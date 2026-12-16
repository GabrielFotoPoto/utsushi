//! `IStream` en lecture seule construit sur une poignée de fichier déjà ouverte (jamais un chemin).
//! Media Foundation l'enveloppe ensuite dans un `IMFByteStream` (`MFCreateMFByteStreamOnStreamEx`).
//! Porté du micro-spike 1.2a (`spikes/s12a-poignee/src/handle_stream.rs`, C38 : go).
//! Seul module avec de l'`unsafe` autour de `ReadFile` ; chaque bloc dit pourquoi il est sûr.

#![allow(clippy::not_unsafe_ptr_arg_deref, reason = "signatures imposées par les traits COM de windows-core")]

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle, RawHandle};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use utsushi_ipc::ErrorCode;
use utsushi_process::child_side;
use windows::Win32::Foundation::{
    CloseHandle, E_NOTIMPL, E_POINTER, ERROR_HANDLE_EOF, HANDLE, STG_E_ACCESSDENIED, STG_E_INVALIDFUNCTION,
};
use windows::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileSizeEx, GetFileType, ReadFile};
use windows::Win32::System::Com::{
    ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG, STATSTG, STGC, STGTY_STREAM, STREAM_SEEK,
    STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET,
};
use windows::Win32::System::IO::OVERLAPPED;
use windows::core::HRESULT;
use windows_core::implement;

use crate::error::{Fail, Stage};

/// Poignée possédée ; partagée entre un flux et ses clones (chacun a sa propre position).
#[derive(Debug)]
pub struct OwnedFile(HANDLE);

// SAFETY : une poignee est un identifiant d'objet noyau, utilisable depuis tout fil ; `read_at` fournit
// toujours un decalage explicite (`ReadFile` + `OVERLAPPED`), donc aucune lecture de `OwnedFile` ne depend
// de `CurrentByteOffset`. En revanche `ReadFile` + `OVERLAPPED` sur poignee synchrone met quand meme a jour
// `CurrentByteOffset` du `FILE_OBJECT` : chaque processus fils doit recevoir son propre `FILE_OBJECT`
// independant (via `ReOpenFile` dans `utsushi-process`).
unsafe impl Send for OwnedFile {}
// SAFETY : voir ci-dessus, aucune lecture de `OwnedFile` ne depend de `CurrentByteOffset`.
unsafe impl Sync for OwnedFile {}

impl OwnedFile {
    /// Prend possession de `handle` (poignée de fichier synchrone, droit `FILE_READ_DATA` au moins).
    pub fn new(handle: HANDLE) -> Arc<Self> {
        Arc::new(Self(handle))
    }

    /// Adopte la poignée dont le principal a donné la valeur (`Open`, déjà dupliquée dans ce processus).
    /// Un seul point de vérité : `utsushi_process::child_side::take_handed_file` refuse une valeur qui n'est pas un
    /// fichier sur disque, l'entrée, la sortie et l'erreur standard, et toute seconde adoption (`OpenFailed`) : une
    /// valeur quelconque ne doit jamais faire fermer ou lire un tube, un événement ou une texture de ce processus.
    pub fn adopt(value: u64) -> Result<Arc<Self>, Fail> {
        let file = child_side::take_handed_file(value)
            .map_err(|_| Fail::new(ErrorCode::OpenFailed, "handle refused by take_handed_file"))?;
        let file = OwnedFile::new(HANDLE(file.into_raw_handle()));
        file.size().map_err(|e| Fail::from_windows(Stage::OpenReader, "file size", &e))?;
        Ok(file)
    }

    pub fn size(&self) -> windows::core::Result<u64> {
        let mut size = 0i64;
        // SAFETY : `self.0` est une poignée valide possédée par `self` ; `size` est local.
        unsafe { GetFileSizeEx(self.0, &mut size)? };
        Ok(size as u64)
    }

    /// Lit a un decalage absolu explicite (`ReadFile` + `OVERLAPPED` : met a jour `CurrentByteOffset` du
    /// `FILE_OBJECT`, mais nos lectures ne s'en servent pas ; plusieurs flux sur ce `OwnedFile` restent possibles).
    pub fn read_at(&self, offset: u64, buf: &mut [u8]) -> windows::core::Result<u32> {
        let mut overlapped = OVERLAPPED::default();
        overlapped.Anonymous.Anonymous.Offset = offset as u32;
        overlapped.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
        let mut done = 0u32;
        // SAFETY : `buf` est une tranche valide pour toute la durée de l'appel ; la poignée est synchrone, donc
        // `ReadFile` n'est pas asynchrone et `overlapped` (qui ne sert qu'à donner le décalage) vit assez longtemps.
        let result = unsafe { ReadFile(self.0, Some(buf), Some(&mut done), Some(&mut overlapped)) };
        match result {
            Ok(()) => Ok(done),
            Err(e) if e.code() == ERROR_HANDLE_EOF.to_hresult() => Ok(0),
            Err(e) => Err(e),
        }
    }
}

impl Drop for OwnedFile {
    fn drop(&mut self) {
        // SAFETY : la poignée nous appartient et n'est fermée qu'ici.
        unsafe { CloseHandle(self.0).ok() };
    }
}

/// Une poignée de tube du canal de paquets v1 ne s'adopte qu'une seule fois par processus.
static PIPE_TAKEN: AtomicBool = AtomicBool::new(false);

/// Adopte la poignée de tube du canal de paquets v1 dupliquée par le principal dans `Open` (`--packet-ipc`).
/// Mêmes gardes que `utsushi_process::child_side::take_handed_file` : refuse 0, `usize::MAX`, les flux
/// standard (`stdin`/`stdout`/`stderr`), toute poignée qui n'est pas un tube (`FILE_TYPE_PIPE`), et toute
/// seconde adoption (`OpenFailed`).
pub fn take_handed_pipe(value: u64) -> Result<File, Fail> {
    let refused = || Fail::new(ErrorCode::OpenFailed, "pipe handle refused");
    let raw = usize::try_from(value).map_err(|_| refused())?;
    let handle = raw as RawHandle;
    let standard = [io::stdin().as_raw_handle(), io::stdout().as_raw_handle(), io::stderr().as_raw_handle()];
    if raw == 0 || raw == usize::MAX || standard.contains(&handle) {
        return Err(refused());
    }
    // SAFETY : `GetFileType` n'a pas d'effet de bord et renvoie `FILE_TYPE_UNKNOWN` si la poignée n'est pas ouverte.
    if unsafe { GetFileType(HANDLE(handle)) } != FILE_TYPE_PIPE {
        return Err(refused());
    }
    if PIPE_TAKEN.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return Err(refused());
    }
    // SAFETY : poignée de tube valide de ce processus, dupliquée pour nous seuls par le principal ; le garde
    // `PIPE_TAKEN` garantit une prise de possession unique, fermée au `Drop` de `File`.
    Ok(unsafe { File::from_raw_handle(handle) })
}

/// Flux vivants : révèle une fuite de références COM de notre côté (après fermeture du lecteur, doit valoir 0).
static LIVE_STREAMS: AtomicUsize = AtomicUsize::new(0);

pub fn live_streams() -> usize {
    LIVE_STREAMS.load(Ordering::SeqCst)
}

#[implement(IStream)]
pub struct HandleStream {
    file: Arc<OwnedFile>,
    pos: Mutex<u64>,
}

impl Drop for HandleStream {
    fn drop(&mut self) {
        LIVE_STREAMS.fetch_sub(1, Ordering::SeqCst);
    }
}

impl HandleStream {
    pub fn open(file: &Arc<OwnedFile>) -> IStream {
        LIVE_STREAMS.fetch_add(1, Ordering::SeqCst);
        HandleStream { file: Arc::clone(file), pos: Mutex::new(0) }.into()
    }
}

impl ISequentialStream_Impl for HandleStream_Impl {
    fn Read(&self, pv: *mut c_void, cb: u32, pcbread: *mut u32) -> HRESULT {
        if pv.is_null() {
            return E_POINTER;
        }
        // SAFETY : le contrat d'`ISequentialStream::Read` garantit que `pv` pointe sur `cb` octets inscriptibles.
        let buf = unsafe { std::slice::from_raw_parts_mut(pv.cast::<u8>(), cb as usize) };
        let mut pos = self.pos.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let result = self.file.read_at(*pos, buf);
        let read = *result.as_ref().unwrap_or(&0);
        *pos += u64::from(read);
        if !pcbread.is_null() {
            // SAFETY : non nul, et le contrat COM en fait un `ULONG` inscriptible.
            unsafe { *pcbread = read };
        }
        match result {
            Ok(_) => HRESULT(0),
            Err(e) => e.code(),
        }
    }

    fn Write(&self, _: *const c_void, _: u32, _: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for HandleStream_Impl {
    fn Seek(&self, dlibmove: i64, dworigin: STREAM_SEEK, plibnewposition: *mut u64) -> windows::core::Result<()> {
        let mut pos = self.pos.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let base = match dworigin {
            STREAM_SEEK_SET => 0i64,
            STREAM_SEEK_CUR => i64::try_from(*pos).map_err(|_| STG_E_INVALIDFUNCTION)?,
            STREAM_SEEK_END => i64::try_from(self.file.size()?).map_err(|_| STG_E_INVALIDFUNCTION)?,
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        let target = base.checked_add(dlibmove).filter(|t| *t >= 0).ok_or(STG_E_INVALIDFUNCTION)?;
        *pos = target as u64;
        if !plibnewposition.is_null() {
            // SAFETY : non nul, et le contrat COM en fait un `ULARGE_INTEGER` inscriptible.
            unsafe { *plibnewposition = *pos };
        }
        Ok(())
    }

    fn SetSize(&self, _: u64) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn CopyTo(&self, _: windows::core::Ref<IStream>, _: u64, _: *mut u64, _: *mut u64) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Commit(&self, _: &STGC) -> windows::core::Result<()> {
        Ok(())
    }

    fn Revert(&self) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Stat(&self, pstatstg: *mut STATSTG, _: &STATFLAG) -> windows::core::Result<()> {
        if pstatstg.is_null() {
            return Err(E_POINTER.into());
        }
        let stat = STATSTG { r#type: STGTY_STREAM.0 as u32, cbSize: self.file.size()?, ..Default::default() };
        // SAFETY : non nul, et le contrat COM en fait une `STATSTG` inscriptible (sans nom : `pwcsName` nul).
        unsafe { pstatstg.write(stat) };
        Ok(())
    }

    fn Clone(&self) -> windows::core::Result<IStream> {
        Ok(HandleStream::open(&self.file))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::os::windows::io::IntoRawHandle;

    use windows::Win32::System::Com::STATFLAG_NONAME;

    use super::*;

    /// Les tests créent des flux : celui qui les compte ne doit pas voir ceux des autres.
    static SERIAL: Mutex<()> = Mutex::new(());

    /// Fichier fictif de 1000 octets (0, 1, 2, ... modulo 256) ; renvoie la poignée en lecture, sans chemin ensuite.
    fn fixture(name: &str) -> Arc<OwnedFile> {
        let path = std::env::temp_dir().join(format!("utsushi-media-{name}-{}.bin", std::process::id()));
        let bytes: Vec<u8> = (0..1000u32).map(|i| i as u8).collect();
        std::fs::File::create(&path).unwrap().write_all(&bytes).unwrap();
        let handle = std::fs::File::open(&path).unwrap().into_raw_handle();
        std::fs::remove_file(&path).unwrap();
        OwnedFile::new(HANDLE(handle))
    }

    fn read(stream: &IStream, n: usize) -> Vec<u8> {
        let mut buf = vec![0u8; n];
        let mut got = 0u32;
        // SAFETY : `buf` est inscriptible sur `n` octets ; `got` est local.
        unsafe { stream.Read(buf.as_mut_ptr().cast(), n as u32, Some(&mut got)).ok().unwrap() };
        buf.truncate(got as usize);
        buf
    }

    #[test]
    fn given_a_stream_when_read_and_seeked_then_bytes_and_size_match() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let stream = HandleStream::open(&fixture("rw"));
        assert_eq!(read(&stream, 4), [0, 1, 2, 3]);
        let mut at = 0u64;
        // SAFETY : sortie locale.
        unsafe { stream.Seek(-2, STREAM_SEEK_END, Some(&mut at)).unwrap() };
        assert_eq!(at, 998);
        assert_eq!(read(&stream, 10), [(998 % 256) as u8, (999 % 256) as u8]);
        assert!(read(&stream, 10).is_empty(), "fin de fichier : zéro octet, pas d'erreur");
        let mut stat = STATSTG::default();
        // SAFETY : sortie locale.
        unsafe { stream.Stat(&mut stat, STATFLAG_NONAME).unwrap() };
        assert_eq!(stat.cbSize, 1000);
    }

    #[test]
    fn given_a_stream_when_written_or_seeked_before_zero_then_refused_and_clones_have_their_own_position() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let stream = HandleStream::open(&fixture("ro"));
        // SAFETY : tampon d'un octet valide ; l'écriture doit être refusée.
        let write = unsafe { stream.Write([7u8].as_ptr().cast(), 1, None) };
        assert_eq!(write, STG_E_ACCESSDENIED);
        // SAFETY : pas de sortie demandée.
        assert!(unsafe { stream.Seek(-1, STREAM_SEEK_SET, None) }.is_err());
        assert_eq!(read(&stream, 2), [0, 1]);
        // SAFETY : COM ; le clone est un nouveau flux à la position 0.
        let clone = unsafe { stream.Clone().unwrap() };
        assert_eq!(read(&clone, 2), [0, 1]);
        assert_eq!(read(&stream, 2), [2, 3]);
    }

    #[test]
    fn given_streams_dropped_when_counted_then_none_is_alive() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let file = fixture("live");
        let before = live_streams();
        let stream = HandleStream::open(&file);
        // SAFETY : COM.
        let clone = unsafe { stream.Clone().unwrap() };
        assert_eq!(live_streams(), before + 2);
        drop((stream, clone));
        assert_eq!(live_streams(), before);
    }
}
