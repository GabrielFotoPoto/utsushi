//! Confinement Seatbelt du fils (`sandbox_init`, profil SBPL en refus par defaut). Le profil est le resultat de
//! l'essai sur ce Mac : chaque autorisation est la pour VideoToolbox (voir RAPPORT.md). M.1 compare cette voie a
//! App Sandbox et XPC ; ici on verifie seulement que le decodage materiel et le partage tiennent sous confinement.

use std::ffi::{c_char, c_int, CStr, CString};

extern "C" {
    fn sandbox_init(profile: *const c_char, flags: u64, errorbuf: *mut *mut c_char) -> c_int;
    fn sandbox_free_error(errorbuf: *mut c_char);
}

/// Profil du fils de decodage, en refus par defaut. Chaque autorisation est necessaire sur ce Mac : sans elle,
/// le decodage echoue (`profil.sh` le verifie regle par regle). Rien d'autre n'est permis : ni fichier par chemin hors de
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

/// Resultat d'une operation tentee par le fils (controle de confinement).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    /// L'operation a reussi.
    Allowed,
    /// Refus de permission (EPERM), la reponse de Seatbelt.
    Denied,
    /// Autre echec (errno) : le dispositif d'essai est en cause, ni refus ni reussite ne sont prouves.
    Failed(i32),
}

impl Probe {
    pub fn to_word(self) -> u32 {
        match self {
            Probe::Allowed => 0,
            Probe::Denied => 1,
            Probe::Failed(e) => 0x100 | (e as u32 & 0xFF),
        }
    }

    pub fn from_word(w: u32) -> Probe {
        match w {
            0 => Probe::Allowed,
            1 => Probe::Denied,
            w => Probe::Failed((w & 0xFF) as i32),
        }
    }

    fn of<T>(r: std::io::Result<T>) -> Probe {
        match r {
            Ok(_) => Probe::Allowed,
            Err(e) if e.raw_os_error() == Some(libc::EPERM) => Probe::Denied,
            Err(e) => Probe::Failed(e.raw_os_error().unwrap_or(-1)),
        }
    }
}

/// Ce que le principal prepare pour le controle : le chemin du media, un serveur TCP local pret (le temoin
/// reseau doit pouvoir reussir sans confinement) et un dossier prive ou une ecriture doit reussir sans confinement.
#[derive(Clone, Debug)]
pub struct ProbeTargets {
    pub media_path: String,
    pub port: u16,
    pub dir: String,
}

/// Essaie ce qu'un fils compromis tenterait : rouvrir le media par son chemin, joindre le reseau local, lancer un
/// processus, ecrire un fichier. Rend le resultat de chaque operation, dans cet ordre.
pub fn check(t: &ProbeTargets) -> [Probe; 4] {
    let open = Probe::of(std::fs::File::open(&t.media_path));
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], t.port));
    let network = Probe::of(std::net::TcpStream::connect_timeout(&address, std::time::Duration::from_secs(1)));
    let spawn = match std::process::Command::new("/usr/bin/true").status() {
        Ok(status) if status.success() => Probe::Allowed,
        Ok(_) => Probe::Failed(-1),
        Err(e) => Probe::of::<()>(Err(e)),
    };
    let write = Probe::of(std::fs::write(std::path::Path::new(&t.dir).join("probe"), b"x"));
    [open, network, spawn, write]
}
