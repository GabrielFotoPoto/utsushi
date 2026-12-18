//! Reparation ciblee des droits NTFS pour le confinement AppContainer (lot pre-version Windows, V2).
//!
//! Quand le zip portable est extrait dans un dossier utilisateur (`Telechargements`, `Bureau`, etc.),
//! le SID `ALL APPLICATION PACKAGES` (`S-1-15-2-1`) n'a pas le droit de lecture et d'execution sur les
//! executables : `utsushi-process` refuse alors tout lancement (pas de repli non confine, D10).
//!
//! Sur accord explicite de l'utilisateur, [`repair_packaged_executables`] (sans parametre libre) :
//! - resout le dossier de l'executable courant et verifie qu'il s'agit d'un paquet installe
//!   (presence des fichiers du paquet, hors arborescence de developpement Cargo) ;
//! - valide que le dossier est un emplacement local reel (ni reseau, ni racine de disque, ni dossier
//!   systeme, ni jonction, lien symbolique ou chemin redirige) et **garde sa poignee ouverte sans
//!   `FILE_SHARE_DELETE`** pendant toute l'operation pour empecher tout renommage TOCTOU ;
//! - ouvre chacun des quatre executables livrables par sa poignee sans suivre les liens
//!   (`FILE_FLAG_OPEN_REPARSE_POINT`) et sans `FILE_SHARE_DELETE`, verifie qu'il s'agit d'un fichier
//!   regulier unique (`nNumberOfLinks == 1`) et que son chemin final canonique correspond exactement
//!   au dossier verrouille et au nom attendu ;
//! - ajoute **uniquement** une entree `(RX)` sans heritage (`NO_INHERITANCE`) pour `S-1-15-2-1`
//!   directement sur chaque poignee ouverte (`SetSecurityInfo`) ;
//! - reverifie l'acces effectif **sur ces memes poignees ouvertes** (`GetSecurityInfo`) avant de
//!   relacher les verrous ;
//! - en cas d'echec, tente de restaurer la DACL d'origine de tous les fichiers deja modifies et
//!   remonte explicitement le fichier concerne ainsi que tout echec de restauration.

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
    FILE_LIST_DIRECTORY, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GETFINALPATHNAMEBYHANDLE_FLAGS, GetDriveTypeW, GetFileAttributesW, GetFileInformationByHandle,
    GetFinalPathNameByHandleW, INVALID_FILE_ATTRIBUTES, OPEN_EXISTING, READ_CONTROL, SYNCHRONIZE, VOLUME_NAME_DOS,
    WRITE_DAC,
};
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

use crate::appcontainer::check_dacl_for_sid;

/// Les quatre executables livrables dans le paquet Windows (docs/LOT-PREVERSION-WINDOWS.md, section 1).
pub const DELIVERABLE_EXES: &[&str] =
    &["utsushi.exe", "utsushi-decode.exe", "utsushi-analyze-child.exe", "utsushi-audio.exe"];

/// Fichiers marqueurs obligatoires d'un paquet portable Windows assemble (`scripts/package-windows.ps1`).
const PACKAGE_MARKERS: &[&str] = &["LICENSE", "README-PREVERSION.md", "THIRD-PARTY-LICENSES"];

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

/// Raison d'un refus d'emplacement (garde-fous P2 et distinction paquet / dev).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalReason {
    NotAbsolute,
    NetworkPath,
    DriveRoot,
    SystemFolder,
    ReparsePointOrRedirected,
    NotADirectory,
    NotAPackagedInstall,
}

/// Echec de la reparation des droits, avec fichier concerne et etat de la restauration (rollback).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepairError {
    RefusedLocation(RefusalReason),
    InvalidExecutable { file: &'static str },
    PermissionDenied { file: &'static str, code: u32, rollback_failed: Vec<&'static str> },
    StillUnreadable { file: &'static str, rollback_failed: Vec<&'static str> },
    OsError { file: Option<&'static str>, code: u32, rollback_failed: Vec<&'static str> },
}

impl RepairError {
    /// Nom fixe de l'executable concerne (jamais un chemin personnel), si applicable.
    pub fn file(&self) -> Option<&'static str> {
        match self {
            RepairError::RefusedLocation(_) => None,
            RepairError::InvalidExecutable { file }
            | RepairError::PermissionDenied { file, .. }
            | RepairError::StillUnreadable { file, .. } => Some(file),
            RepairError::OsError { file, .. } => *file,
        }
    }

    /// Liste des executables dont la restauration (rollback) a echoue (vide si restaure proprement).
    pub fn rollback_failed(&self) -> &[&'static str] {
        match self {
            RepairError::PermissionDenied { rollback_failed, .. }
            | RepairError::StillUnreadable { rollback_failed, .. }
            | RepairError::OsError { rollback_failed, .. } => rollback_failed,
            RepairError::RefusedLocation(_) | RepairError::InvalidExecutable { .. } => &[],
        }
    }

    /// Identifiant fixe pour le journal local (aucune donnee personnelle ni chemin).
    pub fn log_code(&self) -> &'static str {
        if !self.rollback_failed().is_empty() {
            return "rollback-failed";
        }
        match self {
            RepairError::RefusedLocation(RefusalReason::NotAPackagedInstall) => "not-packaged",
            RepairError::RefusedLocation(_) => "refused-location",
            RepairError::InvalidExecutable { .. } => "invalid-executable",
            RepairError::PermissionDenied { .. } => "permission-denied",
            RepairError::StillUnreadable { .. } => "still-unreadable",
            RepairError::OsError { .. } => "os-error",
        }
    }
}

impl fmt::Display for RepairError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RepairError::RefusedLocation(RefusalReason::NotAPackagedInstall) => {
                write!(f, "reparation reservee a un paquet Utsushi installe (refusee en dossier de developpement)")
            }
            RepairError::RefusedLocation(_) => {
                write!(f, "emplacement refuse pour la reparation automatique des droits")
            }
            RepairError::InvalidExecutable { file } => {
                write!(f, "executable manquant ou non conforme : {file}")
            }
            RepairError::PermissionDenied { file, rollback_failed, .. } => {
                if rollback_failed.is_empty() {
                    write!(f, "droits insuffisants sur {file} (droits precedents restaures)")
                } else {
                    write!(
                        f,
                        "droits insuffisants sur {file} et echec de restauration sur {}",
                        rollback_failed.join(", ")
                    )
                }
            }
            RepairError::StillUnreadable { file, rollback_failed } => {
                if rollback_failed.is_empty() {
                    write!(f, "{file} reste illisible par le confinement (droits precedents restaures)")
                } else {
                    write!(
                        f,
                        "{file} reste illisible par le confinement et echec de restauration sur {}",
                        rollback_failed.join(", ")
                    )
                }
            }
            RepairError::OsError { file, rollback_failed, .. } => {
                let target = file.unwrap_or("dossier");
                if rollback_failed.is_empty() {
                    write!(f, "erreur systeme lors de la reparation de {target}")
                } else {
                    write!(f, "erreur systeme sur {target} et echec de restauration sur {}", rollback_failed.join(", "))
                }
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
            // SAFETY : pointeur alloue par Win32 (`GetSecurityInfo` / `SetEntriesInAclW` / `ConvertStringSidToSidW`).
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0)));
            }
        }
    }
}

/// Identifiant noyau d'un fichier ou dossier sur un volume NTFS (`GetFileInformationByHandle`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileId {
    volume: u32,
    high: u32,
    low: u32,
}

impl FileId {
    fn from_info(info: &BY_HANDLE_FILE_INFORMATION) -> Self {
        Self { volume: info.dwVolumeSerialNumber, high: info.nFileIndexHigh, low: info.nFileIndexLow }
    }
}

struct LockedExecutable {
    name: &'static str,
    handle: OwnedHandle,
    file_id: FileId,
    _old_sd: OwnedLocalMem,
    old_dacl: *mut ACL,
    already_readable: bool,
}

/// Retire le prefixe `\\?\` d'un chemin DOS canonique, ou renvoie `None` pour un chemin UNC (`\\?\UNC\`).
fn strip_verbatim_dos(s: &str) -> Option<&str> {
    if s.starts_with(r"\\?\UNC\") {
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

/// Retourne `true` si `clean` (sans `\\?\`) est la racine d'un disque (`X:` ou `X:\`).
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
        return Err(RepairError::OsError { file: None, code, rollback_failed: Vec::new() });
    }
    let mut buf = vec![0u16; needed as usize + 1];
    // SAFETY : tampon alloue de taille suffisante.
    let len = unsafe { GetFinalPathNameByHandleW(handle, &mut buf, flags) };
    if len == 0 || (len as usize) >= buf.len() {
        let code = std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32;
        return Err(RepairError::OsError { file: None, code, rollback_failed: Vec::new() });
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

/// Verifie que `dir` correspond a un paquet portable installe et non a un dossier de developpement Cargo.
fn verify_packaged_install(canonical_dir: &Path) -> Result<(), RepairError> {
    let norm = normalize_for_compare(&canonical_dir.to_string_lossy());
    if norm.ends_with(r"\target\debug")
        || norm.ends_with(r"\target\release")
        || norm.contains(r"\target\debug\")
        || norm.contains(r"\target\release\")
    {
        return Err(RepairError::RefusedLocation(RefusalReason::NotAPackagedInstall));
    }
    // Si un `Cargo.toml` existe dans le dossier ou ses trois ancetres directs, c'est un depot de dev.
    let mut ancestor = Some(canonical_dir);
    for _ in 0..4 {
        let Some(cur) = ancestor else { break };
        if cur.join("Cargo.toml").exists() {
            return Err(RepairError::RefusedLocation(RefusalReason::NotAPackagedInstall));
        }
        ancestor = cur.parent();
    }
    // Tous les marqueurs du paquet doivent etre presents comme fichiers reguliers (non liens).
    for marker in PACKAGE_MARKERS {
        let p = canonical_dir.join(marker);
        let wide = HSTRING::from(p.as_os_str());
        // SAFETY : lecture seule des attributs du fichier marqueur.
        let attrs = unsafe { GetFileAttributesW(PCWSTR(wide.as_ptr())) };
        if attrs == INVALID_FILE_ATTRIBUTES
            || (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0
            || (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
        {
            return Err(RepairError::RefusedLocation(RefusalReason::NotAPackagedInstall));
        }
    }
    Ok(())
}

/// Valide que `dir` satisfait tous les garde-fous P2 et retourne son chemin canonique DOS,
/// sa **poignee ouverte sans `FILE_SHARE_DELETE`** (avec `FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE`
/// pour bloquer reellement tout renommage du dossier avant meme d'ouvrir les fichiers) et son `FileId`.
fn validate_and_lock_dir(dir: &Path) -> Result<(PathBuf, OwnedHandle, FileId), RepairError> {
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

    // Ouvre le dossier sans suivre un eventuel lien ET sans `FILE_SHARE_DELETE`.
    // `FILE_LIST_DIRECTORY` (acces non-metadonnees) impose le partage Windows et bloque tout renommage.
    let wide_dir = HSTRING::from(clean);
    // SAFETY : ouverture en lecture/liste avec `FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT`
    // et sans `FILE_SHARE_DELETE` (bloque tout renommage du dossier tant que la poignee reste ouverte).
    let dir_handle = unsafe {
        CreateFileW(
            PCWSTR(wide_dir.as_ptr()),
            FILE_LIST_DIRECTORY.0 | FILE_READ_ATTRIBUTES.0 | SYNCHRONIZE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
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
    // SAFETY : `dir_handle` est valide et reste ouvert.
    if unsafe { GetFileInformationByHandle(dir_handle.0, &mut info) }.is_err() {
        return Err(RepairError::RefusedLocation(RefusalReason::NotADirectory));
    }
    if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        return Err(RepairError::RefusedLocation(RefusalReason::ReparsePointOrRedirected));
    }
    if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) == 0 {
        return Err(RepairError::RefusedLocation(RefusalReason::NotADirectory));
    }
    let dir_id = FileId::from_info(&info);

    // Relit le chemin final sur la poignee verrouillee puis verifie les ancetres.
    let final_raw = final_path_of_handle(dir_handle.0)?;
    let final_clean = strip_verbatim_dos(&final_raw).ok_or(RepairError::RefusedLocation(RefusalReason::NetworkPath))?;

    let norm_input = normalize_for_compare(clean);
    let norm_final = normalize_for_compare(final_clean);
    if norm_input != norm_final {
        return Err(RepairError::RefusedLocation(RefusalReason::ReparsePointOrRedirected));
    }
    if is_drive_root(final_clean) {
        return Err(RepairError::RefusedLocation(RefusalReason::DriveRoot));
    }

    // Aucun ancetre ne doit etre un reparse point (verifie apres verrouillage de la poignee du dossier).
    check_no_reparse_in_ancestors(final_clean)?;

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

    let canonical_dir = PathBuf::from(final_clean);
    verify_packaged_install(&canonical_dir)?;

    Ok((canonical_dir, dir_handle, dir_id))
}

fn handle_readable_by_all_app_packages(handle: HANDLE, all_app_packages_sid: PSID) -> Result<bool, u32> {
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    // SAFETY : lecture de la DACL sur une poignee ouverte valide ; `sd` est libere avant retour.
    let err = unsafe {
        GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut dacl),
            None,
            Some(&mut sd),
        )
    };
    if err.0 != 0 {
        return Err(err.0);
    }
    let _sd_guard = OwnedLocalMem(sd.0);
    check_dacl_for_sid(dacl, all_app_packages_sid)
}

fn open_and_verify_executable(
    canonical_dir: &Path,
    name: &'static str,
    all_app_packages_sid: PSID,
) -> Result<LockedExecutable, RepairError> {
    let expected_path = canonical_dir.join(name);
    let expected_str = expected_path.to_str().ok_or(RepairError::InvalidExecutable { file: name })?;
    let wide_path = HSTRING::from(expected_str);

    // SAFETY : ouvre le fichier lui-meme sans suivre les liens, avec `FILE_READ_DATA` (active le verrou de
    // partage Windows) et sans `FILE_SHARE_DELETE` (bloque tout renommage/suppression pendant l'operation).
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide_path.as_ptr()),
            READ_CONTROL.0 | WRITE_DAC.0 | FILE_READ_ATTRIBUTES.0 | FILE_READ_DATA.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .map_err(|err| {
        let code = (err.code().0 as u32) & 0xFFFF;
        if code == ERROR_ACCESS_DENIED.0 {
            RepairError::PermissionDenied { file: name, code, rollback_failed: Vec::new() }
        } else {
            RepairError::InvalidExecutable { file: name }
        }
    })?;
    if handle == INVALID_HANDLE_VALUE {
        return Err(RepairError::InvalidExecutable { file: name });
    }
    let handle = OwnedHandle(handle);

    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY : `handle` est ouvert et valide.
    if unsafe { GetFileInformationByHandle(handle.0, &mut info) }.is_err() {
        return Err(RepairError::InvalidExecutable { file: name });
    }
    // Exclure reparse points (liens symboliques), repertoires et liens physiques (`nNumberOfLinks != 1`).
    if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
        || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0
        || info.nNumberOfLinks != 1
    {
        return Err(RepairError::InvalidExecutable { file: name });
    }

    let file_id = FileId::from_info(&info);
    // Relire l'identite de chemin sur la poignee ouverte (ferme la fenetre TOCTOU).
    let final_raw = final_path_of_handle(handle.0)?;
    let final_clean = strip_verbatim_dos(&final_raw).ok_or(RepairError::InvalidExecutable { file: name })?;
    if normalize_for_compare(final_clean) != normalize_for_compare(expected_str) {
        return Err(RepairError::InvalidExecutable { file: name });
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
            RepairError::PermissionDenied { file: name, code: err.0, rollback_failed: Vec::new() }
        } else {
            RepairError::OsError { file: Some(name), code: err.0, rollback_failed: Vec::new() }
        });
    }
    let old_sd = OwnedLocalMem(old_sd.0);

    let already_readable = check_dacl_for_sid(old_dacl, all_app_packages_sid).unwrap_or(false);

    Ok(LockedExecutable { name, handle, file_id, _old_sd: old_sd, old_dacl, already_readable })
}

/// Tente de restaurer la DACL d'origine de chaque executable deja modifie, et renvoie les noms
/// des fichiers dont la restauration a echoue (jamais ignore silencieusement).
fn rollback_dacls(
    locked: &[LockedExecutable],
    modified_indices: &[usize],
    fail_rollback_on: Option<&'static str>,
) -> Vec<&'static str> {
    let mut failed = Vec::new();
    for &idx in modified_indices.iter().rev() {
        let item = &locked[idx];
        if fail_rollback_on == Some(item.name) {
            failed.push(item.name);
            continue;
        }
        // SAFETY : `item.handle` et `item.old_dacl` sont toujours vivants.
        let err = unsafe {
            SetSecurityInfo(
                item.handle.0,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(item.old_dacl),
                None,
            )
        };
        if err.0 != 0 {
            failed.push(item.name);
        }
    }
    failed
}

#[derive(Default)]
struct RepairHooks<'a> {
    on_locked: Option<&'a dyn Fn(&Path)>,
    fail_set_on: Option<&'static str>,
    fail_rollback_on: Option<&'static str>,
    expected_dir_id: Option<FileId>,
    expected_self_id: Option<FileId>,
}

fn repair_in_dir_internal(dir: &Path, hooks: RepairHooks<'_>) -> Result<RepairOutcome, RepairError> {
    // 1. Verrouiller le dossier (sans FILE_SHARE_DELETE, avec FILE_LIST_DIRECTORY) et valider P2 + paquet.
    let (canonical_dir, _dir_lock, dir_id) = validate_and_lock_dir(dir)?;
    if let Some(expected_dir) = hooks.expected_dir_id
        && dir_id != expected_dir
    {
        return Err(RepairError::RefusedLocation(RefusalReason::ReparsePointOrRedirected));
    }

    let mut all_app_packages_sid = PSID::default();
    // SAFETY : conversion du SID bien connu `S-1-15-2-1` (`ALL APPLICATION PACKAGES`).
    unsafe { ConvertStringSidToSidW(w!("S-1-15-2-1"), &mut all_app_packages_sid) }.map_err(|e| {
        RepairError::OsError { file: None, code: (e.code().0 as u32) & 0xFFFF, rollback_failed: Vec::new() }
    })?;
    let _sid_guard = OwnedLocalMem(all_app_packages_sid.0);

    // 2. Ouvrir, verifier et verrouiller les 4 executables (sans FILE_SHARE_DELETE) avant toute ecriture.
    let mut locked: Vec<LockedExecutable> = Vec::with_capacity(DELIVERABLE_EXES.len());
    for &name in DELIVERABLE_EXES {
        let item = open_and_verify_executable(&canonical_dir, name, all_app_packages_sid)?;
        if item.file_id.volume != dir_id.volume
            || item.file_id == dir_id
            || locked.iter().any(|prev| prev.file_id == item.file_id)
        {
            return Err(RepairError::InvalidExecutable { file: name });
        }
        if name == DELIVERABLE_EXES[0]
            && let Some(expected_self) = hooks.expected_self_id
            && item.file_id != expected_self
        {
            return Err(RepairError::RefusedLocation(RefusalReason::ReparsePointOrRedirected));
        }
        locked.push(item);
    }

    if let Some(cb) = hooks.on_locked {
        cb(&canonical_dir);
    }

    // 3. P3 : si tous sont deja lisibles par `S-1-15-2-1`, ne rien modifier.
    if locked.iter().all(|item| item.already_readable) {
        return Ok(RepairOutcome::AlreadyReadable);
    }

    // 4. Poser l'ACE `(RX)` sans heritage sur chaque poignee ouverte qui en a besoin.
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
        if hooks.fail_set_on == Some(item.name) {
            let rollback_failed = rollback_dacls(&locked, &modified_indices, hooks.fail_rollback_on);
            return Err(RepairError::PermissionDenied {
                file: item.name,
                code: ERROR_ACCESS_DENIED.0,
                rollback_failed,
            });
        }
        let mut new_dacl: *mut ACL = std::ptr::null_mut();
        // SAFETY : `item.old_dacl` provient de `GetSecurityInfo`, `ea` pointe vers le SID valide.
        let err = unsafe { SetEntriesInAclW(Some(&[ea]), Some(item.old_dacl), &mut new_dacl) };
        if err.0 != 0 {
            let rollback_failed = rollback_dacls(&locked, &modified_indices, hooks.fail_rollback_on);
            return Err(RepairError::OsError { file: Some(item.name), code: err.0, rollback_failed });
        }
        let _new_dacl_guard = OwnedLocalMem(new_dacl.cast());

        // SAFETY : application par la poignee deja ouverte et verrouillee (zero TOCTOU).
        let set_err = unsafe {
            SetSecurityInfo(item.handle.0, SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, None, None, Some(new_dacl), None)
        };
        if set_err.0 != 0 {
            let rollback_failed = rollback_dacls(&locked, &modified_indices, hooks.fail_rollback_on);
            return Err(if set_err == ERROR_ACCESS_DENIED {
                RepairError::PermissionDenied { file: item.name, code: set_err.0, rollback_failed }
            } else {
                RepairError::OsError { file: Some(item.name), code: set_err.0, rollback_failed }
            });
        }
        modified_indices.push(idx);
    }

    // 5. Reverifier l'acces effectif SUR LES MEMES POIGNEES OUVERTES (zero re-ouverture par chemin).
    for item in &locked {
        match handle_readable_by_all_app_packages(item.handle.0, all_app_packages_sid) {
            Ok(true) => {}
            Ok(false) | Err(_) => {
                let rollback_failed = rollback_dacls(&locked, &modified_indices, hooks.fail_rollback_on);
                return Err(RepairError::StillUnreadable { file: item.name, rollback_failed });
            }
        }
    }

    // `_dir_lock` et toutes les poignees de `locked` sont liberes ici seulement, apres controle final.
    Ok(RepairOutcome::Repaired)
}

/// Lit le `FileId` d'un fichier ou dossier existant sans suivre les liens.
fn file_id_of_path(path: &Path, is_dir: bool) -> Result<FileId, RepairError> {
    let wide = HSTRING::from(path.as_os_str());
    let flags =
        if is_dir { FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT } else { FILE_FLAG_OPEN_REPARSE_POINT };
    // SAFETY : lecture seule d'attributs pour relever l'identifiant noyau `(volume, high, low)`.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            flags,
            None,
        )
    }
    .map_err(|_| RepairError::RefusedLocation(RefusalReason::NotADirectory))?;
    if handle == INVALID_HANDLE_VALUE {
        return Err(RepairError::RefusedLocation(RefusalReason::NotADirectory));
    }
    let handle = OwnedHandle(handle);
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY : `handle` est ouvert et valide.
    if unsafe { GetFileInformationByHandle(handle.0, &mut info) }.is_err() {
        return Err(RepairError::RefusedLocation(RefusalReason::NotADirectory));
    }
    Ok(FileId::from_info(&info))
}

/// Unique point d'entree public : repare les droits des quatre executables livrables voisins de
/// `current_exe()`, uniquement dans un paquet portable installe, sans aucun parametre libre.
pub fn repair_packaged_executables() -> Result<RepairOutcome, RepairError> {
    let exe = std::env::current_exe().map_err(|e| RepairError::OsError {
        file: None,
        code: e.raw_os_error().unwrap_or(0) as u32,
        rollback_failed: Vec::new(),
    })?;
    let dir = exe.parent().ok_or(RepairError::RefusedLocation(RefusalReason::NotADirectory))?;
    let expected_self_id = file_id_of_path(&exe, false)?;
    let expected_dir_id = file_id_of_path(dir, true)?;
    repair_in_dir_internal(
        dir,
        RepairHooks {
            expected_dir_id: Some(expected_dir_id),
            expected_self_id: Some(expected_self_id),
            ..Default::default()
        },
    )
}

/// Point d'entree reserve aux tests d'integration (`test-faults` interdit en release par CD8).
#[cfg(all(feature = "test-faults", debug_assertions))]
pub fn repair_packaged_in_for_test(dir: &Path) -> Result<RepairOutcome, RepairError> {
    repair_in_dir_internal(dir, RepairHooks::default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    static NEXT_TEST_ID: AtomicU64 = AtomicU64::new(1);

    struct ScratchDir(PathBuf);

    impl ScratchDir {
        fn new(tag: &str) -> Self {
            let id = NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed);
            let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
            let clean = base.to_string_lossy().strip_prefix(r"\\?\").map(PathBuf::from).unwrap_or(base);
            let path = clean.join(format!("ZZ-TEST-acl-unit-{tag}-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("creation dossier temporaire");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn make_private_package(dir: &Path) {
        let user = std::env::var("USERNAME").expect("USERNAME");
        let status = Command::new("icacls")
            .arg(dir)
            .args(["/inheritance:r", "/grant:r", &format!("{user}:(OI)(CI)F"), "/grant", "SYSTEM:(OI)(CI)F"])
            .status()
            .expect("icacls");
        assert!(status.success());
        for exe in DELIVERABLE_EXES {
            fs::write(dir.join(exe), b"ZZ-TEST-EXE").expect("exe");
        }
        for marker in PACKAGE_MARKERS {
            fs::write(dir.join(marker), b"ZZ-TEST-MARKER").expect("marker");
        }
    }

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
            validate_and_lock_dir(Path::new(r"\\serveur\partage\utsushi")).err(),
            Some(RepairError::RefusedLocation(RefusalReason::NetworkPath))
        );
        assert_eq!(
            validate_and_lock_dir(Path::new(r"C:\")).err(),
            Some(RepairError::RefusedLocation(RefusalReason::DriveRoot))
        );
        assert_eq!(
            validate_and_lock_dir(Path::new(r"dossier\relatif")).err(),
            Some(RepairError::RefusedLocation(RefusalReason::NotAbsolute))
        );
        if let Ok(sys) = std::env::var("SystemRoot") {
            assert_eq!(
                validate_and_lock_dir(Path::new(&sys)).err(),
                Some(RepairError::RefusedLocation(RefusalReason::SystemFolder))
            );
            assert_eq!(
                validate_and_lock_dir(&Path::new(&sys).join("System32")).err(),
                Some(RepairError::RefusedLocation(RefusalReason::SystemFolder))
            );
        }
    }

    #[test]
    fn toctou_poignee_dossier_seule_bloque_renommage_avec_erreur_partage() {
        // Test TDD : avec UNIQUEMENT la poignee du dossier ouverte (avant d'ouvrir les 4 exe),
        // une tentative de renommage du dossier doit echouer avec ERROR_SHARING_VIOLATION (32) ;
        // une fois la poignee fermee (temoin positif), le meme renommage doit reussir.
        let tmp = ScratchDir::new("toctou-dir-only");
        make_private_package(tmp.path());

        let (_canonical, dir_lock, _dir_id) = validate_and_lock_dir(tmp.path()).expect("verrouillage dossier");
        let renamed_dir =
            tmp.path().with_file_name(format!("{}-renomme", tmp.path().file_name().unwrap().to_string_lossy()));

        let err = fs::rename(tmp.path(), &renamed_dir)
            .expect_err("TOCTOU : la poignee du dossier seule doit bloquer son renommage");
        assert_eq!(
            err.raw_os_error(),
            Some(32), // ERROR_SHARING_VIOLATION
            "code Win32 exact ERROR_SHARING_VIOLATION (32) attendu, recu : {err:?}"
        );

        // Temoin positif : apres fermeture de la poignee du dossier, le meme renommage reussit.
        drop(dir_lock);
        fs::rename(tmp.path(), &renamed_dir).expect("temoin positif : le renommage doit reussir apres drop(dir_lock)");
        fs::rename(&renamed_dir, tmp.path()).expect("restauration dossier temporaire");
    }

    #[test]
    fn toctou_renommage_dossier_et_fichier_bloque_pendant_reparation() {
        let tmp = ScratchDir::new("toctou");
        make_private_package(tmp.path());

        let hook_ran = AtomicBool::new(false);
        let dir_rename_blocked = AtomicBool::new(false);
        let file_rename_blocked = AtomicBool::new(false);

        let renamed_dir =
            tmp.path().with_file_name(format!("{}-renomme", tmp.path().file_name().unwrap().to_string_lossy()));

        let outcome = repair_in_dir_internal(
            tmp.path(),
            RepairHooks {
                on_locked: Some(&|locked_dir| {
                    hook_ran.store(true, Ordering::SeqCst);
                    // Tentative de renommage du dossier pendant l'operation : doit echouer avec ERROR_SHARING_VIOLATION (32).
                    dir_rename_blocked.store(
                        fs::rename(locked_dir, &renamed_dir).err().and_then(|e| e.raw_os_error()) == Some(32),
                        Ordering::SeqCst,
                    );
                    // Tentative de renommage d'un executable pendant l'operation : doit echouer avec ERROR_SHARING_VIOLATION (32).
                    let exe = locked_dir.join(DELIVERABLE_EXES[1]);
                    let exe_alt = locked_dir.join("echange.exe");
                    file_rename_blocked.store(
                        fs::rename(&exe, &exe_alt).err().and_then(|e| e.raw_os_error()) == Some(32),
                        Ordering::SeqCst,
                    );
                }),
                ..Default::default()
            },
        )
        .expect("reparation nominale");

        assert_eq!(outcome, RepairOutcome::Repaired);
        assert!(hook_ran.load(Ordering::SeqCst));
        assert!(dir_rename_blocked.load(Ordering::SeqCst), "TOCTOU : le renommage du dossier doit etre bloque");
        assert!(file_rename_blocked.load(Ordering::SeqCst), "TOCTOU : le renommage d'un exe doit etre bloque");

        // Temoins positifs : une fois la reparation terminee (poignees fermees), les deux renommages reussissent.
        let exe = tmp.path().join(DELIVERABLE_EXES[1]);
        let exe_alt = tmp.path().join("echange.exe");
        fs::rename(&exe, &exe_alt).expect("temoin positif : renommage exe apres fermeture des poignees");
        fs::rename(&exe_alt, &exe).expect("restauration exe");
        fs::rename(tmp.path(), &renamed_dir).expect("temoin positif : renommage dossier apres fermeture des poignees");
        fs::rename(&renamed_dir, tmp.path()).expect("restauration dossier");
    }

    #[test]
    fn hors_paquet_et_dossier_dev_refuses() {
        // 1. Dossier sans marqueurs de paquet (LICENSE / README-PREVERSION.md / THIRD-PARTY-LICENSES).
        let no_markers = ScratchDir::new("sans-marqueurs");
        let user = std::env::var("USERNAME").expect("USERNAME");
        let _ = Command::new("icacls")
            .arg(no_markers.path())
            .args(["/inheritance:r", "/grant:r", &format!("{user}:(OI)(CI)F"), "/grant", "SYSTEM:(OI)(CI)F"])
            .status();
        for exe in DELIVERABLE_EXES {
            fs::write(no_markers.path().join(exe), b"ZZ-TEST-EXE").expect("exe");
        }
        assert_eq!(
            repair_in_dir_internal(no_markers.path(), RepairHooks::default()),
            Err(RepairError::RefusedLocation(RefusalReason::NotAPackagedInstall))
        );

        // 2. Dossier dans un depot de dev (Cargo.toml present dans un ancetre).
        let dev_root = ScratchDir::new("dev-repo");
        fs::write(dev_root.path().join("Cargo.toml"), b"[workspace]").expect("Cargo.toml");
        let pkg_inside_dev = dev_root.path().join("sous");
        fs::create_dir_all(&pkg_inside_dev).expect("sous");
        make_private_package(&pkg_inside_dev);
        assert_eq!(
            repair_in_dir_internal(&pkg_inside_dev, RepairHooks::default()),
            Err(RepairError::RefusedLocation(RefusalReason::NotAPackagedInstall))
        );

        // 3. Appel direct depuis un binaire de test Cargo (`target\debug\deps`) : refuse (hors paquet ou jonction target).
        assert!(matches!(
            repair_packaged_executables(),
            Err(RepairError::RefusedLocation(
                RefusalReason::NotAPackagedInstall | RefusalReason::ReparsePointOrRedirected
            ))
        ));
    }

    #[test]
    fn rollback_remonte_fichier_concerne_et_echec_de_restauration() {
        // Cas A : echec sur le 3e exe, rollback reussi sur les 2 premiers.
        let tmp_ok = ScratchDir::new("rb-ok");
        make_private_package(tmp_ok.path());
        let err = repair_in_dir_internal(
            tmp_ok.path(),
            RepairHooks { fail_set_on: Some(DELIVERABLE_EXES[2]), ..Default::default() },
        )
        .expect_err("echec provoque");
        assert_eq!(
            err,
            RepairError::PermissionDenied {
                file: DELIVERABLE_EXES[2],
                code: ERROR_ACCESS_DENIED.0,
                rollback_failed: Vec::new(),
            }
        );
        assert_eq!(err.log_code(), "permission-denied");

        // Cas B : echec sur le 3e exe ET echec de rollback sur le 1er exe -> remonte explicitement.
        let tmp_fail = ScratchDir::new("rb-fail");
        make_private_package(tmp_fail.path());
        let err_rb = repair_in_dir_internal(
            tmp_fail.path(),
            RepairHooks {
                fail_set_on: Some(DELIVERABLE_EXES[2]),
                fail_rollback_on: Some(DELIVERABLE_EXES[0]),
                ..Default::default()
            },
        )
        .expect_err("echec provoque avec rollback en echec");
        assert_eq!(
            err_rb,
            RepairError::PermissionDenied {
                file: DELIVERABLE_EXES[2],
                code: ERROR_ACCESS_DENIED.0,
                rollback_failed: vec![DELIVERABLE_EXES[0]],
            }
        );
        assert_eq!(err_rb.rollback_failed(), &[DELIVERABLE_EXES[0]]);
        assert_eq!(err_rb.log_code(), "rollback-failed");
    }
}
