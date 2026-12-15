//! Pré-vérification des paquets AppX de l'extension Store HEVC Microsoft hors AppContainer (F.2d.3).
//!
//! Déplacé depuis `utsushi-media` vers `utsushi-process` afin que le processus principal puisse
//! interroger `PackageManager` hors AppContainer sans lier D3D11 ni Media Foundation, et sans
//! ajouter de dépendance externe. Le fils `utsushi-decode` continue sa propre re-vérification
//! (`MFTEnumEx`, DACL non inscriptible, `AppxManifest.xml` et ancrage `WindowsApps`).

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows::ApplicationModel::PackageSignatureKind;
use windows::Management::Deployment::PackageManager;
use windows::Win32::Foundation::{ERROR_SUCCESS, GENERIC_ALL, GENERIC_WRITE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW, GetNamedSecurityInfoW,
    SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, EqualSid, GetLengthSid, GetSecurityDescriptorDacl,
    GetSecurityDescriptorOwner, IsValidSid, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
};
use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY, FILE_APPEND_DATA, FILE_DELETE_CHILD, FILE_WRITE_ATTRIBUTES,
    FILE_WRITE_DATA, FILE_WRITE_EA, WRITE_DAC, WRITE_OWNER,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::{GUID, HSTRING, PCWSTR};

/// Identifiants de paquet AppX signés Microsoft autorisés pour l'extension Store HEVC (menace 6).
pub const ALLOWED_HEVC_APPX_FAMILIES: &[&str] =
    &["Microsoft.HEVCVideoExtension_8wekyb3d8bbwe", "Microsoft.HEVCVideoExtensions_8wekyb3d8bbwe"];

/// Éditeur officiel Microsoft requis pour les paquets AppX de l'extension HEVC (menace 6).
pub const ALLOWED_MICROSOFT_PUBLISHER: &str =
    "CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US";

/// Identifiant d'éditeur Microsoft dans les noms de famille et de dossier AppX (`*_8wekyb3d8bbwe`).
pub const ALLOWED_MICROSOFT_PUBLISHER_ID: &str = "8wekyb3d8bbwe";

/// Type de signature d'un paquet AppX vérifié par le système (`Package.SignatureKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppxSignatureKind {
    Store,
    System,
    Other,
}

/// Preuve système d'un paquet AppX réellement installé et vérifié via `PackageManager`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedAppxPackage {
    pub package_family_name: String,
    pub publisher: String,
    pub signature_kind: AppxSignatureKind,
    pub install_dir: PathBuf,
}

/// Garde RAII COM MTA pour les appels WinRT/Shell qui peuvent tourner sur un thread sans `Runtime`.
/// Sans ce compteur de référence MTA propre au thread, un autre thread qui appelle `CoUninitialize()`
/// (ex. `Runtime::drop`) peut détruire l'appartement MTA du processus sous les pieds de `PackageManager`.
pub struct ComMtaGuard(bool);

impl ComMtaGuard {
    pub fn enter() -> Self {
        // SAFETY : `CoInitializeEx` est apparié avec `CoUninitialize` uniquement si le retour est
        // `S_OK` ou `S_FALSE` (`is_ok()`). Si le thread est déjà en STA (`RPC_E_CHANGED_MODE`),
        // COM reste actif sans désinitialisation à faire.
        let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        Self(init)
    }
}

impl Drop for ComMtaGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY : défait exactement l'initialisation réussie dans `enter()`.
            unsafe { CoUninitialize() };
        }
    }
}

/// Constantes ABI Win32 pour les types et drapeaux d'ACE (évite d'ajouter `Win32_System_SystemServices`).
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0x0;
const ACCESS_DENIED_ACE_TYPE: u8 = 0x1;
const ACCESS_ALLOWED_OBJECT_ACE_TYPE: u8 = 0x5;
const ACCESS_DENIED_OBJECT_ACE_TYPE: u8 = 0x6;
const ACCESS_ALLOWED_CALLBACK_ACE_TYPE: u8 = 0x9;
const ACCESS_DENIED_CALLBACK_ACE_TYPE: u8 = 0xA;
const ACCESS_ALLOWED_CALLBACK_OBJECT_ACE_TYPE: u8 = 0xB;
const ACCESS_DENIED_CALLBACK_OBJECT_ACE_TYPE: u8 = 0xC;
const INHERIT_ONLY_ACE: u8 = 0x08;
const ACE_OBJECT_TYPE_PRESENT: u32 = 0x1;
const ACE_INHERITED_OBJECT_TYPE_PRESENT: u32 = 0x2;
/// En-tête fixe d'un SID Win32 : `Revision` (1) + `SubAuthorityCount` (1) + `IdentifierAuthority` (6).
const MIN_SID_HEADER_LEN: usize = 8;

/// Droits d'écriture, de suppression ou de modification d'ACL/propriétaire sur un dossier
/// (`FILE_WRITE_DATA` == `FILE_ADD_FILE`, `FILE_APPEND_DATA` == `FILE_ADD_SUBDIRECTORY`).
const DIR_WRITE_MASK: u32 = FILE_WRITE_DATA.0
    | FILE_APPEND_DATA.0
    | FILE_ADD_FILE.0
    | FILE_ADD_SUBDIRECTORY.0
    | FILE_WRITE_EA.0
    | FILE_DELETE_CHILD.0
    | FILE_WRITE_ATTRIBUTES.0
    | DELETE.0
    | WRITE_DAC.0
    | WRITE_OWNER.0
    | GENERIC_WRITE.0
    | GENERIC_ALL.0;

/// SID système/administrateurs Windows seuls autorisés à posséder ou écrire dans le dossier
/// d'installation d'un paquet AppX (`WindowsApps`, décision de l'utilisateur du 14/12) :
/// - `NT AUTHORITY\SYSTEM` (`S-1-5-18`)
/// - `BUILTIN\Administrators` (`S-1-5-32-544`)
/// - `NT SERVICE\TrustedInstaller` (`S-1-5-80-956008885-...`)
const PRIVILEGED_WINDOWS_SIDS: &[&str] =
    &["S-1-5-18", "S-1-5-32-544", "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"];

struct LocalMemGuard(HLOCAL);

impl Drop for LocalMemGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY : mémoire allouée par `GetNamedSecurityInfoW` ou `ConvertStringSidToSidW`.
            unsafe {
                let _ = LocalFree(Some(self.0));
            }
        }
    }
}

fn wide_null_terminated(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

unsafe fn is_privileged_windows_sid(sid: PSID) -> bool {
    if sid.is_invalid() {
        return false;
    }
    for sid_str in PRIVILEGED_WINDOWS_SIDS {
        let wide: Vec<u16> = sid_str.encode_utf16().chain(std::iter::once(0)).collect();
        let mut allowed_sid = PSID::default();
        if unsafe { ConvertStringSidToSidW(PCWSTR(wide.as_ptr()), &mut allowed_sid) }.is_ok() {
            let _guard = LocalMemGuard(HLOCAL(allowed_sid.0));
            if unsafe { EqualSid(sid, allowed_sid) }.is_ok() {
                return true;
            }
        }
    }
    false
}

struct ParsedAce {
    is_allow: bool,
    ace_flags: u8,
    mask: u32,
    sid: PSID,
}

unsafe fn parse_and_validate_ace(ace_ptr: *const u8, remaining: usize) -> Option<(ParsedAce, usize)> {
    let header_len = std::mem::size_of::<ACE_HEADER>();
    if remaining < header_len {
        return None;
    }
    let header = unsafe { std::ptr::read_unaligned(ace_ptr.cast::<ACE_HEADER>()) };
    let ace_size = usize::from(header.AceSize);
    if ace_size < header_len || ace_size > remaining || !ace_size.is_multiple_of(4) {
        return None;
    }
    let mask_offset = header_len;
    let u32_len = std::mem::size_of::<u32>();
    let (is_allow, mask, sid_offset) = match header.AceType {
        ACCESS_ALLOWED_ACE_TYPE
        | ACCESS_DENIED_ACE_TYPE
        | ACCESS_ALLOWED_CALLBACK_ACE_TYPE
        | ACCESS_DENIED_CALLBACK_ACE_TYPE => {
            let sid_offset = mask_offset + u32_len;
            if ace_size < sid_offset {
                return None;
            }
            let mask = unsafe { std::ptr::read_unaligned(ace_ptr.add(mask_offset).cast::<u32>()) };
            let is_allow = matches!(header.AceType, ACCESS_ALLOWED_ACE_TYPE | ACCESS_ALLOWED_CALLBACK_ACE_TYPE);
            (is_allow, mask, sid_offset)
        }
        ACCESS_ALLOWED_OBJECT_ACE_TYPE
        | ACCESS_DENIED_OBJECT_ACE_TYPE
        | ACCESS_ALLOWED_CALLBACK_OBJECT_ACE_TYPE
        | ACCESS_DENIED_CALLBACK_OBJECT_ACE_TYPE => {
            let flags_offset = mask_offset + u32_len;
            let base_len = flags_offset + u32_len;
            if ace_size < base_len {
                return None;
            }
            let mask = unsafe { std::ptr::read_unaligned(ace_ptr.add(mask_offset).cast::<u32>()) };
            let flags = unsafe { std::ptr::read_unaligned(ace_ptr.add(flags_offset).cast::<u32>()) };
            if (flags & !(ACE_OBJECT_TYPE_PRESENT | ACE_INHERITED_OBJECT_TYPE_PRESENT)) != 0 {
                return None;
            }
            let mut sid_offset = base_len;
            if (flags & ACE_OBJECT_TYPE_PRESENT) != 0 {
                sid_offset += std::mem::size_of::<GUID>();
            }
            if (flags & ACE_INHERITED_OBJECT_TYPE_PRESENT) != 0 {
                sid_offset += std::mem::size_of::<GUID>();
            }
            let is_allow =
                matches!(header.AceType, ACCESS_ALLOWED_OBJECT_ACE_TYPE | ACCESS_ALLOWED_CALLBACK_OBJECT_ACE_TYPE);
            (is_allow, mask, sid_offset)
        }
        _ => return None,
    };

    let sid_avail = ace_size.checked_sub(sid_offset)?;
    if sid_avail < MIN_SID_HEADER_LEN {
        return None;
    }
    let sid_ptr = unsafe { ace_ptr.add(sid_offset) };
    let sub_auth_count = unsafe { *sid_ptr.add(1) };
    let expected_sid_len = MIN_SID_HEADER_LEN.checked_add(4usize.checked_mul(usize::from(sub_auth_count))?)?;
    if expected_sid_len > sid_avail {
        return None;
    }
    let sid = PSID(sid_ptr.cast_mut().cast());
    if !unsafe { IsValidSid(sid) }.as_bool() {
        return None;
    }
    let sid_len = unsafe { GetLengthSid(sid) } as usize;
    if sid_len == 0 || sid_offset.saturating_add(sid_len) > ace_size {
        return None;
    }
    Some((ParsedAce { is_allow, ace_flags: header.AceFlags, mask, sid }, ace_size))
}

unsafe fn is_dacl_protected(owner: PSID, dacl: *const ACL) -> bool {
    if dacl.is_null() || owner.is_invalid() || !unsafe { IsValidSid(owner) }.as_bool() {
        return false;
    }
    if !unsafe { is_privileged_windows_sid(owner) } {
        return false;
    }
    let acl = unsafe { *dacl };
    let acl_size = usize::from(acl.AclSize);
    let mut offset = std::mem::size_of::<ACL>();
    if acl_size < offset {
        return false;
    }
    let base = dacl.cast::<u8>();
    for _ in 0..u32::from(acl.AceCount) {
        let remaining = acl_size - offset;
        let Some((ace, ace_size)) = (unsafe { parse_and_validate_ace(base.add(offset), remaining) }) else {
            return false;
        };
        offset += ace_size;
        if !ace.is_allow || (ace.ace_flags & INHERIT_ONLY_ACE) != 0 || (ace.mask & DIR_WRITE_MASK) == 0 {
            continue;
        }
        if !unsafe { is_privileged_windows_sid(ace.sid) } {
            return false;
        }
    }
    true
}

/// Évalue la même politique DACL sur un descripteur de sécurité au format SDDL (tests).
pub fn is_sddl_protected_dacl(sddl: &str) -> bool {
    let wide: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY : conversion SDDL lecture seule ; `sd` est libéré par `LocalMemGuard`.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(wide.as_ptr()), SDDL_REVISION_1, &mut sd, None)
    }
    .is_err()
        || sd.is_invalid()
    {
        return false;
    }
    let _sd_guard = LocalMemGuard(HLOCAL(sd.0));
    let mut owner = PSID::default();
    let mut owner_defaulted = windows::core::BOOL(0);
    if unsafe { GetSecurityDescriptorOwner(sd, &mut owner, &mut owner_defaulted) }.is_err() {
        return false;
    }
    let mut dacl_present = windows::core::BOOL(0);
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut dacl_defaulted = windows::core::BOOL(0);
    if unsafe { GetSecurityDescriptorDacl(sd, &mut dacl_present, &mut dacl, &mut dacl_defaulted) }.is_err() {
        return false;
    }
    if !dacl_present.as_bool() || dacl.is_null() {
        return false;
    }
    unsafe { is_dacl_protected(owner, dacl) }
}

/// Vérifie que le dossier d'installation `install_dir` existe, se canonicalise et que sa DACL
/// ainsi que son propriétaire n'autorisent aucune écriture hors SID privilégiés Windows/administrateurs.
pub fn is_package_dir_protected_dacl(install_dir: &Path) -> bool {
    let Ok(canonical) = std::fs::canonicalize(install_dir) else {
        return false;
    };
    if !canonical.is_dir() {
        return false;
    }
    let wide = wide_null_terminated(&canonical);
    let mut owner = PSID::default();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY : lecture seule du descripteur de sécurité ; `sd` est libéré par `LocalMemGuard`.
    let status = unsafe {
        GetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            Some(&mut dacl),
            None,
            &mut sd,
        )
    };
    let _sd_guard = LocalMemGuard(HLOCAL(sd.0));
    if status != ERROR_SUCCESS {
        return false;
    }
    unsafe { is_dacl_protected(owner, dacl) }
}

/// Vérifie qu'un paquet AppX installé provient bien de Microsoft avec une signature `Store` ou
/// `System` et que son dossier d'installation est protégé par DACL contre l'écriture non administrateur.
pub fn is_trusted_microsoft_appx(pkg: &VerifiedAppxPackage) -> bool {
    ALLOWED_HEVC_APPX_FAMILIES.contains(&pkg.package_family_name.as_str())
        && matches!(pkg.signature_kind, AppxSignatureKind::Store | AppxSignatureKind::System)
        && pkg.publisher == ALLOWED_MICROSOFT_PUBLISHER
        && !pkg.install_dir.as_os_str().is_empty()
        && is_package_dir_protected_dacl(&pkg.install_dir)
}

/// Interroge Windows (`PackageManager`) pour vérifier qu'un paquet AppX de cette famille est
/// réellement installé, signé `Store` ou `System` et édité par Microsoft.
pub fn query_verified_appx_package(package_family_name: &str) -> Option<VerifiedAppxPackage> {
    query_verified_appx_package_with_entry_hook(package_family_name, || {})
}

/// Variante interne permettant aux tests de synchronisation d'observer exactement le moment où
/// `ComMtaGuard` et `PackageManager` sont entrés avant de poursuivre l'énumération.
#[doc(hidden)]
pub fn query_verified_appx_package_with_entry_hook(
    package_family_name: &str,
    on_entered: impl FnOnce(),
) -> Option<VerifiedAppxPackage> {
    if !ALLOWED_HEVC_APPX_FAMILIES.contains(&package_family_name) {
        on_entered();
        return None;
    }
    // Déclaré avant tout objet WinRT afin que `PackageManager` et ses itérateurs soient libérés
    // avant `CoUninitialize()` (ordre inverse de déclaration).
    let _com = ComMtaGuard::enter();
    let pm = PackageManager::new();
    on_entered();
    let pm = pm.ok()?;
    let empty_sid = HSTRING::new();
    let family = HSTRING::from(package_family_name);
    let packages = pm.FindPackagesByUserSecurityIdPackageFamilyName(&empty_sid, &family).ok()?;
    for pkg in packages {
        let sig = match pkg.SignatureKind().ok()? {
            PackageSignatureKind::Store => AppxSignatureKind::Store,
            PackageSignatureKind::System => AppxSignatureKind::System,
            _ => AppxSignatureKind::Other,
        };
        let id = pkg.Id().ok()?;
        let actual_family = id.FamilyName().ok()?.to_string();
        let publisher = id.Publisher().ok()?.to_string();
        let install_dir = PathBuf::from(pkg.InstalledPath().ok()?.to_string());
        let verified =
            VerifiedAppxPackage { package_family_name: actual_family, publisher, signature_kind: sig, install_dir };
        if verified.package_family_name == package_family_name && is_trusted_microsoft_appx(&verified) {
            return Some(verified);
        }
    }
    None
}

/// Pré-vérification hors AppContainer de l'extension Store HEVC Microsoft (parcourt la liste blanche).
pub fn query_verified_hevc_appx_package() -> Option<VerifiedAppxPackage> {
    ALLOWED_HEVC_APPX_FAMILIES.iter().find_map(|fam| query_verified_appx_package(fam))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_raw_acl(acl_size_override: Option<u16>, aces: &[&[u8]]) -> Vec<u32> {
        let mut bytes = Vec::new();
        let computed_size: usize = 8 + aces.iter().map(|a| a.len()).sum::<usize>();
        let acl_size = acl_size_override.unwrap_or(computed_size as u16);
        let ace_count = aces.len() as u16;
        bytes.push(4u8);
        bytes.push(0u8);
        bytes.extend_from_slice(&acl_size.to_le_bytes());
        bytes.extend_from_slice(&ace_count.to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        for ace in aces {
            bytes.extend_from_slice(ace);
        }
        while !bytes.len().is_multiple_of(4) {
            bytes.push(0);
        }
        bytes.as_chunks::<4>().0.iter().map(|&c| u32::from_le_bytes(c)).collect()
    }

    fn system_sid_bytes() -> Vec<u8> {
        let mut sid = vec![1u8, 1u8, 0, 0, 0, 0, 0, 5];
        sid.extend_from_slice(&18u32.to_le_bytes());
        sid
    }

    fn with_system_owner<F: FnOnce(PSID)>(f: F) {
        let wide: Vec<u16> = "S-1-5-18".encode_utf16().chain(std::iter::once(0)).collect();
        let mut owner = PSID::default();
        unsafe { ConvertStringSidToSidW(PCWSTR(wide.as_ptr()), &mut owner) }.expect("SYSTEM SID");
        let _guard = LocalMemGuard(HLOCAL(owner.0));
        f(owner);
    }

    #[test]
    fn truncated_deny_ace_is_rejected() {
        with_system_owner(|owner| {
            let mut no_sid_deny = Vec::new();
            no_sid_deny.push(ACCESS_DENIED_ACE_TYPE);
            no_sid_deny.push(0u8);
            no_sid_deny.extend_from_slice(&8u16.to_le_bytes());
            no_sid_deny.extend_from_slice(&0x0012_00a9u32.to_le_bytes());
            let acl_buf = build_raw_acl(None, &[&no_sid_deny]);
            let dacl = acl_buf.as_ptr().cast::<ACL>();
            assert!(!unsafe { is_dacl_protected(owner, dacl) }, "une ACE de refus sans SID doit être refusée");

            let mut trunc_sid_deny = Vec::new();
            trunc_sid_deny.push(ACCESS_DENIED_ACE_TYPE);
            trunc_sid_deny.push(0u8);
            trunc_sid_deny.extend_from_slice(&20u16.to_le_bytes());
            trunc_sid_deny.extend_from_slice(&0x0012_00a9u32.to_le_bytes());
            trunc_sid_deny.extend_from_slice(&[1, 2, 0, 0, 0, 0, 0, 5]);
            trunc_sid_deny.extend_from_slice(&32u32.to_le_bytes());
            let acl_buf = build_raw_acl(None, &[&trunc_sid_deny]);
            let dacl = acl_buf.as_ptr().cast::<ACL>();
            assert!(!unsafe { is_dacl_protected(owner, dacl) }, "une ACE de refus avec SID tronqué doit être refusée");

            let mut overflow_deny = Vec::new();
            overflow_deny.push(ACCESS_DENIED_ACE_TYPE);
            overflow_deny.push(0u8);
            overflow_deny.extend_from_slice(&64u16.to_le_bytes());
            overflow_deny.extend_from_slice(&0x0012_00a9u32.to_le_bytes());
            overflow_deny.extend_from_slice(&system_sid_bytes());
            let acl_buf = build_raw_acl(Some(28), &[&overflow_deny]);
            let dacl = acl_buf.as_ptr().cast::<ACL>();
            assert!(
                !unsafe { is_dacl_protected(owner, dacl) },
                "une ACE de refus dont AceSize dépasse la taille restante de l'ACL doit être refusée"
            );
        });
    }

    #[test]
    fn truncated_or_sidless_object_read_ace_is_rejected() {
        with_system_owner(|owner| {
            let mut sidless_obj = Vec::new();
            sidless_obj.push(ACCESS_ALLOWED_OBJECT_ACE_TYPE);
            sidless_obj.push(0u8);
            sidless_obj.extend_from_slice(&12u16.to_le_bytes());
            sidless_obj.extend_from_slice(&0x0012_00a9u32.to_le_bytes());
            sidless_obj.extend_from_slice(&0u32.to_le_bytes());
            let acl_buf = build_raw_acl(None, &[&sidless_obj]);
            let dacl = acl_buf.as_ptr().cast::<ACL>();
            assert!(!unsafe { is_dacl_protected(owner, dacl) }, "une ACE objet de lecture sans SID doit être refusée");

            let mut guid_only_obj = Vec::new();
            guid_only_obj.push(ACCESS_ALLOWED_OBJECT_ACE_TYPE);
            guid_only_obj.push(0u8);
            guid_only_obj.extend_from_slice(&28u16.to_le_bytes());
            guid_only_obj.extend_from_slice(&0x0012_00a9u32.to_le_bytes());
            guid_only_obj.extend_from_slice(&0x1u32.to_le_bytes());
            guid_only_obj.extend_from_slice(&[0u8; 16]);
            let acl_buf = build_raw_acl(None, &[&guid_only_obj]);
            let dacl = acl_buf.as_ptr().cast::<ACL>();
            assert!(
                !unsafe { is_dacl_protected(owner, dacl) },
                "une ACE objet de lecture avec ObjectType mais sans SID doit être refusée"
            );

            let mut trunc_obj = Vec::new();
            trunc_obj.push(ACCESS_ALLOWED_OBJECT_ACE_TYPE);
            trunc_obj.push(0u8);
            trunc_obj.extend_from_slice(&52u16.to_le_bytes());
            trunc_obj.extend_from_slice(&0x0012_00a9u32.to_le_bytes());
            trunc_obj.extend_from_slice(&0x3u32.to_le_bytes());
            trunc_obj.extend_from_slice(&[0u8; 32]);
            trunc_obj.extend_from_slice(&[1, 1, 0, 0, 0, 0, 0, 5]);
            let acl_buf = build_raw_acl(None, &[&trunc_obj]);
            let dacl = acl_buf.as_ptr().cast::<ACL>();
            assert!(
                !unsafe { is_dacl_protected(owner, dacl) },
                "une ACE objet de lecture avec SID tronqué doit être refusée"
            );
        });
    }

    #[test]
    fn query_verified_appx_package_rejects_unknown_family() {
        assert!(query_verified_appx_package("ZZ-TEST.FakeHEVC_0000000000000").is_none());
    }
}
