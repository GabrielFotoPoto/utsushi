//! Capture d'image (issue #75) : encodage PNG natif (WIC sous Windows, AppKit sous macOS), ecriture atomique
//! sans fichier partiel et copie dans le presse-papiers.
//!
//! Sous Windows, la copie exclut l'image de l'historique du presse-papiers et de la synchronisation nuage
//! (`CanIncludeInClipboardHistory` = 0, `CanUploadToCloudClipboard` = 0) conformement a la documentation Microsoft :
//! https://learn.microsoft.com/en-us/windows/win32/dataxchg/clipboard-formats

#![allow(unsafe_code)]

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use utsushi_render::{Capture, MAX_CAPTURE_BYTES, MAX_CAPTURE_DIM};
use utsushi_ui::osd::{CaptureErrorKind, OsdMessage};

/// Formats enregistres Windows pour exclure la capture de l'historique et du presse-papiers nuage.
/// Reference Microsoft Learn : https://learn.microsoft.com/en-us/windows/win32/dataxchg/clipboard-formats
pub const WIN_CLIPBOARD_HISTORY_FORMAT: &str = "CanIncludeInClipboardHistory";
pub const WIN_CLOUD_CLIPBOARD_FORMAT: &str = "CanUploadToCloudClipboard";
pub const WIN_PNG_CLIPBOARD_FORMAT: &str = "PNG";

/// Nombre maximal de suffixes de collision dans une meme seconde (`-2` .. `-999`).
const MAX_COLLISION_SUFFIX: u32 = 999;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Horodatage local pour le nom neutre `utsushi-capture-AAAAMMJJ-HHMMSS.png`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureTimestamp {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

/// Erreur de capture d'image. Ne contient jamais de chemin, de nom de video ni de donnee utilisateur (critere 3 et 9).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CaptureError {
    FolderMissing,
    PermissionDenied,
    DiskFull,
    InvalidDimensions,
    EncodeFailed,
    ClipboardFailed,
    WriteFailed,
}

impl CaptureError {
    pub fn to_osd_kind(self) -> CaptureErrorKind {
        match self {
            Self::FolderMissing => CaptureErrorKind::FolderMissing,
            Self::PermissionDenied => CaptureErrorKind::PermissionDenied,
            Self::DiskFull => CaptureErrorKind::DiskFull,
            Self::ClipboardFailed => CaptureErrorKind::ClipboardFailed,
            Self::InvalidDimensions | Self::EncodeFailed | Self::WriteFailed => CaptureErrorKind::Failed,
        }
    }
}

impl fmt::Debug for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::FolderMissing => "CaptureError::FolderMissing",
            Self::PermissionDenied => "CaptureError::PermissionDenied",
            Self::DiskFull => "CaptureError::DiskFull",
            Self::InvalidDimensions => "CaptureError::InvalidDimensions",
            Self::EncodeFailed => "CaptureError::EncodeFailed",
            Self::ClipboardFailed => "CaptureError::ClipboardFailed",
            Self::WriteFailed => "CaptureError::WriteFailed",
        })
    }
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::FolderMissing => "dossier des captures introuvable",
            Self::PermissionDenied => "dossier des captures protege en ecriture",
            Self::DiskFull => "espace disque insuffisant",
            Self::InvalidDimensions => "dimensions de capture invalides ou hors bornes",
            Self::EncodeFailed => "encodage PNG impossible",
            Self::ClipboardFailed => "copie dans le presse-papiers impossible",
            Self::WriteFailed => "ecriture de la capture impossible",
        })
    }
}

impl std::error::Error for CaptureError {}

/// Decision de dossier avant d'enregistrer une capture (critere 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureFolderDecision {
    UseExisting(PathBuf),
    ChosenAndRemember(PathBuf),
    Cancelled,
}

/// Resout le dossier de destination : utilise celui retenu, sinon demande a l'utilisateur ;
/// si l'utilisateur annule, ne cree rien et ne retient rien.
pub fn resolve_capture_folder<F>(saved: Option<PathBuf>, pick_folder: F) -> CaptureFolderDecision
where
    F: FnOnce() -> Option<PathBuf>,
{
    match saved {
        Some(dir) => CaptureFolderDecision::UseExisting(dir),
        None => match pick_folder() {
            Some(dir) => CaptureFolderDecision::ChosenAndRemember(dir),
            None => CaptureFolderDecision::Cancelled,
        },
    }
}

/// Valide les dimensions et la taille du tampon BGRA avant toute allocation (critere 8).
pub fn validate_bgra_buffer(width: u32, height: u32, bgra: &[u8]) -> Result<(), CaptureError> {
    if width == 0 || height == 0 || width > MAX_CAPTURE_DIM || height > MAX_CAPTURE_DIM {
        return Err(CaptureError::InvalidDimensions);
    }
    let bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|px| px.checked_mul(4))
        .ok_or(CaptureError::InvalidDimensions)?;
    if bytes > MAX_CAPTURE_BYTES {
        return Err(CaptureError::InvalidDimensions);
    }
    let expected = usize::try_from(bytes).map_err(|_| CaptureError::InvalidDimensions)?;
    if bgra.len() != expected {
        return Err(CaptureError::InvalidDimensions);
    }
    Ok(())
}

/// Construit le nom neutre `utsushi-capture-AAAAMMJJ-HHMMSS.png` (ou `-2.png` en cas de collision dans la meme
/// seconde). Ne prend jamais ni titre, ni nom, ni chemin de la video (critere 9).
pub fn capture_filename(ts: CaptureTimestamp, suffix: Option<u32>) -> String {
    match suffix {
        None => format!(
            "utsushi-capture-{:04}{:02}{:02}-{:02}{:02}{:02}.png",
            ts.year, ts.month, ts.day, ts.hour, ts.minute, ts.second
        ),
        Some(n) => format!(
            "utsushi-capture-{:04}{:02}{:02}-{:02}{:02}{:02}-{n}.png",
            ts.year, ts.month, ts.day, ts.hour, ts.minute, ts.second
        ),
    }
}

/// Garde RAII : supprime le fichier temporaire si l'ecriture ou la publication echoue (critere 3).
struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

fn classify_io_error(err: &io::Error) -> CaptureError {
    #[cfg(windows)]
    {
        // ERROR_HANDLE_DISK_FULL (39), ERROR_DISK_FULL (112)
        if matches!(err.raw_os_error(), Some(39 | 112)) {
            return CaptureError::DiskFull;
        }
    }
    #[cfg(unix)]
    {
        // ENOSPC = 28, EDQUOT = 122 (Linux) / 69 (macOS)
        if matches!(err.raw_os_error(), Some(28 | 69 | 122)) {
            return CaptureError::DiskFull;
        }
    }
    match err.kind() {
        io::ErrorKind::NotFound => CaptureError::FolderMissing,
        io::ErrorKind::PermissionDenied => CaptureError::PermissionDenied,
        io::ErrorKind::StorageFull => CaptureError::DiskFull,
        _ => CaptureError::WriteFailed,
    }
}

/// Enregistre `png` atomiquement dans `dir` avec un nom neutre unique (critere 3 et 4).
/// Retourne uniquement le nom de fichier (jamais le chemin complet).
pub fn save_png_atomic(dir: &Path, ts: CaptureTimestamp, png: &[u8]) -> Result<String, CaptureError> {
    save_png_atomic_with_writer(dir, ts, |file| {
        file.write_all(png)?;
        file.flush()?;
        file.sync_all()
    })
}

/// Variante testable permettant d'injecter une panne d'ecriture (ex. disque plein en cours d'ecriture).
fn save_png_atomic_with_writer<F>(dir: &Path, ts: CaptureTimestamp, write_fn: F) -> Result<String, CaptureError>
where
    F: FnOnce(&mut File) -> io::Result<()>,
{
    if !dir.is_dir() {
        return Err(CaptureError::FolderMissing);
    }

    let pid = std::process::id();
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = dir.join(format!(".utsushi-capture-{pid}-{seq}.tmp"));
    let mut tmp_file =
        OpenOptions::new().write(true).create_new(true).open(&tmp_path).map_err(|e| classify_io_error(&e))?;
    let mut guard = TempFileGuard::new(tmp_path.clone());

    if let Err(err) = write_fn(&mut tmp_file) {
        drop(tmp_file);
        drop(guard);
        return Err(classify_io_error(&err));
    }
    drop(tmp_file);

    for attempt in 0..=MAX_COLLISION_SUFFIX {
        let suffix = if attempt == 0 { None } else { Some(attempt + 1) };
        let filename = capture_filename(ts, suffix);
        let target = dir.join(&filename);
        match fs::hard_link(&tmp_path, &target) {
            Ok(()) => {
                // `target` pointe sur le fichier complet ; supprimer le nom temporaire.
                let _ = fs::remove_file(&tmp_path);
                guard.disarm();
                return Ok(filename);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) if matches!(err.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::StorageFull) => {
                return Err(classify_io_error(&err));
            }
            Err(_) => {
                // Repli pour systemes de fichiers sans liens durs (ex. FAT32/exFAT) :
                // ne jamais ecraser un fichier existant.
                if target.exists() {
                    continue;
                }
                match fs::rename(&tmp_path, &target) {
                    Ok(()) => {
                        guard.disarm();
                        return Ok(filename);
                    }
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(err) => return Err(classify_io_error(&err)),
                }
            }
        }
    }
    Err(CaptureError::WriteFailed)
}

/// Construit un DIB v3 (BITMAPINFOHEADER 40 octets + pixels BGRA 32 bits de bas en haut) pour `CF_DIB`.
pub fn build_dib_v3_from_bgra(width: u32, height: u32, bgra: &[u8]) -> Result<Vec<u8>, CaptureError> {
    validate_bgra_buffer(width, height, bgra)?;
    let w_i32 = i32::try_from(width).map_err(|_| CaptureError::InvalidDimensions)?;
    let h_i32 = i32::try_from(height).map_err(|_| CaptureError::InvalidDimensions)?;
    let image_size = u32::try_from(bgra.len()).map_err(|_| CaptureError::InvalidDimensions)?;
    let total = 40usize.checked_add(bgra.len()).ok_or(CaptureError::InvalidDimensions)?;

    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&40u32.to_le_bytes()); // biSize
    out.extend_from_slice(&w_i32.to_le_bytes()); // biWidth
    out.extend_from_slice(&h_i32.to_le_bytes()); // biHeight (> 0 : bottom-up)
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    out.extend_from_slice(&image_size.to_le_bytes()); // biSizeImage
    out.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    out.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant

    let row_bytes = (width as usize) * 4;
    for row in bgra.chunks_exact(row_bytes).rev() {
        out.extend_from_slice(row);
    }
    Ok(out)
}

/// Format ecrit dans le presse-papiers Windows (abstraction testable sans toucher au presse-papiers reel).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardFormat<'a> {
    Dib,
    Registered(&'a str),
}

/// Abstraction d'ecriture dans le presse-papiers (permet de tester les criteres 5 et 6 sans ecraser le presse-papiers
/// de l'utilisateur).
pub trait ClipboardWriter {
    fn clear(&mut self) -> Result<(), CaptureError>;
    fn set_data(&mut self, format: ClipboardFormat<'_>, bytes: &[u8]) -> Result<(), CaptureError>;
}

/// Ecrit l'image (`CF_DIB` + `PNG`) et les drapeaux d'exclusion vie privee (`CanIncludeInClipboardHistory` = 0,
/// `CanUploadToCloudClipboard` = 0) dans `writer`.
/// Documentation Microsoft : https://learn.microsoft.com/en-us/windows/win32/dataxchg/clipboard-formats
pub fn write_image_payload_to_clipboard<W: ClipboardWriter>(
    writer: &mut W,
    width: u32,
    height: u32,
    bgra: &[u8],
    png: &[u8],
) -> Result<(), CaptureError> {
    let dib = build_dib_v3_from_bgra(width, height, bgra)?;
    let zero_dword = 0u32.to_le_bytes();
    writer.clear()?;
    writer.set_data(ClipboardFormat::Dib, &dib)?;
    writer.set_data(ClipboardFormat::Registered(WIN_PNG_CLIPBOARD_FORMAT), png)?;
    writer.set_data(ClipboardFormat::Registered(WIN_CLIPBOARD_HISTORY_FORMAT), &zero_dword)?;
    writer.set_data(ClipboardFormat::Registered(WIN_CLOUD_CLIPBOARD_FORMAT), &zero_dword)?;
    Ok(())
}

/// Lance l'encodage PNG et l'enregistrement atomique hors du fil d'interface (critere 8).
pub fn spawn_capture_save<F>(capture: Capture, dir: PathBuf, on_done: F)
where
    F: FnOnce(OsdMessage) + Send + 'static,
{
    let _ = std::thread::Builder::new().name("utsushi-capture".into()).spawn(move || {
        let msg = match encode_bgra_to_png(capture.width, capture.height, &capture.bgra)
            .and_then(|png| save_png_atomic(&dir, current_local_timestamp(), &png))
        {
            Ok(name) => OsdMessage::CaptureSaved { name },
            Err(err) => OsdMessage::CaptureError(err.to_osd_kind()),
        };
        on_done(msg);
    });
}

/// Lance l'encodage PNG et la copie dans le presse-papiers hors du fil d'interface (critere 8).
pub fn spawn_capture_copy<F>(capture: Capture, on_done: F)
where
    F: FnOnce(OsdMessage) + Send + 'static,
{
    let _ = std::thread::Builder::new().name("utsushi-capture".into()).spawn(move || {
        let msg = match copy_capture_to_system_clipboard(&capture) {
            Ok(()) => OsdMessage::CaptureCopied,
            Err(err) => OsdMessage::CaptureError(err.to_osd_kind()),
        };
        on_done(msg);
    });
}

#[cfg(windows)]
pub fn current_local_timestamp() -> CaptureTimestamp {
    use windows::Win32::System::SystemInformation::GetLocalTime;
    // SAFETY: GetLocalTime lit simplement l'horloge locale systeme sans effet de bord.
    let st = unsafe { GetLocalTime() };
    CaptureTimestamp {
        year: st.wYear,
        month: st.wMonth as u8,
        day: st.wDay as u8,
        hour: st.wHour as u8,
        minute: st.wMinute as u8,
        second: st.wSecond as u8,
    }
}

#[cfg(windows)]
pub fn encode_bgra_to_png(width: u32, height: u32, bgra: &[u8]) -> Result<Vec<u8>, CaptureError> {
    win_impl::encode_bgra_to_png(width, height, bgra)
}

#[cfg(windows)]
pub fn copy_capture_to_system_clipboard(capture: &Capture) -> Result<(), CaptureError> {
    let png = encode_bgra_to_png(capture.width, capture.height, &capture.bgra)?;
    let mut writer = win_impl::Win32ClipboardWriter::open()?;
    write_image_payload_to_clipboard(&mut writer, capture.width, capture.height, &capture.bgra, &png)
}

#[cfg(windows)]
mod win_impl {
    use super::{CaptureError, ClipboardFormat, ClipboardWriter, validate_bgra_buffer};
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, RPC_E_CHANGED_MODE};
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory,
        WICBitmapEncoderNoCache,
    };
    use windows::Win32::System::Com::StructuredStorage::{CreateStreamOnHGlobal, GetHGlobalFromStream};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
        STATFLAG_NONAME, STATSTG,
    };
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::core::PCWSTR;

    const CF_DIB: u32 = 8;

    struct ComGuard(bool);

    impl ComGuard {
        fn init() -> Result<Self, CaptureError> {
            // SAFETY: CoInitializeEx initialise COM sur le fil courant ; sans effet si deja initialise.
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            if hr.is_ok() {
                Ok(Self(true))
            } else if hr == RPC_E_CHANGED_MODE {
                Ok(Self(false))
            } else {
                Err(CaptureError::EncodeFailed)
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: appaire exactement avec un CoInitializeEx reussi sur ce fil.
                unsafe { CoUninitialize() };
            }
        }
    }

    struct GlobalLockGuard {
        handle: HGLOBAL,
        ptr: *mut u8,
    }

    impl GlobalLockGuard {
        fn lock(handle: HGLOBAL) -> Result<Self, CaptureError> {
            // SAFETY: handle est un HGLOBAL valide alloue par GlobalAlloc ou GetHGlobalFromStream.
            let ptr = unsafe { GlobalLock(handle) };
            if ptr.is_null() {
                return Err(CaptureError::EncodeFailed);
            }
            Ok(Self { handle, ptr: ptr.cast::<u8>() })
        }

        fn as_slice(&self, len: usize) -> &[u8] {
            // SAFETY: ptr est verrouille par GlobalLock pour au moins `len` octets.
            unsafe { std::slice::from_raw_parts(self.ptr, len) }
        }

        fn as_mut_slice(&mut self, len: usize) -> &mut [u8] {
            // SAFETY: ptr est verrouille exclusivement par GlobalLock sur un bloc recemment alloue de `len` octets.
            unsafe { std::slice::from_raw_parts_mut(self.ptr, len) }
        }
    }

    impl Drop for GlobalLockGuard {
        fn drop(&mut self) {
            // SAFETY: appaire exactement avec GlobalLock reussi.
            unsafe {
                let _ = GlobalUnlock(self.handle);
            }
        }
    }

    /// Garde RAII : libere le HGLOBAL si le transfert de propriete a SetClipboardData n'a pas eu lieu.
    struct HGlobalGuard(Option<HGLOBAL>);

    impl HGlobalGuard {
        fn alloc_copy(bytes: &[u8]) -> Result<Self, CaptureError> {
            // SAFETY: GlobalAlloc(GMEM_MOVEABLE, len) alloue un bloc memoire global gere par Windows.
            let hglobal =
                unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }.map_err(|_| CaptureError::ClipboardFailed)?;
            let guard = Self(Some(hglobal));
            {
                let mut lock = GlobalLockGuard::lock(hglobal).map_err(|_| CaptureError::ClipboardFailed)?;
                lock.as_mut_slice(bytes.len()).copy_from_slice(bytes);
            }
            Ok(guard)
        }

        fn handle(&self) -> HGLOBAL {
            self.0.expect("HGlobalGuard actif")
        }

        fn disarm(&mut self) {
            self.0 = None;
        }
    }

    impl Drop for HGlobalGuard {
        fn drop(&mut self) {
            if let Some(h) = self.0.take() {
                // SAFETY: SetClipboardData n'a pas pris la propriete de `h` ; on libere pour eviter toute fuite.
                unsafe {
                    let _ = GlobalFree(Some(h));
                }
            }
        }
    }

    pub struct Win32ClipboardWriter;

    impl Win32ClipboardWriter {
        pub fn open() -> Result<Self, CaptureError> {
            // Quelques essais courts si un autre programme tient le presse-papiers un instant.
            for _ in 0..5 {
                // SAFETY: OpenClipboard(None) ouvre le presse-papiers pour la tache courante ; ferme dans Drop.
                if unsafe { OpenClipboard(Some(HWND::default())) }.is_ok() {
                    return Ok(Self);
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(CaptureError::ClipboardFailed)
        }
    }

    impl Drop for Win32ClipboardWriter {
        fn drop(&mut self) {
            // SAFETY: appaire exactement avec OpenClipboard reussi.
            unsafe {
                let _ = CloseClipboard();
            }
        }
    }

    impl ClipboardWriter for Win32ClipboardWriter {
        fn clear(&mut self) -> Result<(), CaptureError> {
            // SAFETY: le presse-papiers est ouvert par self.
            unsafe { EmptyClipboard() }.map_err(|_| CaptureError::ClipboardFailed)
        }

        fn set_data(&mut self, format: ClipboardFormat<'_>, bytes: &[u8]) -> Result<(), CaptureError> {
            let format_id = match format {
                ClipboardFormat::Dib => CF_DIB,
                ClipboardFormat::Registered(name) => {
                    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
                    // SAFETY: `wide` est une chaine UTF-16 terminee par NUL valide le temps de l'appel.
                    let id = unsafe { RegisterClipboardFormatW(PCWSTR(wide.as_ptr())) };
                    if id == 0 {
                        return Err(CaptureError::ClipboardFailed);
                    }
                    id
                }
            };
            let mut mem = HGlobalGuard::alloc_copy(bytes)?;
            // SAFETY: le presse-papiers est ouvert et `mem` est un HGLOBAL GMEM_MOVEABLE valide non verrouille.
            // Si SetClipboardData reussit, Windows prend la propriete du HGLOBAL (mem.disarm()).
            unsafe { SetClipboardData(format_id, Some(HANDLE(mem.handle().0))) }
                .map_err(|_| CaptureError::ClipboardFailed)?;
            mem.disarm();
            Ok(())
        }
    }

    pub fn encode_bgra_to_png(width: u32, height: u32, bgra: &[u8]) -> Result<Vec<u8>, CaptureError> {
        validate_bgra_buffer(width, height, bgra)?;
        let stride = width.checked_mul(4).ok_or(CaptureError::InvalidDimensions)?;

        let _com = ComGuard::init()?;
        // SAFETY: COM est initialise sur ce fil ; CLSID_WICImagingFactory est le CLSID systeme WIC.
        let factory: IWICImagingFactory =
            unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
                .map_err(|_| CaptureError::EncodeFailed)?;
        // SAFETY: CreateStreamOnHGlobal alloue un IStream en memoire libere automatiquement (fdeleteonrelease = true).
        let stream =
            unsafe { CreateStreamOnHGlobal(HGLOBAL::default(), true) }.map_err(|_| CaptureError::EncodeFailed)?;
        // SAFETY: appels COM valides sur des interfaces WIC obtenues de `factory` sur ce fil ; `bgra` a exactement
        // `stride * height` octets (verifie par validate_bgra_buffer).
        unsafe {
            let encoder = factory
                .CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())
                .map_err(|_| CaptureError::EncodeFailed)?;
            encoder.Initialize(&stream, WICBitmapEncoderNoCache).map_err(|_| CaptureError::EncodeFailed)?;
            let mut frame = None;
            encoder.CreateNewFrame(&mut frame, std::ptr::null_mut()).map_err(|_| CaptureError::EncodeFailed)?;
            let frame = frame.ok_or(CaptureError::EncodeFailed)?;
            frame.Initialize(None).map_err(|_| CaptureError::EncodeFailed)?;
            frame.SetSize(width, height).map_err(|_| CaptureError::EncodeFailed)?;
            let mut pixel_format = GUID_WICPixelFormat32bppBGRA;
            frame.SetPixelFormat(&mut pixel_format).map_err(|_| CaptureError::EncodeFailed)?;
            frame.WritePixels(height, stride, bgra).map_err(|_| CaptureError::EncodeFailed)?;
            frame.Commit().map_err(|_| CaptureError::EncodeFailed)?;
            encoder.Commit().map_err(|_| CaptureError::EncodeFailed)?;
        }

        let mut stat = STATSTG::default();
        // SAFETY: stream est un IStream valide.
        unsafe { stream.Stat(&mut stat, STATFLAG_NONAME) }.map_err(|_| CaptureError::EncodeFailed)?;
        let len = usize::try_from(stat.cbSize).map_err(|_| CaptureError::EncodeFailed)?;
        // SAFETY: stream a ete cree par CreateStreamOnHGlobal.
        let hglobal = unsafe { GetHGlobalFromStream(&stream) }.map_err(|_| CaptureError::EncodeFailed)?;
        let lock = GlobalLockGuard::lock(hglobal)?;
        Ok(lock.as_slice(len).to_vec())
    }
}

#[cfg(target_os = "macos")]
pub fn current_local_timestamp() -> CaptureTimestamp {
    use objc2_foundation::{NSDate, NSDateFormatter, NSLocale, NSString};
    let formatter = NSDateFormatter::new();
    let locale = NSLocale::localeWithLocaleIdentifier(&NSString::from_str("en_US_POSIX"));
    formatter.setLocale(Some(&locale));
    formatter.setDateFormat(Some(&NSString::from_str("yyyyMMddHHmmss")));
    let s = formatter.stringFromDate(&NSDate::date()).to_string();
    let bytes = s.as_bytes();
    if bytes.len() == 14 {
        let parse = |range: std::ops::Range<usize>| std::str::from_utf8(&bytes[range]).ok()?.parse().ok();
        if let (Some(year), Some(month), Some(day), Some(hour), Some(minute), Some(second)) =
            (parse(0..4), parse(4..6), parse(6..8), parse(8..10), parse(10..12), parse(12..14))
        {
            return CaptureTimestamp { year, month, day, hour, minute, second };
        }
    }
    CaptureTimestamp { year: 1970, month: 1, day: 1, hour: 0, minute: 0, second: 0 }
}

#[cfg(target_os = "macos")]
pub fn encode_bgra_to_png(width: u32, height: u32, bgra: &[u8]) -> Result<Vec<u8>, CaptureError> {
    use objc2::AnyThread;
    use objc2_app_kit::{NSBitmapFormat, NSBitmapImageFileType, NSBitmapImageRep, NSDeviceRGBColorSpace};
    use objc2_foundation::NSDictionary;

    validate_bgra_buffer(width, height, bgra)?;
    let w = isize::try_from(width).map_err(|_| CaptureError::InvalidDimensions)?;
    let h = isize::try_from(height).map_err(|_| CaptureError::InvalidDimensions)?;
    let bytes_per_row = w.checked_mul(4).ok_or(CaptureError::InvalidDimensions)?;

    // Convertit BGRA -> RGBA pour NSBitmapImageRep.
    let mut rgba = Vec::with_capacity(bgra.len());
    for px in bgra.chunks_exact(4) {
        rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }

    // SAFETY: `rep` alloue son propre tampon RGBA (`planes: null_mut()`) aux dimensions validees `w x h`.
    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bitmapFormat_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            w,
            h,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            NSBitmapFormat::AlphaNonpremultiplied,
            bytes_per_row,
            32,
        )
    }
    .ok_or(CaptureError::EncodeFailed)?;

    // SAFETY: bitmapData pointe vers le tampon interne de `rep` de taille `rgba.len()` octets.
    unsafe {
        let dst = rep.bitmapData();
        if dst.is_null() {
            return Err(CaptureError::EncodeFailed);
        }
        std::ptr::copy_nonoverlapping(rgba.as_ptr(), dst, rgba.len());
    }

    let props = NSDictionary::new();
    // SAFETY: representationUsingType_properties est un appel AppKit standard sur un NSBitmapImageRep valide.
    let data = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &props) }
        .ok_or(CaptureError::EncodeFailed)?;
    Ok(data.to_vec())
}

#[cfg(target_os = "macos")]
pub fn copy_capture_to_system_clipboard(capture: &Capture) -> Result<(), CaptureError> {
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypePNG};
    use objc2_foundation::NSData;

    let png = encode_bgra_to_png(capture.width, capture.height, &capture.bgra)?;
    let pasteboard = NSPasteboard::generalPasteboard();
    pasteboard.clearContents();
    let data = NSData::with_bytes(&png);
    // SAFETY: NSPasteboardTypePNG est une constante AppKit valide.
    let ok = unsafe { pasteboard.setData_forType(Some(&data), NSPasteboardTypePNG) };
    if ok { Ok(()) } else { Err(CaptureError::ClipboardFailed) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_ts() -> CaptureTimestamp {
        CaptureTimestamp { year: 2026, month: 12, day: 29, hour: 14, minute: 30, second: 12 }
    }

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ZZ-TEST-utsushi-capture-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Parcourt les chunks PNG (apres les 8 octets d'en-tete) et renvoie leurs types ASCII 4 octets.
    fn png_chunk_types(png: &[u8]) -> Vec<[u8; 4]> {
        let mut out = Vec::new();
        let mut pos = 8;
        while pos + 12 <= png.len() {
            let len = u32::from_be_bytes(png[pos..pos + 4].try_into().unwrap()) as usize;
            let ty: [u8; 4] = png[pos + 4..pos + 8].try_into().unwrap();
            out.push(ty);
            pos = pos.saturating_add(12).saturating_add(len);
        }
        out
    }

    #[test]
    fn critere_1_et_9_wic_encode_png_dimensions_et_aucune_metadonnee_texte() {
        // 2x2 BGRA (rouge, vert, bleu, blanc)
        let bgra: [u8; 16] = [0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255, 255, 255, 255, 255];
        let png = encode_bgra_to_png(2, 2, &bgra).expect("encodage PNG");
        assert_eq!(&png[0..8], b"\x89PNG\r\n\x1a\n");
        let chunks = png_chunk_types(&png);
        assert_eq!(chunks.first(), Some(b"IHDR"));
        assert_eq!(chunks.last(), Some(b"IEND"));
        let w = u32::from_be_bytes(png[16..20].try_into().unwrap());
        let h = u32::from_be_bytes(png[20..24].try_into().unwrap());
        assert_eq!((w, h), (2, 2));
        // Critere 9 : aucun chunk de metadonnees texte (tEXt, zTXt, iTXt).
        assert!(!chunks.iter().any(|c| matches!(c, b"tEXt" | b"zTXt" | b"iTXt")), "chunks: {chunks:?}");
    }

    #[test]
    fn critere_2_premier_usage_annuler_ne_cree_rien_et_ne_retient_rien() {
        let dir = test_dir("cancel");
        let decision = resolve_capture_folder(None, || None);
        assert_eq!(decision, CaptureFolderDecision::Cancelled);
        assert!(fs::read_dir(&dir).unwrap().next().is_none());

        let chosen = resolve_capture_folder(None, || Some(dir.clone()));
        assert_eq!(chosen, CaptureFolderDecision::ChosenAndRemember(dir.clone()));

        let existing = resolve_capture_folder(Some(dir.clone()), || panic!("ne doit pas redemander"));
        assert_eq!(existing, CaptureFolderDecision::UseExisting(dir.clone()));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn critere_3_dossier_disparu_ou_panne_ecriture_aucun_fichier_partiel_ni_chemin() {
        let missing = std::env::temp_dir().join(format!("ZZ-TEST-utsushi-inexistant-{}", std::process::id()));
        let _ = fs::remove_dir_all(&missing);
        let err = save_png_atomic(&missing, sample_ts(), b"png").unwrap_err();
        assert_eq!(err, CaptureError::FolderMissing);
        assert!(!missing.exists(), "ne doit rien creer");
        assert!(!format!("{err:?}").contains("ZZ-TEST"), "Debug sans chemin");
        assert!(!format!("{err}").contains("ZZ-TEST"), "Display sans chemin");

        // Simule un disque plein en cours d'ecriture : le fichier temporaire est nettoye par le garde RAII.
        let dir = test_dir("diskfull");
        let err = save_png_atomic_with_writer(&dir, sample_ts(), |file| {
            file.write_all(b"partiel")?;
            Err(io::Error::new(io::ErrorKind::StorageFull, "simulated disk full"))
        })
        .unwrap_err();
        assert_eq!(err, CaptureError::DiskFull);
        let remaining: Vec<_> = fs::read_dir(&dir).unwrap().collect();
        assert!(remaining.is_empty(), "aucun fichier partiel ni .tmp ne doit rester : {remaining:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn critere_4_deux_captures_meme_seconde_deux_fichiers_distincts() {
        let dir = test_dir("collision");
        let n1 = save_png_atomic(&dir, sample_ts(), b"PNG-1").expect("premiere capture");
        let n2 = save_png_atomic(&dir, sample_ts(), b"PNG-2").expect("seconde capture");
        assert_eq!(n1, "utsushi-capture-20261229-143012.png");
        assert_eq!(n2, "utsushi-capture-20261229-143012-2.png");
        assert_eq!(fs::read(dir.join(&n1)).unwrap(), b"PNG-1");
        assert_eq!(fs::read(dir.join(&n2)).unwrap(), b"PNG-2");
        let _ = fs::remove_dir_all(&dir);
    }

    struct MockClipboard {
        cleared: bool,
        entries: Vec<(String, Vec<u8>)>,
    }

    impl ClipboardWriter for MockClipboard {
        fn clear(&mut self) -> Result<(), CaptureError> {
            self.cleared = true;
            self.entries.clear();
            Ok(())
        }

        fn set_data(&mut self, format: ClipboardFormat<'_>, bytes: &[u8]) -> Result<(), CaptureError> {
            let key = match format {
                ClipboardFormat::Dib => "CF_DIB".to_string(),
                ClipboardFormat::Registered(name) => name.to_string(),
            };
            self.entries.push((key, bytes.to_vec()));
            Ok(())
        }
    }

    #[test]
    fn criteres_5_et_6_payload_presse_papiers_avec_exclusions_windows() {
        let bgra: [u8; 16] = [
            10, 20, 30, 255, // ligne 0 (haut)
            40, 50, 60, 255, 70, 80, 90, 255, // ligne 1 (bas)
            100, 110, 120, 255,
        ];
        let png = encode_bgra_to_png(2, 2, &bgra).expect("PNG");
        let mut mock = MockClipboard { cleared: false, entries: Vec::new() };
        write_image_payload_to_clipboard(&mut mock, 2, 2, &bgra, &png).expect("clipboard payload");

        assert!(mock.cleared);
        let find = |k: &str| mock.entries.iter().find(|(name, _)| name == k).map(|(_, v)| v.as_slice());
        // Critere 5 : CF_DIB (bottom-up : ligne 1 en premier) et PNG presents.
        let dib = find("CF_DIB").expect("CF_DIB");
        assert_eq!(dib.len(), 40 + 16);
        assert_eq!(&dib[40..44], &[70, 80, 90, 255]);
        assert_eq!(find(WIN_PNG_CLIPBOARD_FORMAT), Some(png.as_slice()));
        // Critere 6 : historique et synchronisation nuage desactives (DWORD 0).
        assert_eq!(find(WIN_CLIPBOARD_HISTORY_FORMAT), Some(&0u32.to_le_bytes()[..]));
        assert_eq!(find(WIN_CLOUD_CLIPBOARD_FORMAT), Some(&0u32.to_le_bytes()[..]));
    }

    #[test]
    fn critere_8_dimensions_bornees_avant_allocation_et_encodage_hors_fil_principal() {
        assert_eq!(validate_bgra_buffer(0, 100, &[]), Err(CaptureError::InvalidDimensions));
        assert_eq!(validate_bgra_buffer(MAX_CAPTURE_DIM + 1, 1, &[]), Err(CaptureError::InvalidDimensions));
        assert_eq!(validate_bgra_buffer(16_384, 16_384, &[]), Err(CaptureError::InvalidDimensions));

        // Encodage et ecriture sur un fil dedie (ThreadId distinct de l'appelant).
        let dir = test_dir("async");
        let caller_tid = std::thread::current().id();
        let (tx, rx) = std::sync::mpsc::channel();
        let cap = Capture { width: 2, height: 2, bgra: vec![255; 16] };
        spawn_capture_save(cap, dir.clone(), move |msg| {
            let _ = tx.send((std::thread::current().id(), msg));
        });
        let (worker_tid, msg) = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("reponse capture");
        assert_ne!(worker_tid, caller_tid, "encodage doit tourner hors du fil d'interface");
        assert!(matches!(msg, OsdMessage::CaptureSaved { .. }), "msg: {msg:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn critere_9_nom_neutre_sans_titre_ni_chemin() {
        let name = capture_filename(sample_ts(), None);
        assert_eq!(name, "utsushi-capture-20261229-143012.png");
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "touche au presse-papiers reel de l'utilisateur"]
    fn integration_presse_papiers_reel_windows() {
        let cap = Capture {
            width: 2,
            height: 2,
            bgra: vec![0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255, 255, 255, 255, 255],
        };
        copy_capture_to_system_clipboard(&cap).expect("copie dans le presse-papiers Windows");
    }
}
