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

use windows::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_HANDLE_EOF, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, HANDLE,
    HLOCAL, LocalFree,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_CREATE_PIPE_INSTANCE, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ,
    FILE_GENERIC_WRITE, FILE_SHARE_NONE, FILE_TYPE_PIPE, GetFileType, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
};
use windows::Win32::System::Com::CoCreateGuid;
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{CreateEventW, GetCurrentProcess, OpenProcessToken, ResetEvent};
use windows::core::{PCWSTR, PWSTR};

/// Taille du tampon noyau par sens pour le canal de paquets v1 (64 Kio).
const PIPE_BUFFER_BYTES: u32 = 64 * 1024;

/// Masque minimal lecture/écriture duplex sur le tube nommé, sans `FILE_CREATE_PIPE_INSTANCE`
/// (empêche la création d'une seconde instance même par l'utilisateur courant).
const PIPE_CLIENT_ACCESS: u32 = (FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0) & !FILE_CREATE_PIPE_INSTANCE.0;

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

/// Libère une mémoire allouée par l'API Win32 (`LocalAlloc` / `ConvertSidToStringSidW` /
/// `ConvertStringSecurityDescriptorToSecurityDescriptorW`).
struct LocalMemGuard(HLOCAL);

impl Drop for LocalMemGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY : mémoire allouée par l'API Win32 `LocalAlloc`.
            unsafe {
                let _ = LocalFree(Some(self.0));
            }
        }
    }
}

/// Retourne la représentation SDDL (`S-1-5-...`) du SID de l'utilisateur du processus courant.
fn current_user_sid_string() -> io::Result<String> {
    let mut token_raw = HANDLE::default();
    // SAFETY : lecture du jeton du processus courant avec `TOKEN_QUERY` uniquement.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token_raw) }.map_err(io::Error::from)?;
    // SAFETY : `OpenProcessToken` a réussi ; propriété transférée à `OwnedHandle`.
    let token = unsafe { OwnedHandle::from_raw_handle(token_raw.0) };

    let mut needed = 0u32;
    // SAFETY : premier appel de dimensionnement pour `TokenUser`.
    let _ = unsafe { GetTokenInformation(HANDLE(token.as_raw_handle()), TokenUser, None, 0, &mut needed) };
    if needed == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buf = vec![0u8; needed as usize];
    // SAFETY : `buf` a au moins `needed` octets ; remplit `TOKEN_USER`.
    unsafe {
        GetTokenInformation(
            HANDLE(token.as_raw_handle()),
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            needed,
            &mut needed,
        )
    }
    .map_err(io::Error::from)?;

    // SAFETY : `GetTokenInformation(TokenUser)` garantit un `TOKEN_USER` valide en tête de `buf`.
    let user_sid = unsafe { (*(buf.as_ptr().cast::<TOKEN_USER>())).User.Sid };
    let mut sid_wstr = PWSTR::null();
    // SAFETY : `user_sid` est valide tant que `buf` vit ; le tampon retourné est libéré par `LocalMemGuard`.
    unsafe { ConvertSidToStringSidW(user_sid, &mut sid_wstr) }.map_err(io::Error::from)?;
    let _guard = LocalMemGuard(HLOCAL(sid_wstr.0.cast()));
    // SAFETY : `sid_wstr` est une chaîne UTF-16 terminée par zéro allouée par `ConvertSidToStringSidW`.
    let s = unsafe { sid_wstr.to_string() }.map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok(s)
}

/// Construit un descripteur de sécurité protégeant le tube nommé par une DACL explicite
/// sans héritage (`D:P`) n'autorisant **que** l'utilisateur courant.
///
/// Les fils AppContainer ne se connectent jamais par le nom du tube : ils reçoivent uniquement
/// des poignées déjà ouvertes via `DuplicateHandle`. Aucun autre principal (ni `Everyone`, ni
/// `Authenticated Users`, ni `ALL APPLICATION PACKAGES`, ni un autre AppContainer) n'a de droit.
fn build_current_user_only_sd() -> io::Result<(PSECURITY_DESCRIPTOR, LocalMemGuard)> {
    let user_sid = current_user_sid_string()?;
    let sddl = format!("D:P(A;;0x{PIPE_CLIENT_ACCESS:08x};;;{user_sid})");
    let wide: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY : `wide` est UTF-16 terminé par zéro ; le descripteur retourné est libéré par `LocalMemGuard`.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(wide.as_ptr()), SDDL_REVISION_1, &mut sd, None)
    }
    .map_err(io::Error::from)?;
    Ok((sd, LocalMemGuard(HLOCAL(sd.0))))
}

/// Génère un nom de tube imprévisible (2 GUID Win32 CSPRNG, 244 bits d'entropie).
fn random_pipe_name() -> io::Result<String> {
    // SAFETY : `CoCreateGuid` génère un UUID v4 cryptographiquement aléatoire sans exiger COM.
    let g1 = unsafe { CoCreateGuid() }.map_err(io::Error::from)?;
    let g2 = unsafe { CoCreateGuid() }.map_err(io::Error::from)?;
    Ok(format!(
        r"\\.\pipe\utsushi-v1-{:08x}{:04x}{:04x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}-{:08x}{:04x}{:04x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        g1.data1,
        g1.data2,
        g1.data3,
        g1.data4[0],
        g1.data4[1],
        g1.data4[2],
        g1.data4[3],
        g1.data4[4],
        g1.data4[5],
        g1.data4[6],
        g1.data4[7],
        g2.data1,
        g2.data2,
        g2.data3,
        g2.data4[0],
        g2.data4[1],
        g2.data4[2],
        g2.data4[3],
        g2.data4[4],
        g2.data4[5],
        g2.data4[6],
        g2.data4[7],
    ))
}

fn create_pipe_server(name: &str) -> io::Result<OwnedHandle> {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let (sd, _sd_guard) = build_current_user_only_sd()?;
    let sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };

    // SAFETY : `wide` est UTF-16 terminé par zéro ; `sa` référence `sd` qui reste vivant durant l'appel ;
    // instance unique (`nMaxInstances = 1`, `FILE_FLAG_FIRST_PIPE_INSTANCE`), locale uniquement
    // (`PIPE_REJECT_REMOTE_CLIENTS`), duplex overlapped.
    let server_raw = unsafe {
        CreateNamedPipeW(
            PCWSTR(wide.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            PIPE_BUFFER_BYTES,
            PIPE_BUFFER_BYTES,
            0,
            Some(&sa),
        )
    };
    if server_raw.is_invalid() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY : `CreateNamedPipeW` a réussi ; propriété transférée à `OwnedHandle`.
    Ok(unsafe { OwnedHandle::from_raw_handle(server_raw.0) })
}

fn open_pipe_client(name: &str) -> io::Result<OwnedHandle> {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY : ouvre l'unique instance qui vient d'être créée, en duplex overlapped, avec droits
    // minimaux (sans `FILE_CREATE_PIPE_INSTANCE`) et niveau d'emprunt d'identité limité à
    // `SECURITY_IDENTIFICATION` (le fils AppContainer qui reçoit le serveur ne peut pas emprunter
    // le jeton du principal pour accéder à une ressource).
    let client_raw = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            PIPE_CLIENT_ACCESS,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            None,
        )
    }
    .map_err(io::Error::from)?;
    // SAFETY : `CreateFileW` a réussi ; propriété transférée à `OwnedHandle`.
    Ok(unsafe { OwnedHandle::from_raw_handle(client_raw.0) })
}

/// Annule et attend la complétion d'un `ConnectNamedPipe` asynchrone en cours avant toute
/// libération de `OVERLAPPED` et de son événement (évite tout UAF noyau en cas d'erreur).
struct PendingConnectGuard {
    pipe: HANDLE,
    ov: *mut OVERLAPPED,
    pending: bool,
}

impl Drop for PendingConnectGuard {
    fn drop(&mut self) {
        if self.pending {
            // SAFETY : `pipe` et `ov` (ainsi que `ov.hEvent`) sont encore vivants au moment du `Drop`
            // (ordre inverse de déclaration). On annule l'E/S et on attend sa complétion effective.
            unsafe {
                let _ = CancelIoEx(self.pipe, Some(self.ov));
                let mut transferred = 0u32;
                let _ = GetOverlappedResult(self.pipe, self.ov, &mut transferred, true);
            }
        }
    }
}

fn connect_duplex_with<F>(server: OwnedHandle, open_client: F) -> io::Result<(DuplexPipeEnd, DuplexPipeEnd)>
where
    F: FnOnce() -> io::Result<OwnedHandle>,
{
    let connect_event = create_manual_reset_event()?;
    let mut ov = OVERLAPPED { hEvent: HANDLE(connect_event.as_raw_handle()), ..Default::default() };
    let server_handle = HANDLE(server.as_raw_handle());
    // SAFETY : `server`, `connect_event` et `ov` vivent jusqu'après le `Drop` de `cancel_guard`
    // ou le retour de `GetOverlappedResult(..., true)`.
    let connect_pending = match unsafe { ConnectNamedPipe(server_handle, Some(&mut ov)) } {
        Ok(()) => false,
        Err(err) if err.code() == ERROR_IO_PENDING.to_hresult() => true,
        Err(err) if err.code() == ERROR_PIPE_CONNECTED.to_hresult() => false,
        Err(err) => return Err(io::Error::from(err)),
    };

    // Garde RAII : si `open_client()` échoue ou panique, `CancelIoEx` + `GetOverlappedResult(..., true)`
    // s'exécutent impérativement avant la destruction de `ov` et `connect_event`.
    let mut cancel_guard = PendingConnectGuard { pipe: server_handle, ov: &mut ov, pending: connect_pending };

    let client = open_client()?;

    if cancel_guard.pending {
        cancel_guard.pending = false;
        let mut transferred = 0u32;
        // SAFETY : le client est connecté ; `GetOverlappedResult` finalise `ConnectNamedPipe`.
        unsafe { GetOverlappedResult(server_handle, &ov, &mut transferred, true) }.map_err(io::Error::from)?;
    }

    Ok((DuplexPipeEnd::from_owned_pipe(server), DuplexPipeEnd::from_owned_pipe(client)))
}

/// Crée une paire de poignées connectées sur un tube nommé duplex unique (`nMaxInstances = 1`,
/// `FILE_FLAG_FIRST_PIPE_INSTANCE`, `FILE_FLAG_OVERLAPPED`, `PIPE_REJECT_REMOTE_CLIENTS`),
/// protégé par une DACL restreinte au seul utilisateur courant et un nom imprévisible (2 GUID).
///
/// Un tube anonyme (`CreatePipe`) ne convient pas : il est unidirectionnel et synchrone, alors que
/// le contrat IPC v3 transmet une unique poignée `file_handle` au décodeur qui lit et écrit en
/// parallèle (`FILE_FLAG_OVERLAPPED`). L'instance unique est connectée immédiatement avant retour ;
/// les deux extrémités sont ensuite transmises par poignée uniquement aux fils confinés.
pub fn create_duplex_pipe() -> io::Result<(DuplexPipeEnd, DuplexPipeEnd)> {
    let name = random_pipe_name()?;
    let server = create_pipe_server(&name)?;
    connect_duplex_with(server, || open_pipe_client(&name))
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

    #[test]
    fn duplex_pipe_rejects_third_party_client_via_restricted_dacl() {
        use windows::Win32::Foundation::ERROR_ACCESS_DENIED;
        use windows::Win32::Security::Authorization::{
            ConvertStringSidToSidW, GetEffectiveRightsFromAclW, GetSecurityInfo, SE_KERNEL_OBJECT, TRUSTEE_IS_SID,
            TRUSTEE_IS_UNKNOWN, TRUSTEE_IS_USER, TRUSTEE_W,
        };
        use windows::Win32::Security::{ACL, DACL_SECURITY_INFORMATION, ImpersonateAnonymousToken, PSID, RevertToSelf};
        use windows::Win32::System::Threading::GetCurrentThread;

        let name = random_pipe_name().expect("random pipe name");
        let server = create_pipe_server(&name).expect("create_pipe_server");

        // 1. Contrôle DACL : ni Everyone, ni Authenticated Users, ni ALL APPLICATION PACKAGES n'ont de droit.
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        let status = unsafe {
            GetSecurityInfo(
                HANDLE(server.as_raw_handle()),
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(&mut dacl),
                None,
                Some(&mut sd),
            )
        };
        assert_eq!(status.0, 0, "GetSecurityInfo doit réussir");
        let _sd_guard = LocalMemGuard(HLOCAL(sd.0));
        assert!(!dacl.is_null(), "DACL explicite requise");

        for forbidden_sid in ["S-1-1-0", "S-1-5-11", "S-1-15-2-1"] {
            let wide: Vec<u16> = forbidden_sid.encode_utf16().chain(std::iter::once(0)).collect();
            let mut sid = PSID::default();
            unsafe { ConvertStringSidToSidW(PCWSTR(wide.as_ptr()), &mut sid) }.expect("ConvertStringSidToSidW");
            let _sid_guard = LocalMemGuard(HLOCAL(sid.0));
            let trustee = TRUSTEE_W {
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: TRUSTEE_IS_UNKNOWN,
                ptstrName: PWSTR(sid.0.cast()),
                ..Default::default()
            };
            let mut access = u32::MAX;
            let err = unsafe { GetEffectiveRightsFromAclW(dacl, &trustee, &mut access) };
            assert_eq!(err.0, 0, "GetEffectiveRightsFromAclW({forbidden_sid})");
            assert_eq!(access, 0, "SID tiers {forbidden_sid} ne doit avoir aucun droit sur le tube (reçu {access:#x})");
        }

        // 2. Contrôle DACL pour l'utilisateur courant : pas de GA ni de FILE_CREATE_PIPE_INSTANCE.
        {
            use windows::Win32::Storage::FileSystem::{DELETE, FILE_CREATE_PIPE_INSTANCE, WRITE_DAC, WRITE_OWNER};
            let current_sid_str = current_user_sid_string().expect("current_user_sid_string");
            let wide: Vec<u16> = current_sid_str.encode_utf16().chain(std::iter::once(0)).collect();
            let mut sid = PSID::default();
            unsafe { ConvertStringSidToSidW(PCWSTR(wide.as_ptr()), &mut sid) }.expect("ConvertStringSidToSidW(user)");
            let _sid_guard = LocalMemGuard(HLOCAL(sid.0));
            let trustee = TRUSTEE_W {
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: TRUSTEE_IS_USER,
                ptstrName: PWSTR(sid.0.cast()),
                ..Default::default()
            };
            let mut access = 0u32;
            let err = unsafe { GetEffectiveRightsFromAclW(dacl, &trustee, &mut access) };
            assert_eq!(err.0, 0, "GetEffectiveRightsFromAclW(current_user)");
            let forbidden_bits = FILE_CREATE_PIPE_INSTANCE.0 | DELETE.0 | WRITE_DAC.0 | WRITE_OWNER.0;
            assert_eq!(
                access & forbidden_bits,
                0,
                "la DACL ne doit accorder ni FILE_CREATE_PIPE_INSTANCE ni les droits GA superflus (reçu {access:#x})"
            );
        }

        // 3. Tentative réelle d'ouverture par un client tiers (jeton anonyme sur thread dédié) : refus noyau.
        let name_clone = name.clone();
        let client_err = thread::spawn(move || {
            unsafe { ImpersonateAnonymousToken(GetCurrentThread()) }.expect("ImpersonateAnonymousToken");
            let res = open_pipe_client(&name_clone);
            unsafe { RevertToSelf() }.expect("RevertToSelf");
            res.expect_err("un client tiers (anonyme) doit être refusé sur le tube nommé")
        })
        .join()
        .expect("thread client tiers");
        assert_eq!(
            client_err.raw_os_error(),
            Some(ERROR_ACCESS_DENIED.to_hresult().0),
            "ERROR_ACCESS_DENIED attendu pour client tiers, reçu {client_err:?}"
        );
    }

    #[test]
    fn duplex_pipe_rejects_second_instance_and_second_client() {
        use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_PIPE_BUSY};

        let name = random_pipe_name().expect("random pipe name");
        let server = create_pipe_server(&name).expect("first instance");

        // Une deuxième instance serveur avec le même nom doit être refusée
        // (`FILE_FLAG_FIRST_PIPE_INSTANCE` + `nMaxInstances = 1` -> `ERROR_ACCESS_DENIED` ou `ERROR_PIPE_BUSY`).
        let second_err = create_pipe_server(&name).expect_err("deuxième instance serveur doit échouer");
        assert!(
            matches!(
                second_err.raw_os_error(),
                Some(code) if code == ERROR_ACCESS_DENIED.0 as i32 || code == ERROR_PIPE_BUSY.0 as i32
            ),
            "ERROR_ACCESS_DENIED ou ERROR_PIPE_BUSY attendu sur deuxième instance, reçu {second_err:?}"
        );

        // Après connexion de l'unique client, une deuxième connexion client doit être refusée (`nMaxInstances = 1`).
        let (_s, _c) = connect_duplex_with(server, || open_pipe_client(&name)).expect("first client connect");
        let second_client_err = open_pipe_client(&name).expect_err("deuxième client doit être refusé");
        assert_eq!(
            second_client_err.raw_os_error(),
            Some(ERROR_PIPE_BUSY.to_hresult().0),
            "ERROR_PIPE_BUSY attendu sur deuxième client, reçu {second_client_err:?}"
        );
    }

    #[test]
    fn duplex_pipe_cancels_pending_connect_cleanly_when_client_open_fails() {
        use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;

        // Exerce en boucle le chemin d'erreur où `ConnectNamedPipe` est en attente (`ERROR_IO_PENDING`)
        // et `open_client` échoue : `PendingConnectGuard` doit appeler `CancelIoEx` puis
        // `GetOverlappedResult(..., true)` avant de libérer `OVERLAPPED` et l'événement.
        for _ in 0..16 {
            let name = random_pipe_name().expect("random pipe name");
            let server = create_pipe_server(&name).expect("create_pipe_server");
            let err = connect_duplex_with(server, || open_pipe_client(r"\\.\pipe\utsushi-inexistant-test-cancel"))
                .expect_err("ouverture d'un tube inexistant doit échouer");
            assert_eq!(
                err.raw_os_error(),
                Some(ERROR_FILE_NOT_FOUND.to_hresult().0),
                "ERROR_FILE_NOT_FOUND attendu, reçu {err:?}"
            );
        }
    }

    #[test]
    fn duplex_pipe_limits_server_impersonation_to_identification() {
        use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_BAD_IMPERSONATION_LEVEL};
        use windows::Win32::Security::{
            RevertToSelf, SECURITY_IMPERSONATION_LEVEL, SecurityAnonymous, SecurityIdentification,
            TokenImpersonationLevel,
        };
        use windows::Win32::System::Pipes::ImpersonateNamedPipeClient;
        use windows::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

        struct RevertGuard;
        impl Drop for RevertGuard {
            fn drop(&mut self) {
                let _ = unsafe { RevertToSelf() };
            }
        }

        let (server, client) = create_duplex_pipe().expect("duplex pipe");
        let (mut srv_r, _srv_w) = server.split().expect("split server");
        let (_cli_r, mut cli_w) = client.split().expect("split client");

        // Windows exige au moins une lecture depuis le client avant `ImpersonateNamedPipeClient`.
        cli_w.write_all(&[0x42]).expect("client write");
        let mut byte = [0u8; 1];
        srv_r.read_exact(&mut byte).expect("server read");
        assert_eq!(byte, [0x42]);

        let exe_path = std::env::current_exe().expect("current_exe");
        let srv_handle_raw = srv_r.handle.as_raw_handle() as usize;

        // Exécute l'emprunt d'identité sur un thread dédié pour ne jamais contaminer le thread de test.
        let (level, open_err) = thread::spawn(move || {
            let _keep_client = cli_w;
            let _keep_srv = srv_r;
            unsafe { ImpersonateNamedPipeClient(HANDLE(srv_handle_raw as *mut _)) }
                .expect("ImpersonateNamedPipeClient");
            let _revert = RevertGuard;

            let mut token_raw = HANDLE::default();
            unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut token_raw) }.expect("OpenThreadToken");
            let token = unsafe { OwnedHandle::from_raw_handle(token_raw.0) };

            let mut level = SECURITY_IMPERSONATION_LEVEL::default();
            let mut returned = 0u32;
            unsafe {
                GetTokenInformation(
                    HANDLE(token.as_raw_handle()),
                    TokenImpersonationLevel,
                    Some((&mut level as *mut SECURITY_IMPERSONATION_LEVEL).cast()),
                    size_of::<SECURITY_IMPERSONATION_LEVEL>() as u32,
                    &mut returned,
                )
            }
            .expect("GetTokenInformation(TokenImpersonationLevel)");

            // Un jeton de niveau Identification ne permet pas d'ouvrir une ressource locale.
            let open_res = std::fs::File::open(&exe_path);
            (level, open_res.err())
        })
        .join()
        .expect("thread impersonation");

        assert!(
            level == SecurityIdentification || level == SecurityAnonymous,
            "ImpersonateNamedPipeClient doit donner au plus SecurityIdentification, reçu {level:?}"
        );
        let err = open_err.expect("l'ouverture d'une ressource sous jeton Identification doit échouer");
        assert!(
            matches!(
                err.raw_os_error(),
                Some(code) if code == ERROR_BAD_IMPERSONATION_LEVEL.0 as i32 || code == ERROR_ACCESS_DENIED.0 as i32
            ),
            "ERROR_BAD_IMPERSONATION_LEVEL ou ERROR_ACCESS_DENIED attendu, reçu {err:?}"
        );
    }
}
