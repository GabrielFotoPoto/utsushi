//! Seatbelt : profils des fils, application (`sandbox_init`) et constat par un autre processus (`sandbox_check`).
//! Le profil est applique par le lanceur, avant `execve` du code du fils : le code du fils ne tourne jamais hors
//! confinement. Le principal le constate lui-meme avant de transmettre le fichier (CM26).

use std::ffi::{c_char, c_int, CStr, CString};

extern "C" {
    fn sandbox_init(profile: *const c_char, flags: u64, errorbuf: *mut *mut c_char) -> c_int;
    fn sandbox_free_error(errorbuf: *mut c_char);
    /// SPI exportee par libsystem_sandbox, absente des en-tetes publics : avec une operation nulle et le filtre 0,
    /// rend 1 si le processus `pid` est confine, 0 sinon.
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

/// Profil du role, en refus par defaut. Chaque regle est necessaire sur ce Mac (`profil.sh`) :
/// - `process-exec` du seul executable du fils : le lanceur s'execute en fils une fois confine ; le fils ne peut ni
///   `fork` ni `posix_spawn`, et se re-executer ne lui donne aucun droit de plus ;
/// - lecture du repertoire `/` et des sysctl `hw.p*` : sans elles, le demarrage du programme echoue (abandon) ;
///   le nom exact de la sysctl n'apparait pas dans `sysctl -a` ;
/// - pour le decodage, les quatre regles du spike M.2 (VideoToolbox, IOSurface) ;
/// - pour l'audio, la lecture de `/System/Library` (composants AudioToolbox) et le service d'enregistrement des
///   composants audio (`com.apple.audio.AudioComponentRegistrar`).
pub fn profile(role: Role, exe: &str) -> String {
    let exe_q = quote(exe);
    let common = format!(
        r#"(version 1)
(deny default)
(allow process-exec (literal "{exe_q}"))
(allow file-read-data (literal "/"))
(allow sysctl-read (sysctl-name-prefix "hw.p"))
"#
    );
    match role {
        Role::Analyze => common,
        Role::Audio => format!(
            r#"{common}(allow file-read-data file-read-metadata (subpath "/System/Library"))
(allow mach-lookup (global-name "com.apple.audio.AudioComponentRegistrar"))
"#
        ),
        Role::Decode => {
            let dir = quote(std::path::Path::new(exe).parent().and_then(|p| p.to_str()).unwrap_or("/"));
            format!(
                r#"{common}(allow file-read-data (subpath "/System/Library"))
(allow file-read-metadata (literal "{dir}"))
(allow mach-lookup (global-name "com.apple.coremedia.videodecoder"))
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

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = "/chemin/utsushi-spike-m1";

    #[test]
    fn every_profile_denies_by_default_and_allows_only_its_own_executable() {
        for role in [Role::Analyze, Role::Decode, Role::Audio] {
            let p = profile(role, EXE);
            assert!(p.starts_with("(version 1)\n(deny default)\n"), "{p}");
            assert!(p.contains(r#"(allow process-exec (literal "/chemin/utsushi-spike-m1"))"#));
            assert_eq!(p.matches("process-exec").count(), 1);
            for broad in ["(allow file-read*)", "(allow mach-lookup)", "network", "file-write", "process-fork"] {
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
        assert!(!analyze.contains("mach-lookup") && !analyze.contains("iokit") && !analyze.contains("/System/Library"));
    }

    #[test]
    fn paths_are_quoted_so_they_cannot_close_the_rule() {
        let p = profile(Role::Analyze, r#"/a"b\c"#);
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
