//! Decodeur MPEG-4 Part 2 (Xvid / DivX) via `Mpeg4s Decoder MFT` (`System32\mp4sdecd.dll`), lot F.6b.3.
//!
//! Execute exclusivement dans le processus de decodage confine AppContainer `utsushi.decode` (`Policies::STRICT`).
//! Charge directement `System32\mp4sdecd.dll` par chemin absolu canonique (`GetSystemDirectoryW` +
//! `LoadLibraryExW(LOAD_LIBRARY_SEARCH_SYSTEM32)` + `DllGetClassObject` sur `CLSID_MPEG4S_DECODER_MFT`),
//! sans enumeration MFT, sans registre COM et sans filtre DirectShow (menace 6, CF6b-6).
//!
//! Cette MFT est logicielle CPU (`MF_SA_D3D11_AWARE = 0`, sortie `NV12`) : la copie CPU `NV12` vers la texture
//! partagee D3D11 est une derogation ciblee a D2 (accord utilisateur 2026-12-21), limitee a ce seul decodeur.

use std::ffi::{OsString, c_void};
use std::mem::ManuallyDrop;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr;
use std::sync::Arc;

use utsushi_ipc::ErrorCode;
use utsushi_ipc::limits::MAX_DIMENSION;
use utsushi_ipc::mpeg4::{VolError, VolInfo, VolReject, adapt_bvop_resync_markers, validate_packet_vols};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer2, IMFMediaBuffer, IMFMediaType, IMFSample, IMFShutdown, IMFTransform, MF_E_NO_MORE_TYPES,
    MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_DEFAULT_STRIDE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF2DBuffer_LockFlags_Read,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFT_MESSAGE_COMMAND_DRAIN,
    MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_END_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
};
use windows::Win32::System::Com::IClassFactory;
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
    GetModuleHandleExW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::core::{GUID, HRESULT, Interface, PCSTR, PCWSTR};

use crate::error::Fail;
use crate::gpu::validate_nv12_upload_layout;

/// Nom amical exact de la MFT systeme Microsoft autorisee pour MPEG-4 Part 2 (menace 6).
pub const ALLOWED_MPEG4S_MFT_NAME: &str = "Mpeg4s Decoder MFT";

/// CLSID exact de la MFT systeme Microsoft autorisee pour MPEG-4 Part 2 (`CLSID_CMpeg4sDecMFT`, menace 6).
pub const ALLOWED_MPEG4S_MFT_CLSID: GUID = GUID::from_u128(0x5686a0d9_fe39_409f_9dff_3fdbc849f9f5);

/// Nom de fichier exact de la DLL systeme Microsoft portant `CLSID_CMpeg4sDecMFT` dans `System32`.
pub const ALLOWED_MPEG4S_MFT_DLL: &str = "mp4sdecd.dll";

/// Sous-type video `MFVideoFormat_MP4V` (`FCC('MP4V')`) accepte par `Mpeg4s Decoder MFT` pour Xvid/DivX.
pub const MF_VIDEO_FORMAT_MP4V: GUID = GUID::from_u128(0x5634504d_0000_0010_8000_00aa00389b71);

/// Plafond absolu d'un tampon de sortie MFT (64 Mio), applique avant toute allocation.
pub const MAX_MPEG4S_OUTPUT_BUFFER_BYTES: u32 = 64 * 1024 * 1024;

/// Plafond de renegociations `MF_E_TRANSFORM_STREAM_CHANGE` sur un seul appel `pull_one_output`.
const MAX_STREAM_CHANGES: usize = 4;

/// Plafond de retours `ProcessOutput == Ok(())` sans sample sur un seul appel `pull_one_output`.
const MAX_EMPTY_OUTPUTS: usize = 4;

/// Plafond d'enumeration des types de sortie disponibles (`GetOutputAvailableType`).
pub const MAX_MPEG4S_OUTPUT_TYPES: u32 = 64;

/// Verifie qu'un candidat MFT MPEG-4 Part 2 correspond exactement a la liste blanche (CLSID + nom amical).
pub fn is_allowed_mpeg4s_mft(clsid: Option<GUID>, friendly_name: Option<&str>) -> bool {
    clsid == Some(ALLOWED_MPEG4S_MFT_CLSID) && friendly_name == Some(ALLOWED_MPEG4S_MFT_NAME)
}

/// Valide les dimensions video avant toute allocation ou ouverture de DLL/MFT (CF6b-3).
pub fn validate_mpeg4s_dimensions(width: u32, height: u32) -> Result<(), Fail> {
    if width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(Fail::new(ErrorCode::LimitExceeded, "mpeg4s dimensions > MAX_DIMENSION"));
    }
    if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(Fail::new(ErrorCode::CorruptMedia, "mpeg4s invalid dimensions"));
    }
    Ok(())
}

/// Calcule et plafonne la taille d'allocation du tampon de sortie NV12 avant toute allocation.
pub fn validate_output_buffer_size(width: u32, height: u32, stride: u32, cb_size: u32) -> Result<u32, Fail> {
    let min_nv12 = validate_nv12_upload_layout(width, height, stride, usize::MAX)?;
    let min_nv12_u32 = u32::try_from(min_nv12).map_err(|_| Fail::new(ErrorCode::LimitExceeded, "nv12 > u32"))?;
    // Plafond proportionnel (4x la taille NV12 nominale) et borne absolue (64 Mio).
    let cap = min_nv12_u32.saturating_mul(4).min(MAX_MPEG4S_OUTPUT_BUFFER_BYTES);
    if min_nv12_u32 > MAX_MPEG4S_OUTPUT_BUFFER_BYTES || cb_size > cap {
        return Err(Fail::new(ErrorCode::LimitExceeded, "mpeg4s cbSize exceeds cap"));
    }
    Ok(cb_size.max(min_nv12_u32))
}

/// Valide les parametres d'un `IMFMediaType` de sortie NV12 lors de la configuration initiale ou d'une renegociation.
/// Retourne le pas de ligne verifie (`Option<u32>`) si `MF_MT_DEFAULT_STRIDE` est annonce.
pub fn validate_negotiated_nv12_params(
    subtype: GUID,
    expected_w: u32,
    expected_h: u32,
    actual_w: u32,
    actual_h: u32,
    default_stride: Option<i32>,
) -> Result<Option<u32>, Fail> {
    if subtype != MFVideoFormat_NV12 {
        return Err(Fail::new(ErrorCode::UnsupportedProfile, "mpeg4s output subtype != NV12"));
    }
    if actual_w != expected_w || actual_h != expected_h {
        return Err(Fail::new(ErrorCode::UnsupportedProfile, "mpeg4s output dimensions mismatch"));
    }
    match default_stride {
        None => Ok(None),
        Some(s) if s <= 0 => Err(Fail::new(ErrorCode::DecoderFailed, "mpeg4s non-positive stride")),
        Some(s) => {
            let stride = s as u32;
            if stride < expected_w {
                return Err(Fail::new(ErrorCode::DecoderFailed, "mpeg4s stride < width"));
            }
            let _ = validate_nv12_upload_layout(expected_w, expected_h, stride, usize::MAX)?;
            Ok(Some(stride))
        }
    }
}

/// Valide les pointeurs et la longueur renvoyes par `IMF2DBuffer2::Lock2DSize` en arithmetique verifiee.
/// Retourne `(offset_depuis_debut, octets_requis)` avant toute lecture memoire.
pub fn validate_lock2d_bounds(
    width: u32,
    height: u32,
    buf_start: usize,
    buf_len: usize,
    scanline0: usize,
    pitch: i32,
) -> Result<usize, Fail> {
    if buf_start == 0 || scanline0 == 0 || pitch <= 0 {
        return Err(Fail::new(ErrorCode::DecoderFailed, "mpeg4s invalid lock2d ptr or pitch"));
    }
    let offset = scanline0
        .checked_sub(buf_start)
        .ok_or_else(|| Fail::new(ErrorCode::DecoderFailed, "mpeg4s scanline0 before buffer start"))?;
    let accessible = buf_len
        .checked_sub(offset)
        .ok_or_else(|| Fail::new(ErrorCode::DecoderFailed, "mpeg4s scanline0 past buffer end"))?;
    validate_nv12_upload_layout(width, height, pitch as u32, accessible)
}

/// Detecte un code de depart VOL (`00 00 01 20..=2F`) ou Visual Object (`00 00 01 B5`) coupe
/// a cheval sur deux paquets consecutifs (`prev_tail` = jusqu'aux 3 derniers octets du paquet
/// precedent, `next_packet` = paquet courant).
pub fn has_split_mpeg4_header(prev_tail: &[u8], next_packet: &[u8]) -> bool {
    let p_len = prev_tail.len().min(3);
    let n_len = next_packet.len().min(3);
    let total = p_len + n_len;
    if p_len == 0 || n_len == 0 || total < 4 {
        return false;
    }
    let mut buf = [0u8; 6];
    buf[..p_len].copy_from_slice(&prev_tail[prev_tail.len() - p_len..]);
    buf[p_len..total].copy_from_slice(&next_packet[..n_len]);
    for i in 0..=(total - 4) {
        if i < p_len
            && i + 4 > p_len
            && buf[i] == 0x00
            && buf[i + 1] == 0x00
            && buf[i + 2] == 0x01
            && ((0x20..=0x2F).contains(&buf[i + 3]) || buf[i + 3] == 0xB5)
        {
            return true;
        }
    }
    false
}

fn map_vol_reject(reject: VolReject) -> Fail {
    match reject {
        VolReject::DimensionsTooLarge => Fail::new(ErrorCode::LimitExceeded, "mpeg4 vol dimensions > MAX_DIMENSION"),
        VolReject::InvalidDimensions => Fail::new(ErrorCode::CorruptMedia, "mpeg4 vol invalid dimensions"),
        VolReject::UnsupportedBitDepth => Fail::new(ErrorCode::UnsupportedBitDepth, "mpeg4 vol bit depth != 8"),
        VolReject::UnsupportedChroma => Fail::new(ErrorCode::UnsupportedChroma, "mpeg4 vol chroma != 4:2:0"),
        VolReject::UnsupportedShape => Fail::new(ErrorCode::UnsupportedProfile, "mpeg4 vol non-rectangular"),
        VolReject::UnsupportedInterlaced => Fail::new(ErrorCode::UnsupportedProfile, "mpeg4 vol interlaced"),
        VolReject::UnsupportedQpel => Fail::new(ErrorCode::UnsupportedProfile, "mpeg4 vol qpel"),
        VolReject::UnsupportedGmc => Fail::new(ErrorCode::UnsupportedProfile, "mpeg4 vol gmc"),
    }
}

fn map_vol_error(err: VolError) -> Fail {
    match err {
        VolError::NotFound => Fail::new(ErrorCode::CorruptMedia, "mpeg4 vol missing"),
        VolError::Truncated => Fail::new(ErrorCode::CorruptMedia, "mpeg4 vol truncated"),
        VolError::Malformed => Fail::new(ErrorCode::CorruptMedia, "mpeg4 vol malformed"),
        VolError::Changed => Fail::new(ErrorCode::UnsupportedProfile, "mpeg4 vol changed"),
        VolError::Rejected(r) => map_vol_reject(r),
    }
}

fn strict_lexical_windows_components(path: &Path) -> Option<Vec<String>> {
    let s = path.to_string_lossy();
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    if stripped.split(['\\', '/']).any(|seg| seg == "." || seg == "..") {
        return None;
    }
    let cleaned = Path::new(stripped);
    if !cleaned.is_absolute() {
        return None;
    }
    let mut out = Vec::new();
    let mut has_disk_prefix = false;
    let mut has_root = false;
    for c in cleaned.components() {
        match c {
            Component::Prefix(p) => match p.kind() {
                Prefix::Disk(_) | Prefix::VerbatimDisk(_) => {
                    has_disk_prefix = true;
                    out.push(p.as_os_str().to_string_lossy().to_ascii_lowercase());
                }
                _ => return None,
            },
            Component::RootDir => has_root = true,
            Component::CurDir | Component::ParentDir => return None,
            Component::Normal(part) => out.push(part.to_string_lossy().to_ascii_lowercase()),
        }
    }
    if !has_disk_prefix || !has_root || out.len() < 2 {
        return None;
    }
    Some(out)
}

/// Normalise un chemin Windows apres canonicalisation systeme (insensible a la casse, sans `\\?\`).
/// En confinement AppContainer sur Windows Server, `canonicalize` sur `System32` peut renvoyer
/// `PermissionDenied` alors que `LoadLibraryExW(LOAD_LIBRARY_SEARCH_SYSTEM32)` est autorise :
/// dans ce seul cas, repli lexical strict. Toute autre erreur reste fail-closed.
fn normalize_windows_components(path: &Path) -> Option<Vec<String>> {
    match std::fs::canonicalize(path) {
        Ok(resolved) => strict_lexical_windows_components(&resolved),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => strict_lexical_windows_components(path),
        Err(_) => None,
    }
}

fn system32_dir() -> Option<PathBuf> {
    let mut buf = vec![0u16; 260];
    loop {
        // SAFETY : appel Win32 lecture seule dans un tampon UTF-16 alloue par l'appelant.
        let len = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
        if len == 0 {
            return None;
        }
        if len < buf.len() {
            return Some(PathBuf::from(OsString::from_wide(&buf[..len])));
        }
        buf.resize(len + 1, 0);
    }
}

/// `true` si `module_path` designe exactement `System32\mp4sdecd.dll` (comparaison canonique par
/// composants, jamais par suffixe, fail-closed sur toute erreur).
pub fn is_allowed_system_mpeg4s_dll(module_path: &Path) -> bool {
    if !module_path.is_absolute() {
        return false;
    }
    let Some(sys32) = system32_dir() else {
        return false;
    };
    let Some(mut expected) = normalize_windows_components(&sys32) else {
        return false;
    };
    expected.push(ALLOWED_MPEG4S_MFT_DLL.to_ascii_lowercase());
    let Some(mod_norm) = normalize_windows_components(module_path) else {
        return false;
    };
    mod_norm == expected
}

/// Module DLL charge directement via `LoadLibraryExW(LOAD_LIBRARY_SEARCH_SYSTEM32)`.
/// Prive et lie a `IMFTransform` dans [`Mpeg4sMft`] afin qu'aucun appelant ne puisse
/// separer la DLL de l'objet COM : `FreeLibrary` n'est appele qu'apres le dernier `Release` COM.
#[derive(Debug)]
struct LoadedMpeg4sLibrary(HMODULE);

// SAFETY : `HMODULE` est une poignee de module valide a l'echelle du processus.
unsafe impl Send for LoadedMpeg4sLibrary {}
// SAFETY : aucune mutation interieure.
unsafe impl Sync for LoadedMpeg4sLibrary {}

impl Drop for LoadedMpeg4sLibrary {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY : poignee issue de `LoadLibraryExW`, liberee apres destruction de `transform`.
            unsafe {
                let _ = FreeLibrary(self.0);
            }
        }
    }
}

fn module_path_for_address(addr: *const c_void) -> Option<PathBuf> {
    let mut hmod = HMODULE::default();
    // SAFETY : lecture de la poignee du module contenant `addr` sans incrementer son compteur de references.
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(addr.cast()),
            &mut hmod,
        )
        .ok()?;
    }
    let mut buf = vec![0u16; 512];
    loop {
        // SAFETY : lecture du chemin complet du module dans le tampon UTF-16 alloue par l'appelant.
        let len = unsafe { GetModuleFileNameW(Some(hmod), &mut buf) } as usize;
        if len == 0 {
            return None;
        }
        if len < buf.len() {
            return Some(PathBuf::from(OsString::from_wide(&buf[..len])));
        }
        buf.resize(buf.len() * 2, 0);
    }
}

/// Charge une DLL depuis `System32` et instancie `CLSID_MPEG4S_DECODER_MFT` via `DllGetClassObject`.
/// Prive : la DLL et `IMFTransform` restent toujours lies dans [`Mpeg4sMft`].
fn load_mpeg4s_mft_from_system32_named(dll_name: &str) -> Result<(Arc<LoadedMpeg4sLibrary>, IMFTransform), Fail> {
    let sys32 = system32_dir().ok_or_else(|| Fail::new(ErrorCode::DecoderFailed, "system32 dir"))?;
    let candidate = sys32.join(dll_name);
    let resolved = match std::fs::canonicalize(&candidate) {
        Ok(canonical) => {
            if !canonical.is_file() {
                return Err(Fail::new(ErrorCode::DecoderFailed, "mpeg4s dll missing"));
            }
            canonical
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => candidate,
        Err(_) => return Err(Fail::new(ErrorCode::DecoderFailed, "mpeg4s dll missing")),
    };
    if !is_allowed_system_mpeg4s_dll(&resolved) {
        return Err(Fail::new(ErrorCode::DecoderFailed, "mpeg4s dll not allowed"));
    }

    let wide: Vec<u16> = resolved.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY : chemin absolu verifie dans `System32`, flag `LOAD_LIBRARY_SEARCH_SYSTEM32`.
    let hmod = unsafe { LoadLibraryExW(PCWSTR(wide.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.map_err(|e| {
        Fail { code: ErrorCode::DecoderFailed, at: "LoadLibraryExW mp4sdecd", hresult: Some(e.code().0) }
    })?;
    let module = Arc::new(LoadedMpeg4sLibrary(hmod));

    // SAFETY : lecture du point d'entree COM standard `DllGetClassObject`.
    let proc = unsafe { GetProcAddress(module.0, PCSTR(c"DllGetClassObject".as_ptr().cast())) }
        .ok_or_else(|| Fail::new(ErrorCode::DecoderFailed, "DllGetClassObject missing"))?;
    let actual_path = module_path_for_address(proc as *const c_void);
    if !actual_path.as_deref().is_some_and(is_allowed_system_mpeg4s_dll) {
        return Err(Fail::new(ErrorCode::DecoderFailed, "mpeg4s loaded module mismatch"));
    }

    type DllGetClassObjectFn = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;
    // SAFETY : signature Win32 documentee de `DllGetClassObject`.
    let get_class_obj: DllGetClassObjectFn = unsafe { std::mem::transmute(proc) };
    let mut factory_ptr: *mut c_void = ptr::null_mut();
    // SAFETY : appel de `DllGetClassObject` sur le CLSID exact `ALLOWED_MPEG4S_MFT_CLSID`.
    let hr = unsafe { get_class_obj(&ALLOWED_MPEG4S_MFT_CLSID, &IClassFactory::IID, &mut factory_ptr) };
    if hr.is_err() || factory_ptr.is_null() {
        return Err(Fail { code: ErrorCode::DecoderFailed, at: "DllGetClassObject mp4sdecd", hresult: Some(hr.0) });
    }
    // SAFETY : `factory_ptr` est un pointeur `IClassFactory` valide retourne avec +1 refcount.
    let factory: IClassFactory = unsafe { IClassFactory::from_raw(factory_ptr) };
    // SAFETY : instanciation directe de `IMFTransform` sans registre COM.
    let transform: IMFTransform = unsafe { factory.CreateInstance(None) }.map_err(|e| Fail {
        code: ErrorCode::DecoderFailed,
        at: "CreateInstance IMFTransform mp4sdecd",
        hresult: Some(e.code().0),
    })?;

    Ok((module, transform))
}

fn pack_u64(hi: u32, lo: u32) -> u64 {
    (u64::from(hi) << 32) | u64::from(lo)
}

fn unpack_u64(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, v as u32)
}

/// Image CPU NV12 validee, prete a etre transferee vers une texture D3D11 partagee.
pub struct CpuNv12Frame {
    pub data: Vec<u8>,
    pub row_pitch: u32,
    pub width: u32,
    pub height: u32,
    pub pts_us: i64,
}

/// Instance active de `Mpeg4s Decoder MFT` (`System32\mp4sdecd.dll`).
///
/// Ordre de `Drop` garanti par Rust :
/// 1. `transform` (`IMFTransform` : arret + `Release` COM) ;
/// 2. `_module` (`Arc<LoadedMpeg4sLibrary>` : `FreeLibrary` uniquement apres le dernier `Release` COM).
pub struct Mpeg4sMft {
    transform: Option<IMFTransform>,
    width: u32,
    height: u32,
    provides_samples: bool,
    min_output_bytes: u32,
    negotiated_stride: Option<u32>,
    reference_vol: Option<VolInfo>,
    prev_tail: [u8; 3],
    prev_tail_len: usize,
    #[cfg(any(test, feature = "test-hooks"))]
    process_input_calls: u64,
    _module: Arc<LoadedMpeg4sLibrary>,
}

#[cfg(feature = "test-hooks")]
std::thread_local! {
    static TEST_DLL_OVERRIDE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Remplace temporairement le nom de DLL charge par [`Mpeg4sMft::open`] sur le thread courant
/// (`CF6b-4` : simulation Windows N sans `mp4sdecd.dll` dans `packet_bridge`, interdit en release).
#[cfg(feature = "test-hooks")]
pub struct Mpeg4sDllOverrideGuard {
    previous: Option<String>,
}

#[cfg(feature = "test-hooks")]
impl Mpeg4sDllOverrideGuard {
    pub fn set(dll_name: &str) -> Self {
        let previous = TEST_DLL_OVERRIDE.with(|slot| slot.borrow_mut().replace(dll_name.to_owned()));
        Self { previous }
    }
}

#[cfg(feature = "test-hooks")]
impl Drop for Mpeg4sDllOverrideGuard {
    fn drop(&mut self) {
        TEST_DLL_OVERRIDE.with(|slot| {
            *slot.borrow_mut() = self.previous.take();
        });
    }
}

impl Mpeg4sMft {
    /// Valide les dimensions (`CF6b-3`), charge `System32\mp4sdecd.dll` (`CF6b-4`, `CF6b-6`),
    /// configure l'entree `MP4V` et la sortie `NV12`.
    pub fn open(width: u32, height: u32) -> Result<Self, Fail> {
        #[cfg(feature = "test-hooks")]
        if let Some(override_name) = TEST_DLL_OVERRIDE.with(|slot| slot.borrow().clone()) {
            return Self::open_with_dll_name(width, height, &override_name);
        }
        Self::open_with_dll_name(width, height, ALLOWED_MPEG4S_MFT_DLL)
    }

    /// Variante pour tests (`CF6b-4` : DLL absente -> `ErrorCode::DecoderFailed`), conservant
    /// l'encapsulation de la DLL et de l'objet COM dans [`Mpeg4sMft`].
    pub fn open_with_dll_name(width: u32, height: u32, dll_name: &str) -> Result<Self, Fail> {
        validate_mpeg4s_dimensions(width, height)?;
        let (module, transform) = load_mpeg4s_mft_from_system32_named(dll_name)?;

        // SAFETY : appels Media Foundation sur `transform` valide.
        unsafe {
            let in_type: IMFMediaType = MFCreateMediaType().map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "MFCreateMediaType mp4s",
                hresult: Some(e.code().0),
            })?;
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "SetGUID major mp4s",
                hresult: Some(e.code().0),
            })?;
            in_type.SetGUID(&MF_MT_SUBTYPE, &MF_VIDEO_FORMAT_MP4V).map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "SetGUID subtype mp4s",
                hresult: Some(e.code().0),
            })?;
            in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(width, height)).map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "SetUINT64 frame_size mp4s",
                hresult: Some(e.code().0),
            })?;
            in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "SetUINT32 interlace mp4s",
                hresult: Some(e.code().0),
            })?;
            transform.SetInputType(0, &in_type, 0).map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "SetInputType mp4s",
                hresult: Some(e.code().0),
            })?;

            let negotiated_stride = configure_nv12_output(&transform, width, height)?;

            let out_info = transform.GetOutputStreamInfo(0).map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "GetOutputStreamInfo mp4s",
                hresult: Some(e.code().0),
            })?;
            let provides_samples = (out_info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0;
            let stride_for_alloc = negotiated_stride.unwrap_or(width);
            let min_output_bytes = validate_output_buffer_size(width, height, stride_for_alloc, out_info.cbSize)?;

            let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);

            Ok(Self {
                transform: Some(transform),
                width,
                height,
                provides_samples,
                min_output_bytes,
                negotiated_stride,
                reference_vol: None,
                prev_tail: [0u8; 3],
                prev_tail_len: 0,
                #[cfg(any(test, feature = "test-hooks"))]
                process_input_calls: 0,
                _module: module,
            })
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// Compteur des appels reels a `IMFTransform::ProcessInput` (tests / `test-hooks` uniquement).
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn process_input_calls(&self) -> u64 {
        self.process_input_calls
    }

    /// Fixe ou reverifie le VOL de reference (issu de `StreamInit`, y compris apres `FLUSH`)
    /// avant tout envoi a la MFT.
    pub fn set_reference_vol(&mut self, vol: &VolInfo) -> Result<(), Fail> {
        vol.validate_supported().map_err(map_vol_reject)?;
        if vol.width != self.width || vol.height != self.height {
            return Err(Fail::new(ErrorCode::CorruptMedia, "mpeg4 vol dimensions mismatch"));
        }
        if let Some(ref prev) = self.reference_vol
            && !prev.same_stream_params(vol)
        {
            return Err(Fail::new(ErrorCode::UnsupportedProfile, "mpeg4 vol changed"));
        }
        self.reference_vol = Some(vol.clone());
        Ok(())
    }

    fn mft(&self) -> Result<&IMFTransform, Fail> {
        self.transform.as_ref().ok_or_else(|| Fail::new(ErrorCode::DecoderFailed, "mpeg4s mft missing"))
    }

    /// Purge la MFT au seek (`MFT_MESSAGE_COMMAND_FLUSH`) sans recreeer l'instance ni le pool.
    pub fn flush(&mut self) -> Result<(), Fail> {
        self.prev_tail_len = 0;
        let mft = self.mft()?;
        // SAFETY : appels COM/MF sur instance active.
        unsafe {
            mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0).map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "mpeg4s flush",
                hresult: Some(e.code().0),
            })?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "mpeg4s start post-flush",
                hresult: Some(e.code().0),
            })?;
        }
        Ok(())
    }

    /// Signale la fin du flux et demande le drainage des B-frames en attente.
    pub fn begin_drain(&mut self) -> Result<(), Fail> {
        let mft = self.mft()?;
        // SAFETY : appels COM/MF sur instance active.
        unsafe {
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0).map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "mpeg4s drain",
                hresult: Some(e.code().0),
            })?;
        }
        Ok(())
    }

    fn update_tail(&mut self, packet: &[u8]) {
        if packet.len() >= 3 {
            self.prev_tail.copy_from_slice(&packet[packet.len() - 3..]);
            self.prev_tail_len = 3;
        } else {
            let mut combined = [0u8; 6];
            combined[..self.prev_tail_len].copy_from_slice(&self.prev_tail[..self.prev_tail_len]);
            combined[self.prev_tail_len..self.prev_tail_len + packet.len()].copy_from_slice(packet);
            let total = self.prev_tail_len + packet.len();
            let keep = total.min(3);
            self.prev_tail[..keep].copy_from_slice(&combined[total - keep..total]);
            self.prev_tail_len = keep;
        }
    }

    /// Verifie tout VOL present dans `packet` contre le VOL de reference avant `ProcessInput`,
    /// refuse tout start code VOL/B5 coupe a cheval sur deux paquets, puis tente d'injecter
    /// le paquet brut `00dc` (N-VOPs conserves tels quels) dans la MFT.
    /// Retourne `Ok(true)` si accepte, `Ok(false)` sur `MF_E_NOTACCEPTING`.
    pub fn try_push_input(&mut self, packet: &[u8], pts_us: i64) -> Result<bool, Fail> {
        if packet.is_empty() {
            return Err(Fail::new(ErrorCode::CorruptMedia, "empty mpeg4 packet"));
        }
        if has_split_mpeg4_header(&self.prev_tail[..self.prev_tail_len], packet) {
            return Err(Fail::new(ErrorCode::CorruptMedia, "mpeg4 split header across packets"));
        }
        // Reference VOL obligatoire : aucun `ProcessInput` sans `set_reference_vol` prealable.
        let Some(ref expected) = self.reference_vol else {
            return Err(Fail::new(ErrorCode::CorruptMedia, "mpeg4 reference vol missing"));
        };
        validate_packet_vols(expected, packet).map_err(map_vol_error)?;
        let adapted = adapt_bvop_resync_markers(expected, packet);
        let payload = adapted.as_ref();

        let len_u32 = u32::try_from(payload.len()).map_err(|_| Fail::new(ErrorCode::LimitExceeded, "packet > u32"))?;
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.process_input_calls = self.process_input_calls.saturating_add(1);
        }
        let mft = self.mft()?;
        // SAFETY : copie bornee dans `IMFMediaBuffer` puis passage a `ProcessInput`.
        unsafe {
            let sample: IMFSample = MFCreateSample().map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "MFCreateSample mp4s",
                hresult: Some(e.code().0),
            })?;
            let buffer = MFCreateMemoryBuffer(len_u32).map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "MFCreateMemoryBuffer mp4s",
                hresult: Some(e.code().0),
            })?;
            let mut dst = ptr::null_mut();
            buffer.Lock(&mut dst, None, None).map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "buffer Lock mp4s",
                hresult: Some(e.code().0),
            })?;
            ptr::copy_nonoverlapping(payload.as_ptr(), dst, payload.len());
            buffer.Unlock().map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "buffer Unlock mp4s",
                hresult: Some(e.code().0),
            })?;
            buffer.SetCurrentLength(len_u32).map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "SetCurrentLength mp4s",
                hresult: Some(e.code().0),
            })?;
            sample.AddBuffer(&buffer).map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "AddBuffer mp4s",
                hresult: Some(e.code().0),
            })?;
            sample.SetSampleTime(pts_us.saturating_mul(10)).map_err(|e| Fail {
                code: ErrorCode::DecoderFailed,
                at: "SetSampleTime mp4s",
                hresult: Some(e.code().0),
            })?;
            match mft.ProcessInput(0, &sample, 0) {
                Ok(()) => {
                    self.update_tail(payload);
                    Ok(true)
                }
                Err(e) if e.code() == MF_E_NOTACCEPTING => Ok(false),
                Err(e) => {
                    Err(Fail { code: ErrorCode::DecoderFailed, at: "ProcessInput mp4s", hresult: Some(e.code().0) })
                }
            }
        }
    }

    /// Extrait au plus une image CPU `NV12` disponible depuis la MFT, avec verification stricte du
    /// pas de ligne et de la taille avant de renvoyer les octets.
    pub fn pull_one_output(&mut self) -> Result<Option<CpuNv12Frame>, Fail> {
        let mut stream_changes = 0usize;
        let mut empty_outputs = 0usize;

        loop {
            let width = self.width;
            let height = self.height;
            let provides_samples = self.provides_samples;
            let min_output_bytes = self.min_output_bytes;
            let negotiated_stride = self.negotiated_stride;
            let mft = self.mft()?;

            // SAFETY : `ProcessOutput` avec tampon alloue si la MFT ne fournit pas ses samples.
            let (res, sample_opt) = unsafe {
                let alloc_sample = if provides_samples {
                    None
                } else {
                    let s = MFCreateSample().map_err(|e| Fail {
                        code: ErrorCode::DecoderFailed,
                        at: "MFCreateSample out mp4s",
                        hresult: Some(e.code().0),
                    })?;
                    let b = MFCreateMemoryBuffer(min_output_bytes).map_err(|e| Fail {
                        code: ErrorCode::DecoderFailed,
                        at: "MFCreateMemoryBuffer out mp4s",
                        hresult: Some(e.code().0),
                    })?;
                    s.AddBuffer(&b).map_err(|e| Fail {
                        code: ErrorCode::DecoderFailed,
                        at: "AddBuffer out mp4s",
                        hresult: Some(e.code().0),
                    })?;
                    Some(s)
                };
                let mut status = 0u32;
                let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(alloc_sample),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None),
                }];
                let res = mft.ProcessOutput(0, &mut buffers, &mut status);
                let sample = ManuallyDrop::take(&mut buffers[0].pSample);
                let _events = ManuallyDrop::take(&mut buffers[0].pEvents);
                (res, sample)
            };

            match res {
                Ok(()) => {
                    let Some(sample) = sample_opt else {
                        empty_outputs += 1;
                        if empty_outputs > MAX_EMPTY_OUTPUTS {
                            return Err(Fail::new(ErrorCode::DecoderFailed, "mpeg4s empty output loop"));
                        }
                        continue;
                    };
                    return extract_nv12_frame(&sample, width, height, negotiated_stride).map(Some);
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    stream_changes += 1;
                    if stream_changes > MAX_STREAM_CHANGES {
                        return Err(Fail::new(ErrorCode::DecoderFailed, "mpeg4s too many stream changes"));
                    }
                    // SAFETY : reconfiguration stricte en NV12 + revalidation dimensions/stride/cbSize.
                    let (new_stride, new_provides, new_min_bytes) = unsafe {
                        let stride = configure_nv12_output(mft, width, height)?;
                        let out_info = mft.GetOutputStreamInfo(0).map_err(|e| Fail {
                            code: ErrorCode::DecoderFailed,
                            at: "GetOutputStreamInfo stream_change mp4s",
                            hresult: Some(e.code().0),
                        })?;
                        let provides = (out_info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0;
                        let stride_for_alloc = stride.unwrap_or(width);
                        let min_bytes = validate_output_buffer_size(width, height, stride_for_alloc, out_info.cbSize)?;
                        (stride, provides, min_bytes)
                    };
                    self.negotiated_stride = new_stride;
                    self.provides_samples = new_provides;
                    self.min_output_bytes = new_min_bytes;
                }
                Err(e) => {
                    return Err(Fail {
                        code: ErrorCode::DecoderFailed,
                        at: "ProcessOutput mp4s",
                        hresult: Some(e.code().0),
                    });
                }
            }
        }
    }
}

impl Drop for Mpeg4sMft {
    fn drop(&mut self) {
        // SAFETY : arret ordonne avant `Release` COM puis `FreeLibrary` sur `_module`.
        unsafe {
            if let Some(mft) = self.transform.take() {
                let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
                let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
                if let Ok(shutdown) = mft.cast::<IMFShutdown>() {
                    let _ = shutdown.Shutdown();
                }
                drop(mft);
            }
        }
    }
}

unsafe fn configure_nv12_output(
    transform: &IMFTransform,
    expected_w: u32,
    expected_h: u32,
) -> Result<Option<u32>, Fail> {
    let mut idx = 0u32;
    loop {
        if idx >= MAX_MPEG4S_OUTPUT_TYPES {
            return Err(Fail::new(ErrorCode::DecoderFailed, "mpeg4s too many output types"));
        }
        match unsafe { transform.GetOutputAvailableType(0, idx) } {
            Ok(mt) => {
                if let Ok(st) = unsafe { mt.GetGUID(&MF_MT_SUBTYPE) }
                    && st == MFVideoFormat_NV12
                {
                    let packed = unsafe { mt.GetUINT64(&MF_MT_FRAME_SIZE) }.map_err(|e| Fail {
                        code: ErrorCode::DecoderFailed,
                        at: "GetOutputAvailableType frame_size mp4s",
                        hresult: Some(e.code().0),
                    })?;
                    let (actual_w, actual_h) = unpack_u64(packed);
                    let default_stride = unsafe { mt.GetUINT32(&MF_MT_DEFAULT_STRIDE) }.ok().map(|v| v as i32);
                    let _stride = validate_negotiated_nv12_params(
                        st,
                        expected_w,
                        expected_h,
                        actual_w,
                        actual_h,
                        default_stride,
                    )?;
                    unsafe { transform.SetOutputType(0, &mt, 0) }.map_err(|e| Fail {
                        code: ErrorCode::DecoderFailed,
                        at: "SetOutputType NV12 mp4s",
                        hresult: Some(e.code().0),
                    })?;
                    // Relit le type courant effectif apres SetOutputType : obligatoire pour confirmer
                    // sous-type NV12, dimensions et pas de ligne reels.
                    let cur = unsafe { transform.GetOutputCurrentType(0) }.map_err(|e| Fail {
                        code: ErrorCode::DecoderFailed,
                        at: "GetOutputCurrentType mp4s",
                        hresult: Some(e.code().0),
                    })?;
                    let cur_st = unsafe { cur.GetGUID(&MF_MT_SUBTYPE) }.map_err(|e| Fail {
                        code: ErrorCode::DecoderFailed,
                        at: "GetOutputCurrentType subtype mp4s",
                        hresult: Some(e.code().0),
                    })?;
                    let cur_packed = unsafe { cur.GetUINT64(&MF_MT_FRAME_SIZE) }.map_err(|e| Fail {
                        code: ErrorCode::DecoderFailed,
                        at: "GetOutputCurrentType frame_size mp4s",
                        hresult: Some(e.code().0),
                    })?;
                    let (cur_w, cur_h) = unpack_u64(cur_packed);
                    let cur_stride = unsafe { cur.GetUINT32(&MF_MT_DEFAULT_STRIDE) }.ok().map(|v| v as i32);
                    return validate_negotiated_nv12_params(cur_st, expected_w, expected_h, cur_w, cur_h, cur_stride);
                }
                idx += 1;
            }
            Err(e) if e.code() == MF_E_NO_MORE_TYPES => {
                return Err(Fail::new(ErrorCode::UnsupportedProfile, "mpeg4s nv12 output missing"));
            }
            Err(e) => {
                return Err(Fail {
                    code: ErrorCode::DecoderFailed,
                    at: "GetOutputAvailableType mp4s",
                    hresult: Some(e.code().0),
                });
            }
        }
    }
}

fn extract_nv12_frame(
    sample: &IMFSample,
    width: u32,
    height: u32,
    negotiated_stride: Option<u32>,
) -> Result<CpuNv12Frame, Fail> {
    // SAFETY : lecture du timestamp et verrouillage borne du tampon NV12 de `sample`.
    unsafe {
        let pts_100ns = sample.GetSampleTime().unwrap_or(0);
        let pts_us = pts_100ns / 10;
        let buffer: IMFMediaBuffer = sample.ConvertToContiguousBuffer().map_err(|e| Fail {
            code: ErrorCode::DecoderFailed,
            at: "ConvertToContiguousBuffer mp4s",
            hresult: Some(e.code().0),
        })?;

        // Voie preferee : `IMF2DBuffer2::Lock2DSize` donne debut reel, longueur reelle et pas de ligne.
        if let Ok(buf2d) = buffer.cast::<IMF2DBuffer2>() {
            let mut scanline0 = ptr::null_mut();
            let mut pitch = 0i32;
            let mut buf_start = ptr::null_mut();
            let mut buf_len = 0u32;
            if buf2d
                .Lock2DSize(MF2DBuffer_LockFlags_Read, &mut scanline0, &mut pitch, &mut buf_start, &mut buf_len)
                .is_ok()
            {
                let copy_res = (|| -> Result<CpuNv12Frame, Fail> {
                    let required = validate_lock2d_bounds(
                        width,
                        height,
                        buf_start as usize,
                        buf_len as usize,
                        scanline0 as usize,
                        pitch,
                    )?;
                    let slice = std::slice::from_raw_parts(scanline0 as *const u8, required);
                    Ok(CpuNv12Frame { data: slice.to_vec(), row_pitch: pitch as u32, width, height, pts_us })
                })();
                let unlock_res = buf2d.Unlock2D().map_err(|e| Fail {
                    code: ErrorCode::DecoderFailed,
                    at: "Unlock2D mp4s",
                    hresult: Some(e.code().0),
                });
                let frame = copy_res?;
                unlock_res?;
                return Ok(frame);
            }
        }

        // Repli lineaire : n'assume JAMAIS `stride == width` ; exige un `MF_MT_DEFAULT_STRIDE` connu et valide.
        let stride =
            negotiated_stride.ok_or_else(|| Fail::new(ErrorCode::DecoderFailed, "mpeg4s unknown linear stride"))?;
        let mut data_ptr = ptr::null_mut();
        let mut cur_len = 0u32;
        buffer.Lock(&mut data_ptr, None, Some(&mut cur_len)).map_err(|e| Fail {
            code: ErrorCode::DecoderFailed,
            at: "Lock out mp4s",
            hresult: Some(e.code().0),
        })?;
        let copy_res = (|| -> Result<CpuNv12Frame, Fail> {
            if data_ptr.is_null() {
                return Err(Fail::new(ErrorCode::DecoderFailed, "mpeg4s null output ptr"));
            }
            let required = validate_nv12_upload_layout(width, height, stride, cur_len as usize)?;
            let slice = std::slice::from_raw_parts(data_ptr as *const u8, required);
            Ok(CpuNv12Frame { data: slice.to_vec(), row_pitch: stride, width, height, pts_us })
        })();
        let unlock_res = buffer.Unlock().map_err(|e| Fail {
            code: ErrorCode::DecoderFailed,
            at: "Unlock out mp4s",
            hresult: Some(e.code().0),
        });
        let frame = copy_res?;
        unlock_res?;
        Ok(frame)
    }
}
