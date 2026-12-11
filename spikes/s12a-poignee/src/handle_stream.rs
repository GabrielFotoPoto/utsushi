//! `IStream` en lecture seule construit sur une poignee de fichier deja ouverte (jamais un chemin).
//! Media Foundation l'enveloppe ensuite dans un `IMFByteStream` (`MFCreateMFByteStreamOnStreamEx`).
//! Seul module avec de l'`unsafe` autour de `ReadFile` ; chaque bloc dit pourquoi il est sur.
use crate::Res;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use windows::core::HRESULT;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_HANDLE_EOF, E_NOTIMPL, E_POINTER, HANDLE, STG_E_ACCESSDENIED, STG_E_INVALIDFUNCTION,
};
use windows::Win32::Storage::FileSystem::{GetFileSizeEx, ReadFile};
use windows::Win32::System::Com::{
    ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG, STATSTG, STGC, STGTY_STREAM, STREAM_SEEK,
    STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET,
};
use windows::Win32::System::IO::OVERLAPPED;
use windows_core::implement;

/// Poignee possedee ; partagee entre un flux et ses clones (chacun a sa propre position).
pub struct OwnedFile(HANDLE);

// SAFETY : une poignee est un identifiant d objet noyau, utilisable depuis tout fil ; nous ne lisons qu avec un decalage
// explicite (`ReadFile` + `OVERLAPPED`), donc aucun etat de position partage n est modifie.
unsafe impl Send for OwnedFile {}
unsafe impl Sync for OwnedFile {}

impl OwnedFile {
    /// Prend possession de `handle` (poignee de fichier synchrone, droit FILE_READ_DATA au moins).
    pub fn new(handle: HANDLE) -> Arc<Self> {
        Arc::new(Self(handle))
    }

    pub fn raw(&self) -> HANDLE {
        self.0
    }

    fn size(&self) -> windows::core::Result<u64> {
        let mut size = 0i64;
        // SAFETY : `self.0` est une poignee valide possedee par `self` ; `size` est local.
        unsafe { GetFileSizeEx(self.0, &mut size)? };
        Ok(size as u64)
    }

    /// Lit a un decalage absolu (pas de position partagee dans le noyau : plusieurs flux possibles).
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> windows::core::Result<u32> {
        let mut ov = OVERLAPPED::default();
        ov.Anonymous.Anonymous.Offset = offset as u32;
        ov.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
        let mut done = 0u32;
        // SAFETY : `buf` est une tranche valide pour toute la duree de l'appel ; la poignee est synchrone, donc
        // `ReadFile` n'est pas asynchrone et `ov` (qui ne sert qu'a donner le decalage) vit assez longtemps.
        let r = unsafe { ReadFile(self.0, Some(buf), Some(&mut done), Some(&mut ov)) };
        match r {
            Ok(()) => Ok(done),
            Err(e) if e.code() == ERROR_HANDLE_EOF.to_hresult() => Ok(0),
            Err(e) => Err(e),
        }
    }
}

impl Drop for OwnedFile {
    fn drop(&mut self) {
        // SAFETY : la poignee nous appartient et n'est fermee qu'ici.
        unsafe { CloseHandle(self.0).ok() };
    }
}

/// Flux vivants : revele une fuite de references COM de notre cote (apres fermeture du lecteur, doit valoir 0).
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
        let mut pos = self.pos.lock().unwrap();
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
        let mut pos = self.pos.lock().unwrap();
        let base = match dworigin {
            STREAM_SEEK_SET => 0i64,
            STREAM_SEEK_CUR => *pos as i64,
            STREAM_SEEK_END => self.file.size()? as i64,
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

/// Encapsule une poignee recue (valeur numerique transmise par le principal) en `OwnedFile`.
pub fn adopt(value: &str) -> Res<Arc<OwnedFile>> {
    let raw: usize = value.trim().parse()?;
    Ok(OwnedFile::new(HANDLE(raw as *mut c_void)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::windows::io::IntoRawHandle;
    use windows::Win32::System::Com::{STATFLAG_NONAME, STREAM_SEEK_END};

    /// Fichier fictif de 1000 octets (0, 1, 2, ... modulo 256) ; renvoie la poignee en lecture, sans chemin ensuite.
    fn fixture(name: &str) -> Arc<OwnedFile> {
        let path = std::env::temp_dir().join(format!("utsushi-s12a-{name}-{}.bin", std::process::id()));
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
    fn reads_seeks_and_stats() {
        let stream = HandleStream::open(&fixture("rw"));
        assert_eq!(read(&stream, 4), [0, 1, 2, 3]);
        let mut at = 0u64;
        // SAFETY : sortie locale.
        unsafe { stream.Seek(-2, STREAM_SEEK_END, Some(&mut at)).unwrap() };
        assert_eq!(at, 998);
        assert_eq!(read(&stream, 10), [(998 % 256) as u8, (999 % 256) as u8]);
        assert!(read(&stream, 10).is_empty(), "fin de fichier : zero octet, pas d'erreur");
        let mut stat = STATSTG::default();
        // SAFETY : sortie locale.
        unsafe { stream.Stat(&mut stat, STATFLAG_NONAME).unwrap() };
        assert_eq!(stat.cbSize, 1000);
    }

    #[test]
    fn write_and_negative_seek_are_refused_and_clones_have_their_own_position() {
        let stream = HandleStream::open(&fixture("ro"));
        // SAFETY : tampon d'un octet valide ; l'ecriture doit etre refusee.
        let write = unsafe { stream.Write([7u8].as_ptr().cast(), 1, None) };
        assert_eq!(write, STG_E_ACCESSDENIED);
        // SAFETY : pas de sortie demandee.
        assert!(unsafe { stream.Seek(-1, STREAM_SEEK_SET, None) }.is_err());
        assert_eq!(read(&stream, 2), [0, 1]);
        // SAFETY : COM ; le clone est un nouveau flux a la position 0.
        let clone = unsafe { stream.Clone().unwrap() };
        assert_eq!(read(&clone, 2), [0, 1]);
        assert_eq!(read(&stream, 2), [2, 3]);
    }
}
