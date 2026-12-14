//! `IStream` en lecture seule sur une poignee de fichier deja ouverte (jamais un chemin).
//! Repris de `crates/utsushi-media/src/handle_stream.rs` pour le micro-spike D10.0.

#![allow(clippy::not_unsafe_ptr_arg_deref, reason = "signatures imposees par les traits COM de windows-core")]

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{
    CloseHandle, E_NOTIMPL, E_POINTER, ERROR_HANDLE_EOF, HANDLE, STG_E_ACCESSDENIED, STG_E_INVALIDFUNCTION,
};
use windows::Win32::Storage::FileSystem::{GetFileSizeEx, ReadFile};
use windows::Win32::System::Com::{
    ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG, STATSTG, STGC, STGTY_STREAM, STREAM_SEEK,
    STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET,
};
use windows::Win32::System::IO::OVERLAPPED;
use windows::core::HRESULT;
use windows_core::implement;

#[derive(Debug)]
pub struct OwnedFile(HANDLE);

// SAFETY : poignee de fichier lue uniquement avec un decalage explicite (`OVERLAPPED`), aucun etat partage.
unsafe impl Send for OwnedFile {}
// SAFETY : voir ci-dessus.
unsafe impl Sync for OwnedFile {}

impl OwnedFile {
    pub fn new(handle: HANDLE) -> Arc<Self> {
        Arc::new(Self(handle))
    }

    pub fn size(&self) -> windows::core::Result<u64> {
        let mut size = 0i64;
        // SAFETY : `self.0` est une poignee valide possedee par `self` ; `size` est local.
        unsafe { GetFileSizeEx(self.0, &mut size)? };
        Ok(size as u64)
    }

    pub fn read_at(&self, offset: u64, buf: &mut [u8]) -> windows::core::Result<u32> {
        let mut overlapped = OVERLAPPED::default();
        overlapped.Anonymous.Anonymous.Offset = offset as u32;
        overlapped.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
        let mut done = 0u32;
        // SAFETY : `buf` et `overlapped` vivent pendant tout l'appel synchrone `ReadFile`.
        let res = unsafe { ReadFile(self.0, Some(buf), Some(&mut done), Some(&mut overlapped)) };
        match res {
            Ok(()) => Ok(done),
            Err(e) if e.code() == ERROR_HANDLE_EOF.to_hresult() => Ok(0),
            Err(e) => Err(e),
        }
    }
}

impl Drop for OwnedFile {
    fn drop(&mut self) {
        // SAFETY : poignee possedee uniquement par `OwnedFile`.
        unsafe { CloseHandle(self.0).ok() };
    }
}

static LIVE_STREAMS: AtomicUsize = AtomicUsize::new(0);

#[implement(IStream)]
pub struct HandleStream {
    file: Arc<OwnedFile>,
    pos: Mutex<u64>,
}

impl HandleStream {
    pub fn into_istream(file: Arc<OwnedFile>) -> IStream {
        LIVE_STREAMS.fetch_add(1, Ordering::Relaxed);
        Self { file, pos: Mutex::new(0) }.into()
    }

    pub fn live_count() -> usize {
        LIVE_STREAMS.load(Ordering::Relaxed)
    }
}

impl Drop for HandleStream {
    fn drop(&mut self) {
        LIVE_STREAMS.fetch_sub(1, Ordering::Relaxed);
    }
}

impl ISequentialStream_Impl for HandleStream_Impl {
    fn Read(&self, pv: *mut c_void, cb: u32, pcbread: *mut u32) -> HRESULT {
        if pv.is_null() {
            return E_POINTER;
        }
        let mut pos = self.pos.lock().unwrap_or_else(|p| p.into_inner());
        // SAFETY : COM garantit un tampon valide de `cb` octets.
        let buf = unsafe { std::slice::from_raw_parts_mut(pv.cast::<u8>(), cb as usize) };
        match self.file.read_at(*pos, buf) {
            Ok(done) => {
                *pos = pos.saturating_add(u64::from(done));
                if !pcbread.is_null() {
                    // SAFETY : pointeur de sortie valide fourni par l'appelant COM.
                    unsafe { *pcbread = done };
                }
                HRESULT(0)
            }
            Err(e) => e.code(),
        }
    }

    fn Write(&self, _pv: *const c_void, _cb: u32, _pcbwritten: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for HandleStream_Impl {
    fn Seek(&self, dlibmove: i64, dworigin: STREAM_SEEK, plibnewposition: *mut u64) -> windows::core::Result<()> {
        let size = self.file.size()?;
        let mut pos = self.pos.lock().unwrap_or_else(|p| p.into_inner());
        let base: i128 = match dworigin {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => i128::from(*pos),
            STREAM_SEEK_END => i128::from(size),
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        let target = base + i128::from(dlibmove);
        if target < 0 || target > i128::from(u64::MAX) {
            return Err(STG_E_INVALIDFUNCTION.into());
        }
        *pos = target as u64;
        if !plibnewposition.is_null() {
            // SAFETY : pointeur de sortie valide fourni par l'appelant COM.
            unsafe { *plibnewposition = *pos };
        }
        Ok(())
    }

    fn SetSize(&self, _libnewsize: u64) -> windows::core::Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }

    fn CopyTo(
        &self,
        _pstm: windows_core::Ref<'_, IStream>,
        _cb: u64,
        _pcbread: *mut u64,
        _pcbwritten: *mut u64,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Commit(&self, _grfcommitflags: &STGC) -> windows::core::Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }

    fn Revert(&self) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn LockRegion(&self, _liboffset: u64, _cb: u64, _dwlocktype: &LOCKTYPE) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn UnlockRegion(&self, _liboffset: u64, _cb: u64, _dwlocktype: u32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Stat(&self, pstatstg: *mut STATSTG, _grfstatflag: &STATFLAG) -> windows::core::Result<()> {
        if pstatstg.is_null() {
            return Err(E_POINTER.into());
        }
        let size = self.file.size()?;
        // SAFETY : pointeur de sortie valide fourni par l'appelant COM.
        unsafe {
            *pstatstg = STATSTG { r#type: STGTY_STREAM.0 as u32, cbSize: size, ..Default::default() };
        }
        Ok(())
    }

    fn Clone(&self) -> windows::core::Result<IStream> {
        let cur = *self.pos.lock().unwrap_or_else(|p| p.into_inner());
        LIVE_STREAMS.fetch_add(1, Ordering::Relaxed);
        Ok(HandleStream { file: Arc::clone(&self.file), pos: Mutex::new(cur) }.into())
    }
}
