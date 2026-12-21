//! Profils Seatbelt des fils, application par le fils (`sandbox_init`) et preuve par le principal (`sandbox_check`).

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;

use utsushi_ipc::Peer;

use super::os;

unsafe extern "C" {
    fn sandbox_init(profile: *const c_char, flags: u64, errorbuf: *mut *mut c_char) -> c_int;
    fn sandbox_free_error(errorbuf: *mut c_char);
}

/// SPI de libsystem_sandbox : 1 si l'opération est refusée au processus (ou, sans opération, s'il est confiné), 0
/// sinon. Rend aussi 1 pour un PID inexistant (constaté en M.1), d'où les contrôles de [`prove`].
type SandboxCheck = unsafe extern "C" fn(libc::pid_t, *const c_char, c_int, ...) -> c_int;

/// Plafond mémoire du fils audio, comme sous Windows (`child.rs`).
pub const AUDIO_MEMORY_LIMIT_BYTES: u64 = 32 << 20;
/// Plafond mémoire du fils de sous-titres, comme sous Windows (`child.rs`, mesures du lot ST.10).
pub const SUBTITLE_MEMORY_LIMIT_BYTES: u64 = 256 << 20;

const VIDEO_SERVICE: &str = "com.apple.coremedia.videodecoder";
const AUDIO_SERVICE: &str = "com.apple.audio.AudioComponentRegistrar";

/// Rôle d'un fils : il fixe son profil de confinement et son plafond mémoire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildRole {
    Analyze,
    Decode,
    Audio,
    Subtitles,
}

impl ChildRole {
    pub(super) const ALL: [ChildRole; 4] =
        [ChildRole::Analyze, ChildRole::Decode, ChildRole::Audio, ChildRole::Subtitles];

    /// L'interlocuteur correspondant de la session IPC.
    pub(super) fn peer(self) -> Peer {
        match self {
            ChildRole::Analyze => Peer::Analyze,
            ChildRole::Decode => Peer::Decode,
            ChildRole::Audio => Peer::Audio,
            ChildRole::Subtitles => Peer::Subtitles,
        }
    }

    /// Plafond de l'empreinte physique, appliqué par le noyau, ou `None` pour les fils sans plafond sous Windows.
    pub fn memory_limit(self) -> Option<u64> {
        match self {
            ChildRole::Audio => Some(AUDIO_MEMORY_LIMIT_BYTES),
            ChildRole::Subtitles => Some(SUBTITLE_MEMORY_LIMIT_BYTES),
            ChildRole::Analyze | ChildRole::Decode => None,
        }
    }
}

/// Profil du rôle, en refus par défaut et sans aucune exécution permise : un fils ne peut pas se relancer pour perdre
/// son plafond mémoire. Chaque règle est nécessaire (`spikes/m1-confinement/profil.sh`). `exe_dir` : dossier de
/// l'exécutable du fils, sans lien symbolique.
pub(super) fn profile(role: ChildRole, exe_dir: &str) -> String {
    let rules = match role {
        // Le fichier arrive par descripteur : rien d'autre à autoriser.
        ChildRole::Analyze | ChildRole::Subtitles => String::new(),
        ChildRole::Audio => format!(
            r#"(allow file-read-data file-read-metadata (subpath "/System/Library/Components") (subpath "/System/Library/Frameworks"))
(allow mach-lookup (global-name "{AUDIO_SERVICE}"))
"#
        ),
        ChildRole::Decode => format!(
            r#"(allow file-read-data (subpath "/System/Library/Video/Plug-Ins"))
(allow file-read-metadata (literal "{}"))
(allow mach-lookup (global-name "{VIDEO_SERVICE}"))
(allow iokit-open-user-client (iokit-user-client-class "IOSurfaceRootUserClient"))
"#,
            exe_dir.replace('\\', "\\\\").replace('"', "\\\"")
        ),
    };
    format!("(version 1)\n(deny default)\n{rules}")
}

/// Applique `profile` au processus courant, sans retour possible. `false` : confinement refusé par le système.
pub(super) fn enter(profile: &str) -> bool {
    let Ok(profile) = CString::new(profile) else { return false };
    let mut error: *mut c_char = std::ptr::null_mut();
    // SAFETY : chaîne C valide ; le message d'erreur éventuel est libéré par la fonction prévue pour lui.
    unsafe {
        let entered = sandbox_init(profile.as_ptr(), 0, &mut error) == 0;
        if !error.is_null() {
            sandbox_free_error(error);
        }
        entered
    }
}

/// Ce que le système répond sur le confinement d'un fils.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proof {
    Confined,
    NotConfined,
    /// Confiné, mais pas par le profil de son rôle.
    WrongProfile,
    /// Mort, ou pas l'enfant attendu, au moment du constat : la réponse du système ne prouve rien.
    NotAlive,
    /// Le système ne sait pas répondre (interface absente ou réponse inattendue).
    Unknown,
}

/// Preuve du confinement de `pid` par le profil de `role`. Le fils doit être vivant et enfant de `parent` avant et
/// après le constat ; le faucheur ne récolte pas un fils à l'insu du principal, donc le PID n'est pas réutilisé.
pub(super) fn prove(pid: libc::pid_t, parent: libc::pid_t, role: ChildRole, exe_dir: &str) -> Proof {
    let Some(symbol) = os::private_symbol(c"sandbox_check") else { return Proof::Unknown };
    // SAFETY : signature de la SPI, stable depuis macOS 10.7 et éprouvée par le spike M.1.
    let check = unsafe { std::mem::transmute::<*mut c_void, SandboxCheck>(symbol) };
    if !os::is_live_child_of(pid, parent) {
        return Proof::NotAlive;
    }
    let verdict = match denied(check, pid, None, Filter::None) {
        Some(true) if signature_matches(check, pid, role, exe_dir) => Proof::Confined,
        Some(true) => Proof::WrongProfile,
        Some(false) => Proof::NotConfined,
        None => Proof::Unknown,
    };
    if os::is_live_child_of(pid, parent) { verdict } else { Proof::NotAlive }
}

#[derive(Clone, Copy)]
enum Filter<'a> {
    None,
    Path(&'a str),
    MachService(&'a str),
}

/// Le système refuse-t-il `operation` à `pid` (sans opération : est-il confiné) ? `None` : réponse inexploitable.
fn denied(check: SandboxCheck, pid: libc::pid_t, operation: Option<&CStr>, filter: Filter<'_>) -> Option<bool> {
    const PATH: c_int = 1;
    const GLOBAL_NAME: c_int = 2;
    // Une question posée au système n'est pas une tentative du fils : rien au journal.
    const NO_REPORT: c_int = 0x4000_0000;

    let operation = operation.map_or(std::ptr::null(), CStr::as_ptr);
    let (kind, value) = match filter {
        Filter::None => (0, None),
        Filter::Path(path) => (PATH, Some(CString::new(path).ok()?)),
        Filter::MachService(name) => (GLOBAL_NAME, Some(CString::new(name).ok()?)),
    };
    // SAFETY : chaînes C vivantes pendant l'appel ; l'argument variadique suit le type de filtre annoncé.
    let answer = unsafe {
        match &value {
            Some(value) => check(pid, operation, kind | NO_REPORT, value.as_ptr()),
            None if operation.is_null() => check(pid, operation, 0),
            None => check(pid, operation, NO_REPORT),
        }
    };
    match answer {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

/// Reconnaît le profil du rôle : ses règles sont permises, celles des autres rôles et quelques opérations interdites
/// à tous sont refusées. La règle IOKit et l'exécution ne sont pas interrogeables ainsi (constaté en M.1), et un accès
/// ajouté à un dossier absent de la liste ne se verrait pas : la preuve ne porte que sur les opérations listées.
///
/// Les chemins sondés doivent exister : `sandbox_check` répond « refusé » pour un chemin absent, quel que soit le
/// profil.
fn signature_matches(check: SandboxCheck, pid: libc::pid_t, role: ChildRole, exe_dir: &str) -> bool {
    let decode = role == ChildRole::Decode;
    let audio = role == ChildRole::Audio;
    let Some(home) = std::env::home_dir().and_then(|home| home.canonicalize().ok()) else { return false };
    let Some(home) = home.to_str() else { return false };
    let expected = [
        (c"mach-lookup", Filter::MachService(VIDEO_SERVICE), decode),
        (c"mach-lookup", Filter::MachService(AUDIO_SERVICE), audio),
        (c"file-read-data", Filter::Path("/System/Library/Video/Plug-Ins/AppleVideoDecoder.bundle"), decode),
        (c"file-read-metadata", Filter::Path(exe_dir), decode),
        (c"file-read-data", Filter::Path("/System/Library/Components/AudioCodecs.component"), audio),
        (c"file-read-data", Filter::Path("/private/etc/hosts"), false),
        (c"file-read-data", Filter::Path("/private/tmp"), false),
        (c"file-read-data", Filter::Path("/Volumes"), false),
        (c"file-read-data", Filter::Path("/Users"), false),
        (c"file-read-data", Filter::Path(home), false),
        (c"file-write-data", Filter::Path("/private/etc/hosts"), false),
        (c"file-write-data", Filter::Path("/private/tmp"), false),
        (c"file-write-data", Filter::Path(home), false),
        (c"process-fork", Filter::None, false),
        (c"network-outbound", Filter::None, false),
    ];
    expected.iter().all(|&(operation, filter, allowed)| denied(check, pid, Some(operation), filter) == Some(!allowed))
}

/// Dossier de l'exécutable sans lien symbolique : le profil et la preuve doivent nommer le même.
pub(super) fn real_exe_dir(exe: &Path) -> Option<String> {
    Some(exe.canonicalize().ok()?.parent()?.to_str()?.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_profile_denies_by_default_and_allows_nothing_broad() {
        for role in ChildRole::ALL {
            let text = profile(role, "/app");
            assert!(text.starts_with("(version 1)\n(deny default)\n"), "{role:?}");
            for broad in ["process-", "network", "file-write", "file-read*", "(allow mach-lookup)"] {
                assert!(!text.contains(broad), "{role:?} : {broad}");
            }
        }
    }

    #[test]
    fn media_services_are_granted_to_their_role_only() {
        for role in ChildRole::ALL {
            let text = profile(role, "/app");
            assert_eq!(text.contains(VIDEO_SERVICE), role == ChildRole::Decode, "{role:?}");
            assert_eq!(text.contains("IOSurfaceRootUserClient"), role == ChildRole::Decode, "{role:?}");
            assert_eq!(text.contains(AUDIO_SERVICE), role == ChildRole::Audio, "{role:?}");
        }
        assert_eq!(profile(ChildRole::Analyze, "/app"), "(version 1)\n(deny default)\n");
        assert_eq!(profile(ChildRole::Subtitles, "/app"), profile(ChildRole::Analyze, "/app"));
    }

    #[test]
    fn a_path_cannot_close_its_rule() {
        assert!(profile(ChildRole::Decode, r#"/a"b\c"#).contains(r#"(literal "/a\"b\\c")"#));
    }

    #[test]
    fn memory_limits_match_windows() {
        assert_eq!(ChildRole::Audio.memory_limit(), Some(33_554_432));
        assert_eq!(ChildRole::Subtitles.memory_limit(), Some(268_435_456));
        assert_eq!((ChildRole::Analyze.memory_limit(), ChildRole::Decode.memory_limit()), (None, None));
    }

    #[test]
    fn a_missing_process_is_not_proven_confined() {
        let me = std::process::id().cast_signed();
        assert_eq!(prove(libc::pid_t::MAX, me, ChildRole::Analyze, "/app"), Proof::NotAlive);
    }
}
