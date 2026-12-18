//! Confinement Seatbelt du fils (`sandbox_init`, profil SBPL en refus par defaut). Le profil est le resultat de
//! l'essai sur ce Mac : chaque autorisation est la pour VideoToolbox (voir RAPPORT.md). M.1 compare cette voie a
//! App Sandbox et XPC ; ici on verifie seulement que le decodage materiel et le partage tiennent sous confinement.

use std::ffi::{c_char, c_int, CStr, CString};

extern "C" {
    fn sandbox_init(profile: *const c_char, flags: u64, errorbuf: *mut *mut c_char) -> c_int;
    fn sandbox_free_error(errorbuf: *mut c_char);
}

/// Profil du fils de decodage, en refus par defaut. Chaque autorisation a ete trouvee par elimination sur ce Mac
/// (RAPPORT.md) : sans elle, VideoToolbox echoue. Rien d'autre n'est permis : ni fichier par chemin hors de
/// `/System/Library`, ni ecriture, ni reseau, ni lancement de processus. Le fichier video arrive deja ouvert.
/// `exe_dir` : dossier de l'executable (CoreFoundation y cherche le paquet principal ; en production, le `.app`).
pub fn decode_profile(exe_dir: &str) -> String {
    let quoted = exe_dir.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        r#"(version 1)
(deny default)
(allow file-read-data (subpath "/System/Library"))
(allow file-read-metadata (literal "{quoted}"))
(allow mach-lookup (global-name "com.apple.coremedia.videodecoder"))
(allow iokit-open-user-client (iokit-user-client-class "IOSurfaceRootUserClient"))
(allow sysctl-read (sysctl-name-prefix "hw."))
"#
    )
}

/// Applique le profil au processus courant (irreversible).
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
        // SAFETY : message C termine par un nul, libere juste apres la copie.
        let m = unsafe { CStr::from_ptr(error) }.to_string_lossy().into_owned();
        unsafe { sandbox_free_error(error) };
        m
    };
    Err(format!("sandbox_init : {message}"))
}

/// Bits du controle de confinement (cote fils, apres `enter`) : 1 = l'operation a ete refusee.
pub const DENIED_OPEN_BY_PATH: u32 = 1;
pub const DENIED_NETWORK: u32 = 2;
pub const DENIED_SPAWN: u32 = 4;
pub const DENIED_WRITE: u32 = 8;
pub const ALL_DENIED: u32 = 15;

/// Essaie ce qu'un fils compromis tenterait : rouvrir le media par son chemin, joindre le reseau, lancer un
/// processus, ecrire un fichier. Rend les bits des operations refusees.
pub fn check(media_path: &str) -> u32 {
    let mut denied = 0;
    if std::fs::File::open(media_path).is_err() {
        denied |= DENIED_OPEN_BY_PATH;
    }
    if std::net::TcpStream::connect_timeout(&"127.0.0.1:9".parse().unwrap(), std::time::Duration::from_millis(300))
        .map_err(|e| e.kind() == std::io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(libc::EPERM))
        .err()
        .unwrap_or(false)
    {
        denied |= DENIED_NETWORK;
    }
    if std::process::Command::new("/usr/bin/true").status().is_err() {
        denied |= DENIED_SPAWN;
    }
    let tmp = std::env::temp_dir().join(format!("utsushi-m2-{}", std::process::id()));
    if std::fs::write(&tmp, b"x").is_err() && std::fs::write("/private/tmp/utsushi-m2-probe", b"x").is_err() {
        denied |= DENIED_WRITE;
    }
    denied
}
