//! Adaptateur MFT Media Foundation D3D11 (sous-lot F.2a).
//!
//! - Énumération MFT sous **liste blanche explicite** (menace 6 : `Microsoft H264 Video Decoder MFT`,
//!   `HEVCVideoExtension`), zéro socket réseau (C18).
//! - Diagnostic distingué : `SystemExtensionMissing` (aucun candidat autorisé), `UnsupportedProfile`
//!   (non `MF_SA_D3D11_AWARE`, `SET_D3D_MANAGER` refusé ou sortie non `IMFDXGIBuffer`/NV12), `DecoderFailed`
//!   (échec d'activation ou d'exécution MFT).
//! - Sortie 100 % GPU NV12 via `IMFDXGIBuffer` -> `CopySubresourceRegion` sans retour CPU (D2).
//! - Recréation de l'instance MFT HEVC au seek (contournement de la fuite ~7,8 poignées/seek de
//!   `MFT_MESSAGE_COMMAND_FLUSH` sur `HEVCVideoExtension`, tolérance zéro CF2a-3).

use std::ffi::{OsString, c_void};
use std::mem::ManuallyDrop;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use utsushi_ipc::{Codec, ErrorCode, PixelFormat, fits_declared_size};
pub use utsushi_process::{
    ALLOWED_HEVC_APPX_FAMILIES, ALLOWED_MICROSOFT_PUBLISHER, ALLOWED_MICROSOFT_PUBLISHER_ID, AppxSignatureKind,
    ComMtaGuard, VerifiedAppxPackage, is_package_dir_protected_dacl, is_sddl_protected_dacl, is_trusted_microsoft_appx,
    query_verified_appx_package,
};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, FreeLibrary, HMODULE};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_P010};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFDXGIBuffer, IMFMediaType, IMFSample, IMFShutdown, IMFTransform, MF_E_NOTACCEPTING,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_SA_D3D11_AWARE, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video,
    MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_LOCALMFT,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_DRAIN,
    MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_END_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER,
    MFT_OUTPUT_DATA_BUFFER, MFT_REGISTER_TYPE_INFO, MFT_TRANSFORM_CLSID_Attribute, MFTEnumEx, MFVideoFormat_H264,
    MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoFormat_P010,
};
use windows::Win32::Storage::Packaging::Appx::GetPackagePathByFullName;
use windows::Win32::System::Com::{CoTaskMemFree, IClassFactory};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
    GetModuleHandleExW, GetProcAddress, LOAD_LIBRARY_FLAGS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
    LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::WinRT::IActivationFactory;
use windows::Win32::UI::Shell::{FOLDERID_ProgramFiles, FOLDERID_System, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::core::{GUID, HRESULT, HSTRING, Interface, PCSTR, PCWSTR, PWSTR};

use crate::error::Fail;
use crate::gpu::{Gpu, Pool, Region};
use crate::mft_mpeg4s::{ALLOWED_MPEG4S_MFT_NAME, CpuNv12Frame, Mpeg4sMft};

/// Nombre d'emplacements dans le pool de textures partagées (cohérent avec `decoder.rs`).
const POOL_SLOTS: usize = 5;

/// Nom exact de la MFT système autorisée pour H.264 (menace 6).
pub const ALLOWED_H264_MFT: &str = "Microsoft H264 Video Decoder MFT";

/// CLSID exact de la MFT système autorisée pour H.264 (`CLSID_CMSH264DecoderMFT`, menace 6).
pub const ALLOWED_H264_MFT_CLSID: GUID = GUID::from_u128(0x62ce7e72_4c71_4d20_b15d_452831a87d9d);

/// Nom exact de la MFT système autorisée pour HEVC (menace 6).
pub const ALLOWED_HEVC_MFT: &str = "HEVCVideoExtension";

/// CLSID exact de la MFT système autorisée pour HEVC COM (`CLSID_MSH265DecoderMFT`, menace 6).
pub const ALLOWED_HEVC_MFT_CLSID: GUID = GUID::from_u128(0x420a51a3_d605_430c_b4fc_45274fa6c562);

/// Classe WinRT activable de l'extension Store HEVC Microsoft (menace 6).
pub const ALLOWED_HEVC_ACTIVATABLE_CLASS: &str = "H265Decoder.CH265DecoderTransform";

/// Attribut `IMFActivate` exposant le `PackageFamilyName` d'une MFT d'extension AppX Windows.
const MFT_APPX_PACKAGE_FAMILY_ATTR: GUID = GUID::from_u128(0x9d8b61a8_6bc8_4bff_b31f_3a31060afa3d);

/// Attribut `IMFActivate` exposant l'`ActivatableClassId` WinRT d'une MFT d'extension AppX Windows.
const MFT_APPX_ACTIVATABLE_CLASS_ATTR: GUID = GUID::from_u128(0xde106d30_42fb_4767_808d_0fcc6811b0b9);

/// Identité technique d'une MFT renvoyée par `MFTEnumEx` (CLSID COM ou identité AppX vérifiée).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MftIdentity {
    pub clsid: Option<GUID>,
    pub package_family_name: Option<String>,
    pub activatable_class_id: Option<String>,
    /// Preuve issue de `PackageManager` (signature Store/System, éditeur Microsoft, dossier d'installation).
    pub verified_appx: Option<VerifiedAppxPackage>,
    /// Chemin du module DLL effectivement chargé par l'objet COM activé (`GetModuleHandleExW`), s'il est connu.
    pub module_path: Option<PathBuf>,
}

/// Vérifie que `module_path` réside strictement à l'intérieur du dossier d'installation `install_dir`
/// après canonicalisation système (comparaison insensible à la casse par composants sur Windows,
/// sans collision de préfixe). Tout échec de canonicalisation entraîne un refus par défaut.
pub fn is_module_in_package_dir(module_path: &Path, install_dir: &Path) -> bool {
    let Some(mod_norm) = normalize_windows_components(module_path) else {
        return false;
    };
    let Some(dir_norm) = normalize_windows_components(install_dir) else {
        return false;
    };
    !dir_norm.is_empty() && mod_norm.len() > dir_norm.len() && mod_norm[..dir_norm.len()] == dir_norm[..]
}

fn normalize_windows_components(path: &Path) -> Option<Vec<String>> {
    let resolved = std::fs::canonicalize(path).ok()?;
    let s = resolved.to_string_lossy();
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    Some(
        Path::new(stripped)
            .components()
            .filter_map(|c| match c {
                Component::Prefix(p) => Some(p.as_os_str().to_string_lossy().to_ascii_lowercase()),
                Component::RootDir => None,
                Component::CurDir => None,
                Component::ParentDir => Some("..".to_string()),
                Component::Normal(part) => Some(part.to_string_lossy().to_ascii_lowercase()),
            })
            .collect(),
    )
}

fn current_appx_arch() -> &'static str {
    #[cfg(target_arch = "x86_64")]
    {
        "x64"
    }
    #[cfg(target_arch = "aarch64")]
    {
        "arm64"
    }
    #[cfg(target_arch = "x86")]
    {
        "x86"
    }
}

/// Extrait le chemin relatif de la DLL d'un `MediaCodec` `videoDecoder` depuis `AppxManifest.xml`.
fn extract_appx_media_codec_dll(
    manifest_xml: &str,
    display_name: &str,
    activatable_class_id: &str,
    arch: &str,
) -> Option<PathBuf> {
    let mut rest = manifest_xml;
    while let Some(lt) = rest.find('<') {
        rest = &rest[lt + 1..];
        let Some(gt) = rest.find('>') else {
            break;
        };
        let tag = &rest[..gt];
        rest = &rest[gt + 1..];
        let tag_name = tag.split_whitespace().next().unwrap_or("");
        let local_name = tag_name.rsplit(':').next().unwrap_or(tag_name);
        if local_name != "MediaCodec" {
            continue;
        }
        let attrs = &tag[tag_name.len()..];
        let got_display = find_xml_attr(attrs, "DisplayName")?;
        let got_category = find_xml_attr(attrs, "Category")?;
        let got_class = find_xml_attr(attrs, "ActivatableClassId")?;
        let got_path = find_xml_attr(attrs, "Path")?;
        let got_arch = find_xml_attr(attrs, "ProcessorArchitecture");
        if got_display != display_name
            || got_category != "videoDecoder"
            || got_class != activatable_class_id
            || got_arch.is_some_and(|a| !a.eq_ignore_ascii_case(arch))
        {
            continue;
        }
        let rel = PathBuf::from(got_path);
        if rel.is_absolute()
            || rel.components().any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
        {
            return None;
        }
        return Some(rel);
    }
    None
}

fn find_xml_attr<'a>(attrs: &'a str, target_local_name: &str) -> Option<&'a str> {
    let mut s = attrs;
    while let Some(eq) = s.find('=') {
        let name_part = s[..eq].trim_end();
        let name_token = name_part.split_whitespace().last().unwrap_or("");
        let local = name_token.rsplit(':').next().unwrap_or(name_token);
        let after_eq = s[eq + 1..].trim_start();
        let quote = after_eq.chars().next()?;
        if quote != '"' && quote != '\'' {
            return None;
        }
        let val_rest = &after_eq[1..];
        let end = val_rest.find(quote)?;
        let val = &val_rest[..end];
        if local == target_local_name {
            return Some(val);
        }
        s = &val_rest[end + 1..];
    }
    None
}

/// Extrait `(Name, Publisher)` de la balise `<Identity ...>` de `AppxManifest.xml`,
/// en ignorant les commentaires XML `<!-- ... -->`.
fn extract_appx_manifest_identity(manifest_xml: &str) -> Option<(&str, &str)> {
    let mut rest = manifest_xml;
    while let Some(lt) = rest.find('<') {
        rest = &rest[lt + 1..];
        if let Some(after_comment) = rest.strip_prefix("!--") {
            let end = after_comment.find("-->")?;
            rest = &after_comment[end + 3..];
            continue;
        }
        let Some(gt) = rest.find('>') else {
            break;
        };
        let tag = &rest[..gt];
        rest = &rest[gt + 1..];
        if tag.starts_with('/') || tag.starts_with('?') || tag.starts_with('!') {
            continue;
        }
        let tag_name = tag.split_whitespace().next().unwrap_or("").trim_end_matches('/');
        if tag_name != "Identity" {
            continue;
        }
        let attrs = &tag[tag_name.len()..];
        let name = find_xml_attr(attrs, "Name")?;
        let publisher = find_xml_attr(attrs, "Publisher")?;
        return Some((name, publisher));
    }
    None
}

fn allowed_hevc_family_parts(family: &str) -> Option<(&str, &str)> {
    if !ALLOWED_HEVC_APPX_FAMILIES.contains(&family) {
        return None;
    }
    let (name, pub_id) = family.split_once('_')?;
    if name.is_empty() || pub_id != ALLOWED_MICROSOFT_PUBLISHER_ID {
        return None;
    }
    Some((name, pub_id))
}

fn is_valid_appx_version(version: &str) -> bool {
    let mut count = 0usize;
    for part in version.split('.') {
        if part.is_empty() || part.parse::<u16>().is_err() {
            return false;
        }
        count += 1;
    }
    count == 4
}

fn is_valid_appx_resource_id(resource_id: &str) -> bool {
    resource_id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

/// Vérifie que le nom du dossier correspond au format `PackageFullName`
/// (`<Name>_<Version>_<Arch>_<ResourceId>_<PublisherId>`) pour une famille de
/// `ALLOWED_HEVC_APPX_FAMILIES` et l'identifiant d'éditeur Microsoft (`8wekyb3d8bbwe`).
fn appx_dir_name_matches_family(dir_name: &str, family: &str) -> bool {
    let Some((expected_name, expected_pub_id)) = allowed_hevc_family_parts(family) else {
        return false;
    };
    let parts: Vec<&str> = dir_name.split('_').collect();
    if parts.len() != 5 {
        return false;
    }
    let [name, version, arch, resource_id, pub_id] = [parts[0], parts[1], parts[2], parts[3], parts[4]];
    name.eq_ignore_ascii_case(expected_name)
        && is_valid_appx_version(version)
        && matches!(arch.to_ascii_lowercase().as_str(), "x64" | "arm64" | "x86" | "neutral")
        && is_valid_appx_resource_id(resource_id)
        && pub_id.eq_ignore_ascii_case(expected_pub_id)
}

/// Interroge le dépôt de paquets système Windows (`GetPackagePathByFullName`) pour obtenir
/// le chemin d'installation officiel d'un `PackageFullName`, sans aucune variable d'environnement.
fn query_system_package_path(package_full_name: &str) -> Option<PathBuf> {
    let wide_name: Vec<u16> = package_full_name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut len: u32 = 0;
    let first = unsafe { GetPackagePathByFullName(PCWSTR(wide_name.as_ptr()), &mut len, None) };
    if first != ERROR_INSUFFICIENT_BUFFER || len == 0 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    let second =
        unsafe { GetPackagePathByFullName(PCWSTR(wide_name.as_ptr()), &mut len, Some(PWSTR(buf.as_mut_ptr()))) };
    if second != ERROR_SUCCESS || len == 0 {
        return None;
    }
    let actual_len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    if actual_len == 0 {
        return None;
    }
    Some(PathBuf::from(OsString::from_wide(&buf[..actual_len])))
}

/// Retourne le vrai dossier `System32` via `SHGetKnownFolderPath(FOLDERID_System)`
/// (sans variable d'environnement).
fn system32_dir() -> Option<PathBuf> {
    let _com = ComMtaGuard::enter();
    let raw = unsafe { SHGetKnownFolderPath(&FOLDERID_System, KF_FLAG_DEFAULT, None) }.ok()?;
    let slice = unsafe { raw.as_wide() };
    let path = PathBuf::from(OsString::from_wide(slice));
    unsafe { CoTaskMemFree(Some(raw.0.cast())) };
    Some(path)
}

/// Retourne les composants normalises du vrai dossier `System32` via `SHGetKnownFolderPath(FOLDERID_System)`
/// (sans variable d'environnement).
fn system32_components() -> Option<Vec<String>> {
    normalize_windows_components(&system32_dir()?)
}

/// Resout et valide le chemin canonique absolu de `System32\msmpeg2vdec.dll` avant chargement direct.
fn resolve_system_h264_dll() -> Result<PathBuf, Fail> {
    let sys32 = system32_dir().ok_or_else(|| Fail::new(ErrorCode::DecoderFailed, "FOLDERID_System unavailable"))?;
    let candidate = sys32.join("msmpeg2vdec.dll");
    let canonical = std::fs::canonicalize(&candidate)
        .map_err(|_| Fail::new(ErrorCode::SystemExtensionMissing, "msmpeg2vdec.dll missing"))?;
    if !canonical.is_file() || !is_allowed_system_h264_dll(&canonical) {
        return Err(Fail::new(ErrorCode::DecoderFailed, "h264 dll path invalid"));
    }
    Ok(canonical)
}

/// `true` si `module_path` designe exactement le decodeur H.264/MPEG-2 Microsoft dans le vrai `System32`
/// (comparaison canonique de composants, jamais par suffixe).
pub fn is_allowed_system_h264_dll(module_path: &Path) -> bool {
    let Some(mut expected) = system32_components() else {
        return false;
    };
    expected.push("msmpeg2vdec.dll".to_string());
    let Some(mod_norm) = normalize_windows_components(module_path) else {
        return false;
    };
    mod_norm == expected
}

/// Retourne les composants normalisés de la vraie racine système `WindowsApps` via
/// `SHGetKnownFolderPath(FOLDERID_ProgramFiles)` (sans lire aucune variable d'environnement).
fn system_windows_apps_components() -> Option<Vec<String>> {
    let _com = ComMtaGuard::enter();
    let raw = unsafe { SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None) }.ok()?;
    let program_files = {
        let slice = unsafe { raw.as_wide() };
        let path = PathBuf::from(OsString::from_wide(slice));
        unsafe { CoTaskMemFree(Some(raw.0.cast())) };
        path
    };
    let win_apps = program_files.join("WindowsApps");
    normalize_windows_components(&win_apps).or_else(|| {
        let mut comps = normalize_windows_components(&program_files)?;
        comps.push("windowsapps".to_string());
        Some(comps)
    })
}

fn is_canonical_dir_under_root_for_family(dir: &Path, windows_apps_root: &[String], family: &str) -> bool {
    if windows_apps_root.is_empty() {
        return false;
    }
    let Some(dir_norm) = normalize_windows_components(dir) else {
        return false;
    };
    if dir_norm.len() != windows_apps_root.len() + 1 {
        return false;
    }
    if dir_norm[..windows_apps_root.len()] != *windows_apps_root {
        return false;
    }
    appx_dir_name_matches_family(&dir_norm[windows_apps_root.len()], family)
}

fn manifest_identity_matches(manifest_xml: &str, family: &str, expected_publisher: &str) -> bool {
    let Some((expected_name, _)) = allowed_hevc_family_parts(family) else {
        return false;
    };
    let Some((name, publisher)) = extract_appx_manifest_identity(manifest_xml) else {
        return false;
    };
    name == expected_name && publisher == expected_publisher
}

/// Résout et vérifie sur disque le chemin canonicalisé de la DLL déclarée par le manifeste d'un
/// paquet AppX Microsoft signé, **avant** toute activation COM (`ActivateObject`).
pub fn resolve_verified_appx_dll(
    pkg: &VerifiedAppxPackage,
    display_name: &str,
    activatable_class_id: &str,
) -> Option<PathBuf> {
    if !is_trusted_microsoft_appx(pkg) {
        return None;
    }
    let manifest_path = pkg.install_dir.join("AppxManifest.xml");
    if !is_module_in_package_dir(&manifest_path, &pkg.install_dir) {
        return None;
    }
    let manifest_xml = std::fs::read_to_string(&manifest_path).ok()?;
    if !manifest_identity_matches(&manifest_xml, &pkg.package_family_name, &pkg.publisher) {
        return None;
    }
    let rel_dll = extract_appx_media_codec_dll(&manifest_xml, display_name, activatable_class_id, current_appx_arch())?;
    let candidate = pkg.install_dir.join(rel_dll);
    let canonical = std::fs::canonicalize(&candidate).ok()?;
    if !canonical.is_file() || !is_module_in_package_dir(&canonical, &pkg.install_dir) {
        return None;
    }
    Some(canonical)
}

/// Construit et vérifie une `MftIdentity` à partir des attributs bruts d'un descripteur MFT
/// (`PackageManager` ou dossier d'installation pré-vérifié par le principal + contrôle WindowsApps,
/// nom de paquet, DACL non inscriptible et `<Identity>` de `AppxManifest.xml` avant chargement).
pub fn verify_mft_identity(
    clsid: Option<GUID>,
    package_family_name: Option<String>,
    activatable_class_id: Option<String>,
    friendly_name: &str,
) -> MftIdentity {
    verify_mft_identity_with_store_dir(clsid, package_family_name, activatable_class_id, friendly_name, None)
}

fn verify_prechecked_store_dir(family: &str, dir: &Path) -> Option<VerifiedAppxPackage> {
    verify_prechecked_store_dir_inner(family, dir, true)
}

fn verify_prechecked_store_dir_inner(family: &str, dir: &Path, check_dacl: bool) -> Option<VerifiedAppxPackage> {
    let root = system_windows_apps_components()?;
    let pkg = verify_prechecked_store_dir_with_root(family, dir, &root, check_dacl)?;
    let package_full_name = pkg.install_dir.file_name()?.to_str()?;
    let official_path = query_system_package_path(package_full_name)?;
    let official_canonical = std::fs::canonicalize(&official_path).ok()?;
    let pkg_norm = normalize_windows_components(&pkg.install_dir)?;
    let official_norm = normalize_windows_components(&official_canonical)?;
    if pkg_norm != official_norm {
        return None;
    }
    Some(pkg)
}

fn verify_prechecked_store_dir_with_root(
    family: &str,
    dir: &Path,
    windows_apps_root: &[String],
    check_dacl: bool,
) -> Option<VerifiedAppxPackage> {
    allowed_hevc_family_parts(family)?;
    if !dir.is_absolute() {
        return None;
    }
    let canonical = std::fs::canonicalize(dir).ok()?;
    if !canonical.is_dir() {
        return None;
    }
    if !is_canonical_dir_under_root_for_family(&canonical, windows_apps_root, family) {
        return None;
    }
    if check_dacl && !is_package_dir_protected_dacl(&canonical) {
        return None;
    }
    let manifest_path = canonical.join("AppxManifest.xml");
    if !is_module_in_package_dir(&manifest_path, &canonical) {
        return None;
    }
    let manifest_xml = std::fs::read_to_string(&manifest_path).ok()?;
    if !manifest_identity_matches(&manifest_xml, family, ALLOWED_MICROSOFT_PUBLISHER) {
        return None;
    }
    Some(VerifiedAppxPackage {
        package_family_name: family.to_owned(),
        publisher: ALLOWED_MICROSOFT_PUBLISHER.to_owned(),
        signature_kind: AppxSignatureKind::Store,
        install_dir: canonical,
    })
}

pub(crate) fn verify_mft_identity_with_store_dir(
    clsid: Option<GUID>,
    package_family_name: Option<String>,
    activatable_class_id: Option<String>,
    friendly_name: &str,
    hevc_store_dir: Option<&Path>,
) -> MftIdentity {
    let verified_appx = if clsid.is_none() {
        package_family_name.as_deref().and_then(|family| {
            query_verified_appx_package(family).or_else(|| {
                // Dans un AppContainer sans capacité, `PackageManager::new()` est refusé par Windows.
                // Si le principal a pré-vérifié le paquet hors AppContainer et transmis son dossier
                // d'installation, on re-vérifie la liste blanche de famille et la DACL non inscriptible.
                verify_prechecked_store_dir(family, hevc_store_dir?)
            })
        })
    } else {
        None
    };
    let module_path = match (&verified_appx, activatable_class_id.as_deref()) {
        (Some(pkg), Some(class_id)) => resolve_verified_appx_dll(pkg, friendly_name, class_id),
        _ => None,
    };
    MftIdentity { clsid, package_family_name, activatable_class_id, verified_appx, module_path }
}

/// Vérifie qu'une MFT appartient à la liste blanche explicite du codec :
/// - H.264 : CLSID et nom système Microsoft (`System32\msmpeg2vdec.dll`) ;
/// - HEVC : uniquement paquet AppX Microsoft effectivement installé, signé `Store`/`System`,
///   protégé par DACL et dont la DLL est résolue avant chargement (aucun chemin COM/`ActivateObject`).
pub fn is_allowed_mft(codec: Codec, identity: &MftIdentity, friendly_name: &str) -> bool {
    match codec {
        Codec::H264 => identity.clsid == Some(ALLOWED_H264_MFT_CLSID) && friendly_name == ALLOWED_H264_MFT,
        Codec::Hevc => {
            if friendly_name != ALLOWED_HEVC_MFT {
                return false;
            }
            if identity.clsid.is_some() {
                return false;
            }
            let Some(declared_family) = identity.package_family_name.as_deref() else {
                return false;
            };
            if !ALLOWED_HEVC_APPX_FAMILIES.contains(&declared_family) {
                return false;
            }
            if identity.activatable_class_id.as_deref() != Some(ALLOWED_HEVC_ACTIVATABLE_CLASS) {
                return false;
            }
            let Some(pkg) = identity.verified_appx.as_ref() else {
                return false;
            };
            if pkg.package_family_name != declared_family || !is_trusted_microsoft_appx(pkg) {
                return false;
            }
            let Some(mod_path) = identity.module_path.as_deref() else {
                return false;
            };
            is_module_in_package_dir(mod_path, &pkg.install_dir)
        }
        _ => false,
    }
}

/// Descripteur d'une MFT renvoyée par `MFTEnumEx` (sans activation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MftDescriptor {
    pub identity: MftIdentity,
    pub friendly_name: String,
}

/// Ce que le type de sortie d'une MFT declare de la couleur et de l'affichage (valeurs Media Foundation brutes).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct OutputDeclared {
    pub matrix: Option<u32>,
    pub nominal_range: Option<u32>,
    pub pixel_aspect_ratio: Option<u64>,
    pub rotation: Option<u32>,
}

/// Énumère les décodeurs MFT enregistrés pour `codec` via `MFTEnumEx` sans les activer.
pub fn enumerate_mft_descriptors(codec: Codec) -> Result<Vec<MftDescriptor>, Fail> {
    let subtype = match codec {
        Codec::H264 => MFVideoFormat_H264,
        Codec::Hevc => MFVideoFormat_HEVC,
        _ => return Err(Fail::new(ErrorCode::UnsupportedFormat, "mft unsupported codec")),
    };
    let input_info = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype };
    let flags = MFT_ENUM_FLAG_SYNCMFT
        | MFT_ENUM_FLAG_ASYNCMFT
        | MFT_ENUM_FLAG_HARDWARE
        | MFT_ENUM_FLAG_LOCALMFT
        | MFT_ENUM_FLAG_SORTANDFILTER;
    // SAFETY : énumération Media Foundation lecture seule ; les pointeurs COM et le tableau sont libérés avant retour.
    unsafe {
        let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        MFTEnumEx(MFT_CATEGORY_VIDEO_DECODER, flags, Some(&input_info), None, &mut activates, &mut count)
            .map_err(|e| Fail { code: ErrorCode::DecoderFailed, at: "MFTEnumEx", hresult: Some(e.code().0) })?;
        if count == 0 || activates.is_null() {
            if !activates.is_null() {
                CoTaskMemFree(Some(activates.cast()));
            }
            return Ok(Vec::new());
        }
        let slice = std::slice::from_raw_parts_mut(activates, count as usize);
        let mut out = Vec::with_capacity(slice.len());
        for slot in slice.iter_mut() {
            if let Some(act) = slot.take() {
                let friendly_name = read_friendly_name(&act);
                let identity = read_mft_identity(&act, &friendly_name);
                out.push(MftDescriptor { identity, friendly_name });
            }
        }
        CoTaskMemFree(Some(activates.cast()));
        Ok(out)
    }
}

/// Résumé d'un candidat MFT énuméré, utilisé pour la sélection et les tests unitaires sans GPU (CF2a-4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MftCandidate {
    pub identity: MftIdentity,
    pub friendly_name: String,
    pub activated: bool,
    pub d3d11_aware: bool,
    pub d3d_manager_accepted: bool,
}

/// Sélectionne le premier candidat autorisé et compatible D3D11, sinon classe l'échec :
/// - `SystemExtensionMissing` : aucun candidat de la liste blanche n'est présent ;
/// - `UnsupportedProfile` : un candidat autorisé est présent mais incompatible D3D11/D2 ;
/// - `DecoderFailed` : un candidat autorisé a échoué à l'activation.
pub fn select_mft_candidate(codec: Codec, candidates: &[MftCandidate]) -> Result<usize, Fail> {
    let mut saw_allowed = false;
    let mut saw_unsupported_profile = false;
    let mut saw_decoder_failed = false;

    for (idx, cand) in candidates.iter().enumerate() {
        if !is_allowed_mft(codec, &cand.identity, &cand.friendly_name) {
            continue;
        }
        saw_allowed = true;
        if !cand.activated {
            saw_decoder_failed = true;
            continue;
        }
        if !cand.d3d11_aware || !cand.d3d_manager_accepted {
            saw_unsupported_profile = true;
            continue;
        }
        return Ok(idx);
    }

    if !saw_allowed {
        return Err(Fail::new(ErrorCode::SystemExtensionMissing, "mft missing"));
    }
    if saw_unsupported_profile {
        return Err(Fail::new(ErrorCode::UnsupportedProfile, "mft not d3d11 aware"));
    }
    if saw_decoder_failed {
        return Err(Fail::new(ErrorCode::DecoderFailed, "mft activate failed"));
    }
    Err(Fail::new(ErrorCode::DecoderFailed, "mft selection failed"))
}

/// Image GPU décodée et copiée dans le pool partagé D3D11 (sans retour CPU, D2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodedFrame {
    pub slot: usize,
    pub fence_val: u64,
    pub pts_us: i64,
}

/// Texture GPU NV12 décodée par la MFT, pas encore copiée dans le pool partagé (F.2d.2).
/// Conserve `IMFSample` vivant jusqu'à la fin de la copie (`Drop` après `texture`) pour empêcher
/// la MFT DXVA (`IMFTrackedSample`) de réutiliser la surface avant `CopySubresourceRegion`, et
/// maintient le module DLL chargé (`_module`) déclaré APRÈS `texture` et `_sample` afin que le
/// dernier `Release` COM ait toujours lieu avant `FreeLibrary`.
enum RawFrameSource {
    Gpu {
        texture: ID3D11Texture2D,
        _sample: IMFSample,
        subresource: u32,
        _module: Option<Arc<LoadedMftLibrary>>,
    },
    /// Sortie logicielle CPU `NV12` produite exclusivement par `Mpeg4s Decoder MFT` (`Codec::Mpeg4Part2`).
    CpuNv12(CpuNv12Frame),
}

pub struct RawGpuFrame {
    source: RawFrameSource,
    width: u32,
    height: u32,
    pub pts_us: i64,
}

impl RawGpuFrame {
    /// Copie sur le GPU la zone `region` de la texture NV12 vers l'emplacement `slot` du pool
    /// partage puis signale `fence_value`, apres verification des bornes contre la texture
    /// (aucune lecture hors texture, aucune exposition de `ID3D11Texture2D` ni de `IMFSample`).
    /// Pour `Codec::Mpeg4Part2` uniquement (`CpuNv12`), charge le tampon CPU NV12 verifie vers la texture D3D11.
    pub(crate) fn copy_to(
        &self,
        gpu: &Gpu,
        pool: &Pool,
        slot: usize,
        region: Region,
        fence_value: u64,
    ) -> Result<(), Fail> {
        match &self.source {
            RawFrameSource::Gpu { texture, subresource, .. } => {
                let mut desc = Default::default();
                // SAFETY : COM ; `desc` est local et `texture` est une texture D3D11 valide.
                unsafe { texture.GetDesc(&mut desc) };
                let inside = u64::from(region.x) + u64::from(region.width) <= u64::from(desc.Width)
                    && u64::from(region.y) + u64::from(region.height) <= u64::from(desc.Height);
                let subresource_ok = crate::source::subresource_in_bounds(*subresource, desc.ArraySize, desc.MipLevels);
                let expected_dxgi = match pool.pixel_format {
                    PixelFormat::Nv12 => DXGI_FORMAT_NV12,
                    PixelFormat::P010 => DXGI_FORMAT_P010,
                    PixelFormat::Unknown => {
                        return Err(Fail::new(ErrorCode::UnsupportedProfile, "unknown pool format"));
                    }
                };
                if desc.Format != expected_dxgi || !inside {
                    return Err(Fail::new(ErrorCode::CorruptMedia, "sample outside its texture"));
                }
                if !subresource_ok {
                    return Err(Fail::new(ErrorCode::CorruptMedia, "subresource outside its texture"));
                }
                gpu.copy_and_signal(pool, slot, texture, *subresource, region, fence_value)
            }
            RawFrameSource::CpuNv12(cpu) => {
                gpu.upload_nv12_and_signal(pool, slot, &cpu.data, cpu.row_pitch, fence_value)
            }
        }
    }
}

/// Module DLL verifie et charge directement via `LoadLibraryExW` (System32 H.264 ou AppX HEVC).
/// Partage via `Arc` entre `MftInstance` et chaque `RawGpuFrame` afin que `FreeLibrary` ne soit
/// appele qu'apres le dernier `Release` COM (`IMFTransform` et tous les `IMFSample` issus de la DLL).
struct LoadedMftLibrary(HMODULE);

// SAFETY : `HMODULE` est une poignee de module valide a l'echelle du processus ; `FreeLibrary`
// peut etre appele depuis n'importe quel thread lorsque le dernier `Arc` est libere.
unsafe impl Send for LoadedMftLibrary {}
// SAFETY : `LoadedMftLibrary` n'expose aucune mutation interieure.
unsafe impl Sync for LoadedMftLibrary {}

impl Drop for LoadedMftLibrary {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY : poignee issue de `LoadLibraryExW`, liberee apres destruction de `mft` et des `IMFSample`.
            unsafe {
                let _ = FreeLibrary(self.0);
            }
        }
    }
}

/// Source d'activation d'une MFT autorisee, reutilisee a l'identique au seek :
/// - `DirectSystemH264Dll` : MFT H.264 Microsoft chargee directement depuis `System32\msmpeg2vdec.dll`
///   par `LoadLibraryExW` + `DllGetClassObject`, sans registre ni activation COM ;
/// - `DirectAppxDll` : MFT Store HEVC chargee directement depuis la DLL canonique du paquet
///   verifie par `PackageManager` et protege par DACL, sans jamais passer par l'activation COM.
enum MftActivationSource {
    DirectSystemH264Dll {
        module: Arc<LoadedMftLibrary>,
        module_path: PathBuf,
    },
    DirectAppxDll {
        module: Arc<LoadedMftLibrary>,
        module_path: PathBuf,
        install_dir: PathBuf,
        activatable_class_id: String,
    },
}

impl MftActivationSource {
    fn module(&self) -> Arc<LoadedMftLibrary> {
        match self {
            Self::DirectSystemH264Dll { module, .. } | Self::DirectAppxDll { module, .. } => Arc::clone(module),
        }
    }
}

/// Instance COM d'une MFT active, avec libération explicite (D3D manager détaché + `IMFShutdown`)
/// pour ramener la fuite externe `HEVCVideoExtension` à au plus +1 sémaphore NT par seek (CF2a-3, #124).
/// `mft` est déclaré AVANT `source` pour garantir que `IMFTransform` est libéré avant `Arc<LoadedMftLibrary>`.
struct MftInstance {
    mft: Option<IMFTransform>,
    source: MftActivationSource,
    friendly_name: String,
}

impl MftInstance {
    fn mft(&self) -> Result<&IMFTransform, Fail> {
        self.mft.as_ref().ok_or_else(|| Fail::new(ErrorCode::DecoderFailed, "mft dropped"))
    }

    fn module(&self) -> Arc<LoadedMftLibrary> {
        self.source.module()
    }

    fn shutdown_mft(&mut self) {
        // SAFETY : libération COM/MF ordonnée ; chaque méthode est ignorée si déjà arrêtée.
        unsafe {
            if let Some(mft) = self.mft.take() {
                let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
                let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
                let _ = mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
                if let Ok(shutdown) = mft.cast::<IMFShutdown>() {
                    let _ = shutdown.Shutdown();
                }
                drop(mft);
            }
        }
    }

    /// Libère proprement l'instance `IMFTransform` tout en conservant sa source d'activation
    /// vérifiée pour réactivation au seek par le même chemin.
    fn shutdown_and_take_source(mut self) -> (MftActivationSource, String) {
        self.shutdown_mft();
        let mut this = ManuallyDrop::new(self);
        // SAFETY : `self.mft` est déjà `None` et `ManuallyDrop` empêche l'exécution de `Drop` après lecture.
        let source = unsafe { std::ptr::read(&this.source) };
        let friendly_name = std::mem::take(&mut this.friendly_name);
        (source, friendly_name)
    }
}

impl Drop for MftInstance {
    fn drop(&mut self) {
        self.shutdown_mft();
    }
}

/// Décodeur MFT D3D11 (NV12 ou P010) alimenté en paquets Annex B.
pub struct MftDecoder {
    codec: Codec,
    instance: Option<MftInstance>,
    mpeg4s: Option<Mpeg4sMft>,
    friendly_name: String,
    width: u32,
    height: u32,
    pixel_format: PixelFormat,
    expected_format: PixelFormat,
    pool: Pool,
    fence_val: u64,
    slot: usize,
    /// Une première image est sortie : la taille réelle du flux a été comparée à celle du conteneur.
    has_output: bool,
    hevc_store_dir: Option<PathBuf>,
}

impl MftDecoder {
    /// Ouvre une MFT autorisée (liste blanche) en mode D3D11 DXVA et crée le pool de textures partagées.
    pub fn open(gpu: &Gpu, codec: Codec, width: u32, height: u32) -> Result<MftDecoder, Fail> {
        let format = if codec == Codec::Hevc { PixelFormat::Unknown } else { PixelFormat::Nv12 };
        Self::open_with_store_dir_and_format(gpu, codec, width, height, None, format)
    }

    /// Variante de [`MftDecoder::open`] acceptant le dossier d'installation de l'extension Store HEVC
    /// pré-vérifié par le principal hors AppContainer (re-vérifié par DACL et `AppxManifest.xml` côté fils).
    pub fn open_with_store_dir(
        gpu: &Gpu,
        codec: Codec,
        width: u32,
        height: u32,
        hevc_store_dir: Option<&Path>,
    ) -> Result<MftDecoder, Fail> {
        Self::open_with_store_dir_and_format(gpu, codec, width, height, hevc_store_dir, PixelFormat::Nv12)
    }

    /// Ouvre la MFT avec le format de pixels attendu (`Nv12`, `P010`, ou `Unknown` pour négociation libre NV12/P010).
    pub fn open_with_store_dir_and_format(
        gpu: &Gpu,
        codec: Codec,
        width: u32,
        height: u32,
        hevc_store_dir: Option<&Path>,
        expected_format: PixelFormat,
    ) -> Result<MftDecoder, Fail> {
        if codec == Codec::Mpeg4Part2 {
            // CF6b-3 : validation dimensions + ouverture System32\mp4sdecd.dll AVANT creation du pool GPU.
            let mpeg4s = Mpeg4sMft::open(width, height)?;
            let pool = gpu.create_pool_with_format(width, height, POOL_SLOTS, PixelFormat::Nv12)?;
            return Ok(MftDecoder {
                codec,
                instance: None,
                mpeg4s: Some(mpeg4s),
                friendly_name: ALLOWED_MPEG4S_MFT_NAME.to_owned(),
                width,
                height,
                pixel_format: PixelFormat::Nv12,
                expected_format: PixelFormat::Nv12,
                pool,
                fence_val: 0,
                slot: 0,
                has_output: false,
                hevc_store_dir: None,
            });
        }
        let (instance, out_w, out_h, negotiated) =
            open_mft_instance(gpu, codec, width, height, hevc_store_dir, expected_format)?;
        let friendly_name = instance.friendly_name.clone();
        // Si le flux est annonce P010 d'apres hvcC, le pool est cree directement en P010 meme si la MFT
        // n'expose que NV12 avant le premier `MF_E_TRANSFORM_STREAM_CHANGE` (prouve au spike P010).
        let pool_format = match expected_format {
            PixelFormat::P010 => PixelFormat::P010,
            PixelFormat::Nv12 => PixelFormat::Nv12,
            PixelFormat::Unknown => negotiated,
        };
        let pool = gpu.create_pool_with_format(out_w, out_h, POOL_SLOTS, pool_format)?;
        Ok(MftDecoder {
            codec,
            instance: Some(instance),
            mpeg4s: None,
            friendly_name,
            width: out_w,
            height: out_h,
            pixel_format: pool_format,
            expected_format,
            pool,
            fence_val: 0,
            slot: 0,
            has_output: false,
            hevc_store_dir: hevc_store_dir.map(Path::to_path_buf),
        })
    }

    pub fn pixel_format(&self) -> PixelFormat {
        self.pixel_format
    }

    pub fn codec(&self) -> Codec {
        self.codec
    }

    pub fn friendly_name(&self) -> &str {
        &self.friendly_name
    }

    /// Chemin canonique de la DLL AppX chargee directement (extension Store HEVC), ou `None` pour une MFT non AppX.
    pub fn loaded_appx_module_path(&self) -> Option<&Path> {
        match self.instance.as_ref().map(|i| &i.source) {
            Some(MftActivationSource::DirectAppxDll { module_path, .. }) => Some(module_path.as_path()),
            _ => None,
        }
    }

    /// Chemin canonique de `System32\msmpeg2vdec.dll` charge directement pour H.264, ou `None` pour HEVC.
    pub fn loaded_direct_h264_module_path(&self) -> Option<&Path> {
        match self.instance.as_ref().map(|i| &i.source) {
            Some(MftActivationSource::DirectSystemH264Dll { module_path, .. }) => Some(module_path.as_path()),
            _ => None,
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// Attributs de couleur et d'affichage declares par le type de sortie courant de la MFT (posés d'apres le SPS ou le
    /// VUI) : ils priment sur ceux du type natif du conteneur, comme avec l'ancien lecteur qui decodait lui-meme.
    pub fn output_declared(&self) -> OutputDeclared {
        use windows::Win32::Media::MediaFoundation::{
            MF_MT_PIXEL_ASPECT_RATIO, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_ROTATION, MF_MT_YUV_MATRIX,
        };
        let Some(mft) = self.instance.as_ref().and_then(|i| i.mft().ok()) else {
            return OutputDeclared::default();
        };
        // SAFETY : COM ; lecture seule du type de sortie courant.
        unsafe {
            let Ok(current) = mft.GetOutputCurrentType(0) else {
                return OutputDeclared::default();
            };
            OutputDeclared {
                matrix: current.GetUINT32(&MF_MT_YUV_MATRIX).ok(),
                nominal_range: current.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).ok(),
                pixel_aspect_ratio: current.GetUINT64(&MF_MT_PIXEL_ASPECT_RATIO).ok(),
                rotation: current.GetUINT32(&MF_MT_VIDEO_ROTATION).ok(),
            }
        }
    }

    /// Zone affichee annoncee par le type de sortie courant de la MFT (`MF_MT_MINIMUM_DISPLAY_APERTURE`, posee d'apres le
    /// SPS : 1080 lignes affichees sur 1088 codees), `None` si la MFT ne la declare pas.
    pub fn output_display_aperture(&self) -> Option<crate::gpu::Region> {
        let mft = self.instance.as_ref()?.mft().ok()?;
        let mut area = [0u8; 16];
        // SAFETY : COM ; lecture seule du type de sortie courant, tampon local de 16 octets (`MFVideoArea`).
        unsafe {
            let current = mft.GetOutputCurrentType(0).ok()?;
            current
                .GetBlob(&windows::Win32::Media::MediaFoundation::MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None)
                .ok()?;
        }
        crate::source::parse_aperture(&area)
    }

    pub fn pool(&self) -> &Pool {
        &self.pool
    }

    /// Fixe ou reverifie le VOL de reference MPEG-4 Part 2 sur la MFT (defense en profondeur, F.6b.3).
    pub fn set_mpeg4_vol(&mut self, vol: &utsushi_ipc::mpeg4::VolInfo) -> Result<(), Fail> {
        if let Some(mpeg4s) = self.mpeg4s.as_mut() {
            mpeg4s.set_reference_vol(vol)?;
        }
        Ok(())
    }

    /// Compteur des appels reels a `IMFTransform::ProcessInput` de `Mpeg4sMft` (tests / `test-hooks` uniquement).
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn mpeg4s_process_input_calls(&self) -> u64 {
        self.mpeg4s.as_ref().map_or(0, Mpeg4sMft::process_input_calls)
    }

    /// Réinitialise la MFT pour un seek sans recréer le pool (mode pont `utsushi-ipc` v3, F.2d.2).
    pub fn reset_for_seek_fixed_pool(&mut self, gpu: &Gpu) -> Result<(), Fail> {
        self.reset_for_seek_inner(gpu, false)
    }

    /// Réinitialise la MFT pour un seek :
    /// - en HEVC : détruit complètement l'instance courante puis la réactive (<= +1 sémaphore/seek, CF2a-3, #124) ;
    /// - en H.264 : purge par `MFT_MESSAGE_COMMAND_FLUSH` (delta = 0 poignée).
    pub fn reset_for_seek(&mut self, gpu: &Gpu) -> Result<(), Fail> {
        self.reset_for_seek_inner(gpu, true)
    }

    fn reset_for_seek_inner(&mut self, gpu: &Gpu, allow_resize: bool) -> Result<(), Fail> {
        match self.codec {
            Codec::Hevc => {
                // Attendre la fin de la dernière copie GPU avant de détruire l'ancienne MFT DXVA.
                if self.fence_val > 0 {
                    self.pool.wait_fence(self.fence_val);
                }
                // Détruit l'ancienne instance et vide les destructions différées D3D11 avant réactivation.
                let old = self.instance.take();
                let (new_instance, out_w, out_h, _negotiated) = if let Some(prev) = old {
                    let (source, friendly_name) = prev.shutdown_and_take_source();
                    gpu.flush();
                    reactivate_and_configure_mft(
                        gpu,
                        self.codec,
                        source,
                        friendly_name,
                        self.width,
                        self.height,
                        self.expected_format,
                    )?
                } else {
                    gpu.flush();
                    open_mft_instance(
                        gpu,
                        self.codec,
                        self.width,
                        self.height,
                        self.hevc_store_dir.as_deref(),
                        self.expected_format,
                    )?
                };
                self.friendly_name = new_instance.friendly_name.clone();
                if out_w != self.width || out_h != self.height {
                    if !allow_resize {
                        if out_w < self.width || out_h < self.height {
                            return Err(Fail::new(ErrorCode::UnsupportedFormat, "frame size changed after seek"));
                        }
                    } else {
                        self.pool = gpu.create_pool_with_format(out_w, out_h, POOL_SLOTS, self.pixel_format)?;
                        self.width = out_w;
                        self.height = out_h;
                    }
                }
                self.instance = Some(new_instance);
                Ok(())
            }
            Codec::H264 => {
                let mft =
                    self.instance.as_ref().ok_or_else(|| Fail::new(ErrorCode::DecoderFailed, "mft missing"))?.mft()?;
                // SAFETY : appels COM/MF sur une instance active.
                unsafe {
                    mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0).map_err(|e| Fail {
                        code: ErrorCode::DecoderFailed,
                        at: "mft flush",
                        hresult: Some(e.code().0),
                    })?;
                    mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).map_err(|e| Fail {
                        code: ErrorCode::DecoderFailed,
                        at: "mft start post-flush",
                        hresult: Some(e.code().0),
                    })?;
                }
                Ok(())
            }
            Codec::Mpeg4Part2 => {
                let mpeg4s =
                    self.mpeg4s.as_mut().ok_or_else(|| Fail::new(ErrorCode::DecoderFailed, "mpeg4s missing"))?;
                mpeg4s.flush()
            }
            _ => Err(Fail::new(ErrorCode::UnsupportedFormat, "mft unsupported codec")),
        }
    }

    /// Copie une [`RawGpuFrame`] dans l'emplacement `slot` du pool partagé et signale `fence_val`.
    pub fn copy_raw_frame(&mut self, gpu: &Gpu, frame: &RawGpuFrame, slot: usize, fence_val: u64) -> Result<(), Fail> {
        let region = Region { x: 0, y: 0, width: frame.width, height: frame.height };
        frame.copy_to(gpu, &self.pool, slot, region, fence_val)?;
        self.fence_val = fence_val;
        Ok(())
    }

    /// Tente d'injecter un paquet Annex B (ou brut MPEG-4 Part 2) dans la MFT sans collecter les sorties (F.2d.2).
    /// Retourne `Ok(true)` si le paquet est accepté, `Ok(false)` sur `MF_E_NOTACCEPTING`
    /// (l'appelant doit alors extraire, copier et libérer une sortie via [`Self::pull_one_output_raw`]
    /// avant de réessayer ce paquet).
    pub fn try_push_input(&mut self, annexb: &[u8], pts_us: i64) -> Result<bool, Fail> {
        if let Some(mpeg4s) = self.mpeg4s.as_mut() {
            return mpeg4s.try_push_input(annexb, pts_us);
        }
        let len_u32 = u32::try_from(annexb.len()).map_err(|_| Fail::new(ErrorCode::LimitExceeded, "packet > u32"))?;

        // SAFETY : COM / Media Foundation ; la mémoire est copiée dans l'IMFMediaBuffer puis libérée avec IMFSample.
        unsafe {
            let sample: IMFSample = MFCreateSample().map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "MFCreateSample",
                hresult: Some(e.code().0),
            })?;
            let buffer = MFCreateMemoryBuffer(len_u32).map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "MFCreateMemoryBuffer",
                hresult: Some(e.code().0),
            })?;
            let mut ptr = std::ptr::null_mut();
            buffer.Lock(&mut ptr, None, None).map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "buffer Lock",
                hresult: Some(e.code().0),
            })?;
            std::ptr::copy_nonoverlapping(annexb.as_ptr(), ptr, annexb.len());
            buffer.Unlock().map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "buffer Unlock",
                hresult: Some(e.code().0),
            })?;
            buffer.SetCurrentLength(len_u32).map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "SetCurrentLength",
                hresult: Some(e.code().0),
            })?;
            sample.AddBuffer(&buffer).map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "AddBuffer",
                hresult: Some(e.code().0),
            })?;
            sample.SetSampleTime(pts_us.saturating_mul(10)).map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "SetSampleTime",
                hresult: Some(e.code().0),
            })?;

            let mft =
                self.instance.as_ref().ok_or_else(|| Fail::new(ErrorCode::DecoderFailed, "mft missing"))?.mft()?;
            match mft.ProcessInput(0, &sample, 0) {
                Ok(()) => Ok(true),
                Err(e) if e.code() == MF_E_NOTACCEPTING => Ok(false),
                Err(e) => Err(Fail { code: ErrorCode::DecoderFailed, at: "ProcessInput", hresult: Some(e.code().0) }),
            }
        }
    }

    /// Signale la fin du flux et demande le drainage à la MFT (F.2d.2) ; les images restantes
    /// s'extraient une par une via [`Self::pull_one_output_raw`].
    pub fn begin_drain(&mut self) -> Result<(), Fail> {
        if let Some(mpeg4s) = self.mpeg4s.as_mut() {
            return mpeg4s.begin_drain();
        }
        // SAFETY : COM / Media Foundation sur instance active.
        unsafe {
            let mft =
                self.instance.as_ref().ok_or_else(|| Fail::new(ErrorCode::DecoderFailed, "mft missing"))?.mft()?;
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0).map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "COMMAND_DRAIN",
                hresult: Some(e.code().0),
            })?;
        }
        Ok(())
    }

    /// Extrait au plus UNE [`RawGpuFrame`] disponible depuis la MFT (F.2d.2).
    /// Retourne `Ok(None)` sur `MF_E_TRANSFORM_NEED_MORE_INPUT`.
    /// L'appelant doit copier et libérer la `RawGpuFrame` (et son `IMFSample`) avant tout nouvel appel
    /// à `ProcessOutput` ou `ProcessInput` pour ne jamais bloquer le pool DXVA (`IMFTrackedSample`).
    pub fn pull_one_output_raw(&mut self, gpu: &Gpu, allow_resize: bool) -> Result<Option<RawGpuFrame>, Fail> {
        if let Some(mpeg4s) = self.mpeg4s.as_mut() {
            return match mpeg4s.pull_one_output()? {
                Some(cpu) => Ok(Some(RawGpuFrame {
                    width: cpu.width,
                    height: cpu.height,
                    pts_us: cpu.pts_us,
                    source: RawFrameSource::CpuNv12(cpu),
                })),
                None => Ok(None),
            };
        }
        // SAFETY : COM / Media Foundation sur instance active.
        unsafe { self.pull_one_output_inner(gpu, allow_resize) }
    }

    /// Envoie un paquet Annex B à la MFT et collecte toutes les images GPU NV12 disponibles.
    pub fn push_packet(&mut self, gpu: &Gpu, annexb: &[u8], pts_us: i64) -> Result<Vec<DecodedFrame>, Fail> {
        let mut frames = Vec::new();
        while !self.try_push_input(annexb, pts_us)? {
            let Some(raw) = self.pull_one_output_raw(gpu, true)? else {
                return Err(Fail::new(ErrorCode::DecoderFailed, "mft not accepting without output"));
            };
            frames.push(self.copy_one_round_robin(gpu, raw)?);
        }
        while let Some(raw) = self.pull_one_output_raw(gpu, true)? {
            frames.push(self.copy_one_round_robin(gpu, raw)?);
        }
        Ok(frames)
    }

    /// Draine les dernières images en attente en fin de flux (`Eos`).
    pub fn drain(&mut self, gpu: &Gpu) -> Result<Vec<DecodedFrame>, Fail> {
        self.begin_drain()?;
        let mut frames = Vec::new();
        while let Some(raw) = self.pull_one_output_raw(gpu, true)? {
            frames.push(self.copy_one_round_robin(gpu, raw)?);
        }
        Ok(frames)
    }

    fn copy_one_round_robin(&mut self, gpu: &Gpu, raw: RawGpuFrame) -> Result<DecodedFrame, Fail> {
        self.fence_val = self.fence_val.saturating_add(1);
        let slot = self.slot % self.pool.len();
        self.slot = self.slot.saturating_add(1);
        let fence_val = self.fence_val;
        self.copy_raw_frame(gpu, &raw, slot, fence_val)?;
        let pts_us = raw.pts_us;
        // `raw` (et son `IMFSample`) est libéré ici dès la copie GPU soumise.
        Ok(DecodedFrame { slot, fence_val, pts_us })
    }

    unsafe fn pull_one_output_inner(&mut self, gpu: &Gpu, allow_resize: bool) -> Result<Option<RawGpuFrame>, Fail> {
        loop {
            let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(None),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0u32;

            let res = {
                let mft =
                    self.instance.as_ref().ok_or_else(|| Fail::new(ErrorCode::DecoderFailed, "mft missing"))?.mft()?;
                unsafe { mft.ProcessOutput(0, &mut buffers, &mut status) }
            };
            // Libère les pointeurs COM retournés quoi qu'il arrive.
            let sample = unsafe { ManuallyDrop::take(&mut buffers[0].pSample) };
            let _events = unsafe { ManuallyDrop::take(&mut buffers[0].pEvents) };

            match res {
                Ok(()) => {
                    if let Some(sample) = sample {
                        let frame = unsafe { self.verify_gpu_sample(sample)? };
                        self.has_output = true;
                        return Ok(Some(frame));
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let (new_w, new_h, new_fmt) = {
                        let mft = self
                            .instance
                            .as_ref()
                            .ok_or_else(|| Fail::new(ErrorCode::DecoderFailed, "mft missing"))?
                            .mft()?;
                        unsafe { select_output_type(mft, self.expected_format, false, self.width, self.height)? }
                    };
                    if new_fmt != self.pixel_format {
                        if !allow_resize {
                            return Err(Fail::new(ErrorCode::UnsupportedProfile, "pixel format mismatch"));
                        }
                        self.pool = gpu.create_pool_with_format(new_w, new_h, POOL_SLOTS, new_fmt)?;
                        self.pixel_format = new_fmt;
                        self.width = new_w;
                        self.height = new_h;
                    } else if new_w != self.width || new_h != self.height {
                        if !allow_resize {
                            if new_w < self.width || new_h < self.height {
                                return Err(Fail::new(ErrorCode::UnsupportedFormat, "frame size changed"));
                            }
                            // Le pool annoncé suit le conteneur : une image bien plus grande y serait rognée sans
                            // erreur (#215). La zone affichée prime, car un SPS recadre légitimement l'image codée.
                            if !self.has_output
                                && !shown_fits(
                                    (new_w, new_h),
                                    self.output_display_aperture(),
                                    (self.width, self.height),
                                )?
                            {
                                return Err(Fail::new(ErrorCode::UnsupportedFormat, "stream larger than container"));
                            }
                        } else {
                            self.pool = gpu.create_pool_with_format(new_w, new_h, POOL_SLOTS, self.pixel_format)?;
                            self.width = new_w;
                            self.height = new_h;
                        }
                    }
                }
                Err(e) => {
                    return Err(Fail {
                        code: ErrorCode::DecoderFailed,
                        at: "ProcessOutput",
                        hresult: Some(e.code().0),
                    });
                }
            }
        }
    }

    /// Vérifie que la sortie est une texture GPU au format attendu (`IMFDXGIBuffer`, sans retour CPU D2)
    /// et conserve `IMFSample` + `Arc<LoadedMftLibrary>` vivants dans `RawGpuFrame` jusqu'après la copie.
    unsafe fn verify_gpu_sample(&self, sample: IMFSample) -> Result<RawGpuFrame, Fail> {
        let module = self.instance.as_ref().map(MftInstance::module);
        unsafe { verify_gpu_sample_dims(sample, self.width, self.height, self.pixel_format, module) }
    }
}

unsafe fn verify_gpu_sample_dims(
    sample: IMFSample,
    max_w: u32,
    max_h: u32,
    expected_format: PixelFormat,
    module: Option<Arc<LoadedMftLibrary>>,
) -> Result<RawGpuFrame, Fail> {
    let pts_hns = unsafe { sample.GetSampleTime().unwrap_or(0) };
    let pts_us = pts_hns / 10;

    let buffer = unsafe {
        sample.GetBufferByIndex(0).map_err(|e| Fail {
            code: ErrorCode::DecoderFailed,
            at: "GetBufferByIndex",
            hresult: Some(e.code().0),
        })?
    };
    let dxgi: IMFDXGIBuffer = buffer.cast().map_err(|e| Fail {
        code: ErrorCode::UnsupportedProfile,
        at: "no IMFDXGIBuffer (D2)",
        hresult: Some(e.code().0),
    })?;
    let mut raw = std::ptr::null_mut();
    unsafe {
        dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw).map_err(|e| Fail {
            code: ErrorCode::UnsupportedProfile,
            at: "GetResource",
            hresult: Some(e.code().0),
        })?;
    }
    let texture = unsafe { ID3D11Texture2D::from_raw(raw) };
    let subresource = unsafe {
        dxgi.GetSubresourceIndex().map_err(|e| Fail {
            code: ErrorCode::DecoderFailed,
            at: "GetSubresourceIndex",
            hresult: Some(e.code().0),
        })?
    };

    let mut desc = Default::default();
    unsafe { texture.GetDesc(&mut desc) };
    let expected_dxgi = dxgi_format_of(expected_format)?;
    if desc.Format != expected_dxgi {
        return Err(Fail::new(ErrorCode::UnsupportedProfile, "unexpected output format"));
    }

    let copy_w = max_w.min(desc.Width);
    let copy_h = max_h.min(desc.Height);
    Ok(RawGpuFrame {
        source: RawFrameSource::Gpu { texture, _sample: sample, subresource, _module: module },
        width: copy_w,
        height: copy_h,
        pts_us,
    })
}

fn wide_null_terminated(path: &Path) -> Vec<u16> {
    let raw = path.as_os_str().to_string_lossy();
    let clean = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    Path::new(clean).as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

/// Charge directement une DLL deja validee depuis son chemin canonique avec des drapeaux restreints.
unsafe fn load_dll_direct(
    canonical_path: &Path,
    flags: LOAD_LIBRARY_FLAGS,
    at: &'static str,
) -> Result<Arc<LoadedMftLibrary>, Fail> {
    let wide = wide_null_terminated(canonical_path);
    let module = unsafe { LoadLibraryExW(PCWSTR(wide.as_ptr()), None, flags) }.map_err(|e| Fail {
        code: ErrorCode::DecoderFailed,
        at,
        hresult: Some(e.code().0),
    })?;
    Ok(Arc::new(LoadedMftLibrary(module)))
}

/// Instancie `IMFTransform` directement via `DllGetClassObject(clsid, IID_IClassFactory)` sans registre
/// ni `IMFActivate::ActivateObject`. La fabrique `IClassFactory` est liberee des le retour (RAII).
unsafe fn create_mft_via_dll_get_class_object(module: HMODULE, clsid: &GUID) -> Result<IMFTransform, Fail> {
    type DllGetClassObjectFn = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;
    let proc = unsafe { GetProcAddress(module, PCSTR(c"DllGetClassObject".as_ptr().cast())) }
        .ok_or_else(|| Fail::new(ErrorCode::DecoderFailed, "DllGetClassObject missing"))?;
    let get_class_object: DllGetClassObjectFn = unsafe { std::mem::transmute(proc) };
    let mut raw_factory: *mut c_void = std::ptr::null_mut();
    let hr = unsafe { get_class_object(clsid, &IClassFactory::IID, &mut raw_factory) };
    if hr.is_err() || raw_factory.is_null() {
        return Err(Fail { code: ErrorCode::DecoderFailed, at: "DllGetClassObject", hresult: Some(hr.0) });
    }
    let factory = unsafe { IClassFactory::from_raw(raw_factory) };
    unsafe { factory.CreateInstance::<_, IMFTransform>(None) }.map_err(|e| Fail {
        code: ErrorCode::DecoderFailed,
        at: "IClassFactory::CreateInstance",
        hresult: Some(e.code().0),
    })
}

/// Charge directement la DLL AppX depuis son chemin canonique verifie apres controle complet du
/// dossier d'installation (depot systeme via `GetPackagePathByFullName`, racine `WindowsApps` via
/// `SHGetKnownFolderPath(FOLDERID_ProgramFiles)`, nom de paquet autorise avec editeur Microsoft,
/// DACL non inscriptible et `<Identity>` de `AppxManifest.xml`), avec drapeaux de recherche
/// restreints (`LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32`).
/// La confiance repose sur le depot systeme Windows et `WindowsApps` protege (decision du 14/12).
unsafe fn load_appx_dll(
    canonical_path: &Path,
    install_dir: &Path,
    expected_family: &str,
) -> Result<Arc<LoadedMftLibrary>, Fail> {
    if verify_prechecked_store_dir(expected_family, install_dir).is_none() {
        return Err(Fail::new(ErrorCode::DecoderFailed, "appx install dir invalid"));
    }
    if !is_module_in_package_dir(canonical_path, install_dir) {
        return Err(Fail::new(ErrorCode::DecoderFailed, "appx dll outside package dir"));
    }
    unsafe {
        load_dll_direct(
            canonical_path,
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            "LoadLibraryExW appx dll",
        )
    }
}

/// Instancie `IMFTransform` H.264 directement depuis `System32\msmpeg2vdec.dll` via `DllGetClassObject`
/// (`ALLOWED_H264_MFT_CLSID`), puis verifie le module de sa vtable COM en defense en profondeur.
unsafe fn instantiate_h264_mft_from_system_module(module: HMODULE) -> Result<IMFTransform, Fail> {
    let mft = unsafe { create_mft_via_dll_get_class_object(module, &ALLOWED_H264_MFT_CLSID) }?;
    // Defense en profondeur : confirme que la vtable COM reside bien dans System32\msmpeg2vdec.dll.
    let mod_ok = unsafe { com_object_module_path(&mft) }.as_deref().is_some_and(is_allowed_system_h264_dll);
    if !mod_ok {
        drop(mft);
        return Err(Fail::new(ErrorCode::DecoderFailed, "h264 com module mismatch"));
    }
    Ok(mft)
}

/// Instancie `IMFTransform` directement depuis la DLL AppX deja verifiee et chargee, sans jamais
/// passer par `IMFActivate::ActivateObject` : tente `DllGetClassObject` (`ALLOWED_HEVC_MFT_CLSID`),
/// puis `DllGetActivationFactory` (`activatable_class_id`).
unsafe fn instantiate_mft_from_appx_module(
    module: HMODULE,
    expected_path: &Path,
    install_dir: &Path,
    activatable_class_id: &str,
) -> Result<IMFTransform, Fail> {
    type DllGetActivationFactoryFn = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT;

    // 1. Chemin COM direct : `DllGetClassObject(CLSID_MSH265DecoderMFT, IID_IClassFactory)`.
    let mut mft_opt: Option<IMFTransform> =
        unsafe { create_mft_via_dll_get_class_object(module, &ALLOWED_HEVC_MFT_CLSID) }.ok();

    // 2. Chemin WinRT direct : `DllGetActivationFactory(activatable_class_id)` -> `ActivateInstance`.
    if mft_opt.is_none()
        && let Some(proc) = unsafe { GetProcAddress(module, PCSTR(c"DllGetActivationFactory".as_ptr().cast())) }
    {
        let get_activation_factory: DllGetActivationFactoryFn = unsafe { std::mem::transmute(proc) };
        let hstr = HSTRING::from(activatable_class_id);
        let hstr_raw: *mut c_void = unsafe { std::mem::transmute_copy(&hstr) };
        let mut raw_factory: *mut c_void = std::ptr::null_mut();
        let hr = unsafe { get_activation_factory(hstr_raw, &mut raw_factory) };
        drop(hstr);
        if hr.is_ok() && !raw_factory.is_null() {
            let factory = unsafe { IActivationFactory::from_raw(raw_factory) };
            if let Ok(inspectable) = unsafe { factory.ActivateInstance() }
                && let Ok(mft) = inspectable.cast::<IMFTransform>()
            {
                mft_opt = Some(mft);
            }
        }
    }

    let mft = mft_opt.ok_or_else(|| Fail::new(ErrorCode::DecoderFailed, "appx direct instantiate failed"))?;
    // Defense en profondeur : confirme que la vtable COM reside bien dans la DLL verifiee.
    let actual_mod = unsafe { com_object_module_path(&mft) };
    let matches_expected = actual_mod.as_deref().is_some_and(|actual| {
        is_module_in_package_dir(actual, install_dir)
            && normalize_windows_components(actual) == normalize_windows_components(expected_path)
    });
    if !matches_expected {
        return Err(Fail::new(ErrorCode::DecoderFailed, "appx com module mismatch"));
    }
    Ok(mft)
}

/// Ordonne les candidats (en HEVC, l'extension Store vérifiée est placée avant toute MFT COM
/// système) puis tente de les ouvrir et configurer dans l'ordre, en passant au candidat autorisé
/// suivant dès qu'une étape échoue (activation, D3D11 ou configuration des flux entrée/NV12).
pub fn open_first_matching_mft<T, Out, F>(
    codec: Codec,
    mut items: Vec<(MftIdentity, String, T)>,
    mut try_open_and_configure: F,
) -> Result<Out, Fail>
where
    F: FnMut(&MftIdentity, &str, T) -> Result<Out, Fail>,
{
    if codec == Codec::Hevc {
        items.sort_by_key(|(id, name, _)| {
            let is_verified_store = id.clsid.is_none() && id.verified_appx.is_some() && is_allowed_mft(codec, id, name);
            !is_verified_store
        });
    }

    let mut saw_allowed = false;
    let mut first_unsupported: Option<Fail> = None;
    let mut first_failure: Option<Fail> = None;

    for (identity, friendly_name, payload) in items {
        if !is_allowed_mft(codec, &identity, &friendly_name) {
            continue;
        }
        saw_allowed = true;
        match try_open_and_configure(&identity, &friendly_name, payload) {
            Ok(out) => return Ok(out),
            Err(err) => {
                if err.code == ErrorCode::UnsupportedProfile && first_unsupported.is_none() {
                    first_unsupported = Some(err);
                } else if first_failure.is_none() {
                    first_failure = Some(err);
                }
            }
        }
    }

    if !saw_allowed {
        return Err(Fail::new(ErrorCode::SystemExtensionMissing, "mft missing"));
    }
    if let Some(err) = first_unsupported {
        return Err(err);
    }
    if let Some(err) = first_failure {
        return Err(err);
    }
    Err(Fail::new(ErrorCode::DecoderFailed, "mft selection failed"))
}

fn dxgi_format_of(pixel_format: PixelFormat) -> Result<DXGI_FORMAT, Fail> {
    match pixel_format {
        PixelFormat::Nv12 => Ok(DXGI_FORMAT_NV12),
        PixelFormat::P010 => Ok(DXGI_FORMAT_P010),
        PixelFormat::Unknown => Err(Fail::new(ErrorCode::UnsupportedProfile, "unknown output format")),
    }
}

/// Ouvre directement le decodeur H.264 Microsoft depuis `System32\msmpeg2vdec.dll`
/// sans `MFTEnumEx`, sans registre COM et sans `IMFActivate::ActivateObject`.
fn open_direct_h264_mft(gpu: &Gpu, width: u32, height: u32) -> Result<(MftInstance, u32, u32, PixelFormat), Fail> {
    let canonical_path = resolve_system_h264_dll()?;
    // SAFETY : DLL systeme canonique validee (`FOLDERID_System` + `is_allowed_system_h264_dll`),
    // drapeau `LOAD_LIBRARY_SEARCH_SYSTEM32` ; la poignee est liberee par `Drop` apres `IMFTransform`.
    unsafe {
        let module = load_dll_direct(&canonical_path, LOAD_LIBRARY_SEARCH_SYSTEM32, "LoadLibraryExW h264 dll")?;
        let mft = instantiate_h264_mft_from_system_module(module.0)?;
        let instance = MftInstance {
            mft: Some(mft),
            source: MftActivationSource::DirectSystemH264Dll { module, module_path: canonical_path },
            friendly_name: ALLOWED_H264_MFT.to_owned(),
        };
        attach_d3d11_and_configure(gpu, instance, MFVideoFormat_H264, width, height, PixelFormat::Nv12)
    }
}

unsafe fn attach_d3d11_and_configure(
    gpu: &Gpu,
    instance: MftInstance,
    subtype: GUID,
    width: u32,
    height: u32,
    expected_format: PixelFormat,
) -> Result<(MftInstance, u32, u32, PixelFormat), Fail> {
    let mft_ref = instance.mft()?;
    let d3d11_aware = unsafe { mft_ref.GetAttributes().and_then(|a| a.GetUINT32(&MF_SA_D3D11_AWARE)) }
        .map(|v| v != 0)
        .unwrap_or(false);
    if !d3d11_aware {
        return Err(Fail::new(ErrorCode::UnsupportedProfile, "mft not d3d11 aware"));
    }
    let mgr_raw = gpu.device_manager().as_raw() as usize;
    unsafe { mft_ref.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr_raw) }.map_err(|e| Fail {
        code: ErrorCode::UnsupportedProfile,
        at: "SET_D3D_MANAGER",
        hresult: Some(e.code().0),
    })?;
    unsafe { configure_mft_streams(instance, subtype, width, height, expected_format) }
}

fn open_mft_instance(
    gpu: &Gpu,
    codec: Codec,
    width: u32,
    height: u32,
    hevc_store_dir: Option<&Path>,
    expected_format: PixelFormat,
) -> Result<(MftInstance, u32, u32, PixelFormat), Fail> {
    if codec == Codec::H264 {
        return open_direct_h264_mft(gpu, width, height);
    }
    let subtype = match codec {
        Codec::Hevc => MFVideoFormat_HEVC,
        _ => return Err(Fail::new(ErrorCode::UnsupportedFormat, "mft unsupported codec")),
    };

    // SAFETY : appels COM/MF bornes ; le tableau COM `activates` est toujours libere via `CoTaskMemFree`.
    unsafe {
        let input_info = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype };
        let flags = MFT_ENUM_FLAG_SYNCMFT
            | MFT_ENUM_FLAG_ASYNCMFT
            | MFT_ENUM_FLAG_HARDWARE
            | MFT_ENUM_FLAG_LOCALMFT
            | MFT_ENUM_FLAG_SORTANDFILTER;

        let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        MFTEnumEx(MFT_CATEGORY_VIDEO_DECODER, flags, Some(&input_info), None, &mut activates, &mut count)
            .map_err(|e| Fail { code: ErrorCode::DecoderFailed, at: "MFTEnumEx", hresult: Some(e.code().0) })?;

        if count == 0 || activates.is_null() {
            if !activates.is_null() {
                CoTaskMemFree(Some(activates.cast()));
            }
            return Err(Fail::new(ErrorCode::SystemExtensionMissing, "MFTEnumEx empty"));
        }

        let slice = std::slice::from_raw_parts_mut(activates, count as usize);
        let mut enumerated = Vec::with_capacity(slice.len());
        for slot in slice.iter_mut() {
            if let Some(act) = slot.take() {
                let friendly_name = read_friendly_name(&act);
                let identity = read_mft_identity_with_store_dir(&act, &friendly_name, hevc_store_dir);
                enumerated.push((identity, friendly_name, act));
            }
        }
        CoTaskMemFree(Some(activates.cast()));

        open_first_matching_mft(codec, enumerated, |identity, friendly_name, act| {
            // `act` est libere immediatement sans jamais etre active : pour HEVC, seul le chemin
            // direct AppX verifie (`PackageManager` + DACL non inscriptible + `LoadLibraryExW`) est autorise.
            drop(act);
            let (Some(expected_path), Some(pkg), Some(class_id)) =
                (identity.module_path.clone(), identity.verified_appx.as_ref(), identity.activatable_class_id.clone())
            else {
                return Err(Fail::new(ErrorCode::DecoderFailed, "appx identity incomplete"));
            };
            let module = load_appx_dll(&expected_path, &pkg.install_dir, &pkg.package_family_name)?;
            let mft = instantiate_mft_from_appx_module(module.0, &expected_path, &pkg.install_dir, &class_id)?;
            let source = MftActivationSource::DirectAppxDll {
                module,
                module_path: expected_path,
                install_dir: pkg.install_dir.clone(),
                activatable_class_id: class_id,
            };

            let instance = MftInstance { mft: Some(mft), source, friendly_name: friendly_name.to_owned() };
            // Si la configuration D3D11 ou des flux echoue, `instance` est liberee proprement
            // par `Drop` et `open_first_matching_mft` passe au candidat suivant.
            attach_d3d11_and_configure(gpu, instance, subtype, width, height, expected_format)
        })
    }
}

fn reactivate_and_configure_mft(
    gpu: &Gpu,
    codec: Codec,
    source: MftActivationSource,
    friendly_name: String,
    width: u32,
    height: u32,
    expected_format: PixelFormat,
) -> Result<(MftInstance, u32, u32, PixelFormat), Fail> {
    let subtype = match codec {
        Codec::H264 => MFVideoFormat_H264,
        Codec::Hevc => MFVideoFormat_HEVC,
        _ => return Err(Fail::new(ErrorCode::UnsupportedFormat, "mft unsupported codec")),
    };
    // SAFETY : reactivation par le meme chemin direct verifie qu'a l'ouverture initiale
    // (DLL System32 directe pour H.264 ou DLL AppX directe deja chargee pour HEVC Store).
    unsafe {
        let mft: IMFTransform = match &source {
            MftActivationSource::DirectSystemH264Dll { module, .. } => {
                instantiate_h264_mft_from_system_module(module.0)?
            }
            MftActivationSource::DirectAppxDll { module, module_path, install_dir, activatable_class_id } => {
                instantiate_mft_from_appx_module(module.0, module_path, install_dir, activatable_class_id)?
            }
        };
        attach_d3d11_and_configure(
            gpu,
            MftInstance { mft: Some(mft), source, friendly_name },
            subtype,
            width,
            height,
            expected_format,
        )
    }
}

unsafe fn configure_mft_streams(
    instance: MftInstance,
    subtype: GUID,
    width: u32,
    height: u32,
    expected_format: PixelFormat,
) -> Result<(MftInstance, u32, u32, PixelFormat), Fail> {
    // SAFETY : configuration COM/MF sur une instance active.
    unsafe {
        let mft = instance.mft()?;
        let in_type: IMFMediaType = MFCreateMediaType().map_err(|e| Fail {
            code: ErrorCode::DecoderFailed,
            at: "MFCreateMediaType",
            hresult: Some(e.code().0),
        })?;
        in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| Fail {
            code: ErrorCode::DecoderFailed,
            at: "in major",
            hresult: Some(e.code().0),
        })?;
        in_type.SetGUID(&MF_MT_SUBTYPE, &subtype).map_err(|e| Fail {
            code: ErrorCode::DecoderFailed,
            at: "in subtype",
            hresult: Some(e.code().0),
        })?;
        let frame_size = (u64::from(width) << 32) | u64::from(height);
        in_type.SetUINT64(&MF_MT_FRAME_SIZE, frame_size).map_err(|e| Fail {
            code: ErrorCode::DecoderFailed,
            at: "in frame size",
            hresult: Some(e.code().0),
        })?;
        mft.SetInputType(0, &in_type, 0).map_err(|e| Fail {
            code: ErrorCode::DecoderFailed,
            at: "SetInputType",
            hresult: Some(e.code().0),
        })?;

        let (out_w, out_h, negotiated) = select_output_type(mft, expected_format, true, width, height)?;

        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).map_err(|e| Fail {
            code: ErrorCode::DecoderFailed,
            at: "BEGIN_STREAMING",
            hresult: Some(e.code().0),
        })?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).map_err(|e| Fail {
            code: ErrorCode::DecoderFailed,
            at: "START_OF_STREAM",
            hresult: Some(e.code().0),
        })?;

        Ok((instance, out_w, out_h, negotiated))
    }
}

unsafe fn select_output_type(
    mft: &IMFTransform,
    expected_format: PixelFormat,
    allow_nv12_bootstrap: bool,
    fallback_w: u32,
    fallback_h: u32,
) -> Result<(u32, u32, PixelFormat), Fail> {
    let mut nv12: Option<IMFMediaType> = None;
    let mut p010: Option<IMFMediaType> = None;
    let mut idx = 0u32;
    while let Ok(media_type) = unsafe { mft.GetOutputAvailableType(0, idx) } {
        let subtype: GUID = unsafe { media_type.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default() };
        if subtype == MFVideoFormat_NV12 && nv12.is_none() {
            nv12 = Some(media_type);
        } else if subtype == MFVideoFormat_P010 && p010.is_none() {
            p010 = Some(media_type);
        }
        idx += 1;
    }
    let (media_type, chosen_fmt) = match expected_format {
        PixelFormat::Nv12 => {
            (nv12.ok_or_else(|| Fail::new(ErrorCode::UnsupportedProfile, "no NV12 output type"))?, PixelFormat::Nv12)
        }
        PixelFormat::P010 => {
            if let Some(mt) = p010 {
                (mt, PixelFormat::P010)
            } else if allow_nv12_bootstrap && let Some(mt) = nv12 {
                // `HEVCVideoExtension` ne liste que NV12 avant le premier `STREAM_CHANGE` sur un flux Main 10.
                (mt, PixelFormat::Nv12)
            } else {
                return Err(Fail::new(ErrorCode::UnsupportedProfile, "no P010 output type"));
            }
        }
        PixelFormat::Unknown => {
            if let Some(mt) = nv12 {
                (mt, PixelFormat::Nv12)
            } else if let Some(mt) = p010 {
                (mt, PixelFormat::P010)
            } else {
                return Err(Fail::new(ErrorCode::UnsupportedProfile, "no NV12 or P010 output type"));
            }
        }
    };
    unsafe {
        mft.SetOutputType(0, &media_type, 0).map_err(|e| Fail {
            code: ErrorCode::UnsupportedProfile,
            at: if chosen_fmt == PixelFormat::P010 { "SetOutputType P010" } else { "SetOutputType NV12" },
            hresult: Some(e.code().0),
        })?;
    }
    let packed = unsafe { media_type.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0) };
    let w = (packed >> 32) as u32;
    let h = (packed & 0xFFFF_FFFF) as u32;
    Ok((if w > 0 { w } else { fallback_w }, if h > 0 { h } else { fallback_h }, chosen_fmt))
}

unsafe fn read_mft_identity(act: &IMFActivate, friendly_name: &str) -> MftIdentity {
    unsafe { read_mft_identity_with_store_dir(act, friendly_name, None) }
}

unsafe fn read_mft_identity_with_store_dir(
    act: &IMFActivate,
    friendly_name: &str,
    hevc_store_dir: Option<&Path>,
) -> MftIdentity {
    let clsid = unsafe { act.GetGUID(&MFT_TRANSFORM_CLSID_Attribute).ok() };
    let package_family_name = unsafe { read_string_attr(act, &MFT_APPX_PACKAGE_FAMILY_ATTR) };
    let activatable_class_id = unsafe { read_string_attr(act, &MFT_APPX_ACTIVATABLE_CLASS_ATTR) };
    verify_mft_identity_with_store_dir(clsid, package_family_name, activatable_class_id, friendly_name, hevc_store_dir)
}

/// Résout le chemin de la DLL qui implémente l'objet COM `mft` à partir du pointeur de fonction
/// `QueryInterface` de sa vtable (`GetModuleHandleExW` + `GetModuleFileNameW`).
pub(crate) unsafe fn com_object_module_path(mft: &IMFTransform) -> Option<PathBuf> {
    let raw = mft.as_raw();
    if raw.is_null() {
        return None;
    }
    // SAFETY : un objet COM valide commence par un pointeur vers sa vtable, dont la première
    // entrée est `IUnknown::QueryInterface` dans la DLL qui implémente l'objet.
    let vtable = unsafe { *(raw as *const *const *const c_void) };
    if vtable.is_null() {
        return None;
    }
    let qi_fn = unsafe { *vtable };
    if qi_fn.is_null() {
        return None;
    }
    let mut hmod = HMODULE::default();
    let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    unsafe { GetModuleHandleExW(flags, PCWSTR(qi_fn.cast::<u16>()), &mut hmod) }.ok()?;
    let mut buf = vec![0u16; 1024];
    let len = unsafe { GetModuleFileNameW(Some(hmod), &mut buf) } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..len])))
}

unsafe fn read_string_attr(act: &IMFActivate, key: &GUID) -> Option<String> {
    let mut ptr = PWSTR::null();
    let mut len = 0u32;
    if unsafe { act.GetAllocatedString(key, &mut ptr, &mut len) }.is_ok() && !ptr.is_null() {
        let s = unsafe { ptr.to_string().unwrap_or_default() };
        unsafe { CoTaskMemFree(Some(ptr.0.cast())) };
        Some(s)
    } else {
        None
    }
}

unsafe fn read_friendly_name(act: &IMFActivate) -> String {
    unsafe { read_string_attr(act, &MFT_FRIENDLY_NAME_Attribute) }.unwrap_or_default()
}

/// Vrai si la zone réellement affichée d'une image de taille `frame` tient dans la taille déclarée.
fn shown_fits(frame: (u32, u32), aperture: Option<Region>, declared: (u32, u32)) -> Result<bool, Fail> {
    let shown = crate::source::display_region(frame, aperture)?;
    Ok(fits_declared_size((shown.width, shown.height), declared))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #215. GIVEN une ouverture d'affichage qui sort de l'image WHEN le flux est comparé au conteneur THEN elle est
    /// ignorée, comme à la copie, et l'image entière compte ; un recadrage valide passe.
    #[test]
    fn given_an_aperture_outside_the_frame_when_compared_to_the_container_then_the_whole_frame_counts() {
        let fits = |x, width| {
            let aperture = Region { x, y: 0, width, height: 180 };
            shown_fits((640, 360), Some(aperture), (320, 180)).expect("zone affichée")
        };
        assert!(fits(0, 320));
        assert!(fits(320, 320));
        assert!(!fits(400, 320), "l'ouverture dépasse le bord droit");
        assert!(!fits(u32::MAX, 320));
        assert!(!shown_fits((640, 360), None, (320, 180)).expect("image entière"));
    }

    #[test]
    fn verify_prechecked_store_dir_rejects_writable_relative_or_unknown_family() {
        let family = ALLOWED_HEVC_APPX_FAMILIES[0];
        let temp_dir = std::env::temp_dir().join(format!("ZZ-TEST-hevc-store-writable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).expect("temp dir");

        assert!(verify_prechecked_store_dir(family, &temp_dir).is_none(), "dossier inscriptible refusé");
        assert!(verify_prechecked_store_dir(family, Path::new("relative\\dir")).is_none(), "chemin relatif refusé");
        assert!(
            verify_prechecked_store_dir("Fake.Family_1234567890abc", &temp_dir).is_none(),
            "famille hors liste blanche refusée"
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn verify_prechecked_store_dir_rejects_protected_dir_outside_windows_apps() {
        // C:\Windows\System32 est absolu et protégé par DACL (TrustedInstaller), mais hors WindowsApps.
        let family = ALLOWED_HEVC_APPX_FAMILIES[0];
        let system32 = Path::new(r"C:\Windows\System32");
        assert!(is_package_dir_protected_dacl(system32));
        assert!(
            verify_prechecked_store_dir(family, system32).is_none(),
            "un dossier protégé par DACL hors WindowsApps doit être refusé"
        );
    }

    #[test]
    fn verify_prechecked_store_dir_rejects_spoofed_env_outside_real_windows_apps() {
        const CHILD_SENTINEL: &str = "ZZ_TEST_UTS_SPOOF_ENV_CHILD";
        // Isole le `set_var` de `ProgramFiles` / `SystemDrive` dans un sous-processus dédié pour ne
        // jamais perturber les autres tests qui tournent en parallèle dans le même binaire.
        if std::env::var_os(CHILD_SENTINEL).is_none() {
            let exe = std::env::current_exe().expect("current_exe");
            let output = std::process::Command::new(exe)
                .env(CHILD_SENTINEL, "1")
                .args([
                    "--exact",
                    "mft::tests::verify_prechecked_store_dir_rejects_spoofed_env_outside_real_windows_apps",
                    "--nocapture",
                ])
                .output()
                .expect("spawn isolated env test");
            assert!(
                output.status.success(),
                "le sous-processus isolé spoof_env a échoué : status={:?}, stderr={}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        struct EnvGuard {
            key: &'static str,
            prev: Option<std::ffi::OsString>,
        }
        impl EnvGuard {
            fn set(key: &'static str, val: &Path) -> Self {
                let prev = std::env::var_os(key);
                // SAFETY: sous-processus dédié à ce seul test, restauré dans Drop.
                unsafe { std::env::set_var(key, val) };
                Self { key, prev }
            }
        }
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                // SAFETY: restauration de la variable d'environnement du processus de test.
                unsafe {
                    match &self.prev {
                        Some(v) => std::env::set_var(self.key, v),
                        None => std::env::remove_var(self.key),
                    }
                }
            }
        }

        let family = ALLOWED_HEVC_APPX_FAMILIES[0];
        let fake_pf = std::env::temp_dir().join(format!("ZZ-TEST-spoof-pf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&fake_pf);
        let fake_pkg_dir = fake_pf.join("WindowsApps").join("Microsoft.HEVCVideoExtension_2.5.25.0_x64__8wekyb3d8bbwe");
        std::fs::create_dir_all(&fake_pkg_dir).expect("fake_pkg_dir");
        let valid_manifest = format!(
            r#"<Package><Identity Name="Microsoft.HEVCVideoExtension" Publisher="{ALLOWED_MICROSOFT_PUBLISHER}" Version="2.5.25.0" ProcessorArchitecture="x64" /></Package>"#
        );
        std::fs::write(fake_pkg_dir.join("AppxManifest.xml"), valid_manifest).expect("manifest");

        let _pf_guard = EnvGuard::set("ProgramFiles", &fake_pf);
        let _sd_guard = EnvGuard::set("SystemDrive", &fake_pf);

        assert!(
            verify_prechecked_store_dir_inner(family, &fake_pkg_dir, false).is_none(),
            "un dossier hors vraie racine système avec nom et manifeste concordants doit être refusé même si ProgramFiles et SystemDrive pointent dessus"
        );
        assert!(
            verify_prechecked_store_dir(family, &fake_pkg_dir).is_none(),
            "verify_prechecked_store_dir doit refuser le dossier usurpé"
        );

        // Témoin positif si l'extension HEVC est installée : le vrai dossier reste accepté malgré
        // l'usurpation de ProgramFiles et SystemDrive (ancrage GetPackagePathByFullName + KnownFolder).
        if let Some(real_pkg) = ALLOWED_HEVC_APPX_FAMILIES.iter().find_map(|fam| query_verified_appx_package(fam)) {
            assert!(
                verify_prechecked_store_dir(&real_pkg.package_family_name, &real_pkg.install_dir).is_some(),
                "le vrai paquet HEVC installé doit rester accepté malgré ProgramFiles/SystemDrive usurpés"
            );
        }

        let _ = std::fs::remove_dir_all(&fake_pf);
    }

    #[test]
    fn verify_prechecked_store_dir_rejects_unauthorized_family_or_folder_name() {
        let family = ALLOWED_HEVC_APPX_FAMILIES[0];
        // Dossier réel de l'extension HEVC s'il existe, sinon test sur un dossier protégé :
        // une famille hors liste blanche ou un mauvais identifiant d'éditeur doit toujours être refusé.
        let root = std::env::temp_dir().join(format!("ZZ-TEST-winapps-fam-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bad_pkg_dir = root.join("ThirdParty.HEVCVideoExtension_2.5.25.0_x64__0000000000000");
        let bad_pub_dir = root.join("Microsoft.HEVCVideoExtension_2.5.25.0_x64__0000000000000");
        std::fs::create_dir_all(&bad_pkg_dir).expect("bad_pkg_dir");
        std::fs::create_dir_all(&bad_pub_dir).expect("bad_pub_dir");
        let valid_manifest = format!(
            r#"<Package><Identity Name="Microsoft.HEVCVideoExtension" Publisher="{ALLOWED_MICROSOFT_PUBLISHER}" Version="2.5.25.0" ProcessorArchitecture="x64" /></Package>"#
        );
        std::fs::write(bad_pkg_dir.join("AppxManifest.xml"), &valid_manifest).expect("manifest 1");
        std::fs::write(bad_pub_dir.join("AppxManifest.xml"), &valid_manifest).expect("manifest 2");

        let root_comps = normalize_windows_components(&root).expect("root_comps");
        assert!(
            verify_prechecked_store_dir_with_root(family, &bad_pkg_dir, &root_comps, false).is_none(),
            "un nom de dossier hors famille autorisée doit être refusé"
        );
        assert!(
            verify_prechecked_store_dir_with_root(family, &bad_pub_dir, &root_comps, false).is_none(),
            "un dossier avec mauvais identifiant d'éditeur Microsoft doit être refusé"
        );
        assert!(
            verify_prechecked_store_dir_with_root(
                "ThirdParty.HEVCVideoExtension_0000000000000",
                &bad_pkg_dir,
                &root_comps,
                false,
            )
            .is_none(),
            "une famille hors ALLOWED_HEVC_APPX_FAMILIES doit être refusée"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn verify_prechecked_store_dir_rejects_mismatched_manifest_identity() {
        let family = ALLOWED_HEVC_APPX_FAMILIES[0];
        let root = std::env::temp_dir().join(format!("ZZ-TEST-winapps-id-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let pkg_dir = root.join("Microsoft.HEVCVideoExtension_2.5.25.0_x64__8wekyb3d8bbwe");
        std::fs::create_dir_all(&pkg_dir).expect("pkg_dir");
        let root_comps = normalize_windows_components(&root).expect("root_comps");

        // 1) Manifeste sans balise Identity.
        std::fs::write(pkg_dir.join("AppxManifest.xml"), "<Package></Package>").expect("no identity");
        assert!(
            verify_prechecked_store_dir_with_root(family, &pkg_dir, &root_comps, false).is_none(),
            "un manifeste sans Identity doit être refusé"
        );

        // 2) Identity avec Name différent du nom du dossier / de la famille.
        let wrong_name = format!(
            r#"<Package><Identity Name="Microsoft.OtherExtension" Publisher="{ALLOWED_MICROSOFT_PUBLISHER}" Version="2.5.25.0" /></Package>"#
        );
        std::fs::write(pkg_dir.join("AppxManifest.xml"), wrong_name).expect("wrong name");
        assert!(
            verify_prechecked_store_dir_with_root(family, &pkg_dir, &root_comps, false).is_none(),
            "un manifeste dont Identity.Name ne correspond pas doit être refusé"
        );

        // 3) Identity avec Publisher différent de Microsoft.
        let wrong_pub = r#"<Package><Identity Name="Microsoft.HEVCVideoExtension" Publisher="CN=Evil Corp" Version="2.5.25.0" /></Package>"#;
        std::fs::write(pkg_dir.join("AppxManifest.xml"), wrong_pub).expect("wrong pub");
        assert!(
            verify_prechecked_store_dir_with_root(family, &pkg_dir, &root_comps, false).is_none(),
            "un manifeste dont Identity.Publisher ne correspond pas doit être refusé"
        );

        // 4) Témoin positif : même dossier, Identity.Name et Identity.Publisher concordants.
        let ok_manifest = format!(
            r#"<Package><Identity Name="Microsoft.HEVCVideoExtension" Publisher="{ALLOWED_MICROSOFT_PUBLISHER}" Version="2.5.25.0" /></Package>"#
        );
        std::fs::write(pkg_dir.join("AppxManifest.xml"), ok_manifest).expect("ok manifest");
        assert!(
            verify_prechecked_store_dir_with_root(family, &pkg_dir, &root_comps, false).is_some(),
            "un paquet concordant sous la racine attendue doit être accepté"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn raw_gpu_frame_keeps_mf_sample_alive_until_drop() {
        use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0};
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_FLAG, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
            D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        use windows::Win32::Media::MediaFoundation::MFCreateDXGISurfaceBuffer;
        use windows::core::IUnknown;

        let _rt = crate::Runtime::start().expect("MF runtime");
        // SAFETY : création d'un périphérique D3D11 WARP + texture NV12 16x16 + IMFSample de test.
        unsafe {
            let mut dev: Option<ID3D11Device> = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0),
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                None,
            )
            .expect("D3D11 WARP device");
            let dev = dev.expect("device");
            let desc = D3D11_TEXTURE2D_DESC {
                Width: 16,
                Height: 16,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut tex: Option<ID3D11Texture2D> = None;
            dev.CreateTexture2D(&desc, None, Some(&mut tex)).expect("NV12 texture");
            let tex = tex.expect("tex");

            let tex_unk: IUnknown = tex.cast().expect("IUnknown");
            let buf = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &tex_unk, 0, false)
                .expect("MFCreateDXGISurfaceBuffer");
            let sample = MFCreateSample().expect("MFCreateSample");
            sample.AddBuffer(&buf).expect("AddBuffer");
            sample.SetSampleTime(123_450).expect("SetSampleTime");

            let sample_probe: IUnknown = sample.cast().expect("sample IUnknown");
            let refcount = |u: &IUnknown| -> u32 {
                // AddRef + Release sur un pointeur COM valide renvoie le compteur courant.
                let vtbl = u.vtable();
                let raw = u.as_raw();
                let _ = (vtbl.AddRef)(raw);
                (vtbl.Release)(raw)
            };

            let lib = load_dll_direct(
                Path::new(r"C:\Windows\System32\kernel32.dll"),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
                "test LoadLibraryExW kernel32",
            )
            .expect("LoadLibraryExW kernel32");
            assert_eq!(Arc::strong_count(&lib), 1);

            let before = refcount(&sample_probe);
            let frame = verify_gpu_sample_dims(sample, 16, 16, PixelFormat::Nv12, Some(Arc::clone(&lib)))
                .expect("verify_gpu_sample_dims");
            assert_eq!(frame.pts_us, 12_345);
            assert_eq!(Arc::strong_count(&lib), 2, "RawGpuFrame doit partager l'Arc<LoadedMftLibrary>");
            let during = refcount(&sample_probe);
            assert!(
                during >= before,
                "RawGpuFrame doit conserver la référence IMFSample (avant={before}, pendant={during})"
            );
            drop(frame);
            assert_eq!(
                Arc::strong_count(&lib),
                1,
                "le Drop de RawGpuFrame doit liberer sa reference Arc<LoadedMftLibrary>"
            );
            let after = refcount(&sample_probe);
            assert_eq!(
                after,
                during - 1,
                "le Drop de RawGpuFrame doit libérer exactement sa référence IMFSample (pendant={during}, après={after})"
            );
            drop(lib);
        }
    }

    #[test]
    fn query_verified_appx_package_survives_concurrent_runtime_drop() {
        // Non-régression : un thread qui ouvre/ferme `Runtime` (CoInitializeEx/CoUninitialize MTA)
        // pendant que `query_verified_appx_package` est déjà entré dans `ComMtaGuard` + `PackageManager`
        // ne doit pas détruire le MTA sous les pieds de l'énumération WinRT.
        let entered_barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let done_barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let eb1 = std::sync::Arc::clone(&entered_barrier);
        let db1 = std::sync::Arc::clone(&done_barrier);
        let t1 = std::thread::spawn(move || {
            for _ in 0..8 {
                let rt = crate::Runtime::start().expect("MF runtime");
                // Attend que `t2` soit effectivement entré dans `query_verified_appx_package` avant `drop(rt)`.
                eb1.wait();
                drop(rt);
                db1.wait();
            }
        });
        let eb2 = std::sync::Arc::clone(&entered_barrier);
        let db2 = std::sync::Arc::clone(&done_barrier);
        let t2 = std::thread::spawn(move || {
            let fam = ALLOWED_HEVC_APPX_FAMILIES[0];
            for _ in 0..8 {
                let eb = std::sync::Arc::clone(&eb2);
                let _ = utsushi_process::query_verified_appx_package_with_entry_hook(fam, move || {
                    eb.wait();
                });
                db2.wait();
            }
        });
        t1.join().expect("thread Runtime");
        t2.join().expect("thread PackageManager");
    }
}
