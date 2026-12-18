//! Faucheur : processus de confiance (il ne lit aucune donnee du media), lance par le principal. Il lance les fils
//! a la demande du principal, en est donc le parent, et les tue tous des que le principal disparait : la fin de sa
//! socket de commande (fermee par le noyau a la mort du principal, meme par `SIGKILL`) suffit. L'arret des fils ne
//! depend donc pas de leur cooperation (CM7). Un fils confine ne peut pas signaler le faucheur (CM9).
//!
//! Commandes (une par message sur le descripteur 3) :
//! - `S <role> <faute> <limite Mio ou 0>` avec deux descripteurs (socket du fils, sortie du fils) : lance
//!   `launch <role> <faute>` ; reponse `P <pid>` ou `E <raison>` ;
//! - `K <pid>` : tue et attend ; reponse `K <statut>` ;
//! - `W <pid>` : attend la fin (au plus 5 s) ; reponse `W <statut>` ou `W attente`.

use std::collections::BTreeSet;
use std::os::fd::{AsRawFd, RawFd};
use std::time::{Duration, Instant};

use crate::os;

const CONTROL_FD: RawFd = 3;

pub fn run() -> i32 {
    let mut children: BTreeSet<libc::pid_t> = BTreeSet::new();
    let devnull = std::fs::File::open("/dev/null").expect("/dev/null");
    loop {
        // Les fils finis sont attendus aussitot : un PID ne peut pas etre reutilise tant qu'il est dans la liste.
        children.retain(|&pid| os::try_wait(pid).is_none());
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
                let args = vec!["launch".to_string(), role.to_string(), fault.to_string(), limit.to_string()];
                let map = [(devnull.as_raw_fd(), 0), (out.as_raw_fd(), 1), (2, 2), (sock.as_raw_fd(), 3)];
                match os::spawn(&args, &map, None) {
                    Ok(pid) => {
                        children.insert(pid);
                        format!("P {pid}")
                    }
                    Err(e) => format!("E {e}"),
                }
            }
            (["K", pid], []) => match pid.parse::<libc::pid_t>() {
                Ok(pid) if children.remove(&pid) => {
                    unsafe { libc::kill(pid, libc::SIGKILL) };
                    format!("K {}", os::wait(pid).unwrap_or(-1))
                }
                _ => "K inconnu".to_string(),
            },
            (["W", pid], []) => match pid.parse::<libc::pid_t>() {
                Ok(pid) if children.contains(&pid) => {
                    let deadline = Instant::now() + Duration::from_secs(5);
                    loop {
                        if let Some(status) = os::try_wait(pid) {
                            children.remove(&pid);
                            break format!("W {status}");
                        }
                        if Instant::now() > deadline {
                            break "W attente".to_string();
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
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
