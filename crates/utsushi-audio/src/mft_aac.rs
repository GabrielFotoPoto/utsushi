//! Decodeur AAC (1 ou 2 canaux) via Media Foundation par chargement direct (issue #168, menace 6).
//!
//! Execute exclusivement dans le processus audio confine AppContainer `utsushi.audio` (D10, 0 capacite).
//! Charge directement `System32\MSAudDecMFT.dll` par chemin absolu canonique (`GetSystemDirectoryW` +
//! `LoadLibraryExW(LOAD_LIBRARY_SEARCH_SYSTEM32)` + `DllGetClassObject` sur `CLSID_CMSAACDecMFT`),
//! sans enumeration MFT, sans registre COM et sans activation COM par registre.
#![allow(unsafe_code)]

use std::ffi::{OsString, c_void};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};
use std::ptr;
use std::sync::{Arc, Mutex};

static LAST_DIAG: Mutex<String> = Mutex::new(String::new());

fn diag_reset() {
    if let Ok(mut g) = LAST_DIAG.lock() {
        g.clear();
    }
}

fn diag_push(msg: impl AsRef<str>) {
    if let Ok(mut g) = LAST_DIAG.lock() {
        if !g.is_empty() {
            g.push_str(" | ");
        }
        g.push_str(msg.as_ref());
    }
}

/// Diagnostic temporaire pour la CI (a retirer apres identification).
pub fn take_last_diag() -> String {
    LAST_DIAG.lock().map(|mut g| std::mem::take(&mut *g)).unwrap_or_default()
}

use utsushi_ipc::ErrorCode;
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, IMFSample, IMFShutdown, IMFTransform, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, MF_MT_AAC_PAYLOAD_TYPE,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_MT_USER_DATA,
    MF_VERSION, MFAudioFormat_AAC, MFAudioFormat_Float, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFMediaType_Audio, MFSTARTUP_NOSOCKET, MFShutdown, MFStartup, MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_COMMAND_FLUSH,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_END_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize, IClassFactory};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
    GetModuleHandleExW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::core::{GUID, HRESULT, Interface, PCSTR, PCWSTR};

/// Nom amical exact de la MFT systeme Microsoft autorisee pour AAC (menace 6).
pub const ALLOWED_AAC_MFT_NAME: &str = "Microsoft AAC Audio Decoder MFT";

/// CLSID exact de la MFT systeme Microsoft autorisee pour AAC (`CLSID_CMSAACDecMFT`, menace 6).
pub const ALLOWED_AAC_MFT_CLSID: GUID = GUID::from_u128(0x32d186a7_218f_4c75_8876_dd77273a8999);

/// Nom de fichier exact de la DLL systeme Microsoft portant `CLSID_CMSAACDecMFT` dans `System32`.
pub const ALLOWED_AAC_MFT_DLL: &str = "MSAudDecMFT.dll";

/// Verifie qu'un candidat MFT AAC correspond exactement a la liste blanche (CLSID + nom amical).
pub fn is_allowed_aac_mft(clsid: Option<GUID>, friendly_name: Option<&str>) -> bool {
    clsid == Some(ALLOWED_AAC_MFT_CLSID) && friendly_name == Some(ALLOWED_AAC_MFT_NAME)
}

/// Normalise un chemin Windows apres canonicalisation systeme (insensible a la casse, sans `\\?\`).
/// Tout echec de canonicalisation renvoie `None` (refus fail-closed).
fn normalize_windows_components(path: &Path) -> Option<Vec<String>> {
    let resolved = std::fs::canonicalize(path).ok()?;
    let s = resolved.to_string_lossy();
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    Some(
        Path::new(stripped)
            .components()
            .filter_map(|c| match c {
                Component::Prefix(p) => Some(p.as_os_str().to_string_lossy().to_ascii_lowercase()),
                Component::RootDir | Component::CurDir => None,
                Component::ParentDir => Some("..".to_string()),
                Component::Normal(part) => Some(part.to_string_lossy().to_ascii_lowercase()),
            })
            .collect(),
    )
}

/// Retourne le vrai dossier `System32` via `GetSystemDirectoryW` (`kernel32`/`kernelbase`,
/// aucune variable d'environnement, aucun appel Shell/COM, compatible AppContainer sur Windows Server).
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

fn system32_components() -> Option<Vec<String>> {
    normalize_windows_components(&system32_dir()?)
}

/// `true` si `module_path` est un chemin absolu designant exactement le decodeur AAC Microsoft dans
/// le vrai `System32` (comparaison canonique de composants, jamais par suffixe, fail-closed sur toute erreur).
pub fn is_allowed_system_aac_dll(module_path: &Path) -> bool {
    if !module_path.is_absolute() {
        return false;
    }
    let Some(mut expected) = system32_components() else {
        return false;
    };
    expected.push(ALLOWED_AAC_MFT_DLL.to_ascii_lowercase());
    let Some(mod_norm) = normalize_windows_components(module_path) else {
        return false;
    };
    mod_norm == expected
}

/// Variante fail-closed de [`is_allowed_system_aac_dll`] refusant `None`.
pub fn is_allowed_system_aac_dll_opt(module_path: Option<&Path>) -> bool {
    module_path.is_some_and(is_allowed_system_aac_dll)
}

/// Resout et valide le chemin canonique absolu de `System32\MSAudDecMFT.dll` avant chargement direct.
fn resolve_system_aac_dll() -> Result<PathBuf, ErrorCode> {
    let sys32 = match system32_dir() {
        Some(p) => {
            diag_push(format!("1.GetSystemDirectoryW=OK({})", p.display()));
            p
        }
        None => {
            diag_push(format!("1.GetSystemDirectoryW=ERR({:?})", std::io::Error::last_os_error()));
            return Err(ErrorCode::DecoderFailed);
        }
    };
    let sys32_canon = std::fs::canonicalize(&sys32);
    diag_push(format!("2a.canon_sys32={sys32_canon:?}"));
    let candidate = sys32.join(ALLOWED_AAC_MFT_DLL);
    let canonical = match std::fs::canonicalize(&candidate) {
        Ok(c) => {
            diag_push(format!("2b.canon_dll=OK({})", c.display()));
            c
        }
        Err(e) => {
            diag_push(format!("2b.canon_dll=ERR({e:?}, os={:?})", e.raw_os_error()));
            return Err(ErrorCode::DecoderFailed);
        }
    };
    let is_file = canonical.is_file();
    let allowed = is_allowed_system_aac_dll(&canonical);
    if !is_file || !allowed {
        diag_push(format!("2c.check_dll=FAIL(is_file={is_file}, allowed={allowed})"));
        return Err(ErrorCode::DecoderFailed);
    }
    Ok(canonical)
}

/// Construit le bloc `MF_MT_USER_DATA` attendu par `Microsoft AAC Audio Decoder MFT` pour du raw AAC-LC :
/// en-tete `HEAACWAVEINFO` de 12 octets (wPayloadType=0, wAudioProfileLevelIndication=0xFE, wStructType=0,
/// wReserved1=0, dwReserved2=0) suivi de l'`AudioSpecificConfig` issu de la boite `esds` MP4.
pub fn build_aac_user_data(audio_specific_config: &[u8]) -> Vec<u8> {
    let mut user_data = Vec::with_capacity(12 + audio_specific_config.len());
    user_data.extend_from_slice(&0u16.to_le_bytes()); // wPayloadType = 0 (raw AAC)
    user_data.extend_from_slice(&0x00FEu16.to_le_bytes()); // wAudioProfileLevelIndication = unspecified
    user_data.extend_from_slice(&0u16.to_le_bytes()); // wStructType = 0
    user_data.extend_from_slice(&0u16.to_le_bytes()); // wReserved1 = 0
    user_data.extend_from_slice(&0u32.to_le_bytes()); // dwReserved2 = 0
    user_data.extend_from_slice(audio_specific_config);
    user_data
}

/// Module DLL verifie et charge directement via `LoadLibraryExW(LOAD_LIBRARY_SEARCH_SYSTEM32)`.
/// Conserve dans un `Arc` declare APRES `IMFTransform` afin que `FreeLibrary` ne soit appele
/// qu'apres le dernier `Release` COM de l'objet issu de cette DLL.
struct LoadedMftLibrary(HMODULE);

// SAFETY : `HMODULE` est une poignee de module valide a l'echelle du processus ; `FreeLibrary`
// peut etre appele depuis n'importe quel thread lorsque le dernier `Arc` est libere.
unsafe impl Send for LoadedMftLibrary {}
// SAFETY : `LoadedMftLibrary` n'expose aucune mutation interieure.
unsafe impl Sync for LoadedMftLibrary {}

impl Drop for LoadedMftLibrary {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY : poignee issue de `LoadLibraryExW`, liberee apres destruction de `transform`.
            unsafe {
                let _ = FreeLibrary(self.0);
            }
        }
    }
}

struct MfRuntimeGuard {
    com_inited: bool,
    mf_started: bool,
}

impl MfRuntimeGuard {
    fn init() -> Result<Self, ErrorCode> {
        // SAFETY : initialisation COM MTA et Media Foundation sans socket (C18 : MFSTARTUP_NOSOCKET).
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let com_inited = hr.is_ok();
        diag_push(format!("0a.CoInit=0x{:08x}", hr.0 as u32));
        // SAFETY : MFStartup avec MFSTARTUP_NOSOCKET interdit toute initialisation Winsock par MF (C18).
        if let Err(e) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) } {
            diag_push(format!("0b.MFStartup=ERR(0x{:08x})", e.code().0 as u32));
            if com_inited {
                unsafe { CoUninitialize() };
            }
            return Err(ErrorCode::DecoderFailed);
        }
        diag_push("0b.MFStartup=OK");
        Ok(Self { com_inited, mf_started: true })
    }
}

impl Drop for MfRuntimeGuard {
    fn drop(&mut self) {
        if self.mf_started {
            // SAFETY : apparie avec `MFStartup` reussi.
            unsafe {
                let _ = MFShutdown();
            }
        }
        if self.com_inited {
            // SAFETY : apparie avec `CoInitializeEx` reussi.
            unsafe { CoUninitialize() };
        }
    }
}

/// Decodeur AAC stereo/mono charge directement depuis `System32\MSAudDecMFT.dll`.
///
/// Ordre de destruction garanti par Rust (champs droppes dans l'ordre de declaration) :
/// 1. `transform` (`IMFTransform` : arret + `Release` COM) ;
/// 2. `_module` (`Arc<LoadedMftLibrary>` : `FreeLibrary` uniquement apres le dernier `Release` COM) ;
/// 3. `_runtime` (`MFShutdown` + `CoUninitialize` en dernier).
pub struct MftAacDecoder {
    transform: IMFTransform,
    sample_rate: u32,
    channels: u8,
    mft_provides_samples: bool,
    min_output_bytes: u32,
    module_path: PathBuf,
    _module: Arc<LoadedMftLibrary>,
    _runtime: MfRuntimeGuard,
}

impl MftAacDecoder {
    /// Cree et configure le decodeur AAC Microsoft par chargement direct depuis `System32\MSAudDecMFT.dll`
    /// pour un flux 1 ou 2 canaux.
    pub fn new(sample_rate: u32, channels: u8, audio_specific_config: &[u8]) -> Result<Self, ErrorCode> {
        diag_reset();
        if channels == 0 || channels > 2 {
            return Err(ErrorCode::UnsupportedFormat);
        }
        let runtime = MfRuntimeGuard::init()?;
        let (module, module_path, transform) = load_direct_system_aac_mft()?;

        configure_input_type(&transform, sample_rate, channels, audio_specific_config)?;
        let (out_rate, out_channels) = configure_output_type(&transform, sample_rate, channels)?;
        let (mft_provides_samples, min_output_bytes) = query_output_stream_info(&transform)?;
        diag_push(format!(
            "7d.ready(rate={out_rate},ch={out_channels},prov={mft_provides_samples},min={min_output_bytes})"
        ));

        // SAFETY : notifications de demarrage de flux standard Media Foundation.
        unsafe {
            let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        }

        Ok(Self {
            transform,
            sample_rate: out_rate,
            channels: out_channels,
            mft_provides_samples,
            min_output_bytes,
            module_path,
            _module: module,
            _runtime: runtime,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u8 {
        self.channels
    }

    /// Chemin canonique de `System32\MSAudDecMFT.dll` charge directement.
    pub fn loaded_module_path(&self) -> &Path {
        &self.module_path
    }

    /// Decode un paquet raw AAC et ajoute les echantillons PCM f32 entrelaces a `out`.
    pub fn decode_packet(&mut self, packet: &[u8], out: &mut Vec<f32>) -> Result<(), ErrorCode> {
        if packet.is_empty() {
            return Ok(());
        }
        let sample = create_input_sample(packet)?;
        // SAFETY : envoi du paquet AAC sur le flux d'entree 0.
        let hr = unsafe { self.transform.ProcessInput(0, &sample, 0) };
        match hr {
            Ok(()) => {}
            Err(e) if e.code() == MF_E_NOTACCEPTING => {
                self.drain_available(out)?;
                // SAFETY : nouvelle tentative apres avoir vide la sortie.
                unsafe { self.transform.ProcessInput(0, &sample, 0) }.map_err(|_| ErrorCode::DecoderFailed)?;
            }
            Err(_) => return Err(ErrorCode::CorruptMedia),
        }
        self.drain_available(out)
    }

    /// Vide les derniers echantillons tamponnes en fin de flux.
    pub fn finish(&mut self, out: &mut Vec<f32>) -> Result<(), ErrorCode> {
        // SAFETY : signalement EOS + drainage de la MFT.
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
        }
        self.drain_available(out)
    }

    /// Reinitialise l'etat interne du decodeur lors d'un `Seek`.
    pub fn reset(&mut self) -> Result<(), ErrorCode> {
        // SAFETY : vidage synchrone de la MFT pour repartir proprement au nouvel instant.
        unsafe {
            self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0).map_err(|_| ErrorCode::DecoderFailed)?;
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        }
        Ok(())
    }

    fn drain_available(&mut self, out: &mut Vec<f32>) -> Result<(), ErrorCode> {
        loop {
            let sample = if self.mft_provides_samples {
                None
            } else {
                Some(create_output_sample(self.min_output_bytes.max(16 * 1024))?)
            };
            let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(sample),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            // SAFETY : lecture d'un bloc decode sur le flux de sortie 0.
            let res = unsafe { self.transform.ProcessOutput(0, &mut buffers, &mut status) };
            let produced = std::mem::ManuallyDrop::into_inner(buffers[0].pSample.clone());
            // Libere proprement les ManuallyDrop sans double-free.
            unsafe {
                std::mem::ManuallyDrop::drop(&mut buffers[0].pSample);
                std::mem::ManuallyDrop::drop(&mut buffers[0].pEvents);
            }
            match res {
                Ok(()) => {
                    if let Some(s) = produced {
                        extract_f32_samples(&s, out)?;
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let (rate, ch) = configure_output_type(&self.transform, self.sample_rate, self.channels)?;
                    self.sample_rate = rate;
                    self.channels = ch;
                    let (prov, min_b) = query_output_stream_info(&self.transform)?;
                    self.mft_provides_samples = prov;
                    self.min_output_bytes = min_b;
                }
                Err(e) => {
                    diag_push(format!("8.ProcessOutput=ERR(0x{:08x})", e.code().0 as u32));
                    return Err(ErrorCode::DecoderFailed);
                }
            }
        }
    }
}

impl Drop for MftAacDecoder {
    fn drop(&mut self) {
        // SAFETY : arret ordonne de la MFT avant la liberation COM de `self.transform`,
        // puis la liberation de `self._module` (`FreeLibrary`) et de `self._runtime`.
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Ok(shutdown) = self.transform.cast::<IMFShutdown>() {
                let _ = shutdown.Shutdown();
            }
        }
    }
}

fn wide_null_terminated(path: &Path) -> Vec<u16> {
    let raw = path.as_os_str().to_string_lossy();
    let clean = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    Path::new(clean).as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

/// Charge directement `System32\MSAudDecMFT.dll` apres controle canonique et instancie
/// `CLSID_CMSAACDecMFT` via `DllGetClassObject` + `IClassFactory::CreateInstance`, puis
/// confirme le chemin du module COM en defense en profondeur (`com_object_module_path`).
fn load_direct_system_aac_mft() -> Result<(Arc<LoadedMftLibrary>, PathBuf, IMFTransform), ErrorCode> {
    let canonical_path = resolve_system_aac_dll()?;
    let wide = wide_null_terminated(&canonical_path);
    // SAFETY : DLL systeme canonique validee (`GetSystemDirectoryW` + `is_allowed_system_aac_dll`),
    // drapeau `LOAD_LIBRARY_SEARCH_SYSTEM32` ; la poignee est liberee par `Drop` apres `IMFTransform`.
    let raw_module = match unsafe { LoadLibraryExW(PCWSTR(wide.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32) } {
        Ok(h) => {
            diag_push("3.LoadLibraryExW=OK");
            h
        }
        Err(e) => {
            diag_push(format!(
                "3.LoadLibraryExW=ERR(hr=0x{:08x}, os={:?}, flags=0x{:x}, path={})",
                e.code().0 as u32,
                std::io::Error::last_os_error().raw_os_error(),
                LOAD_LIBRARY_SEARCH_SYSTEM32.0,
                canonical_path.display()
            ));
            return Err(ErrorCode::DecoderFailed);
        }
    };
    let module = Arc::new(LoadedMftLibrary(raw_module));

    // SAFETY : `module.0` est une DLL chargee valide, `ALLOWED_AAC_MFT_CLSID` est le CLSID Microsoft AAC.
    let mft = unsafe { create_mft_via_dll_get_class_object(module.0, &ALLOWED_AAC_MFT_CLSID) }?;

    // Defense en profondeur : confirme que la vtable COM reside bien dans System32\MSAudDecMFT.dll.
    let actual_mod = unsafe { com_object_module_path(&mft) };
    let allowed = is_allowed_system_aac_dll_opt(actual_mod.as_deref());
    diag_push(format!("6.com_mod={actual_mod:?},allowed={allowed}"));
    if !allowed {
        drop(mft);
        return Err(ErrorCode::DecoderFailed);
    }

    Ok((module, canonical_path, mft))
}

/// Instancie `IMFTransform` directement via `DllGetClassObject(clsid, IID_IClassFactory)` sans registre
/// ni activation COM. La fabrique `IClassFactory` est liberee des le retour (RAII).
unsafe fn create_mft_via_dll_get_class_object(module: HMODULE, clsid: &GUID) -> Result<IMFTransform, ErrorCode> {
    type DllGetClassObjectFn = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;
    let proc = match unsafe { GetProcAddress(module, PCSTR(c"DllGetClassObject".as_ptr().cast())) } {
        Some(p) => {
            diag_push("4a.GetProcAddress=OK");
            p
        }
        None => {
            diag_push(format!("4a.GetProcAddress=ERR({:?})", std::io::Error::last_os_error()));
            return Err(ErrorCode::DecoderFailed);
        }
    };
    let get_class_object: DllGetClassObjectFn = unsafe { std::mem::transmute(proc) };
    let mut raw_factory: *mut c_void = ptr::null_mut();
    let hr = unsafe { get_class_object(clsid, &IClassFactory::IID, &mut raw_factory) };
    if hr.is_err() || raw_factory.is_null() {
        diag_push(format!("4b.DllGetClassObject=ERR(hr=0x{:08x}, null={})", hr.0 as u32, raw_factory.is_null()));
        return Err(ErrorCode::DecoderFailed);
    }
    diag_push("4b.DllGetClassObject=OK");
    let factory = unsafe { IClassFactory::from_raw(raw_factory) };
    match unsafe { factory.CreateInstance::<_, IMFTransform>(None) } {
        Ok(mft) => {
            diag_push("5.CreateInstance=OK");
            Ok(mft)
        }
        Err(e) => {
            diag_push(format!("5.CreateInstance=ERR(hr=0x{:08x})", e.code().0 as u32));
            Err(ErrorCode::DecoderFailed)
        }
    }
}

/// Resout le chemin de la DLL qui implemente l'objet COM `mft` a partir du pointeur de fonction
/// `QueryInterface` de sa vtable (`GetModuleHandleExW` + `GetModuleFileNameW`).
unsafe fn com_object_module_path(mft: &IMFTransform) -> Option<PathBuf> {
    let raw = mft.as_raw();
    if raw.is_null() {
        return None;
    }
    // SAFETY : un objet COM valide commence par un pointeur vers sa vtable, dont la premiere
    // entree est `IUnknown::QueryInterface` dans la DLL qui implemente l'objet.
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

fn configure_input_type(
    transform: &IMFTransform,
    sample_rate: u32,
    channels: u8,
    audio_specific_config: &[u8],
) -> Result<(), ErrorCode> {
    // SAFETY : creation et configuration d'un `IMFMediaType` d'entree AAC raw.
    unsafe {
        let mt: IMFMediaType = MFCreateMediaType().map_err(|e| {
            diag_push(format!("7a.MFCreateMediaType=ERR(0x{:08x})", e.code().0 as u32));
            ErrorCode::DecoderFailed
        })?;
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(|e| {
            diag_push(format!("7a.SetMajor=ERR(0x{:08x})", e.code().0 as u32));
            ErrorCode::DecoderFailed
        })?;
        mt.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC).map_err(|e| {
            diag_push(format!("7a.SetSub=ERR(0x{:08x})", e.code().0 as u32));
            ErrorCode::DecoderFailed
        })?;
        mt.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate).map_err(|e| {
            diag_push(format!("7a.SetRate=ERR(0x{:08x})", e.code().0 as u32));
            ErrorCode::DecoderFailed
        })?;
        mt.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, u32::from(channels)).map_err(|e| {
            diag_push(format!("7a.SetCh=ERR(0x{:08x})", e.code().0 as u32));
            ErrorCode::DecoderFailed
        })?;
        mt.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0).map_err(|e| {
            diag_push(format!("7a.SetPayload=ERR(0x{:08x})", e.code().0 as u32));
            ErrorCode::DecoderFailed
        })?;
        mt.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0xFE).map_err(|e| {
            diag_push(format!("7a.SetProf=ERR(0x{:08x})", e.code().0 as u32));
            ErrorCode::DecoderFailed
        })?;
        let user_data = build_aac_user_data(audio_specific_config);
        mt.SetBlob(&MF_MT_USER_DATA, &user_data).map_err(|e| {
            diag_push(format!("7a.SetUserData=ERR(0x{:08x})", e.code().0 as u32));
            ErrorCode::DecoderFailed
        })?;
        transform.SetInputType(0, &mt, 0).map_err(|e| {
            diag_push(format!("7a.SetInputType=ERR(0x{:08x})", e.code().0 as u32));
            ErrorCode::DecoderFailed
        })?;
    }
    diag_push("7a.SetInputType=OK");
    Ok(())
}

fn configure_output_type(
    transform: &IMFTransform,
    expected_rate: u32,
    expected_channels: u8,
) -> Result<(u32, u8), ErrorCode> {
    // Recherche d'un type de sortie `MFAudioFormat_Float` (PCM f32) propose par la MFT.
    let mut last_err = String::new();
    for idx in 0..32u32 {
        // SAFETY : enumeration des types de sortie disponibles sur le flux 0.
        let mt = match unsafe { transform.GetOutputAvailableType(0, idx) } {
            Ok(mt) => mt,
            Err(e) => {
                last_err = format!("GetOutAvail({idx})=0x{:08x}", e.code().0 as u32);
                break;
            }
        };
        let subtype = unsafe { mt.GetGUID(&MF_MT_SUBTYPE) }.ok();
        if subtype != Some(MFAudioFormat_Float) {
            continue;
        }
        let rate = unsafe { mt.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND) }.unwrap_or(expected_rate);
        let ch = unsafe { mt.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS) }.unwrap_or(u32::from(expected_channels));
        if ch == 0 || ch > 2 {
            return Err(ErrorCode::UnsupportedFormat);
        }
        let block_align = ch * 4;
        unsafe {
            let _ = mt.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 32);
            let _ = mt.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, block_align);
            let _ = mt.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, rate.saturating_mul(block_align));
            match transform.SetOutputType(0, &mt, 0) {
                Ok(()) => {
                    diag_push(format!("7b.SetOutputType=OK(idx={idx})"));
                    return Ok((rate, ch as u8));
                }
                Err(e) => {
                    last_err = format!("SetOut({idx})=0x{:08x}", e.code().0 as u32);
                }
            }
        }
    }
    diag_push(format!("7b.SetOutputType=ERR({last_err})"));
    Err(ErrorCode::DecoderFailed)
}

fn query_output_stream_info(transform: &IMFTransform) -> Result<(bool, u32), ErrorCode> {
    // SAFETY : lecture des caracteristiques du flux de sortie 0.
    let info = unsafe { transform.GetOutputStreamInfo(0) }.map_err(|_| ErrorCode::DecoderFailed)?;
    let provides = (info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0;
    Ok((provides, info.cbSize))
}

fn create_input_sample(packet: &[u8]) -> Result<IMFSample, ErrorCode> {
    let len = u32::try_from(packet.len()).map_err(|_| ErrorCode::LimitExceeded)?;
    // SAFETY : allocation d'un tampon memoire MF de taille `len` et copie du paquet AAC.
    unsafe {
        let sample = MFCreateSample().map_err(|_| ErrorCode::DecoderFailed)?;
        let buf = MFCreateMemoryBuffer(len).map_err(|_| ErrorCode::DecoderFailed)?;
        let mut ptr: *mut u8 = ptr::null_mut();
        buf.Lock(&mut ptr, None, None).map_err(|_| ErrorCode::DecoderFailed)?;
        ptr::copy_nonoverlapping(packet.as_ptr(), ptr, packet.len());
        buf.Unlock().map_err(|_| ErrorCode::DecoderFailed)?;
        buf.SetCurrentLength(len).map_err(|_| ErrorCode::DecoderFailed)?;
        sample.AddBuffer(&buf).map_err(|_| ErrorCode::DecoderFailed)?;
        Ok(sample)
    }
}

fn create_output_sample(capacity: u32) -> Result<IMFSample, ErrorCode> {
    // SAFETY : allocation d'un tampon de sortie MF borne.
    unsafe {
        let sample = MFCreateSample().map_err(|_| ErrorCode::DecoderFailed)?;
        let buf = MFCreateMemoryBuffer(capacity).map_err(|_| ErrorCode::DecoderFailed)?;
        sample.AddBuffer(&buf).map_err(|_| ErrorCode::DecoderFailed)?;
        Ok(sample)
    }
}

fn extract_f32_samples(sample: &IMFSample, out: &mut Vec<f32>) -> Result<(), ErrorCode> {
    // SAFETY : lecture contigue des octets PCM f32 produits par la MFT.
    unsafe {
        let buf = sample.ConvertToContiguousBuffer().map_err(|_| ErrorCode::DecoderFailed)?;
        let mut ptr: *mut u8 = ptr::null_mut();
        let mut cur_len = 0u32;
        buf.Lock(&mut ptr, None, Some(&mut cur_len)).map_err(|_| ErrorCode::DecoderFailed)?;
        let bytes = std::slice::from_raw_parts(ptr, cur_len as usize);
        let (chunks, _) = bytes.as_chunks::<4>();
        out.reserve(chunks.len());
        for &c in chunks {
            let v = f32::from_le_bytes(c);
            if !v.is_finite() {
                let _ = buf.Unlock();
                return Err(ErrorCode::CorruptMedia);
            }
            out.push(v);
        }
        buf.Unlock().map_err(|_| ErrorCode::DecoderFailed)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn liste_blanche_mft_aac_n_accepte_que_clsid_et_nom_microsoft() {
        assert!(is_allowed_aac_mft(Some(ALLOWED_AAC_MFT_CLSID), Some(ALLOWED_AAC_MFT_NAME)));
        assert!(!is_allowed_aac_mft(Some(GUID::zeroed()), Some(ALLOWED_AAC_MFT_NAME)));
        assert!(!is_allowed_aac_mft(Some(ALLOWED_AAC_MFT_CLSID), Some("ThirdParty AAC Decoder")));
        assert!(!is_allowed_aac_mft(None, Some(ALLOWED_AAC_MFT_NAME)));
    }

    #[test]
    fn build_aac_user_data_prefixed_with_12_byte_heaacwaveinfo() {
        let asc = [0x11, 0x90];
        let data = build_aac_user_data(&asc);
        assert_eq!(data.len(), 14);
        assert_eq!(&data[0..2], &[0x00, 0x00]); // raw AAC payload
        assert_eq!(&data[2..4], &[0xFE, 0x00]); // profile level unspecified
        assert_eq!(&data[12..], &asc);
    }
}
