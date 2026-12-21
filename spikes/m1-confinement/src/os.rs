//! Appels systeme du spike : lancement de processus (descripteurs explicites, environnement vide, limite memoire
//! noyau optionnelle), passage de descripteurs (`SCM_RIGHTS`), attente verifiee.

use std::ffi::{c_int, c_void, CString};
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::time::Duration;

extern "C" {
    fn posix_spawn_file_actions_addinherit_np(actions: *mut libc::posix_spawn_file_actions_t, fd: c_int) -> c_int;
}

fn check(rc: c_int, what: &str) -> Result<(), String> {
    if rc == 0 {
        Ok(())
    } else {
        Err(format!("{what} : {}", std::io::Error::from_raw_os_error(rc)))
    }
}

pub fn exe() -> String {
    std::env::current_exe().expect("exe").to_string_lossy().into_owned()
}

/// Limite memoire noyau a la creation : SPI `posix_spawnattr_setjetsam_ext`, absente des en-tetes publics. Le
/// processus est tue par le noyau des que son empreinte depasse `mb` Mio (limite fatale, active et inactive).
fn set_memory_limit(attr: &mut libc::posix_spawnattr_t, mb: i32) -> Result<(), String> {
    type SetJetsamExt = unsafe extern "C" fn(*mut libc::posix_spawnattr_t, i16, c_int, c_int, c_int) -> c_int;
    let name = CString::new("posix_spawnattr_setjetsam_ext").unwrap();
    // SAFETY : recherche d'un symbole par son nom.
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    if sym.is_null() {
        return Err("posix_spawnattr_setjetsam_ext absente".into());
    }
    // SAFETY : signature de la SPI (libsyscall/wrappers/spawn/spawn_private.h dans les sources XNU).
    let set: SetJetsamExt = unsafe { std::mem::transmute::<*mut c_void, SetJetsamExt>(sym) };
    const MEMLIMIT_ACTIVE_FATAL: i16 = 0x04;
    const MEMLIMIT_INACTIVE_FATAL: i16 = 0x08;
    // Priorite -1 : inchangee.
    check(unsafe { set(attr, MEMLIMIT_ACTIVE_FATAL | MEMLIMIT_INACTIVE_FATAL, -1, mb, mb) }, "setjetsam_ext")
}

/// Lance `exe` avec `args`, environnement vide. `fds` : (descripteur du parent, numero dans le fils) ; tout autre
/// descripteur est ferme (`POSIX_SPAWN_CLOEXEC_DEFAULT`).
pub fn spawn(args: &[String], fds: &[(RawFd, RawFd)], memory_limit_mb: Option<i32>) -> Result<libc::pid_t, String> {
    spawn_with(args, fds, memory_limit_mb)
}

fn spawn_with(args: &[String], fds: &[(RawFd, RawFd)], memory_limit_mb: Option<i32>) -> Result<libc::pid_t, String> {
    let path = CString::new(exe()).unwrap();
    let owned: Vec<CString> =
        std::iter::once(exe()).chain(args.iter().cloned()).map(|a| CString::new(a).unwrap()).collect();
    let mut argv: Vec<*mut libc::c_char> = owned.iter().map(|a| a.as_ptr().cast_mut()).collect();
    argv.push(std::ptr::null_mut());
    let mut envp: Vec<*mut libc::c_char> = vec![std::ptr::null_mut()];
    let mut pid = 0;
    // SAFETY : structures initialisees puis detruites ici ; tableaux termines par un pointeur nul.
    unsafe {
        let mut actions: libc::posix_spawn_file_actions_t = std::ptr::null_mut();
        let mut attr: libc::posix_spawnattr_t = std::ptr::null_mut();
        check(libc::posix_spawn_file_actions_init(&mut actions), "file_actions_init")?;
        check(libc::posix_spawnattr_init(&mut attr), "spawnattr_init")?;
        let prepared = (|| -> Result<(), String> {
            check(
                libc::posix_spawnattr_setflags(&mut attr, libc::POSIX_SPAWN_CLOEXEC_DEFAULT as libc::c_short),
                "setflags",
            )?;
            for &(from, to) in fds {
                // dup2 sur lui-meme ne retire pas FD_CLOEXEC sur macOS : il faut addinherit_np.
                if from == to {
                    check(posix_spawn_file_actions_addinherit_np(&mut actions, to), "addinherit")?;
                } else {
                    check(libc::posix_spawn_file_actions_adddup2(&mut actions, from, to), "adddup2")?;
                }
            }
            if let Some(mb) = memory_limit_mb {
                set_memory_limit(&mut attr, mb)?;
            }
            check(
                libc::posix_spawn(&mut pid, path.as_ptr(), &actions, &attr, argv.as_mut_ptr(), envp.as_mut_ptr()),
                "posix_spawn",
            )
        })();
        libc::posix_spawn_file_actions_destroy(&mut actions);
        libc::posix_spawnattr_destroy(&mut attr);
        prepared?;
    }
    Ok(pid)
}

/// Attend le fils `pid` ; reprend sur EINTR ; le statut n'est jamais suppose.
pub fn wait(pid: libc::pid_t) -> Result<c_int, String> {
    let mut status = 0;
    loop {
        // SAFETY : attente d'un fils du processus courant.
        let rc = unsafe { libc::waitpid(pid, &mut status, 0) };
        if rc == pid {
            return Ok(status);
        }
        let err = std::io::Error::last_os_error();
        if rc == -1 && err.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return Err(format!("waitpid : {err}"));
    }
}

/// Fils termine sans attendre : `Some(statut)` s'il a fini (et est alors attendu), `None` sinon.
/// Le fils `pid` est-il termine ? Sans l'attendre : il reste a l'etat zombie, son PID reserve et ses compteurs lisibles.
/// `Err` : erreur definitive de `waitid` (fils inconnu, par exemple), a ne pas confondre avec « encore vivant ».
pub fn exited(pid: libc::pid_t) -> Result<bool, String> {
    loop {
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY : structure de sortie possedee ; WNOWAIT laisse le fils a l'etat zombie.
        let rc = unsafe {
            libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT)
        };
        if rc == 0 {
            return Ok(info.si_pid == pid);
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EINTR) {
            return Err(format!("waitid : {err}"));
        }
    }
}

/// Maximum de l'empreinte physique atteint par `pid` sur toute sa vie, tenu par le noyau (`ri_lifetime_max_phys_footprint`).
/// Lisible tant que le processus n'a pas ete attendu, zombie compris.
pub fn lifetime_peak(pid: libc::pid_t) -> Option<u64> {
    let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    // SAFETY : structure de la taille attendue par RUSAGE_INFO_V4.
    let rc =
        unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, (&mut info as *mut libc::rusage_info_v4).cast()) };
    (rc == 0).then_some(info.ri_lifetime_max_phys_footprint)
}

#[allow(dead_code)]
pub fn try_wait(pid: libc::pid_t) -> Option<c_int> {
    let mut status = 0;
    // SAFETY : attente non bloquante d'un fils du processus courant.
    (unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) } == pid).then_some(status)
}

pub fn describe(status: c_int) -> String {
    if libc::WIFEXITED(status) {
        format!("sortie {}", libc::WEXITSTATUS(status))
    } else if libc::WIFSIGNALED(status) {
        format!("signal {}", libc::WTERMSIG(status))
    } else {
        format!("statut {status:#x}")
    }
}

pub fn socketpair() -> Result<(OwnedFd, OwnedFd), String> {
    let mut fds = [0; 2];
    // SAFETY : tableau de deux descripteurs.
    if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) } != 0 {
        return Err(format!("socketpair : {}", std::io::Error::last_os_error()));
    }
    for fd in fds {
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    // SAFETY : descripteurs neufs, possedes ici.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

pub fn pipe() -> Result<(OwnedFd, OwnedFd), String> {
    let mut fds = [0; 2];
    // SAFETY : tableau de deux descripteurs.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(format!("pipe : {}", std::io::Error::last_os_error()));
    }
    for fd in fds {
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

/// Envoie `data` et les descripteurs `fds` (`SCM_RIGHTS`) sur la socket `sock`.
pub fn send_with_fds(sock: RawFd, data: &[u8], fds: &[RawFd]) -> Result<(), String> {
    let mut iov = libc::iovec { iov_base: data.as_ptr() as *mut c_void, iov_len: data.len() };
    let space = unsafe { libc::CMSG_SPACE(std::mem::size_of_val(fds) as u32) } as usize;
    let mut control = vec![0u8; space.max(1)];
    // SAFETY : msghdr rempli a la main ; le tampon de controle est assez grand pour `fds`.
    unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        if !fds.is_empty() {
            msg.msg_control = control.as_mut_ptr().cast();
            msg.msg_controllen = space as libc::socklen_t;
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of_val(fds) as u32) as libc::socklen_t;
            std::ptr::copy_nonoverlapping(fds.as_ptr(), libc::CMSG_DATA(cmsg).cast::<RawFd>(), fds.len());
        }
        let sent = libc::sendmsg(sock, &msg, 0);
        if sent < 0 {
            return Err(format!("sendmsg : {}", std::io::Error::last_os_error()));
        }
        // Envoi partiel : refuse (les descripteurs sont partis avec le debut, le message serait incomplet).
        if sent as usize != data.len() {
            return Err(format!("sendmsg : envoi partiel ({sent} sur {} octets)", data.len()));
        }
    }
    Ok(())
}

/// Recoit un message complet termine par `end` : descripteurs avec le premier fragment seulement, au plus
/// `max_len` octets, chaque fragment attendu au plus `timeout`.
pub fn recv_framed(
    sock: RawFd,
    max_fds: usize,
    end: &[u8],
    max_len: usize,
    timeout: Duration,
) -> Result<(Vec<u8>, Vec<OwnedFd>), String> {
    let (mut data, fds) = recv_with_fds(sock, max_fds)?;
    while !data.ends_with(end) {
        if data.len() >= max_len || !readable(sock, timeout) {
            return Err("message incomplet".into());
        }
        let (more, extra) = recv_with_fds(sock, 0)?;
        if more.is_empty() || !extra.is_empty() {
            return Err("message incomplet".into());
        }
        data.extend_from_slice(&more);
    }
    if data.len() > max_len {
        return Err("message trop long".into());
    }
    Ok((data, fds))
}

/// Recoit un message et au plus `max_fds` descripteurs. Un message tronque ou portant plus de descripteurs que
/// prevu est refuse (les descripteurs recus sont alors fermes par `OwnedFd`).
pub fn recv_with_fds(sock: RawFd, max_fds: usize) -> Result<(Vec<u8>, Vec<OwnedFd>), String> {
    let mut data = vec![0u8; 4096];
    let mut iov = libc::iovec { iov_base: data.as_mut_ptr().cast(), iov_len: data.len() };
    let space = unsafe { libc::CMSG_SPACE((8 * std::mem::size_of::<RawFd>()) as u32) } as usize;
    let mut control = vec![0u8; space];
    let mut fds = Vec::new();
    // SAFETY : tampons possedes ; les descripteurs recus sont pris en charge par OwnedFd aussitot.
    let n = unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = space as libc::socklen_t;
        let n = libc::recvmsg(sock, &mut msg, 0);
        if n < 0 {
            return Err(format!("recvmsg : {}", std::io::Error::last_os_error()));
        }
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let count = ((*cmsg).cmsg_len as usize - libc::CMSG_LEN(0) as usize) / std::mem::size_of::<RawFd>();
                let base = libc::CMSG_DATA(cmsg).cast::<RawFd>();
                for i in 0..count {
                    fds.push(OwnedFd::from_raw_fd(*base.add(i)));
                }
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
        // Canal en flux (la fin de fichier signale la mort du pair) : seuls les descripteurs peuvent etre tronques ;
        // un message n'a pas de bornes, chaque echange est donc un message court analyse strictement par l'appelant.
        if msg.msg_flags & libc::MSG_CTRUNC != 0 {
            return Err("descripteurs tronques".into());
        }
        n as usize
    };
    if fds.len() > max_fds {
        return Err(format!("{} descripteurs recus, {max_fds} au plus", fds.len()));
    }
    data.truncate(n);
    Ok((data, fds))
}

/// Le pair d'une socket en flux l'a-t-il fermee ? (lecture sans consommer, sans attendre)
pub fn peer_closed(sock: RawFd) -> bool {
    let mut byte = 0u8;
    // SAFETY : tampon d'un octet ; MSG_PEEK ne consomme rien.
    let n = unsafe { libc::recv(sock, (&mut byte as *mut u8).cast(), 1, libc::MSG_PEEK | libc::MSG_DONTWAIT) };
    n == 0
}

/// `pid` est-il vivant (pas a l'etat zombie) et enfant de `parent` ?
pub fn alive_child_of(pid: libc::pid_t, parent: libc::pid_t) -> bool {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as c_int;
    // SAFETY : structure de la taille annoncee.
    let n = unsafe {
        libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&mut info as *mut libc::proc_bsdinfo).cast(), size)
    };
    n == size
        && info.pbi_pid as libc::pid_t == pid
        && info.pbi_ppid as libc::pid_t == parent
        && info.pbi_status != libc::SZOMB
        && info.pbi_flags & PROC_FLAG_INEXIT == 0
}

/// Processus en cours de sortie (`sys/proc_info.h`) : refuse comme preuve.
const PROC_FLAG_INEXIT: u32 = 4;

/// Attend qu'un descripteur soit lisible, au plus `timeout`.
pub fn readable(fd: RawFd, timeout: Duration) -> bool {
    let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // SAFETY : un seul pollfd.
    unsafe { libc::poll(&mut p, 1, timeout.as_millis() as c_int) > 0 }
}

/// Descripteurs ouverts du processus courant (0 a 255).
/// Descripteurs ouverts, jusqu'a la limite du processus (`getdtablesize`).
pub fn open_fds() -> Vec<RawFd> {
    let max = unsafe { libc::getdtablesize() };
    (0..max).filter(|&fd| unsafe { libc::fcntl(fd, libc::F_GETFD) } != -1).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

    #[test]
    fn a_descriptor_crosses_the_socket_with_its_message() {
        let (a, b) = socketpair().unwrap();
        let (r, _w) = pipe().unwrap();
        send_with_fds(a.as_raw_fd(), b"GO", &[r.as_raw_fd()]).unwrap();
        let (data, fds) = recv_with_fds(b.as_raw_fd(), 1).unwrap();
        assert_eq!((data.as_slice(), fds.len()), (b"GO".as_slice(), 1));
        assert_ne!(fds[0].as_raw_fd(), r.as_raw_fd(), "nouveau descripteur cote reception");
    }

    #[test]
    fn a_framed_message_is_rebuilt_from_its_fragments() {
        let (a, b) = socketpair().unwrap();
        let (r, _w) = pipe().unwrap();
        send_with_fds(a.as_raw_fd(), b"GO\nx", &[r.as_raw_fd()]).unwrap();
        send_with_fds(a.as_raw_fd(), b"y\nFIN", &[]).unwrap();
        let (data, fds) = recv_framed(b.as_raw_fd(), 1, b"\nFIN", 64, Duration::from_millis(200)).unwrap();
        assert_eq!((data.as_slice(), fds.len()), (b"GO\nxy\nFIN".as_slice(), 1));
    }

    #[test]
    fn an_unterminated_or_oversized_message_is_refused() {
        let (a, b) = socketpair().unwrap();
        send_with_fds(a.as_raw_fd(), b"GO\nsans fin", &[]).unwrap();
        assert!(recv_framed(b.as_raw_fd(), 0, b"\nFIN", 64, Duration::from_millis(100)).is_err(), "sans FIN");
        send_with_fds(a.as_raw_fd(), &[b'x'; 80], &[]).unwrap();
        assert!(recv_framed(b.as_raw_fd(), 0, b"\nFIN", 64, Duration::from_millis(100)).is_err(), "trop long");
    }

    #[test]
    fn too_many_descriptors_are_refused_and_closed() {
        let (a, b) = socketpair().unwrap();
        let (r, w) = pipe().unwrap();
        send_with_fds(a.as_raw_fd(), b"GO", &[r.as_raw_fd(), w.as_raw_fd()]).unwrap();
        assert!(recv_with_fds(b.as_raw_fd(), 1).is_err());
        // Plus aucun ecrivain une fois `w` ferme ici : la copie recue a donc ete fermee (fin de fichier, pas EAGAIN).
        drop(w);
        unsafe { libc::fcntl(r.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
        let mut byte = 0u8;
        let n = unsafe { libc::read(r.as_raw_fd(), (&mut byte as *mut u8).cast(), 1) };
        assert_eq!(n, 0, "un ecrivain recu est reste ouvert");
    }

    #[test]
    fn exit_statuses_are_described() {
        assert_eq!(describe(6 << 8), "sortie 6");
        assert_eq!(describe(9), "signal 9");
    }
}
