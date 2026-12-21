//! Faucheur : processus de confiance (il ne lit aucune donnee du media), lance par le principal. Il lance les fils
//! a la demande du principal, en est donc le parent, et les tue tous des que le principal disparait : la fin de sa
//! socket de commande (fermee par le noyau a la mort du principal, meme par `SIGKILL`) suffit. L'arret des fils ne
//! depend donc pas de leur cooperation (CM7). Un fils confine ne peut pas signaler le faucheur (CM9).
//!
//! Commandes (une par message sur le descripteur 3) :
//! - `S <role> <faute> <limite Mio ou 0>` avec deux descripteurs (socket du fils, sortie du fils) : lance
//!   `child <role> <faute>`, limite memoire noyau posee a la creation ; reponse `P <pid>` ou `E <raison>` ;
//! - `K <pid>` : tue et attend ; reponse `K <statut> <pic>` ;
//! - `W <pid>` : attend la fin (au plus 5 s) ; reponse `W <statut> <pic>` ou `W attente`.
//!
//! `<pic>` : maximum de l'empreinte physique du fils sur toute sa vie, lu par le noyau une fois le fils termine et
//! avant de l'attendre (octets, ou `?`).
//!
//! Un fils n'est attendu (son PID libere) que sur `K` ou `W` : tant que le principal decide, son PID reste reserve,
//! et son statut de sortie n'est jamais perdu. Pendant `W`, la fin du canal de commande reste surveillee.

use std::collections::BTreeSet;
use std::os::fd::{AsRawFd, RawFd};
use std::time::{Duration, Instant};

use crate::os;

const CONTROL_FD: RawFd = 3;

pub fn run() -> i32 {
    let mut children: BTreeSet<libc::pid_t> = BTreeSet::new();
    let devnull = std::fs::File::open("/dev/null").expect("/dev/null");
    loop {
        if !os::readable(CONTROL_FD, Duration::from_millis(100)) {
            continue;
        }
        let Ok((data, fds)) = os::recv_with_fds(CONTROL_FD, 2) else {
            return kill_all(&children);
        };
        if data.is_empty() {
            return kill_all(&children);
        }
        let text = String::from_utf8_lossy(&data).into_owned();
        let words: Vec<&str> = text.split(' ').collect();
        let reply = match (words.as_slice(), fds.as_slice()) {
            (["S", role, fault, limit], [sock, out]) => {
                let limit: i32 = limit.parse().unwrap_or(0);
                let args = vec!["child".to_string(), role.to_string(), fault.to_string()];
                // Sortie d'erreur vers /dev/null : aucun canal de plus vers l'exterieur (CM3).
                let map =
                    [(devnull.as_raw_fd(), 0), (out.as_raw_fd(), 1), (devnull.as_raw_fd(), 2), (sock.as_raw_fd(), 3)];
                match os::spawn(&args, &map, (limit > 0).then_some(limit)) {
                    Ok(pid) => {
                        children.insert(pid);
                        format!("P {pid}")
                    }
                    Err(e) => format!("E {e}"),
                }
            }
            (["K", pid], []) => match pid.parse::<libc::pid_t>() {
                // Le fils reste enregistre jusqu'a sa recolte : si le principal meurt pendant l'attente, il est
                // tue avec les autres.
                Ok(pid) if children.contains(&pid) => {
                    // SAFETY : signal a un fils non recolte (son PID ne peut pas avoir ete reutilise).
                    unsafe { libc::kill(pid, libc::SIGKILL) };
                    match await_exit(pid, Duration::from_secs(5)) {
                        Exit::Done => {
                            children.remove(&pid);
                            finish(pid, "K")
                        }
                        Exit::Timeout => "K attente".to_string(),
                        Exit::Error(e) => format!("K erreur {e}"),
                        Exit::PrincipalGone => return kill_all(&children),
                    }
                }
                _ => "K inconnu".to_string(),
            },
            (["W", pid], []) => match pid.parse::<libc::pid_t>() {
                Ok(pid) if children.contains(&pid) => match await_exit(pid, Duration::from_secs(5)) {
                    Exit::Done => {
                        children.remove(&pid);
                        finish(pid, "W")
                    }
                    Exit::Timeout => "W attente".to_string(),
                    Exit::Error(e) => format!("W erreur {e}"),
                    Exit::PrincipalGone => return kill_all(&children),
                },
                _ => "W inconnu".to_string(),
            },
            _ => "E commande".to_string(),
        };
        drop(fds);
        if os::send_with_fds(CONTROL_FD, reply.as_bytes(), &[]).is_err() {
            return kill_all(&children);
        }
    }
}

enum Exit {
    Done,
    Timeout,
    Error(String),
    PrincipalGone,
}

/// Attend la fin de `pid` sans le recolter, au plus `limit`, en surveillant la mort du principal.
fn await_exit(pid: libc::pid_t, limit: Duration) -> Exit {
    let deadline = Instant::now() + limit;
    loop {
        match os::exited(pid) {
            Ok(true) => return Exit::Done,
            Ok(false) => {}
            Err(e) => return Exit::Error(e.replace(' ', "_")),
        }
        if os::peer_closed(CONTROL_FD) {
            return Exit::PrincipalGone;
        }
        if Instant::now() > deadline {
            return Exit::Timeout;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Fils termine (zombie) : lit son pic, puis l'attend ; reponse `<prefixe> <statut> <pic>`.
fn finish(pid: libc::pid_t, prefix: &str) -> String {
    let peak = os::lifetime_peak(pid).map_or("?".to_string(), |p| p.to_string());
    format!("{prefix} {} {peak}", os::wait(pid).unwrap_or(-1))
}

/// Le principal a disparu : tous les fils sont tues sans condition, puis attendus.
fn kill_all(children: &BTreeSet<libc::pid_t>) -> i32 {
    for &pid in children {
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    for &pid in children {
        let _ = os::wait(pid);
    }
    0
}
