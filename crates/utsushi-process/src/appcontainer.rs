//! Confinement Windows AppContainer : profil persistant idempotent (sans aucune modification d'ACL),
//! bloc d'environnement UTF-16 minimal (CD6) et inspection de jeton (CD1).
//!
//! Tout code `unsafe` de gestion de SID et de jeton est isole ici et commente.

use std::borrow::Cow;
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertStringSidToSidW, GetEffectiveRightsFromAclW, GetNamedSecurityInfoW, SE_FILE_OBJECT, TRUSTEE_IS_SID,
    TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
};
use windows::Win32::Security::Isolation::{CreateAppContainerProfile, DeriveAppContainerSidFromAppContainerName};
use windows::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, EqualSid, FreeSid, GetSidSubAuthority, GetSidSubAuthorityCount,
    GetTokenInformation, PSECURITY_DESCRIPTOR, PSID, TOKEN_APPCONTAINER_INFORMATION, TOKEN_GROUPS,
    TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenAppContainerSid, TokenCapabilities,
    TokenIntegrityLevel, TokenIsAppContainer,
};
use windows::Win32::System::Threading::OpenProcessToken;
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

use crate::launch::SpawnError;

/// Variables systeme strictement necessaires au chargement des DLL et pilotes Windows (CD6).
const ALLOWED_SYSTEM_VARS: &[&str] = &["ComSpec", "SystemDrive", "SystemRoot", "WINDIR"];

/// Longueur maximale d'un nom de profil AppContainer (limite Win32 : 64 caracteres).
const MAX_PROFILE_NAME_LEN: usize = 64;

/// Profil AppContainer Windows sans capacite (zero capability).
///
/// Deux profils distincts sont utilises par Utsushi (`utsushi.analyze` et `utsushi.decode`) afin
/// d'assurer l'isolation laterale (CD13). Aucune donnee personnelle ni chemin n'entre dans le nom.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AppContainerProfile(Cow<'static, str>);

impl AppContainerProfile {
    /// Profil dedie au processus d'analyse (`utsushi-analyze-child.exe`).
    pub const ANALYZE: AppContainerProfile = AppContainerProfile(Cow::Borrowed("utsushi.analyze"));
    /// Profil dedie au processus de decodage (`utsushi-decode.exe`).
    pub const DECODE: AppContainerProfile = AppContainerProfile(Cow::Borrowed("utsushi.decode"));
    /// Profil dedie au processus de decodage audio (`utsushi-audio.exe`, lot son S.1).
    pub const AUDIO: AppContainerProfile = AppContainerProfile(Cow::Borrowed("utsushi.audio"));

    /// Valide et construit un nom de profil AppContainer (ASCII alphanumerique, `.`, `-`, `_` ;
    /// pas de separateur de chemin ni `..`).
    pub fn new(name: impl Into<String>) -> Result<Self, SpawnError> {
        let name = name.into();
        if name.is_empty()
            || name.len() > MAX_PROFILE_NAME_LEN
            || name.starts_with('.')
            || name.contains("..")
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        {
            return Err(SpawnError::InvalidProfile);
        }
        Ok(Self(Cow::Owned(name)))
    }

    pub fn name(&self) -> &str {
        &self.0
    }
}

/// Verrou serialisant la creation de profil AppContainer (non thread-safe cote Win32 lors de la 1re creation).
static PROFILE_LOCK: Mutex<()> = Mutex::new(());

/// SID AppContainer possede, libere par `FreeSid` a la destruction.
pub(crate) struct AppContainerSid(PSID);

impl AppContainerSid {
    /// Cree le profil de facon idempotente (`ERROR_ALREADY_EXISTS` -> `DeriveAppContainerSidFromAppContainerName`),
    /// sans jamais modifier aucune ACL sur le disque.
    pub(crate) fn ensure(profile: &AppContainerProfile) -> Result<Self, SpawnError> {
        let _guard = PROFILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let name = HSTRING::from(profile.name());
        // SAFETY : API Win32 d'isolation AppContainer ; le SID retourne est libere dans `Drop`.
        unsafe {
            match CreateAppContainerProfile(&name, &name, &name, None) {
                Ok(sid) => Ok(Self(sid)),
                Err(e) if e.code() == ERROR_ALREADY_EXISTS.to_hresult() => {
                    let sid = DeriveAppContainerSidFromAppContainerName(&name)
                        .map_err(|err| SpawnError::AppContainerProfileFailed { code: Some(err.code().0) })?;
                    Ok(Self(sid))
                }
                Err(e) => Err(SpawnError::AppContainerProfileFailed { code: Some(e.code().0) }),
            }
        }
    }

    /// Derive le SID d'un profil AppContainer en lecture seule (sans jamais creer de profil ni de dossier).
    pub(crate) fn derive(profile: &AppContainerProfile) -> Result<Self, SpawnError> {
        let name = HSTRING::from(profile.name());
        // SAFETY : derivation pure du SID depuis le nom du profil ; libere par `FreeSid` dans `Drop`.
        let sid = unsafe { DeriveAppContainerSidFromAppContainerName(&name) }
            .map_err(|err| SpawnError::AppContainerProfileFailed { code: Some(err.code().0) })?;
        Ok(Self(sid))
    }

    pub(crate) fn raw(&self) -> PSID {
        self.0
    }
}

impl Drop for AppContainerSid {
    fn drop(&mut self) {
        // SAFETY : `self.0` provient de `CreateAppContainerProfile` ou `DeriveAppContainerSidFromAppContainerName`.
        unsafe {
            FreeSid(self.0);
        }
    }
}

/// Cree le profil AppContainer s'il n'existe pas encore (idempotent, aucune modification d'ACL).
pub fn ensure_appcontainer_profile(profile: &AppContainerProfile) -> Result<(), SpawnError> {
    let _sid = AppContainerSid::ensure(profile)?;
    Ok(())
}

/// Droits minimaux de lecture et d'execution sur un binaire fils (`FILE_READ_DATA | FILE_EXECUTE`).
const FILE_READ_AND_EXECUTE: u32 = 0x0001 | 0x0020;

/// Verdict du controle DACL en lecture seule pour un executable cible en mode AppContainer (CD11, CD15).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DaclVerdict {
    /// Le SID du profil ou `ALL APPLICATION PACKAGES` dispose de `(RX)`.
    Allowed,
    /// Refus prouve : le calcul a reussi pour les deux SID et aucun ne dispose de `(RX)`.
    Denied,
}

/// Combine le resultat du controle sur le SID du profil et celui sur `ALL APPLICATION PACKAGES` :
/// une erreur de calcul ne produit jamais un faux `DaclVerdict::Denied`.
pub(crate) fn combine_dacl_checks(
    profile_check: Result<bool, u32>,
    all_app_packages_check: impl FnOnce() -> Result<bool, u32>,
) -> Result<DaclVerdict, SpawnError> {
    match profile_check {
        Ok(true) => Ok(DaclVerdict::Allowed),
        Ok(false) => match all_app_packages_check() {
            Ok(true) => Ok(DaclVerdict::Allowed),
            Ok(false) => Ok(DaclVerdict::Denied),
            Err(code) => Err(SpawnError::ExecutableAccessCheckFailed { code: Some(code as i32) }),
        },
        Err(code) => match all_app_packages_check() {
            Ok(true) => Ok(DaclVerdict::Allowed),
            Ok(false) | Err(_) => Err(SpawnError::ExecutableAccessCheckFailed { code: Some(code as i32) }),
        },
    }
}

pub(crate) fn check_dacl_for_sid(dacl: *const ACL, sid: PSID) -> Result<bool, u32> {
    let trustee = TRUSTEE_W {
        TrusteeForm: TRUSTEE_IS_SID,
        TrusteeType: TRUSTEE_IS_UNKNOWN,
        ptstrName: PWSTR(sid.0.cast()),
        ..Default::default()
    };
    let mut access = 0u32;
    // SAFETY : `dacl` et `sid` sont fournis valides par l'appelant le temps de l'appel.
    let res = unsafe { GetEffectiveRightsFromAclW(dacl, &trustee, &mut access) };
    if res.0 != 0 {
        return Err(res.0);
    }
    Ok((access & FILE_READ_AND_EXECUTE) == FILE_READ_AND_EXECUTE)
}

/// Evalue une DACL deja lue pour `profile_sid` puis `S-1-15-2-1` (`ALL APPLICATION PACKAGES`).
pub(crate) fn evaluate_dacl_for_sids(dacl: *const ACL, profile_sid: PSID) -> Result<DaclVerdict, SpawnError> {
    let profile_res = check_dacl_for_sid(dacl, profile_sid);
    combine_dacl_checks(profile_res, || {
        let mut all_app_packages = PSID::default();
        // SAFETY : conversion de la chaine SDDL bien connue `S-1-15-2-1` (ALL APPLICATION PACKAGES).
        if let Err(err) = unsafe { ConvertStringSidToSidW(w!("S-1-15-2-1"), &mut all_app_packages) } {
            return Err(err.code().0 as u32);
        }
        let res = check_dacl_for_sid(dacl, all_app_packages);
        // SAFETY : libere le SID alloue par `ConvertStringSidToSidW`.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(all_app_packages.0)));
        }
        res
    })
}

/// Verifie **en lecture seule** (sans jamais modifier aucune ACL) si `exe` accorde au moins la lecture et
/// l'execution au SID propre du profil AppContainer ou a `ALL APPLICATION PACKAGES` (`S-1-15-2-1`).
///
/// Distingue un refus prouve (`Ok(DaclVerdict::Denied)`) d'une erreur de calcul de la DACL
/// (`Err(SpawnError::ExecutableAccessCheckFailed)`), sans jamais produire de faux refus (CD11, CD15).
pub(crate) fn exe_readable_by_appcontainer(exe: &Path, profile_sid: PSID) -> Result<DaclVerdict, SpawnError> {
    let wide_path = HSTRING::from(exe.as_os_str());
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    // SAFETY : lecture seule de la DACL d'un fichier existant ; `sd` est libere par `LocalFree` avant retour.
    let err = unsafe {
        GetNamedSecurityInfoW(
            PCWSTR(wide_path.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut dacl),
            None,
            &mut sd,
        )
    };
    if err.0 != 0 {
        return Err(SpawnError::ExecutableAccessCheckFailed { code: Some(err.0 as i32) });
    }
    let verdict = evaluate_dacl_for_sids(dacl, profile_sid);
    // SAFETY : libere le descripteur alloue par `GetNamedSecurityInfoW`.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    verdict
}

/// Verifie en lecture seule (sans modifier aucune ACL ni creer de profil) si `exe` est lisible et executable
/// par `profile` ou par `ALL APPLICATION PACKAGES` (`S-1-15-2-1`).
#[doc(hidden)]
pub fn is_exe_readable_by_appcontainer(exe: &Path, profile: &AppContainerProfile) -> Result<bool, SpawnError> {
    let sid = AppContainerSid::derive(profile)?;
    Ok(exe_readable_by_appcontainer(exe, sid.0)? == DaclVerdict::Allowed)
}

/// Dossier `AC` nativement cree par Windows pour le profil AppContainer (`%LOCALAPPDATA%\Packages\<profil>\AC`).
pub fn profile_ac_dir(profile: &AppContainerProfile) -> Result<PathBuf, SpawnError> {
    let local_app_data =
        std::env::var_os("LOCALAPPDATA").ok_or(SpawnError::AppContainerProfileFailed { code: None })?;
    Ok(PathBuf::from(local_app_data).join("Packages").join(profile.name()).join("AC"))
}

/// Construit un bloc d'environnement Windows UTF-16 (`KEY=VALUE\0...\0\0`), trie par nom
/// insensible a la casse (`CREATE_UNICODE_ENVIRONMENT`).
///
/// Ne transmet que `ComSpec`, `SystemDrive`, `SystemRoot`, `WINDIR` ainsi que `LOCALAPPDATA`, `TEMP`
/// et `TMP`. Lors de `CreateProcessW` avec `PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES`, Windows
/// exige ces trois variables (sinon `ERROR_ENVVAR_NOT_FOUND`, spike D10.0 `RAPPORT.md:20`) et remappe
/// automatiquement le prefixe `%LOCALAPPDATA%` vers `%LOCALAPPDATA%\Packages\<profil>\AC` (et `AC\Temp`).
/// Exclut toujours `USERPROFILE`, `APPDATA`, `PATH` et toute variable utilisateur.
pub(crate) fn build_minimal_env_block(local_app_data: &Path) -> Vec<u16> {
    let mut entries: Vec<(String, OsString)> = ALLOWED_SYSTEM_VARS
        .iter()
        .filter_map(|&name| std::env::var_os(name).map(|val| (name.to_string(), val)))
        .collect();
    let temp = local_app_data.join("Temp");
    entries.push(("LOCALAPPDATA".to_string(), local_app_data.as_os_str().to_os_string()));
    entries.push(("TEMP".to_string(), temp.as_os_str().to_os_string()));
    entries.push(("TMP".to_string(), temp.into_os_string()));
    encode_env_block(&entries)
}

fn encode_env_block(entries: &[(String, OsString)]) -> Vec<u16> {
    let mut sorted: Vec<(&str, &OsString)> = entries.iter().map(|(k, v)| (k.as_str(), v)).collect();
    sorted.sort_by_key(|(k, _)| k.to_ascii_uppercase());

    let mut out = Vec::new();
    for (k, v) in sorted {
        out.extend(k.encode_utf16());
        out.push(b'=' as u16);
        out.extend(v.encode_wide());
        out.push(0);
    }
    if out.is_empty() {
        out.push(0);
    }
    out.push(0);
    out
}

/// Informations de confinement lues sur le jeton d'un processus (CD1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenInfo {
    pub is_app_container: bool,
    pub capability_count: u32,
    pub integrity_rid: u32,
}

/// Lit `TokenIsAppContainer`, `TokenCapabilities` et `TokenIntegrityLevel` sur le jeton de `process`.
pub(crate) fn inspect_process_token(process: HANDLE) -> io::Result<TokenInfo> {
    let mut token = HANDLE::default();
    // SAFETY : `process` est une poignee de processus valide ; `token` est ferme avant retour.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.map_err(io::Error::from)?;
    let res = inspect_token_handle(token);
    // SAFETY : `token` vient d'etre ouvert avec succes ci-dessus.
    unsafe {
        let _ = CloseHandle(token);
    }
    res
}

fn inspect_token_handle(token: HANDLE) -> io::Result<TokenInfo> {
    let mut is_ac = 0u32;
    let mut len = 0u32;
    // SAFETY : `TokenIsAppContainer` ecrit un `u32` (DWORD).
    unsafe {
        GetTokenInformation(
            token,
            TokenIsAppContainer,
            Some((&raw mut is_ac).cast()),
            size_of::<u32>() as u32,
            &mut len,
        )
    }
    .map_err(io::Error::from)?;

    let caps_buf = query_token_var(token, TokenCapabilities)?;
    // SAFETY : `caps_buf` est dimensionne par Windows pour `TOKEN_GROUPS` et aligne sur 8 octets.
    let capability_count = unsafe { (*caps_buf.as_ptr().cast::<TOKEN_GROUPS>()).GroupCount };

    let il_buf = query_token_var(token, TokenIntegrityLevel)?;
    // SAFETY : `il_buf` est dimensionne par Windows pour `TOKEN_MANDATORY_LABEL` ; son SID a au moins 1 sous-autorite.
    let integrity_rid = unsafe {
        let label = &*il_buf.as_ptr().cast::<TOKEN_MANDATORY_LABEL>();
        let sid = label.Label.Sid;
        let count = *GetSidSubAuthorityCount(sid);
        if count == 0 { 0 } else { *GetSidSubAuthority(sid, u32::from(count - 1)) }
    };

    Ok(TokenInfo { is_app_container: is_ac != 0, capability_count, integrity_rid })
}

/// Verifie sur le jeton Windows de `process` (impose par le noyau, jamais autodeclare) que le processus
/// tourne dans l'AppContainer exact `profile`, sans capacite (`CapabilityCount == 0`) et a integrite basse (`0x1000`).
pub(crate) fn token_matches_appcontainer_profile(process: HANDLE, profile: &AppContainerProfile) -> io::Result<bool> {
    let mut token = HANDLE::default();
    // SAFETY : `process` est une poignee de processus valide ; `token` est ferme avant retour.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.map_err(io::Error::from)?;
    let res = token_handle_matches_profile(token, profile);
    // SAFETY : `token` vient d'etre ouvert avec succes ci-dessus.
    unsafe {
        let _ = CloseHandle(token);
    }
    res
}

fn token_handle_matches_profile(token: HANDLE, profile: &AppContainerProfile) -> io::Result<bool> {
    let info = inspect_token_handle(token)?;
    if !info.is_app_container || info.capability_count != 0 || info.integrity_rid != 0x1000 {
        return Ok(false);
    }
    let ac_buf = query_token_var(token, TokenAppContainerSid)?;
    // SAFETY : `ac_buf` est dimensionne par Windows pour `TOKEN_APPCONTAINER_INFORMATION` et aligne sur 8 octets.
    let actual_sid = unsafe { (*ac_buf.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>()).TokenAppContainer };
    if actual_sid.is_invalid() {
        return Ok(false);
    }
    let name = HSTRING::from(profile.name());
    // SAFETY : derivation en lecture seule du SID du profil (calcul pur, sans modification d'ACL ni de registre) ;
    // `expected_sid` est libere par `AppContainerSid::drop`.
    let expected_sid =
        AppContainerSid(unsafe { DeriveAppContainerSidFromAppContainerName(&name) }.map_err(io::Error::from)?);
    // SAFETY : `actual_sid` et `expected_sid.raw()` sont deux SID valides tant que `ac_buf` et `expected_sid` vivent.
    Ok(unsafe { EqualSid(actual_sid, expected_sid.raw()) }.is_ok())
}

fn query_token_var(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> io::Result<Vec<u64>> {
    let mut needed = 0u32;
    // SAFETY : premier appel de dimensionnement ; renvoie la taille requise dans `needed`.
    let _ = unsafe { GetTokenInformation(token, class, None, 0, &mut needed) };
    if needed == 0 {
        return Err(io::Error::other("taille de jeton nulle"));
    }
    let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
    // SAFETY : `buf` fait au moins `needed` octets, alignes sur 8.
    unsafe { GetTokenInformation(token, class, Some(buf.as_mut_ptr().cast()), needed, &mut needed) }
        .map_err(io::Error::from)?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(block: &[u16]) -> Vec<String> {
        block.split(|&c| c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
    }

    #[test]
    fn minimal_env_block_isolates_ac_dirs_and_excludes_user_vars() {
        let local_app = Path::new(r"C:\FakeLocal");
        let block = build_minimal_env_block(local_app);
        assert!(block.ends_with(&[0, 0]));
        let vars = decode(&block);
        assert!(vars.iter().any(|v| v.to_ascii_uppercase().starts_with("SYSTEMROOT=")));
        assert!(vars.iter().any(|v| v == r"LOCALAPPDATA=C:\FakeLocal"));
        assert!(vars.iter().any(|v| v == r"TEMP=C:\FakeLocal\Temp"));
        assert!(vars.iter().any(|v| v == r"TMP=C:\FakeLocal\Temp"));
        for forbidden in ["USERPROFILE=", "APPDATA=", "PATH=", "UTSUSHITEST_SECRET="] {
            assert!(
                !vars.iter().any(|v| v.to_ascii_uppercase().starts_with(forbidden)),
                "variable interdite presente : {forbidden}"
            );
        }
    }

    #[test]
    fn profile_name_validation_rejects_traversal_and_empty() {
        assert!(AppContainerProfile::new("utsushi.test.1").is_ok());
        for bad in ["", ".", "..", "a..b", "a/b", r"a\b", "a b", &"a".repeat(65)] {
            assert_eq!(AppContainerProfile::new(bad), Err(SpawnError::InvalidProfile), "{bad:?}");
        }
    }

    #[test]
    fn cd11_dacl_check_distinguishes_proven_denial_from_computation_error() {
        let profile = AppContainerProfile::ANALYZE;
        let sid = AppContainerSid::ensure(&profile).expect("profil");

        // Cas 1 : refus prouve (fichier temporaire sans droit RX pour le profil).
        let denied_file = std::env::temp_dir().join(format!("ZZ-TEST-dacl-denied-{}.bin", std::process::id()));
        std::fs::write(&denied_file, b"test").expect("ecriture fichier test");
        let verdict = exe_readable_by_appcontainer(&denied_file, sid.raw());
        let _ = std::fs::remove_file(&denied_file);
        assert_eq!(verdict, Ok(DaclVerdict::Denied), "CD11 : refus prouve attendu");

        // Cas 2 : autorise (fichier dans le dossier AC du profil).
        let allowed_file =
            profile_ac_dir(&profile).expect("AC").join(format!("ZZ-TEST-dacl-allowed-{}.bin", std::process::id()));
        std::fs::write(&allowed_file, b"test").expect("ecriture fichier AC");
        let verdict_ok = exe_readable_by_appcontainer(&allowed_file, sid.raw());
        let _ = std::fs::remove_file(&allowed_file);
        assert_eq!(verdict_ok, Ok(DaclVerdict::Allowed), "CD15 : acces autorise attendu");

        // Cas 3 : impossible de calculer (tampon ACL complet de 32 octets contenant 1 ACE avec un SID
        // de revision invalide = 99, 1 sous-autorite -> 12 octets, aucune lecture hors tampon).
        #[repr(C)]
        struct MalformedAcl {
            header: ACL,
            ace_type: u8,
            ace_flags: u8,
            ace_size: u16,
            mask: u32,
            sid: [u8; 16],
        }
        let mut sid_bytes = [0u8; 16];
        sid_bytes[0] = 99; // Revision != SID_REVISION (1)
        sid_bytes[1] = 1; // SubAuthorityCount = 1 (12 octets <= 16)
        let bad_acl = MalformedAcl {
            header: ACL { AclRevision: 2, Sbz1: 0, AclSize: size_of::<MalformedAcl>() as u16, AceCount: 1, Sbz2: 0 },
            ace_type: 0, // ACCESS_ALLOWED_ACE_TYPE
            ace_flags: 0,
            ace_size: (size_of::<MalformedAcl>() - size_of::<ACL>()) as u16,
            mask: 0,
            sid: sid_bytes,
        };
        let err = evaluate_dacl_for_sids(&raw const bad_acl.header, sid.raw())
            .expect_err("CD11 : une erreur de calcul DACL ne doit jamais produire un faux refus");
        assert_eq!(
            err,
            SpawnError::ExecutableAccessCheckFailed {
                code: Some(windows::Win32::Foundation::ERROR_INVALID_SID.0 as i32),
            },
            "CD11 : ExecutableAccessCheckFailed(ERROR_INVALID_SID) attendu, recu {err:?}"
        );
        assert_ne!(err, SpawnError::ExecutableUnreadableByAppContainer);
    }

    #[test]
    fn cd11_dacl_combinator_never_turns_error_into_proven_denial() {
        assert_eq!(combine_dacl_checks(Ok(true), || unreachable!()), Ok(DaclVerdict::Allowed));
        assert_eq!(combine_dacl_checks(Ok(false), || Ok(true)), Ok(DaclVerdict::Allowed));
        assert_eq!(combine_dacl_checks(Ok(false), || Ok(false)), Ok(DaclVerdict::Denied));
        assert_eq!(
            combine_dacl_checks(Ok(false), || Err(1332)),
            Err(SpawnError::ExecutableAccessCheckFailed { code: Some(1332) })
        );
        assert_eq!(combine_dacl_checks(Err(1332), || Ok(true)), Ok(DaclVerdict::Allowed));
        assert_eq!(
            combine_dacl_checks(Err(1332), || Ok(false)),
            Err(SpawnError::ExecutableAccessCheckFailed { code: Some(1332) })
        );
        assert_eq!(
            combine_dacl_checks(Err(1332), || Err(1336)),
            Err(SpawnError::ExecutableAccessCheckFailed { code: Some(1332) })
        );
    }

    #[test]
    fn current_unconfined_process_does_not_match_any_appcontainer_profile() {
        // SAFETY : `GetCurrentProcess` renvoie une pseudo-poignee toujours valide.
        let current = unsafe { windows::Win32::System::Threading::GetCurrentProcess() };
        assert!(!token_matches_appcontainer_profile(current, &AppContainerProfile::DECODE).unwrap());
        assert!(!token_matches_appcontainer_profile(current, &AppContainerProfile::ANALYZE).unwrap());
    }

    #[test]
    fn given_nonexistent_profile_when_is_exe_readable_called_then_no_profile_folder_is_created() {
        let name = format!("ZZ-TEST.readonly.dacl.{}", std::process::id());
        let profile = AppContainerProfile::new(name.clone()).expect("nom valide");
        let exe = std::env::current_exe().expect("exe courant");
        let _ = is_exe_readable_by_appcontainer(&exe, &profile).expect("controle DACL lecture seule");
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let pkg_dir = std::path::PathBuf::from(local).join("Packages").join(&name);
            assert!(!pkg_dir.exists(), "le controle lecture seule ne doit creer aucun dossier de profil: {pkg_dir:?}");
        }
    }
}
