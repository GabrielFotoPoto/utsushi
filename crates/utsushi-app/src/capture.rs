//! Capture d'image (issue #75) : encodage PNG natif (WIC sous Windows, AppKit sous macOS), ecriture atomique
//! sans fichier partiel et copie dans le presse-papiers.
//!
//! Sous Windows, la copie exclut l'image de l'historique du presse-papiers et de la synchronisation nuage
//! (`CanIncludeInClipboardHistory` = 0, `CanUploadToCloudClipboard` = 0) conformement a la documentation Microsoft :
//! https://learn.microsoft.com/en-us/windows/win32/dataxchg/clipboard-formats
//!
//! Sous macOS, la copie limite le contenu a cet appareil (`prepareForNewContentsWithOptions:` avec
//! `NSPasteboardContentsOptions::CurrentHostOnly`) et pose les marqueurs `org.nspasteboard.TransientType` et
//! `org.nspasteboard.ConcealedType` conformement a la documentation Apple et a la convention nspasteboard.org :
//! - https://developer.apple.com/documentation/appkit/nspasteboard/preparefornewcontents(with:)
//! - https://developer.apple.com/documentation/appkit/nspasteboard/contentsoptions/currenthostonly
//! - https://nspasteboard.org/

#![allow(unsafe_code)]

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use utsushi_render::{Capture, MAX_CAPTURE_BYTES, MAX_CAPTURE_DIM};
use utsushi_ui::osd::{CaptureErrorKind, OsdMessage};

/// Formats enregistres Windows pour exclure la capture de l'historique et du presse-papiers nuage.
/// Reference Microsoft Learn : https://learn.microsoft.com/en-us/windows/win32/dataxchg/clipboard-formats
pub const WIN_CLIPBOARD_HISTORY_FORMAT: &str = "CanIncludeInClipboardHistory";
pub const WIN_CLOUD_CLIPBOARD_FORMAT: &str = "CanUploadToCloudClipboard";
pub const WIN_PNG_CLIPBOARD_FORMAT: &str = "PNG";

/// Marqueurs macOS pour exclure la capture des gestionnaires d'historique de presse-papiers.
/// Reference : https://nspasteboard.org/
pub const MACOS_PASTEBOARD_TRANSIENT_TYPE: &str = "org.nspasteboard.TransientType";
pub const MACOS_PASTEBOARD_CONCEALED_TYPE: &str = "org.nspasteboard.ConcealedType";

/// Nombre maximal de suffixes de collision dans une meme seconde (`-2` .. `-999`).
const MAX_COLLISION_SUFFIX: u32 = 999;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Verrou leger garantissant qu'une seule capture d'image est en vol a la fois.
#[derive(Clone, Default)]
pub struct CaptureInFlight(Arc<AtomicBool>);

impl CaptureInFlight {
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    /// Tente de reserver la capture en vol ; renvoie `None` si une capture est deja en cours.
    pub fn try_acquire(&self) -> Option<CaptureFlightGuard> {
        self.0
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| CaptureFlightGuard(Arc::clone(&self.0)))
    }
}

/// Garde RAII liberant `CaptureInFlight` des qu'elle est detruite (succes, erreur ou annulation).
pub struct CaptureFlightGuard(Arc<AtomicBool>);

impl Drop for CaptureFlightGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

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

/// Supprime le fichier temporaire avec une seconde tentative si la premiere echoue (sans exposer le chemin).
fn remove_temp_with_retry(path: &Path) {
    match fs::remove_file(path) {
        Ok(()) => return,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return,
        Err(_) => {}
    }
    std::thread::sleep(std::time::Duration::from_millis(10));
    if let Err(err) = fs::remove_file(path)
        && err.kind() != io::ErrorKind::NotFound
    {
        eprintln!("utsushi: nettoyage du fichier temporaire de capture incomplet");
    }
}

/// Variante testable permettant d'injecter une panne d'ecriture ou de forcer le repli sans lien dur.
fn save_png_atomic_with_options<F>(
    dir: &Path,
    ts: CaptureTimestamp,
    allow_hard_link: bool,
    write_fn: F,
) -> Result<String, CaptureError>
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
        let hard_link_result = if allow_hard_link {
            fs::hard_link(&tmp_path, &target)
        } else {
            Err(io::Error::new(io::ErrorKind::Unsupported, "hard link disabled"))
        };
        match hard_link_result {
            Ok(()) => {
                // `target` pointe sur le fichier complet ; supprimer le nom temporaire.
                remove_temp_with_retry(&tmp_path);
                guard.disarm();
                return Ok(filename);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) if matches!(err.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::StorageFull) => {
                return Err(classify_io_error(&err));
            }
            Err(_) => {
                // Repli pour systemes de fichiers sans liens durs (ex. FAT32/exFAT) :
                // creation exclusive atomique (`create_new(true)`), sans jamais ecraser un fichier ni un lien symbolique.
                let mut dst = match OpenOptions::new().write(true).create_new(true).open(&target) {
                    Ok(file) => file,
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(err) => return Err(classify_io_error(&err)),
                };
                let mut target_guard = TempFileGuard::new(target.clone());
                let copy_res = File::open(&tmp_path).and_then(|mut src| {
                    io::copy(&mut src, &mut dst)?;
                    dst.flush()?;
                    dst.sync_all()
                });
                drop(dst);
                match copy_res {
                    Ok(()) => {
                        target_guard.disarm();
                        remove_temp_with_retry(&tmp_path);
                        guard.disarm();
                        return Ok(filename);
                    }
                    Err(err) => {
                        drop(target_guard);
                        return Err(classify_io_error(&err));
                    }
                }
            }
        }
    }
    Err(CaptureError::WriteFailed)
}

/// Variante testable permettant d'injecter une panne d'ecriture (ex. disque plein en cours d'ecriture).
fn save_png_atomic_with_writer<F>(dir: &Path, ts: CaptureTimestamp, write_fn: F) -> Result<String, CaptureError>
where
    F: FnOnce(&mut File) -> io::Result<()>,
{
    save_png_atomic_with_options(dir, ts, true, write_fn)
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

/// Ecrit d'abord les drapeaux d'exclusion vie privee (`CanIncludeInClipboardHistory` = 0,
/// `CanUploadToCloudClipboard` = 0), puis l'image (`CF_DIB` + `PNG`) dans `writer`.
/// En cas d'echec partiel, vide le presse-papiers afin de ne jamais laisser l'image sans ses exclusions.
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
    let result = (|| {
        writer.set_data(ClipboardFormat::Registered(WIN_CLIPBOARD_HISTORY_FORMAT), &zero_dword)?;
        writer.set_data(ClipboardFormat::Registered(WIN_CLOUD_CLIPBOARD_FORMAT), &zero_dword)?;
        writer.set_data(ClipboardFormat::Dib, &dib)?;
        writer.set_data(ClipboardFormat::Registered(WIN_PNG_CLIPBOARD_FORMAT), png)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = writer.clear();
    }
    result
}

/// Code d'avertissement OSD si le dossier des captures n'a pas ete persiste (point 8).
pub fn capture_dir_save_note(saved: crate::data::Saved) -> u8 {
    match saved {
        crate::data::Saved::Written => 0,
        crate::data::Saved::NotSaved(crate::data::NotSaved::PrivateMode) => 1,
        crate::data::Saved::NotSaved(crate::data::NotSaved::FaultyFile) | crate::data::Saved::Failed => 2,
    }
}

/// Issue de l'enregistrement d'une capture hors du fil d'interface.
pub enum CaptureSaveOutcome {
    Saved(OsdMessage),
    FolderMissing(Capture),
    Error(OsdMessage),
}

/// Lance l'encodage PNG et l'enregistrement atomique hors du fil d'interface (critere 8).
/// Si le dossier disparait entre-temps, renvoie `CaptureSaveOutcome::FolderMissing(capture)` afin que l'interface
/// propose un autre dossier sans perdre l'image capturee.
pub fn spawn_capture_save<F>(capture: Capture, dir: PathBuf, note: u8, on_done: F)
where
    F: FnOnce(CaptureSaveOutcome) + Send + 'static,
{
    let _ = std::thread::Builder::new().name("utsushi-capture".into()).spawn(move || {
        let outcome = match encode_bgra_to_png(capture.width, capture.height, &capture.bgra)
            .and_then(|png| save_png_atomic(&dir, current_local_timestamp(), &png))
        {
            Ok(name) => CaptureSaveOutcome::Saved(OsdMessage::CaptureSaved { name, note }),
            Err(CaptureError::FolderMissing) => CaptureSaveOutcome::FolderMissing(capture),
            Err(err) => CaptureSaveOutcome::Error(OsdMessage::CaptureError(err.to_osd_kind())),
        };
        on_done(outcome);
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
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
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
            if pixel_format != GUID_WICPixelFormat32bppBGRA {
                return Err(CaptureError::EncodeFailed);
            }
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
        // SAFETY: hglobal est un HGLOBAL valide ; on borne `len` par la taille reelle du bloc.
        let global_size = unsafe { GlobalSize(hglobal) };
        if global_size == 0 || len > global_size {
            return Err(CaptureError::EncodeFailed);
        }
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
        let parse_u16 = |range: std::ops::Range<usize>| std::str::from_utf8(&bytes[range]).ok()?.parse::<u16>().ok();
        let parse_u8 = |range: std::ops::Range<usize>| std::str::from_utf8(&bytes[range]).ok()?.parse::<u8>().ok();
        if let (Some(year), Some(month), Some(day), Some(hour), Some(minute), Some(second)) =
            (parse_u16(0..4), parse_u8(4..6), parse_u8(6..8), parse_u8(8..10), parse_u8(10..12), parse_u8(12..14))
        {
            return CaptureTimestamp { year, month, day, hour, minute, second };
        }
    }
    CaptureTimestamp { year: 1970, month: 1, day: 1, hour: 0, minute: 0, second: 0 }
}

/// Convertit `bgra` (serre, `width * 4` octets par ligne) en RGBA ligne par ligne dans `dst` en respectant
/// `dst_bytes_per_row` (qui peut inclure du bourrage d'alignement AppKit). Refuse toute geometrie incoherente
/// pour ne jamais depasser le tampon.
#[cfg(any(target_os = "macos", test))]
fn copy_bgra_to_rgba_rows(
    bgra: &[u8],
    width: u32,
    height: u32,
    dst: &mut [u8],
    dst_bytes_per_row: usize,
) -> Result<(), CaptureError> {
    validate_bgra_buffer(width, height, bgra)?;
    let row_bytes = (width as usize).checked_mul(4).ok_or(CaptureError::InvalidDimensions)?;
    let rows = height as usize;
    if dst_bytes_per_row < row_bytes {
        return Err(CaptureError::EncodeFailed);
    }
    let required_dst = dst_bytes_per_row.checked_mul(rows).ok_or(CaptureError::EncodeFailed)?;
    if dst.len() < required_dst {
        return Err(CaptureError::EncodeFailed);
    }
    for y in 0..rows {
        let src_row = &bgra[y * row_bytes..(y + 1) * row_bytes];
        let dst_row = &mut dst[y * dst_bytes_per_row..y * dst_bytes_per_row + row_bytes];
        for (src_px, dst_px) in src_row.as_chunks::<4>().0.iter().zip(dst_row.as_chunks_mut::<4>().0.iter_mut()) {
            dst_px[0] = src_px[2];
            dst_px[1] = src_px[1];
            dst_px[2] = src_px[0];
            dst_px[3] = src_px[3];
        }
    }
    Ok(())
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

    // SAFETY: `rep` alloue directement son tampon RGBA (`planes: null_mut()`) aux dimensions validees `w x h`.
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

    let actual_w = rep.pixelsWide();
    let actual_h = rep.pixelsHigh();
    let actual_bpr = rep.bytesPerRow();
    if actual_w != w || actual_h != h || actual_bpr < bytes_per_row {
        return Err(CaptureError::EncodeFailed);
    }
    let dst_stride = usize::try_from(actual_bpr).map_err(|_| CaptureError::EncodeFailed)?;
    let rows = usize::try_from(actual_h).map_err(|_| CaptureError::EncodeFailed)?;
    let dst_len = dst_stride.checked_mul(rows).ok_or(CaptureError::EncodeFailed)?;

    // Convertit BGRA -> RGBA ligne par ligne dans le tampon interne de `rep` en respectant `bytesPerRow`.
    // SAFETY: `rep` a valide `pixelsWide == w`, `pixelsHigh == h` et `bytesPerRow == dst_stride >= w * 4` ;
    // `bitmapData()` pointe vers au moins `dst_stride * rows` octets valides.
    unsafe {
        let dst = rep.bitmapData();
        if dst.is_null() {
            return Err(CaptureError::EncodeFailed);
        }
        let dst_slice = std::slice::from_raw_parts_mut(dst, dst_len);
        copy_bgra_to_rgba_rows(bgra, width, height, dst_slice, dst_stride)?;
    }

    let props = NSDictionary::new();
    // SAFETY: representationUsingType_properties est un appel AppKit standard sur un NSBitmapImageRep valide.
    let data = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &props) }
        .ok_or(CaptureError::EncodeFailed)?;
    Ok(data.to_vec())
}

#[cfg(target_os = "macos")]
pub fn copy_capture_to_system_clipboard(capture: &Capture) -> Result<(), CaptureError> {
    use objc2_app_kit::{NSPasteboard, NSPasteboardContentsOptions, NSPasteboardTypePNG};
    use objc2_foundation::{NSData, NSString};

    let png = encode_bgra_to_png(capture.width, capture.height, &capture.bgra)?;
    let pasteboard = NSPasteboard::generalPasteboard();
    // Limite la copie a cet appareil (desactive Universal Clipboard) :
    // https://developer.apple.com/documentation/appkit/nspasteboard/preparefornewcontents(with:)
    // https://developer.apple.com/documentation/appkit/nspasteboard/contentsoptions/currenthostonly
    pasteboard.prepareForNewContentsWithOptions(NSPasteboardContentsOptions::CurrentHostOnly);

    // Pose les marqueurs d'exclusion d'historique AVANT l'image (https://nspasteboard.org/).
    let empty = NSData::new();
    let transient = NSString::from_str(MACOS_PASTEBOARD_TRANSIENT_TYPE);
    let concealed = NSString::from_str(MACOS_PASTEBOARD_CONCEALED_TYPE);
    let data = NSData::with_bytes(&png);

    let ok_transient = pasteboard.setData_forType(Some(&empty), &transient);
    let ok_concealed = ok_transient && pasteboard.setData_forType(Some(&empty), &concealed);
    // SAFETY: NSPasteboardTypePNG est une constante AppKit valide.
    let ok_png = ok_concealed && pasteboard.setData_forType(Some(&data), unsafe { NSPasteboardTypePNG });
    if !ok_png {
        pasteboard.clearContents();
        return Err(CaptureError::ClipboardFailed);
    }
    Ok(())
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
        clear_count: usize,
        fail_on_write: Option<usize>,
        write_calls: usize,
        entries: Vec<(String, Vec<u8>)>,
    }

    impl MockClipboard {
        fn new() -> Self {
            Self { cleared: false, clear_count: 0, fail_on_write: None, write_calls: 0, entries: Vec::new() }
        }

        fn failing_at(step: usize) -> Self {
            Self { cleared: false, clear_count: 0, fail_on_write: Some(step), write_calls: 0, entries: Vec::new() }
        }
    }

    impl ClipboardWriter for MockClipboard {
        fn clear(&mut self) -> Result<(), CaptureError> {
            self.cleared = true;
            self.clear_count += 1;
            self.entries.clear();
            Ok(())
        }

        fn set_data(&mut self, format: ClipboardFormat<'_>, bytes: &[u8]) -> Result<(), CaptureError> {
            self.write_calls += 1;
            if self.fail_on_write == Some(self.write_calls) {
                return Err(CaptureError::ClipboardFailed);
            }
            let key = match format {
                ClipboardFormat::Dib => "CF_DIB".to_string(),
                ClipboardFormat::Registered(name) => name.to_string(),
            };
            self.entries.push((key, bytes.to_vec()));
            Ok(())
        }
    }

    #[test]
    fn criteres_5_et_6_payload_presse_papiers_avec_exclusions_windows_avant_image() {
        let bgra: [u8; 16] = [
            10, 20, 30, 255, // ligne 0 (haut)
            40, 50, 60, 255, 70, 80, 90, 255, // ligne 1 (bas)
            100, 110, 120, 255,
        ];
        let png = encode_bgra_to_png(2, 2, &bgra).expect("PNG");
        let mut mock = MockClipboard::new();
        write_image_payload_to_clipboard(&mut mock, 2, 2, &bgra, &png).expect("clipboard payload");

        assert!(mock.cleared);
        let keys: Vec<&str> = mock.entries.iter().map(|(k, _)| k.as_str()).collect();
        // Point 1 : exclusions posees AVANT CF_DIB et PNG.
        assert_eq!(
            keys,
            vec![WIN_CLIPBOARD_HISTORY_FORMAT, WIN_CLOUD_CLIPBOARD_FORMAT, "CF_DIB", WIN_PNG_CLIPBOARD_FORMAT]
        );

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
    fn point_1_echec_partiel_presse_papiers_vide_tout_jamais_d_image_sans_exclusions() {
        let bgra: [u8; 16] = [255; 16];
        let png = encode_bgra_to_png(2, 2, &bgra).expect("PNG");
        for fail_step in 1..=4 {
            let mut mock = MockClipboard::failing_at(fail_step);
            let err = write_image_payload_to_clipboard(&mut mock, 2, 2, &bgra, &png).unwrap_err();
            assert_eq!(err, CaptureError::ClipboardFailed, "etape {fail_step}");
            assert!(
                mock.entries.is_empty(),
                "presse-papiers doit etre vide apres echec a l'etape {fail_step} : {:?}",
                mock.entries
            );
            assert!(mock.clear_count >= 2, "EmptyClipboard doit etre rappele apres echec a l'etape {fail_step}");
        }
    }

    #[test]
    fn point_5_une_seule_capture_en_vol_a_la_fois() {
        let in_flight = CaptureInFlight::new();
        let guard = in_flight.try_acquire().expect("premiere capture acceptee");
        assert!(in_flight.try_acquire().is_none(), "seconde capture simultanee ignoree");
        drop(guard);
        let guard2 = in_flight.try_acquire().expect("capture suivante acceptee apres liberation");
        drop(guard2);
    }

    #[test]
    fn point_6_repli_sans_lien_dur_creation_exclusive_sans_ecrasement() {
        let dir = test_dir("fallback-exclusive");
        let n1 = save_png_atomic_with_options(&dir, sample_ts(), false, |f| {
            f.write_all(b"PNG-A")?;
            f.flush()
        })
        .expect("premiere capture sans lien dur");
        let n2 = save_png_atomic_with_options(&dir, sample_ts(), false, |f| {
            f.write_all(b"PNG-B")?;
            f.flush()
        })
        .expect("seconde capture sans lien dur");
        assert_eq!(n1, "utsushi-capture-20261229-143012.png");
        assert_eq!(n2, "utsushi-capture-20261229-143012-2.png");
        assert_eq!(fs::read(dir.join(&n1)).unwrap(), b"PNG-A");
        assert_eq!(fs::read(dir.join(&n2)).unwrap(), b"PNG-B");
        // Aucun fichier .tmp ne doit rester.
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "aucun .tmp restant : {leftovers:?}");
        let _ = fs::remove_dir_all(&dir);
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
        spawn_capture_save(cap, dir.clone(), 0, move |outcome| {
            let _ = tx.send((std::thread::current().id(), outcome));
        });
        let (worker_tid, outcome) = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("reponse capture");
        assert_ne!(worker_tid, caller_tid, "encodage doit tourner hors du fil d'interface");
        assert!(matches!(outcome, CaptureSaveOutcome::Saved(OsdMessage::CaptureSaved { note: 0, .. })));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn point_3_et_8_capture_d_abord_puis_choix_dossier_et_avertissement_non_retenu() {
        let dir = test_dir("capture-first");
        let mut active_frame = Capture { width: 2, height: 2, bgra: [0, 0, 255, 255].repeat(4) };
        let captured = active_frame.clone();
        // La video change pendant que l'utilisateur choisit son dossier : l'image capturee ne change pas.
        active_frame.bgra = [255, 0, 0, 255].repeat(4);

        let decision = resolve_capture_folder(None, || Some(dir.clone()));
        let chosen = match decision {
            CaptureFolderDecision::ChosenAndRemember(d) => d,
            other => panic!("attendu ChosenAndRemember, recu {other:?}"),
        };
        let png_first = encode_bgra_to_png(captured.width, captured.height, &captured.bgra).unwrap();
        let png_later = encode_bgra_to_png(active_frame.width, active_frame.height, &active_frame.bgra).unwrap();
        assert_ne!(png_first, png_later);

        let name = save_png_atomic(&chosen, sample_ts(), &png_first).unwrap();
        assert_eq!(fs::read(chosen.join(&name)).unwrap(), png_first);

        // Point 8 : codes d'avertissement pour set_capture_dir.
        assert_eq!(capture_dir_save_note(crate::data::Saved::Written), 0);
        assert_eq!(capture_dir_save_note(crate::data::Saved::NotSaved(crate::data::NotSaved::PrivateMode)), 1);
        assert_eq!(capture_dir_save_note(crate::data::Saved::NotSaved(crate::data::NotSaved::FaultyFile)), 2);
        assert_eq!(capture_dir_save_note(crate::data::Saved::Failed), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn critere_9_nom_neutre_sans_titre_ni_chemin() {
        let name = capture_filename(sample_ts(), None);
        assert_eq!(name, "utsushi-capture-20261229-143012.png");
    }

    #[test]
    fn point_5_spawn_capture_save_dossier_manquant_renvoie_folder_missing_avec_image_intacte() {
        // Cas 1 : dossier qui n'existe pas.
        let missing = std::env::temp_dir().join(format!("ZZ-TEST-utsushi-capture-missing-{}", std::process::id()));
        let _ = fs::remove_dir_all(&missing);
        let original_pixels = vec![10u8, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255];
        let cap = Capture { width: 2, height: 2, bgra: original_pixels.clone() };
        let (tx, rx) = std::sync::mpsc::channel();
        spawn_capture_save(cap, missing, 0, move |outcome| {
            let _ = tx.send(outcome);
        });
        let outcome = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("reponse capture");
        let recovered = match outcome {
            CaptureSaveOutcome::FolderMissing(c) => c,
            CaptureSaveOutcome::Saved(_) => panic!("attendu FolderMissing, recu Saved"),
            CaptureSaveOutcome::Error(msg) => panic!("attendu FolderMissing, recu Error({msg:?})"),
        };
        assert_eq!(recovered.width, 2);
        assert_eq!(recovered.height, 2);
        assert_eq!(recovered.bgra, original_pixels, "l'image capturee doit rester intacte");

        // Cas 2 : dossier supprime entre-temps, puis nouvel enregistrement dans un dossier valide.
        let vanished = test_dir("vanished");
        fs::remove_dir_all(&vanished).unwrap();
        let (tx2, rx2) = std::sync::mpsc::channel();
        spawn_capture_save(recovered, vanished, 0, move |outcome| {
            let _ = tx2.send(outcome);
        });
        let recovered2 = match rx2.recv_timeout(std::time::Duration::from_secs(5)).expect("reponse 2") {
            CaptureSaveOutcome::FolderMissing(c) => c,
            _ => panic!("attendu FolderMissing apres suppression du dossier"),
        };

        let replacement = test_dir("replacement");
        let (tx3, rx3) = std::sync::mpsc::channel();
        spawn_capture_save(recovered2, replacement.clone(), 0, move |outcome| {
            let _ = tx3.send(outcome);
        });
        let outcome3 = rx3.recv_timeout(std::time::Duration::from_secs(5)).expect("reponse 3");
        match outcome3 {
            CaptureSaveOutcome::Saved(OsdMessage::CaptureSaved { name, note: 0 }) => {
                assert!(replacement.join(&name).is_file(), "le PNG doit etre ecrit dans le nouveau dossier");
            }
            _ => panic!("attendu Saved apres choix d'un nouveau dossier"),
        }
        let _ = fs::remove_dir_all(&replacement);
    }

    #[test]
    fn point_4_copy_bgra_to_rgba_rows_respecte_bytes_per_row_et_refuse_depassement() {
        // 2x2 pixels BGRA : ligne 0 = [B=1,G=2,R=3,A=4], [5,6,7,8] ; ligne 1 = [9,10,11,12], [13,14,15,16]
        let bgra: [u8; 16] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        // bytesPerRow = 12 (> width * 4 = 8 : 4 octets de bourrage par ligne).
        let mut dst = vec![0xAAu8; 24];
        copy_bgra_to_rgba_rows(&bgra, 2, 2, &mut dst, 12).expect("copie ligne par ligne avec bourrage");
        assert_eq!(&dst[0..8], &[3, 2, 1, 4, 7, 6, 5, 8]);
        assert_eq!(&dst[8..12], &[0xAA, 0xAA, 0xAA, 0xAA], "bourrage ligne 0 non ecrase");
        assert_eq!(&dst[12..20], &[11, 10, 9, 12, 15, 14, 13, 16]);
        assert_eq!(&dst[20..24], &[0xAA, 0xAA, 0xAA, 0xAA], "bourrage ligne 1 non ecrase");

        // bytesPerRow < width * 4 : erreur propre, jamais de depassement.
        let mut small = vec![0u8; 16];
        assert_eq!(copy_bgra_to_rgba_rows(&bgra, 2, 2, &mut small, 4), Err(CaptureError::EncodeFailed));
        // Tampon destination trop court pour bytesPerRow * height : erreur propre.
        let mut short_dst = vec![0u8; 20];
        assert_eq!(copy_bgra_to_rgba_rows(&bgra, 2, 2, &mut short_dst, 12), Err(CaptureError::EncodeFailed));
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
