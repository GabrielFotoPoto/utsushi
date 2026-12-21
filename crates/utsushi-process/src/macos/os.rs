//! Appels système : lancement (descripteurs explicites, environnement vide, limite mémoire noyau), messages avec
//! descripteurs (`SCM_RIGHTS`), état des processus.

use std::ffi::{CStr, CString, c_int, c_void};
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::time::{Duration, Instant};

unsafe extern "C" {
    fn posix_spawn_file_actions_addinherit_np(actions: *mut libc::posix_spawn_file_actions_t, fd: c_int) -> c_int;
}

/// Descripteurs acceptés au plus dans un message : dimensionne le tampon de contrôle. Au-delà, le noyau tronque et le
/// message est refusé.
const MAX_FDS: usize = 8;

/// Un pair qui ne lit plus ne bloque pas un envoi au-delà.
const SEND_TIMEOUT: Duration = Duration::from_secs(5);

/// Processus en cours de sortie (`PROC_FLAG_INEXIT`, `sys/proc_info.h`, absent de `libc`).
const PROC_FLAG_INEXIT: u32 = 4;

fn check(rc: c_int) -> io::Result<()> {
    if rc == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(rc)) }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Adresse d'un symbole du système absent des en-têtes publics, ou `None` : l'appelant échoue alors fermé.
pub(super) fn private_symbol(name: &CStr) -> Option<*mut c_void> {
    // SAFETY : recherche d'un symbole par son nom, chaîne C valide.
    let symbol = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    (!symbol.is_null()).then_some(symbol)
}

/// Pose la limite mémoire noyau : le processus est tué dès que son empreinte physique la dépasse.
fn set_memory_limit(attr: &mut libc::posix_spawnattr_t, bytes: u64) -> io::Result<()> {
    type SetJetsamExt = unsafe extern "C" fn(*mut libc::posix_spawnattr_t, i16, c_int, c_int, c_int) -> c_int;
    const ACTIVE_FATAL: i16 = 0x04;
    const INACTIVE_FATAL: i16 = 0x08;
    const PRIORITY_UNCHANGED: c_int = -1;

    let mib = c_int::try_from(bytes >> 20).ok().filter(|&mib| mib > 0).ok_or_else(|| invalid("limite mémoire"))?;
    let symbol = private_symbol(c"posix_spawnattr_setjetsam_ext").ok_or(io::ErrorKind::Unsupported)?;
    // SAFETY : signature de la SPI d'après les sources XNU (libsyscall/wrappers/spawn/spawn_private.h).
    let set = unsafe { std::mem::transmute::<*mut c_void, SetJetsamExt>(symbol) };
    // SAFETY : attribut initialisé par l'appelant.
    check(unsafe { set(attr, ACTIVE_FATAL | INACTIVE_FATAL, PRIORITY_UNCHANGED, mib, mib) })
}

/// Attributs de `posix_spawn`, détruits dans tous les cas.
struct SpawnSetup {
    actions: libc::posix_spawn_file_actions_t,
    attr: libc::posix_spawnattr_t,
}

impl SpawnSetup {
    fn new() -> io::Result<SpawnSetup> {
        let mut actions = std::ptr::null_mut();
        let mut attr = std::ptr::null_mut();
        // SAFETY : structures de sortie possédées ici ; la première est détruite si la seconde échoue.
        unsafe {
            check(libc::posix_spawn_file_actions_init(&mut actions))?;
            if let Err(e) = check(libc::posix_spawnattr_init(&mut attr)) {
                libc::posix_spawn_file_actions_destroy(&mut actions);
                return Err(e);
            }
        }
        Ok(SpawnSetup { actions, attr })
    }
}

impl Drop for SpawnSetup {
    fn drop(&mut self) {
        // SAFETY : structures initialisées par `new`, détruites une seule fois.
        unsafe {
            libc::posix_spawn_file_actions_destroy(&mut self.actions);
            libc::posix_spawnattr_destroy(&mut self.attr);
        }
    }
}

/// Session d'un processus lancé.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SessionOf {
    /// Celle du lanceur.
    Parent,
    /// Une nouvelle : un signal envoyé au groupe du lanceur (Ctrl-C, fermeture du terminal) ne l'atteint pas.
    Itself,
}

/// Lance `exe` avec un environnement vide. `fds` donne le descripteur du parent et son numéro dans le fils ; tout
/// autre descripteur est fermé.
pub(super) fn spawn(
    exe: &CStr,
    args: &[CString],
    fds: &[(BorrowedFd<'_>, RawFd)],
    memory_limit: Option<u64>,
    session: SessionOf,
) -> io::Result<libc::pid_t> {
    /// `POSIX_SPAWN_SETSID` (`sys/spawn.h`), absent de `libc` pour macOS.
    const SETSID: c_int = 0x0400;
    let mut argv: Vec<*mut libc::c_char> = vec![exe.as_ptr().cast_mut()];
    argv.extend(args.iter().map(|a| a.as_ptr().cast_mut()));
    argv.push(std::ptr::null_mut());
    let envp: [*mut libc::c_char; 1] = [std::ptr::null_mut()];

    let mut setup = SpawnSetup::new()?;
    let flags = libc::POSIX_SPAWN_CLOEXEC_DEFAULT | if session == SessionOf::Itself { SETSID } else { 0 };
    // SAFETY : attribut initialisé.
    check(unsafe { libc::posix_spawnattr_setflags(&mut setup.attr, flags as libc::c_short) })?;
    for (from, to) in fds {
        // SAFETY : descripteurs ouverts pendant tout l'appel (empruntés).
        check(unsafe {
            if from.as_raw_fd() == *to {
                // `adddup2` d'un descripteur sur lui-même ne retire pas FD_CLOEXEC sur macOS.
                posix_spawn_file_actions_addinherit_np(&mut setup.actions, *to)
            } else {
                libc::posix_spawn_file_actions_adddup2(&mut setup.actions, from.as_raw_fd(), *to)
            }
        })?;
    }
    if let Some(bytes) = memory_limit {
        set_memory_limit(&mut setup.attr, bytes)?;
    }
    let mut pid = 0;
    // SAFETY : tableaux terminés par un pointeur nul, chaînes C vivantes pendant l'appel.
    check(unsafe {
        libc::posix_spawn(&mut pid, exe.as_ptr(), &setup.actions, &setup.attr, argv.as_ptr(), envp.as_ptr())
    })?;
    Ok(pid)
}

/// Ferme `fd` à toute exécution d'un autre programme.
fn set_cloexec(fd: &OwnedFd) -> io::Result<()> {
    // SAFETY : descripteur possédé.
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn set_socket_option<T>(fd: &OwnedFd, option: c_int, value: &T) -> io::Result<()> {
    let size = size_of::<T>() as libc::socklen_t;
    // SAFETY : tampon de la taille annoncée ; `T` est le type attendu par l'option (appels ci-dessous).
    if unsafe { libc::setsockopt(fd.as_raw_fd(), libc::SOL_SOCKET, option, (&raw const *value).cast(), size) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Paire `AF_UNIX` anonyme en flux. Écrire vers un pair disparu ou figé rend une erreur, jamais `SIGPIPE` ni un
/// blocage.
///
/// macOS ne sait pas créer ces descripteurs déjà fermés à l'exécution : un autre fil du principal qui lance un
/// programme au même instant peut en faire fuir une copie. Rien ne dépend donc de leur seule fermeture : le principal
/// coupe le canal ([`shut_down`]) et le faucheur surveille la mort du principal ([`wait_exit_of`]).
pub(super) fn socketpair() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut raw = [0; 2];
    // SAFETY : tableau de deux descripteurs.
    if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, raw.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY : descripteurs neufs, possédés ici.
    let pair = unsafe { (OwnedFd::from_raw_fd(raw[0]), OwnedFd::from_raw_fd(raw[1])) };
    for fd in [&pair.0, &pair.1] {
        set_cloexec(fd)?;
        set_socket_option::<c_int>(fd, libc::SO_NOSIGPIPE, &1)?;
        let limit = libc::timeval { tv_sec: SEND_TIMEOUT.as_secs().cast_signed(), tv_usec: 0 };
        set_socket_option(fd, libc::SO_SNDTIMEO, &limit)?;
    }
    Ok(pair)
}

/// Coupe la connexion dans les deux sens, pour toutes les copies du descripteur : le pair voit la fin de fichier.
pub(super) fn shut_down(sock: BorrowedFd<'_>) {
    // SAFETY : descripteur emprunté ; une socket déjà coupée rend une erreur sans effet.
    unsafe { libc::shutdown(sock.as_raw_fd(), libc::SHUT_RDWR) };
}

/// Bloque jusqu'à la fin du processus `pid`, qui n'a pas à être un enfant. Rend la main aussitôt s'il n'existe plus.
pub(super) fn wait_exit_of(pid: libc::pid_t) -> io::Result<()> {
    // SAFETY : création d'une file d'événements.
    let queue = unsafe { libc::kqueue() };
    if queue == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY : descripteur neuf, possédé ici.
    let queue = unsafe { OwnedFd::from_raw_fd(queue) };
    let watch = libc::kevent {
        ident: pid as libc::uintptr_t,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags: libc::NOTE_EXIT,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    let mut event = watch;
    loop {
        // SAFETY : une demande et un événement, possédés ; aucune limite de temps.
        let count = unsafe { libc::kevent(queue.as_raw_fd(), &watch, 1, &mut event, 1, std::ptr::null()) };
        let error = io::Error::last_os_error();
        match count {
            -1 if error.kind() == io::ErrorKind::Interrupted => {}
            -1 if error.raw_os_error() == Some(libc::ESRCH) => return Ok(()),
            -1 => return Err(error),
            // Un refus de surveiller arrive comme un événement d'erreur.
            _ if event.flags & libc::EV_ERROR != 0 && event.data != libc::ESRCH as isize => {
                return Err(io::Error::from_raw_os_error(event.data as c_int));
            }
            _ => return Ok(()),
        }
    }
}

/// Attend que `fd` soit lisible, au plus jusqu'à `deadline` (`None` : sans limite).
fn wait_readable(fd: BorrowedFd<'_>, deadline: Option<Instant>) -> io::Result<()> {
    loop {
        let timeout = match deadline {
            None => -1,
            Some(deadline) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                // Au moins 1 ms : un reste inférieur ne doit pas devenir une boucle active.
                c_int::try_from(left.as_millis()).unwrap_or(c_int::MAX).max(1)
            }
        };
        let mut poll = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY : un seul pollfd, possédé.
        match unsafe { libc::poll(&mut poll, 1, timeout) } {
            0 => {}
            -1 => {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
            _ => return Ok(()),
        }
    }
}

/// Envoie tout `data` ; les descripteurs partent avec le premier octet.
pub(super) fn send(sock: BorrowedFd<'_>, data: &[u8], fds: &[BorrowedFd<'_>]) -> io::Result<()> {
    if fds.len() > MAX_FDS {
        return Err(invalid("trop de descripteurs"));
    }
    let deadline = Instant::now() + SEND_TIMEOUT;
    let mut sent = 0;
    while sent < data.len() {
        // Un envoi qui expire après une partie du message la compte comme envoyée, sans erreur.
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let attached: &[BorrowedFd<'_>] = if sent == 0 { fds } else { &[] };
        match send_once(sock, &data[sent..], attached) {
            Ok(n) => sent += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Plus grand message de contrôle que macOS laisse envoyer (`MCLBYTES`, `sys/param.h`). Le recevoir en entier permet de
/// refermer tous les descripteurs d'un message hostile : ceux d'un message tronqué resteraient ouverts, inconnus.
const MAX_CONTROL_BYTES: usize = 2048;

/// Octets de contrôle nécessaires pour `count` descripteurs, en mots de 8 octets (alignement de `cmsghdr`).
fn control_buffer(count: usize) -> Vec<u64> {
    // SAFETY : calcul de taille pur.
    let bytes = unsafe { libc::CMSG_SPACE((count * size_of::<RawFd>()) as u32) } as usize;
    vec![0; bytes.div_ceil(size_of::<u64>())]
}

fn send_once(sock: BorrowedFd<'_>, data: &[u8], fds: &[BorrowedFd<'_>]) -> io::Result<usize> {
    let mut iov = libc::iovec { iov_base: data.as_ptr().cast_mut().cast(), iov_len: data.len() };
    let mut control = control_buffer(fds.len());
    // SAFETY : `msghdr` ne contient que des entiers et des pointeurs, nuls par défaut.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    if !fds.is_empty() {
        let payload = size_of_val(fds) as u32;
        msg.msg_control = control.as_mut_ptr().cast();
        // SAFETY : tampon de contrôle dimensionné pour `fds` ; `BorrowedFd` a la représentation de `RawFd`.
        unsafe {
            msg.msg_controllen = libc::CMSG_SPACE(payload);
            let header = libc::CMSG_FIRSTHDR(&msg);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(payload);
            std::ptr::copy_nonoverlapping(fds.as_ptr().cast::<u8>(), libc::CMSG_DATA(header), payload as usize);
        }
    }
    // SAFETY : message rempli ci-dessus, tampons vivants pendant l'appel.
    let sent = unsafe { libc::sendmsg(sock.as_raw_fd(), &msg, 0) };
    if sent < 0 { Err(io::Error::last_os_error()) } else { Ok(sent as usize) }
}

/// Remplit `buf` en entier et rend les descripteurs reçus, `max_fds` au plus. Fin de fichier avant la fin du
/// message : `UnexpectedEof`. En cas d'erreur, les descripteurs déjà reçus sont fermés.
pub(super) fn receive_exact(
    sock: BorrowedFd<'_>,
    buf: &mut [u8],
    max_fds: usize,
    deadline: Option<Instant>,
) -> io::Result<Vec<OwnedFd>> {
    let mut fds = Vec::new();
    let mut filled = 0;
    while filled < buf.len() {
        wait_readable(sock, deadline)?;
        match receive_once(sock, &mut buf[filled..], &mut fds) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
        if fds.len() > max_fds {
            return Err(invalid("descripteur inattendu"));
        }
    }
    Ok(fds)
}

fn receive_once(sock: BorrowedFd<'_>, buf: &mut [u8], fds: &mut Vec<OwnedFd>) -> io::Result<usize> {
    let mut iov = libc::iovec { iov_base: buf.as_mut_ptr().cast(), iov_len: buf.len() };
    let mut control = vec![0u64; MAX_CONTROL_BYTES / size_of::<u64>()];
    // SAFETY : `msghdr` ne contient que des entiers et des pointeurs, nuls par défaut.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = size_of_val(control.as_slice()) as libc::socklen_t;
    // SAFETY : tampons possédés et vivants pendant l'appel.
    let received = unsafe { libc::recvmsg(sock.as_raw_fd(), &mut msg, 0) };
    if received < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY : en-têtes écrits par le noyau dans `control` ; chaque descripteur est neuf et pris en charge aussitôt.
    unsafe {
        let mut header = libc::CMSG_FIRSTHDR(&msg);
        while !header.is_null() {
            if (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS {
                let base = libc::CMSG_DATA(header).cast::<RawFd>();
                // En cas de troncature, macOS laisse dans `cmsg_len` la longueur d'origine : ne jamais lire au-delà des
                // octets réellement reçus.
                let end = (header.addr() + (*header).cmsg_len as usize)
                    .min(control.as_ptr().addr() + msg.msg_controllen as usize);
                for i in 0..end.saturating_sub(base.addr()) / size_of::<RawFd>() {
                    fds.push(OwnedFd::from_raw_fd(base.add(i).read_unaligned()));
                }
            }
            header = libc::CMSG_NXTHDR(&msg, header);
        }
    }
    for fd in fds.iter() {
        set_cloexec(fd)?;
    }
    if msg.msg_flags & libc::MSG_CTRUNC != 0 {
        return Err(invalid("descripteurs tronqués"));
    }
    Ok(received as usize)
}

/// Nature d'un descripteur (`S_IFMT`).
pub(super) fn file_kind(fd: BorrowedFd<'_>) -> io::Result<libc::mode_t> {
    // SAFETY : `stat` ne contient que des entiers.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY : structure de sortie possédée.
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut stat) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stat.st_mode & libc::S_IFMT)
}

/// Le descripteur est-il un fichier ordinaire ouvert en lecture seule ?
pub(super) fn is_read_only_file(fd: BorrowedFd<'_>) -> io::Result<bool> {
    // SAFETY : lecture des drapeaux d'un descripteur emprunté.
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    if flags == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(flags & libc::O_ACCMODE == libc::O_RDONLY && file_kind(fd)? == libc::S_IFREG)
}

/// `pid` est-il vivant (ni zombie, ni en cours de sortie) et enfant de `parent` ?
pub(super) fn is_live_child_of(pid: libc::pid_t, parent: libc::pid_t) -> bool {
    // SAFETY : `proc_bsdinfo` ne contient que des entiers.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = size_of::<libc::proc_bsdinfo>() as c_int;
    // SAFETY : structure de sortie de la taille annoncée.
    let read = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    read == size
        && info.pbi_pid == pid.cast_unsigned()
        && info.pbi_ppid == parent.cast_unsigned()
        && info.pbi_status != libc::SZOMB
        && info.pbi_flags & PROC_FLAG_INEXIT == 0
}

/// Envoie `SIGKILL` à `pid`, un enfant non récolté du processus courant : son PID ne peut pas avoir été réutilisé.
pub(super) fn kill(pid: libc::pid_t) {
    // SAFETY : simple envoi de signal ; un enfant déjà terminé l'ignore.
    unsafe { libc::kill(pid, libc::SIGKILL) };
}

/// Fin d'un enfant : statut brut de `waitpid` et pic de son empreinte physique, tenu par le noyau.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct End {
    pub status: c_int,
    pub peak_footprint: Option<u64>,
}

/// Récolte l'enfant `pid` s'il est terminé ; `None` s'il tourne encore.
pub(super) fn try_reap(pid: libc::pid_t) -> io::Result<Option<End>> {
    // SAFETY : `siginfo_t` est une structure de sortie, nulle par défaut.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let options = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
    // SAFETY : structure possédée ; WNOWAIT laisse l'enfant zombie, donc ses compteurs lisibles.
    if unsafe { libc::waitid(libc::P_PID, pid.cast_unsigned(), &mut info, options) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if info.si_pid != pid {
        return Ok(None);
    }
    let peak_footprint = lifetime_peak(pid);
    // macOS annonce aussi un enfant suspendu (SIGSTOP), même sans WSTOPPED : une récolte bloquante laisserait un fils
    // hostile figer l'appelant en se suspendant.
    Ok(wait_status(pid, libc::WNOHANG)?.map(|status| End { status, peak_footprint }))
}

/// Attend la fin de l'enfant `pid`, sans limite.
pub(super) fn reap(pid: libc::pid_t) -> io::Result<c_int> {
    wait_status(pid, 0)?.ok_or_else(|| invalid("fin sans statut"))
}

/// `waitpid`, repris après un signal ; `None` si l'enfant tourne encore (`WNOHANG`).
fn wait_status(pid: libc::pid_t, options: c_int) -> io::Result<Option<c_int>> {
    let mut status = 0;
    loop {
        // SAFETY : entier de sortie possédé.
        match unsafe { libc::waitpid(pid, &mut status, options) } {
            0 => return Ok(None),
            done if done == pid => return Ok(Some(status)),
            _ => {}
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// Récolte l'enfant `pid`, au plus tard après `limit` ; `None` s'il tourne encore.
pub(super) fn reap_within(pid: libc::pid_t, limit: Duration) -> io::Result<Option<End>> {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(end) = try_reap(pid)? {
            return Ok(Some(end));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn lifetime_peak(pid: libc::pid_t) -> Option<u64> {
    // SAFETY : `rusage_info_v4` ne contient que des entiers.
    let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    // SAFETY : structure de la taille attendue par RUSAGE_INFO_V4.
    let rc = unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, (&raw mut info).cast()) };
    (rc == 0).then_some(info.ri_lifetime_max_phys_footprint)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Read;
    use std::os::fd::AsFd;

    fn soon() -> Option<Instant> {
        Some(Instant::now() + Duration::from_millis(100))
    }

    #[test]
    fn a_message_is_rebuilt_from_its_fragments_with_its_descriptor() {
        let (a, b) = socketpair().unwrap();
        let null = File::open("/dev/null").unwrap();
        send(a.as_fd(), b"abc", &[null.as_fd()]).unwrap();
        send(a.as_fd(), b"def", &[]).unwrap();
        let mut buf = [0; 6];
        let fds = receive_exact(b.as_fd(), &mut buf, 1, soon()).unwrap();
        assert_eq!((&buf, fds.len()), (b"abcdef", 1));
        assert_eq!(file_kind(fds[0].as_fd()).unwrap(), libc::S_IFCHR);
    }

    #[test]
    fn an_unexpected_descriptor_is_refused_and_closed() {
        let (a, b) = socketpair().unwrap();
        let (kept, sent) = socketpair().unwrap();
        send(a.as_fd(), b"x", &[sent.as_fd()]).unwrap();
        drop(sent);
        let error = receive_exact(b.as_fd(), &mut [0; 1], 0, soon()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        // La copie reçue était la dernière : si elle est bien fermée, l'autre bout voit la fin de fichier.
        let error = receive_exact(kept.as_fd(), &mut [0; 1], 0, soon()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn a_silent_or_closed_peer_is_an_error() {
        let (a, b) = socketpair().unwrap();
        send(a.as_fd(), b"x", &[]).unwrap();
        let error = receive_exact(b.as_fd(), &mut [0; 2], 0, soon()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut, "message incomplet");
        drop(a);
        let error = receive_exact(b.as_fd(), &mut [0; 2], 0, soon()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        assert!(send(b.as_fd(), b"x", &[]).is_err(), "pair disparu : une erreur, pas SIGPIPE");
    }

    #[test]
    fn a_peer_that_stops_reading_does_not_block_forever() {
        let (a, _b) = socketpair().unwrap();
        let start = Instant::now();
        assert!(send(a.as_fd(), &vec![0; 1 << 20], &[]).is_err());
        assert!(start.elapsed() < SEND_TIMEOUT * 2, "{:?}", start.elapsed());
    }

    #[test]
    fn shutting_down_reaches_the_peer_even_if_a_copy_is_still_open() {
        let (a, b) = socketpair().unwrap();
        let _leaked_copy = a.try_clone().unwrap();
        shut_down(a.as_fd());
        let error = receive_exact(b.as_fd(), &mut [0; 1], 0, soon()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn the_exit_of_a_process_is_seen_before_and_after_it_happens() {
        // Pas `Command` : il ferait fuir les descripteurs des tests voisins (voir `socketpair`).
        let pid = spawn(c"/bin/sleep", &[c"0.2".into()], &[], None, SessionOf::Parent).unwrap();
        let start = Instant::now();
        wait_exit_of(pid).unwrap();
        assert!(start.elapsed() >= Duration::from_millis(100), "rendu avant la fin");
        reap(pid).unwrap();
        wait_exit_of(pid).unwrap();
    }

    #[test]
    fn only_regular_files_opened_read_only_are_accepted() {
        let path = std::env::temp_dir().join(format!("utsushi-process-os-{}", std::process::id()));
        let writable = File::create(&path).unwrap();
        let readable = File::open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(is_read_only_file(readable.as_fd()).unwrap());
        assert!(!is_read_only_file(writable.as_fd()).unwrap(), "ouvert en écriture");
        assert!(!is_read_only_file(File::open("/dev/null").unwrap().as_fd()).unwrap(), "pas un fichier ordinaire");
    }

    #[test]
    fn a_suspended_child_is_not_reaped_and_does_not_block() {
        let pid = spawn(c"/bin/sleep", &[c"30".into()], &[], None, SessionOf::Parent).unwrap();
        // SAFETY : enfant de ce test, pas encore récolté.
        unsafe { libc::kill(pid, libc::SIGSTOP) };
        let (done, outcome) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(reap_within(pid, Duration::from_millis(300)).unwrap().is_none()));
        let outcome = outcome.recv_timeout(Duration::from_secs(5));
        kill(pid);
        assert_eq!(outcome, Ok(true), "un enfant suspendu n'est pas terminé");
        reap(pid).unwrap();
    }

    #[test]
    fn a_message_with_too_many_descriptors_is_refused_and_leaks_none() {
        for count in [MAX_FDS + 1, 20, 100] {
            let (ours, theirs) = socketpair().unwrap();
            let (mut reader, writer) = io::pipe().unwrap();
            // Sans passer par `send`, comme le ferait un fils compromis.
            send_once(theirs.as_fd(), b"x", &vec![writer.as_fd(); count]).unwrap();
            drop(writer);
            assert!(receive_exact(ours.as_fd(), &mut [0], MAX_FDS, None).is_err(), "{count} descripteurs");
            let (done, closed) = std::sync::mpsc::channel();
            std::thread::spawn(move || done.send(reader.read(&mut [0]).unwrap()));
            assert_eq!(closed.recv_timeout(Duration::from_secs(2)), Ok(0), "{count} : une copie est restée ouverte");
        }
    }

    #[test]
    fn a_memory_limit_below_one_mebibyte_is_refused() {
        let mut setup = SpawnSetup::new().unwrap();
        assert!(set_memory_limit(&mut setup.attr, 0).is_err());
        assert!(set_memory_limit(&mut setup.attr, 1 << 20).is_ok(), "SPI absente de ce système");
    }

    #[test]
    fn an_unknown_process_is_never_a_live_child() {
        let me = std::process::id().cast_signed();
        assert!(!is_live_child_of(me, me), "pas son propre parent");
        assert!(!is_live_child_of(libc::pid_t::MAX, me), "PID inexistant");
    }
}
