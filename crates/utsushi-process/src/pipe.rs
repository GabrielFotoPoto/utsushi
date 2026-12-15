//! Tube OS nommé duplex (`FILE_FLAG_OVERLAPPED`) pour le canal de paquets v1 direct entre
//! `utsushi-analyze-child --demux-stream` et `utsushi-decode --packet-ipc` (#16, CF2d.3-4).
//!
//! Un tube nommé Windows synchrone sérialise `ReadFile` et `WriteFile` sur le même `FILE_OBJECT`
//! (un `ReadFile` bloqué empêche `WriteFile` sur la même poignée ou son clone). L'ouverture en
//! `FILE_FLAG_OVERLAPPED` avec deux événements distincts (`DuplexPipeReader` et `DuplexPipeWriter`)
//! permet au décodeur d'émettre `Hello(Decode)` et `Credit` pendant que son thread de lecture
//! attend le paquet suivant, sans aucun interblocage.

use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_HANDLE_EOF, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED,
    GENERIC_READ, GENERIC_WRITE, HANDLE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE, FILE_TYPE_PIPE, GetFileType,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent};
use windows::core::PCWSTR;

/// Taille du tampon noyau par sens pour le canal de paquets v1 (64 Kio).
const PIPE_BUFFER_BYTES: u32 = 64 * 1024;

static PIPE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Extrémité d'un tube OS duplex (`FILE_TYPE_PIPE`, `FILE_FLAG_OVERLAPPED`).
#[derive(Debug)]
pub struct DuplexPipeEnd {
    handle: OwnedHandle,
}

impl DuplexPipeEnd {
    /// Adopte une poignée déjà validée comme `FILE_TYPE_PIPE` appartenant à l'appelant.
    pub(crate) fn from_owned_pipe(handle: OwnedHandle) -> Self {
        Self { handle }
    }

    pub(crate) fn raw_handle(&self) -> HANDLE {
        HANDLE(self.handle.as_raw_handle())
    }

    /// Vérifie que la poignée sous-jacente est bien un tube OS (`FILE_TYPE_PIPE`).
    pub fn is_pipe(&self) -> bool {
        // SAFETY : `GetFileType` est en lecture seule sur une poignée détenue par `self`.
        unsafe { GetFileType(self.raw_handle()) == FILE_TYPE_PIPE }
    }

    /// Sépare l'extrémité duplex en un lecteur et un écrivain indépendants (utilisables en parallèle
    /// depuis deux threads sans interblocage grâce à `FILE_FLAG_OVERLAPPED`).
    pub fn split(self) -> io::Result<(DuplexPipeReader, DuplexPipeWriter)> {
        let read_event = create_manual_reset_event()?;
        let write_event = create_manual_reset_event()?;
        let shared = Arc::new(self.handle);
        Ok((
            DuplexPipeReader { handle: Arc::clone(&shared), event: read_event },
            DuplexPipeWriter { handle: shared, event: write_event },
        ))
    }
}

/// Lecteur synchrone sur un tube OS duplex `FILE_FLAG_OVERLAPPED`.
#[derive(Debug)]
pub struct DuplexPipeReader {
    handle: Arc<OwnedHandle>,
    event: OwnedHandle,
}

/// Écrivain synchrone sur un tube OS duplex `FILE_FLAG_OVERLAPPED`.
#[derive(Debug)]
pub struct DuplexPipeWriter {
    handle: Arc<OwnedHandle>,
    event: OwnedHandle,
}

fn create_manual_reset_event() -> io::Result<OwnedHandle> {
    // SAFETY : création d'un événement anonyme manuel-reset non signalé ; propriété transférée à `OwnedHandle`.
    let raw = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map_err(io::Error::from)?;
    Ok(unsafe { OwnedHandle::from_raw_handle(raw.0) })
}

fn is_eof_win32(err: &windows::core::Error) -> bool {
    let code = err.code();
    code == ERROR_BROKEN_PIPE.to_hresult()
        || code == ERROR_PIPE_NOT_CONNECTED.to_hresult()
        || code == ERROR_HANDLE_EOF.to_hresult()
}

impl Read for DuplexPipeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let len = u32::try_from(buf.len()).unwrap_or(u32::MAX) as usize;
        let pipe = HANDLE(self.handle.as_raw_handle());
        let ev = HANDLE(self.event.as_raw_handle());
        // SAFETY : `ev` appartient à `self` et n'est utilisé que par cette méthode `&mut self`.
        unsafe { ResetEvent(ev) }.map_err(io::Error::from)?;
        let mut ov = OVERLAPPED { hEvent: ev, ..Default::default() };
        // SAFETY : `buf[..len]` et `ov` vivent jusqu'au retour de `GetOverlappedResult(..., true)`.
        let res = unsafe { ReadFile(pipe, Some(&mut buf[..len]), None, Some(&mut ov)) };
        let mut transferred = 0u32;
        match res {
            Ok(()) => {
                // SAFETY : l'opération vient de réussir ; `GetOverlappedResult` lit le nombre d'octets transférés.
                unsafe { GetOverlappedResult(pipe, &ov, &mut transferred, true) }.map_err(io::Error::from)?;
                Ok(transferred as usize)
            }
            Err(err) if err.code() == ERROR_IO_PENDING.to_hresult() => {
                // SAFETY : attente synchrone de la fin de l'I/O avant de libérer `buf` et `ov`.
                match unsafe { GetOverlappedResult(pipe, &ov, &mut transferred, true) } {
                    Ok(()) => Ok(transferred as usize),
                    Err(e) if is_eof_win32(&e) => Ok(0),
                    Err(e) => Err(io::Error::from(e)),
                }
            }
            Err(err) if is_eof_win32(&err) => Ok(0),
            Err(err) => Err(io::Error::from(err)),
        }
    }
}

impl Write for DuplexPipeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let len = u32::try_from(buf.len()).unwrap_or(u32::MAX) as usize;
        let pipe = HANDLE(self.handle.as_raw_handle());
        let ev = HANDLE(self.event.as_raw_handle());
        // SAFETY : `ev` appartient à `self` et n'est utilisé que par cette méthode `&mut self`.
        unsafe { ResetEvent(ev) }.map_err(io::Error::from)?;
        let mut ov = OVERLAPPED { hEvent: ev, ..Default::default() };
        // SAFETY : `buf[..len]` et `ov` vivent jusqu'au retour de `GetOverlappedResult(..., true)`.
        let res = unsafe { WriteFile(pipe, Some(&buf[..len]), None, Some(&mut ov)) };
        let mut transferred = 0u32;
        match res {
            Ok(()) => {
                // SAFETY : l'opération vient de réussir ; `GetOverlappedResult` lit le nombre d'octets écrits.
                unsafe { GetOverlappedResult(pipe, &ov, &mut transferred, true) }.map_err(io::Error::from)?;
                Ok(transferred as usize)
            }
            Err(err) if err.code() == ERROR_IO_PENDING.to_hresult() => {
                // SAFETY : attente synchrone de la fin de l'I/O avant de libérer `buf` et `ov`.
                unsafe { GetOverlappedResult(pipe, &ov, &mut transferred, true) }.map_err(io::Error::from)?;
                Ok(transferred as usize)
            }
            Err(err) => Err(io::Error::from(err)),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Crée une paire de poignées connectées sur un tube nommé duplex unique (`nMaxInstances = 1`,
/// `FILE_FLAG_FIRST_PIPE_INSTANCE`, `FILE_FLAG_OVERLAPPED`).
///
/// L'instance unique est connectée immédiatement avant le retour : aucun autre processus ne peut
/// se connecter par le nom du tube. Les deux extrémités sont ensuite transmises par poignée
/// uniquement aux fils confinés (jamais par chemin).
pub fn create_duplex_pipe() -> io::Result<(DuplexPipeEnd, DuplexPipeEnd)> {
    let pid = std::process::id();
    let seq = PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    let name = format!(r"\\.\pipe\utsushi-v1-{pid}-{seq}-{nanos:x}");
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();

    // SAFETY : `wide` est UTF-16 terminé par zéro ; instance unique (`nMaxInstances = 1`) duplex overlapped.
    let server_raw = unsafe {
        CreateNamedPipeW(
            PCWSTR(wide.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
            1,
            PIPE_BUFFER_BYTES,
            PIPE_BUFFER_BYTES,
            0,
            None,
        )
    };
    if server_raw.is_invalid() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY : `CreateNamedPipeW` a réussi ; propriété transférée à `OwnedHandle`.
    let server = unsafe { OwnedHandle::from_raw_handle(server_raw.0) };

    let connect_event = create_manual_reset_event()?;
    let mut ov = OVERLAPPED { hEvent: HANDLE(connect_event.as_raw_handle()), ..Default::default() };
    // SAFETY : `server` et `ov` (dont `hEvent`) vivent jusqu'à `GetOverlappedResult`.
    let connect_pending = match unsafe { ConnectNamedPipe(HANDLE(server.as_raw_handle()), Some(&mut ov)) } {
        Ok(()) => false,
        Err(err) if err.code() == ERROR_IO_PENDING.to_hresult() => true,
        Err(err) if err.code() == ERROR_PIPE_CONNECTED.to_hresult() => false,
        Err(err) => return Err(io::Error::from(err)),
    };

    // SAFETY : ouvre l'unique instance qui vient d'être créée, en duplex overlapped.
    let client_raw = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            None,
        )
    }
    .map_err(io::Error::from)?;
    // SAFETY : `CreateFileW` a réussi ; propriété transférée à `OwnedHandle`.
    let client = unsafe { OwnedHandle::from_raw_handle(client_raw.0) };

    if connect_pending {
        let mut transferred = 0u32;
        // SAFETY : le client est déjà connecté ; `GetOverlappedResult` finalise `ConnectNamedPipe`.
        unsafe { GetOverlappedResult(HANDLE(server.as_raw_handle()), &ov, &mut transferred, true) }
            .map_err(io::Error::from)?;
    }

    Ok((DuplexPipeEnd::from_owned_pipe(server), DuplexPipeEnd::from_owned_pipe(client)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn duplex_pipe_allows_concurrent_write_while_read_blocks() {
        let (a, b) = create_duplex_pipe().expect("duplex pipe");
        assert!(a.is_pipe() && b.is_pipe());
        let (mut a_r, mut a_w) = a.split().expect("split a");
        let (mut b_r, mut b_w) = b.split().expect("split b");

        // Bloque un thread en lecture sur `a_r` pendant qu'on écrit sur `a_w` : sans OVERLAPPED,
        // un tube nommé Windows synchrone interbloquerait ici.
        let (read_done_tx, read_done_rx) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut buf = [0u8; 4];
            a_r.read_exact(&mut buf).expect("read a_r");
            let _ = read_done_tx.send(buf);
        });

        thread::sleep(Duration::from_millis(20));
        a_w.write_all(b"ping").expect("write a_w while a_r blocks");

        let mut got = [0u8; 4];
        b_r.read_exact(&mut got).expect("read b_r");
        assert_eq!(&got, b"ping");

        b_w.write_all(b"pong").expect("write b_w");
        assert_eq!(read_done_rx.recv_timeout(Duration::from_secs(2)).expect("a_r reply"), *b"pong");
        reader.join().expect("reader join");
    }
}
