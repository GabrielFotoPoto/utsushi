//! Reparation ciblee des droits NTFS pour le confinement AppContainer (lot pre-version Windows, V2).
//!
//! Quand le zip portable est extrait dans un dossier utilisateur (`Telechargements`, `Bureau`, etc.),
//! le SID `ALL APPLICATION PACKAGES` (`S-1-15-2-1`) n'a pas le droit de lecture et d'execution sur les
//! executables : `utsushi-process` refuse alors tout lancement (pas de repli non confine, D10).
//!
//! Sur accord explicite de l'utilisateur, [`repair_appcontainer_executables`] :
//! - valide que le dossier est un emplacement local reel (ni reseau, ni racine de disque, ni dossier
//!   systeme, ni jonction, lien symbolique ou chemin redirige) ;
//! - ouvre chacun des quatre executables livrables par sa poignee sans suivre les liens
//!   (`FILE_FLAG_OPEN_REPARSE_POINT`), verifie que c'est un fichier regulier unique (`nNumberOfLinks == 1`)
//!   et que son chemin final canonique correspond exactement au dossier valide et au nom attendu ;
//! - ajoute **uniquement** une entree `(RX)` sans heritage (`NO_INHERITANCE`) pour `S-1-15-2-1`
//!   directement sur chaque poignee ouverte (aucun droit modifie sur le dossier ni sur d'autres fichiers) ;
//! - reverifie l'acces effectif de chacun des quatre executables avant de conclure ;
//! - restaure la DACL d'origine de tous les fichiers deja modifies si une etape echoue (rollback).

use std::fmt;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertStringSidToSidW, EXPLICIT_ACCESS_W, GRANT_ACCESS, GetSecurityInfo, SE_FILE_OBJECT, SetEntriesInAclW,
    SetSecurityInfo, TRUSTEE_IS_SID, TRUSTEE_IS_WELL_KNOWN_GROUP, TRUSTEE_W,
};
use windows::Win32::Security::{ACL, DACL_SECURITY_INFORMATION, NO_INHERITANCE, PSECURITY_DESCRIPTOR, PSID};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ,
    FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GETFINALPATHNAMEBYHANDLE_FLAGS, GetDriveTypeW, GetFileAttributesW, GetFileInformationByHandle,
    GetFinalPathNameByHandleW, INVALID_FILE_ATTRIBUTES, OPEN_EXISTING, READ_CONTROL, VOLUME_NAME_DOS, WRITE_DAC,
};
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

use crate::appcontainer::{check_dacl_for_sid, exe_readable_by_all_app_packages};

/// Les quatre executables livrables dans le paquet Windows (docs/LOT-PREVERSION-WINDOWS.md, section 1).
pub const DELIVERABLE_EXES: &[&str] =
    &["utsushi.exe", "utsushi-decode.exe", "utsushi-analyze-child.exe", "utsushi-audio.exe"];

/// Constante Win32 `DRIVE_REMOTE` (lecteur reseau).
const DRIVE_REMOTE: u32 = 4;

/// Resultat nominal d'une demande de reparation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepairOutcome {
    /// Tous les executables etaient deja lisibles par `S-1-15-2-1` : aucune ACL modifiee (P3).
    AlreadyReadable,
    /// L'entree `(RX)` sans heritage pour `S-1-15-2-1` a ete posee sur les executables et reverifiee.
    Repaired,
}

/// Raison d'un refus d'emplacement (garde-fous P2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalReason {
    NotAbsolute,
    NetworkPath,
    DriveRoot,
    SystemFolder,
    ReparsePointOrRedirected,
    NotADirectory,
}

/// Echec de la reparation des droits (avec rollback garanti si une modification avait commence).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepairError {
    RefusedLocation(RefusalReason),
    InvalidExecutable { name: String },
    PermissionDenied { code: u32 },
    StillUnreadable,
    OsError { code: u32 },
}

impl fmt::Display for RepairError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RepairError::RefusedLocation(_) => {
                write!(f, "emplacement refuse pour la reparation automatique des droits")
            }
            RepairError::InvalidExecutable { .. } => {
                write!(f, "executable manquant ou non conforme dans le dossier de l'application")
            }
            RepairError::PermissionDenied { .. } => {
                write!(f, "droits insuffisants pour modifier les autorisations des executables")
            }
            RepairError::StillUnreadable => {
                write!(f, "les executables restent illisibles par le confinement apres modification")
            }
            RepairError::OsError { .. } => {
                write!(f, "erreur systeme lors de la reparation des autorisations")
            }
        }
    }
}

impl std::error::Error for RepairError {}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            // SAFETY : poignee Win32 possedee, fermee une seule fois.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct OwnedLocalMem(*mut core::ffi::c_void);

impl Drop for OwnedLocalMem {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY : pointeur alloue par Win32 (`LocalAlloc` / `GetSecurityInfo` / `SetEntriesInAclW` / `ConvertStringSidToSidW`).
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0)));
            }
        }
    }
}

struct LockedExecutable {
    path: PathBuf,
    handle: OwnedHandle,
    _old_sd: OwnedLocalMem,
    old_dacl: *mut ACL,
    already_readable: bool,
}

/// Retire le prefixe `\\?\` d'un chemin DOS canonique, ou renvoie `None` pour un chemin UNC (`\\?\UNC\`).
fn strip_verbatim_dos(s: &str) -> Option<&str> {
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        let _ = rest;
        return None;
    }
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        return Some(rest);
    }
    if s.starts_with(r"\\") {
        return None;
    }
    Some(s)
}

/// Normalise une chaine de chemin Windows pour comparaison insensible a la casse (sans separateur final).
fn normalize_for_compare(s: &str) -> String {
    let mut out = s.replace('/', "\\");
    while out.len() > 3 && out.ends_with('\\') {
        out.pop();
    }
    out.to_ascii_lowercase()
}

/// Retourne `true` si `path` (sans `\\?\`) est la racine d'un disque (`X:` ou `X:\`).
fn is_drive_root(clean: &str) -> bool {
    let bytes = clean.as_bytes();
    (bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || (bytes.len() == 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/'))
}

/// Retourne `true` si `norm_path` (minuscules, `\` sans slash final) est egal ou sous `norm_prefix`.
fn is_same_or_under(norm_path: &str, norm_prefix: &str) -> bool {
    if norm_prefix.is_empty() {
        return false;
    }
    if norm_path == norm_prefix {
        return true;
    }
    norm_path.starts_with(norm_prefix) && norm_path.as_bytes().get(norm_prefix.len()) == Some(&b'\\')
}

/// Lit le chemin final normalise (`VOLUME_NAME_DOS | FILE_NAME_NORMALIZED`) d'une poignee ouverte.
fn final_path_of_handle(handle: HANDLE) -> Result<String, RepairError> {
    let flags = GETFINALPATHNAMEBYHANDLE_FLAGS(FILE_NAME_NORMALIZED.0 | VOLUME_NAME_DOS.0);
    // SAFETY : premiere requete avec tampon vide pour obtenir la taille requise (en u16).
    let needed = unsafe { GetFinalPathNameByHandleW(handle, &mut [], flags) };
    if needed == 0 {
        let code = std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32;
        return Err(RepairError::OsError { code });
    }
    let mut buf = vec![0u16; needed as usize + 1];
    // SAFETY : tampon alloue de taille suffisante.
    let len = unsafe { GetFinalPathNameByHandleW(handle, &mut buf, flags) };
    if len == 0 || (len as usize) >= buf.len() {
        let code = std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32;
        return Err(RepairError::OsError { code });
    }
    String::from_utf16(&buf[..len as usize])
        .map_err(|_| RepairError::RefusedLocation(RefusalReason::ReparsePointOrRedirected))
}

/// Verifie qu'aucun composant du chemin `clean` (de `X:\a` jusqu'a `clean`) n'est un reparse point.
fn check_no_reparse_in_ancestors(clean: &str) -> Result<(), RepairError> {
    let mut current = PathBuf::new();
    for component in Path::new(clean).components() {
        current.push(component);
        let cur_str = current.to_string_lossy();
        if is_drive_root(&cur_str) {
            continue;
        }
        let wide = HSTRING::from(current.as_os_str());
        // SAFETY : lecture seule des attributs du chemin.
        let attrs = unsafe { GetFileAttributesW(PCWSTR(wide.as_ptr())) };
        if attrs == INVALID_FILE_ATTRIBUTES {
            return Err(RepairError::RefusedLocation(RefusalReason::NotADirectory));
        }
        if (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
            return Err(RepairError::RefusedLocation(RefusalReason::ReparsePointOrRedirected));
        }
    }
    Ok(())
}

/// Verifie que `dir` satisfait tous les garde-fous P2 et retourne son chemin canonique DOS (sans `\\?\`).
fn validate_repair_dir(dir: &Path) -> Result<PathBuf, RepairError> {
    let raw = dir.to_str().ok_or(RepairError::RefusedLocation(RefusalReason::NotAbsolute))?;
    let clean = strip_verbatim_dos(raw).ok_or(RepairError::RefusedLocation(RefusalReason::NetworkPath))?;

    if !Path::new(clean).is_absolute() || clean.contains("..") {
        return Err(RepairError::RefusedLocation(RefusalReason::NotAbsolute));
    }
    if is_drive_root(clean) {
        return Err(RepairError::RefusedLocation(RefusalReason::DriveRoot));
    }

    // Verifie que le lecteur n'est pas un lecteur reseau mappe (ex. Z:\).
    let drive_root = format!("{}\\", &clean[..2]);
    let wide_root = HSTRING::from(drive_root.as_str());
    // SAFETY : lecture seule du type de volume.
    if unsafe { GetDriveTypeW(PCWSTR(wide_root.as_ptr())) } == DRIVE_REMOTE {
        return Err(RepairError::RefusedLocation(RefusalReason::NetworkPath));
    }

    // Aucun ancetre ni le dossier lui-meme ne doit etre une jonction ou un lien symbolique.
    check_no_reparse_in_ancestors(clean)?;

    // Ouvre le dossier sans suivre un eventuel lien et relit son chemin final canonique.
    let wide_dir = HSTRING::from(clean);
    // SAFETY : ouverture en lecture d'attributs seulement avec `FILE_FLAG_OPEN_REPARSE_POINT`.
    let dir_handle = unsafe {
        CreateFileW(
            PCWSTR(wide_dir.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .map_err(|_| RepairError::RefusedLocation(RefusalReason::NotADirectory))?;
    if dir_handle == INVALID_HANDLE_VALUE {
        return Err(RepairError::RefusedLocation(RefusalReason::NotADirectory));
    }
    let dir_handle = OwnedHandle(dir_handle);

    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY : `dir_handle` est valide.
    if unsafe { GetFileInformationByHandle(dir_handle.0, &mut info) }.is_err() {
        return Err(RepairError::RefusedLocation(RefusalReason::NotADirectory));
    }
    if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        return Err(RepairError::RefusedLocation(RefusalReason::ReparsePointOrRedirected));
    }
    if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) == 0 {
        return Err(RepairError::RefusedLocation(RefusalReason::NotADirectory));
    }

    let final_raw = final_path_of_handle(dir_handle.0)?;
    let final_clean = strip_verbatim_dos(&final_raw).ok_or(RepairError::RefusedLocation(RefusalReason::NetworkPath))?;

    // Si le chemin final differe du chemin demande (ex. `subst`, redirection, jonction), refuser.
    let norm_input = normalize_for_compare(clean);
    let norm_final = normalize_for_compare(final_clean);
    if norm_input != norm_final {
        return Err(RepairError::RefusedLocation(RefusalReason::ReparsePointOrRedirected));
    }
    if is_drive_root(final_clean) {
        return Err(RepairError::RefusedLocation(RefusalReason::DriveRoot));
    }

    // Refuser le dossier systeme Windows (`SystemRoot`, `WINDIR`, `C:\Windows`).
    for var in ["SystemRoot", "WINDIR"] {
        if let Ok(sys) = std::env::var(var) {
            let norm_sys = normalize_for_compare(&sys);
            if is_same_or_under(&norm_final, &norm_sys) {
                return Err(RepairError::RefusedLocation(RefusalReason::SystemFolder));
            }
        }
    }
    if is_same_or_under(&norm_final, r"c:\windows") {
        return Err(RepairError::RefusedLocation(RefusalReason::SystemFolder));
    }

    Ok(PathBuf::from(final_clean))
}

fn open_and_verify_executable(
    canonical_dir: &Path,
    name: &str,
    all_app_packages_sid: PSID,
) -> Result<LockedExecutable, RepairError> {
    if name.is_empty() || name.contains('\\') || name.contains('/') || name.contains("..") {
        return Err(RepairError::InvalidExecutable { name: name.to_string() });
    }
    let expected_path = canonical_dir.join(name);
    let expected_str =
        expected_path.to_str().ok_or_else(|| RepairError::InvalidExecutable { name: name.to_string() })?;
    let wide_path = HSTRING::from(expected_str);

    // SAFETY : ouvre le fichier lui-meme sans suivre les liens, avec uniquement les droits DACL + attributs.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide_path.as_ptr()),
            READ_CONTROL.0 | WRITE_DAC.0 | FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .map_err(|err| {
        let code = (err.code().0 as u32) & 0xFFFF;
        if code == ERROR_ACCESS_DENIED.0 {
            RepairError::PermissionDenied { code }
        } else {
            RepairError::InvalidExecutable { name: name.to_string() }
        }
    })?;
    if handle == INVALID_HANDLE_VALUE {
        return Err(RepairError::InvalidExecutable { name: name.to_string() });
    }
    let handle = OwnedHandle(handle);

    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY : `handle` est ouvert et valide.
    if unsafe { GetFileInformationByHandle(handle.0, &mut info) }.is_err() {
        return Err(RepairError::InvalidExecutable { name: name.to_string() });
    }
    // Exclure reparse points (liens symboliques), repertoires et liens physiques (`nNumberOfLinks != 1`).
    if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
        || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0
        || info.nNumberOfLinks != 1
    {
        return Err(RepairError::InvalidExecutable { name: name.to_string() });
    }

    // Relire l'identite de chemin sur la poignee ouverte (ferme la fenetre TOCTOU).
    let final_raw = final_path_of_handle(handle.0)?;
    let final_clean =
        strip_verbatim_dos(&final_raw).ok_or_else(|| RepairError::InvalidExecutable { name: name.to_string() })?;
    if normalize_for_compare(final_clean) != normalize_for_compare(expected_str) {
        return Err(RepairError::InvalidExecutable { name: name.to_string() });
    }

    // Lire la DACL actuelle sur la poignee ouverte (sauvegarde pour rollback + controle P3).
    let mut old_sd = PSECURITY_DESCRIPTOR::default();
    let mut old_dacl: *mut ACL = std::ptr::null_mut();
    // SAFETY : lecture de la DACL sur la poignee ouverte ; `old_sd` est libere via `OwnedLocalMem`.
    let err = unsafe {
        GetSecurityInfo(
            handle.0,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut old_dacl),
            None,
            Some(&mut old_sd),
        )
    };
    if err.0 != 0 {
        return Err(if err == ERROR_ACCESS_DENIED {
            RepairError::PermissionDenied { code: err.0 }
        } else {
            RepairError::OsError { code: err.0 }
        });
    }
    let old_sd = OwnedLocalMem(old_sd.0);

    let already_readable = check_dacl_for_sid(old_dacl, all_app_packages_sid).unwrap_or(false);

    Ok(LockedExecutable { path: expected_path, handle, _old_sd: old_sd, old_dacl, already_readable })
}

fn rollback_dacls(locked: &[LockedExecutable], modified_indices: &[usize]) {
    for &idx in modified_indices.iter().rev() {
        let item = &locked[idx];
        // SAFETY : `item.handle` et `item.old_dacl` sont toujours vivants ; restauration best-effort.
        unsafe {
            let _ = SetSecurityInfo(
                item.handle.0,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(item.old_dacl),
                None,
            );
        }
    }
}

/// Repare les droits `(RX)` sans heritage pour `S-1-15-2-1` sur la liste exacte d'executables `exe_names`
/// situes dans `dir`, avec tous les garde-fous P2 et rollback complet en cas d'echec.
pub fn repair_appcontainer_executables_in(dir: &Path, exe_names: &[&str]) -> Result<RepairOutcome, RepairError> {
    if exe_names.is_empty() {
        return Err(RepairError::InvalidExecutable { name: String::new() });
    }

    let canonical_dir = validate_repair_dir(dir)?;

    let mut all_app_packages_sid = PSID::default();
    // SAFETY : conversion du SID bien connu `S-1-15-2-1` (`ALL APPLICATION PACKAGES`).
    unsafe { ConvertStringSidToSidW(w!("S-1-15-2-1"), &mut all_app_packages_sid) }
        .map_err(|e| RepairError::OsError { code: (e.code().0 as u32) & 0xFFFF })?;
    let _sid_guard = OwnedLocalMem(all_app_packages_sid.0);

    // 1. Ouvrir, verifier et sauvegarder la DACL de tous les executables avant toute ecriture.
    let mut locked = Vec::with_capacity(exe_names.len());
    for &name in exe_names {
        locked.push(open_and_verify_executable(&canonical_dir, name, all_app_packages_sid)?);
    }

    // 2. P3 : si tous sont deja lisibles par `S-1-15-2-1`, ne rien modifier.
    if locked.iter().all(|item| item.already_readable) {
        return Ok(RepairOutcome::AlreadyReadable);
    }

    // 3. Poser l'ACE `(RX)` sans heritage sur chaque poignee qui en a besoin.
    let ea = EXPLICIT_ACCESS_W {
        grfAccessPermissions: (FILE_GENERIC_READ | FILE_GENERIC_EXECUTE).0,
        grfAccessMode: GRANT_ACCESS,
        grfInheritance: NO_INHERITANCE,
        Trustee: TRUSTEE_W {
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
            ptstrName: PWSTR(all_app_packages_sid.0.cast()),
            ..Default::default()
        },
    };

    let mut modified_indices = Vec::with_capacity(locked.len());
    for (idx, item) in locked.iter().enumerate() {
        if item.already_readable {
            continue;
        }
        let mut new_dacl: *mut ACL = std::ptr::null_mut();
        // SAFETY : `item.old_dacl` provient de `GetSecurityInfo`, `ea` pointe vers le SID valide.
        let err = unsafe { SetEntriesInAclW(Some(&[ea]), Some(item.old_dacl), &mut new_dacl) };
        if err.0 != 0 {
            rollback_dacls(&locked, &modified_indices);
            return Err(RepairError::OsError { code: err.0 });
        }
        let _new_dacl_guard = OwnedLocalMem(new_dacl.cast());

        // SAFETY : application par la poignee deja ouverte et verifiee (zero TOCTOU).
        let set_err = unsafe {
            SetSecurityInfo(item.handle.0, SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, None, None, Some(new_dacl), None)
        };
        if set_err.0 != 0 {
            rollback_dacls(&locked, &modified_indices);
            return Err(if set_err == ERROR_ACCESS_DENIED {
                RepairError::PermissionDenied { code: set_err.0 }
            } else {
                RepairError::OsError { code: set_err.0 }
            });
        }
        modified_indices.push(idx);
    }

    // 4. Reverifier l'acces effectif de chacun des executables (meme calcul que le produit, P2).
    for item in &locked {
        match exe_readable_by_all_app_packages(&item.path) {
            Ok(true) => {}
            Ok(false) | Err(_) => {
                rollback_dacls(&locked, &modified_indices);
                return Err(RepairError::StillUnreadable);
            }
        }
    }

    Ok(RepairOutcome::Repaired)
}

/// Repare les droits des quatre executables livrables d'Utsushi dans `dir`.
pub fn repair_appcontainer_executables(dir: &Path) -> Result<RepairOutcome, RepairError> {
    repair_appcontainer_executables_in(dir, DELIVERABLE_EXES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_verbatim_et_racine_disque() {
        assert_eq!(strip_verbatim_dos(r"\\?\C:\Users\Test"), Some(r"C:\Users\Test"));
        assert_eq!(strip_verbatim_dos(r"C:\Users\Test"), Some(r"C:\Users\Test"));
        assert_eq!(strip_verbatim_dos(r"\\serveur\partage\utsushi"), None);
        assert_eq!(strip_verbatim_dos(r"\\?\UNC\serveur\partage\utsushi"), None);

        assert!(is_drive_root(r"C:\"));
        assert!(is_drive_root(r"D:"));
        assert!(!is_drive_root(r"C:\Utsushi"));
    }

    #[test]
    fn chemins_interdits_refuses_avant_toute_ouverture() {
        assert_eq!(
            validate_repair_dir(Path::new(r"\\serveur\partage\utsushi")),
            Err(RepairError::RefusedLocation(RefusalReason::NetworkPath))
        );
        assert_eq!(validate_repair_dir(Path::new(r"C:\")), Err(RepairError::RefusedLocation(RefusalReason::DriveRoot)));
        assert_eq!(
            validate_repair_dir(Path::new(r"dossier\relatif")),
            Err(RepairError::RefusedLocation(RefusalReason::NotAbsolute))
        );
        if let Ok(sys) = std::env::var("SystemRoot") {
            assert_eq!(
                validate_repair_dir(Path::new(&sys)),
                Err(RepairError::RefusedLocation(RefusalReason::SystemFolder))
            );
            assert_eq!(
                validate_repair_dir(&Path::new(&sys).join("System32")),
                Err(RepairError::RefusedLocation(RefusalReason::SystemFolder))
            );
        }
    }
}
