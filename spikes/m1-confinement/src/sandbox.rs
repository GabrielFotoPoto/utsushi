//! Seatbelt : profils des fils, application (`sandbox_init`) et constat par un autre processus (`sandbox_check`).
//! Le profil est applique par le lanceur, avant `execve` du code du fils : le code du fils ne tourne jamais hors
//! confinement. Le principal le constate lui-meme avant de transmettre le fichier (CM26).

use std::ffi::{c_char, c_int, CStr, CString};

extern "C" {
    fn sandbox_init(profile: *const c_char, flags: u64, errorbuf: *mut *mut c_char) -> c_int;
    fn sandbox_free_error(errorbuf: *mut c_char);
    /// SPI exportee par libsystem_sandbox, absente des en-tetes publics : avec une operation nulle et le filtre 0,
    /// rend 1 si le processus `pid` est confine, 0 sinon ; avec une operation et un filtre, 1 si elle est refusee.
    /// Attention : rend aussi 1 pour un PID qui n'existe pas (constate) ; voir `prove`.
    fn sandbox_check(pid: libc::pid_t, operation: *const c_char, filter: c_int, ...) -> c_int;
}

/// Role d'un fils : chacun a son profil (un profil par fils, comme les AppContainer de Windows).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Analyse : lit le fichier par son descripteur, rien d'autre.
    Analyze,
    /// Decodage : profil du spike M.2 (VideoToolbox, IOSurface).
    Decode,
    /// Audio : decodage AAC par AudioToolbox, sortie en memoire partagee.
    Audio,
}

impl Role {
    pub fn parse(s: &str) -> Option<Role> {
        match s {
            "analyze" => Some(Role::Analyze),
            "decode" => Some(Role::Decode),
            "audio" => Some(Role::Audio),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Role::Analyze => "analyze",
            Role::Decode => "decode",
            Role::Audio => "audio",
        }
    }
}

fn quote(path: &str) -> String {
    path.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Profil du role, en refus par defaut, applique par le fils lui-meme avant toute donnee. Aucune execution permise
/// (un fils ne peut pas se re-executer pour perdre sa limite memoire). Chaque regle est necessaire sur ce Mac, et
/// les variantes plus etroites essayees ne suffisent pas (`profil.sh`, RAPPORT.md) :
/// - analyse : rien ;
/// - decodage : lecture des greffons video du systeme (`/System/Library/Video/Plug-Ins`), metadonnees du dossier de
///   l'executable, service `com.apple.coremedia.videodecoder`, classe IOKit `IOSurfaceRootUserClient` ;
/// - audio : lecture de `/System/Library/Components` et `/System/Library/Frameworks` (composants AudioToolbox),
///   service `com.apple.audio.AudioComponentRegistrar`.
pub fn profile(role: Role, exe: &str) -> String {
    let common = "(version 1)\n(deny default)\n";
    match role {
        Role::Analyze => common.to_string(),
        Role::Audio => format!(
            r#"{common}(allow file-read-data file-read-metadata (subpath "/System/Library/Components") (subpath "/System/Library/Frameworks"))
(allow mach-lookup (global-name "{AUDIO_SERVICE}"))
"#
        ),
        Role::Decode => {
            let dir = quote(std::path::Path::new(exe).parent().and_then(|p| p.to_str()).unwrap_or("/"));
            format!(
                r#"{common}(allow file-read-data (subpath "/System/Library/Video/Plug-Ins"))
(allow file-read-metadata (literal "{dir}"))
(allow mach-lookup (global-name "{VIDEO_SERVICE}"))
(allow iokit-open-user-client (iokit-user-client-class "IOSurfaceRootUserClient"))
"#
            )
        }
    }
}

/// Applique `profile` au processus courant (irreversible).
pub fn enter(profile: &str) -> Result<(), String> {
    let c = CString::new(profile).map_err(|_| "profil invalide")?;
    let mut error: *mut c_char = std::ptr::null_mut();
    // SAFETY : chaine C valide ; `error` est rendu par la bibliotheque et libere ci-dessous.
    let rc = unsafe { sandbox_init(c.as_ptr(), 0, &mut error) };
    if rc == 0 {
        return Ok(());
    }
    let message = if error.is_null() {
        "erreur inconnue".to_string()
    } else {
        // SAFETY : `error` est une chaine C allouee par sandbox_init.
        let m = unsafe { CStr::from_ptr(error) }.to_string_lossy().into_owned();
        unsafe { sandbox_free_error(error) };
        m
    };
    Err(format!("sandbox_init : {message}"))
}

/// Etat de confinement du processus `pid`, constate par le systeme : `Some(true)` confine, `Some(false)` non
/// confine, `None` reponse inattendue (le principal la traite comme une absence de preuve).
pub fn is_confined(pid: libc::pid_t) -> Option<bool> {
    // SAFETY : SPI variadique appelee sans argument de filtre.
    match unsafe { sandbox_check(pid, std::ptr::null(), 0) } {
        1 => Some(true),
        0 => Some(false),
        _ => None,
    }
}

/// Le systeme refuse-t-il l'operation `op` a `pid` ? Avec un filtre : nom global Mach (2) ou chemin (1).
/// `None` si la reponse n'est pas un oui ou un non.
fn denies(pid: libc::pid_t, op: &str, filter: Option<(c_int, &str)>) -> Option<bool> {
    const NO_REPORT: c_int = 0x4000_0000;
    let op = CString::new(op).ok()?;
    // SAFETY : chaines C valides pendant l'appel ; argument variadique conforme au type de filtre.
    let rc = match filter {
        Some((kind, value)) => {
            let value = CString::new(value).ok()?;
            unsafe { sandbox_check(pid, op.as_ptr(), kind | NO_REPORT, value.as_ptr()) }
        }
        None => unsafe { sandbox_check(pid, op.as_ptr(), NO_REPORT) },
    };
    match rc {
        1 => Some(true),
        0 => Some(false),
        _ => None,
    }
}

const VIDEO_SERVICE: &str = "com.apple.coremedia.videodecoder";
const AUDIO_SERVICE: &str = "com.apple.audio.AudioComponentRegistrar";
const FILTER_PATH: c_int = 1;
/// Operation, filtre eventuel (type, valeur), refus attendu.
type Check<'a> = (&'a str, Option<(c_int, &'a str)>, bool);
const FILTER_GLOBAL_NAME: c_int = 2;

/// Signature du profil du role, demandee au systeme operation par operation : chaque regle du role est permise,
/// les regles des autres roles et des operations interdites a tous sont refusees. Les regles IOKit et
/// `process-exec` ne sont pas interrogeables par ce moyen ; le profil complet n'est donc pas prouve, seulement
/// ces operations.
fn signature_matches(pid: libc::pid_t, role: Role) -> bool {
    let video_plugin = "/System/Library/Video/Plug-Ins/AppleVideoDecoder.bundle";
    let component = "/System/Library/Components/AudioCodecs.component";
    let exe = crate::os::exe();
    let exe_dir = std::path::Path::new(&exe).parent().map(|d| d.display().to_string()).unwrap_or_default();
    let decode = role == Role::Decode;
    let audio = role == Role::Audio;
    let expected: [Check; 8] = [
        ("mach-lookup", Some((FILTER_GLOBAL_NAME, VIDEO_SERVICE)), !decode),
        ("mach-lookup", Some((FILTER_GLOBAL_NAME, AUDIO_SERVICE)), !audio),
        ("file-read-data", Some((FILTER_PATH, video_plugin)), !decode),
        ("file-read-metadata", Some((FILTER_PATH, &exe_dir)), !decode),
        ("file-read-data", Some((FILTER_PATH, component)), !audio),
        ("process-fork", None, true),
        ("network-outbound", None, true),
        ("file-write-data", Some((FILTER_PATH, "/private/tmp/utsushi-m1-signature")), true),
    ];
    expected.iter().all(|(op, filter, denied)| {
        let got = denies(pid, op, *filter);
        if std::env::var_os("M1_DEBUG_SIGNATURE").is_some() && got != Some(*denied) {
            eprintln!("signature {role:?} : {op} {filter:?} -> {got:?}, attendu refus={denied}");
        }
        got == Some(*denied)
    })
}

/// Resultat de la preuve du confinement d'un fils.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Proof {
    Confined,
    NotConfined,
    /// Confine, mais pas par le profil de son role.
    WrongProfile,
    /// Plus vivant (ou pas l'enfant attendu) au moment du constat : la reponse du systeme ne prouve rien.
    NotAlive,
    Unknown,
}

/// Preuve par le systeme, liee au bon processus : `pid` doit etre vivant et enfant de `parent` avant et apres le
/// constat. Tant que le faucheur ne l'a pas attendu, ce PID ne peut pas etre reutilise ; `sandbox_check` repond 1
/// pour un PID inexistant, d'ou les deux controles. Le profil est reconnu a sa signature (services media).
pub fn prove(pid: libc::pid_t, parent: libc::pid_t, role: Role) -> Proof {
    if !crate::os::alive_child_of(pid, parent) {
        return Proof::NotAlive;
    }
    let confined = is_confined(pid);
    let signature = confined == Some(true) && signature_matches(pid, role);
    if !crate::os::alive_child_of(pid, parent) {
        return Proof::NotAlive;
    }
    match (confined, signature) {
        (Some(true), true) => Proof::Confined,
        (Some(true), false) => Proof::WrongProfile,
        (Some(false), _) => Proof::NotConfined,
        _ => Proof::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = "/chemin/utsushi-spike-m1";

    #[test]
    fn every_profile_denies_by_default_and_allows_no_execution() {
        for role in [Role::Analyze, Role::Decode, Role::Audio] {
            let p = profile(role, EXE);
            assert!(p.starts_with("(version 1)\n(deny default)\n"), "{p}");
            for broad in
                ["process-exec", "(allow file-read*)", "(allow mach-lookup)", "network", "file-write", "process-fork"]
            {
                assert!(!p.contains(broad), "{} : {broad}", role.name());
            }
        }
    }

    #[test]
    fn media_services_are_granted_to_their_role_only() {
        let (analyze, decode, audio) =
            (profile(Role::Analyze, EXE), profile(Role::Decode, EXE), profile(Role::Audio, EXE));
        let video = "com.apple.coremedia.videodecoder";
        let surface = "IOSurfaceRootUserClient";
        let sound = "com.apple.audio.AudioComponentRegistrar";
        assert!(decode.contains(video) && decode.contains(surface) && !decode.contains(sound));
        assert!(audio.contains(sound) && !audio.contains(video) && !audio.contains(surface));
        assert_eq!(analyze, "(version 1)\n(deny default)\n", "l'analyse n'a aucune autorisation");
    }

    #[test]
    fn paths_are_quoted_so_they_cannot_close_the_rule() {
        let p = profile(Role::Decode, r#"/a"b\c/exe"#);
        assert!(p.contains(r#"(literal "/a\"b\\c")"#), "{p}");
    }

    #[test]
    fn roles_round_trip_and_unknown_roles_are_rejected() {
        for role in [Role::Analyze, Role::Decode, Role::Audio] {
            assert_eq!(Role::parse(role.name()), Some(role));
        }
        assert_eq!(Role::parse("principal"), None);
    }
}
