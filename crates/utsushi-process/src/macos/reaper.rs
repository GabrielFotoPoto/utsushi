//! Faucheur : processus de confiance, parent de tous les fils. Il ne lit aucune donnée du média.
//!
//! Il ne fait que répondre au principal, sans jamais attendre un fils. Il surveille aussi la mort du principal, sans se
//! fier à la seule fermeture du canal de commande, dont une copie a pu fuir. Il tue alors tous les fils encore en vie,
//! sans leur coopération (CM7).

use std::collections::BTreeSet;
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::process::ExitCode;

use super::os::SessionOf;
use super::protocol::{self, Reply, Request, SPAWN_FDS};
use super::{CONTROL_FD, os};

/// Corps du programme `utsushi-reaper`. Le canal de commande est le descripteur 3.
pub fn reaper_main() -> ExitCode {
    // SAFETY : descripteur hérité, gardé ouvert jusqu'à la fin du processus ; sa nature est vérifiée avant usage.
    let control = unsafe { BorrowedFd::borrow_raw(CONTROL_FD) };
    if !matches!(os::file_kind(control), Ok(libc::S_IFSOCK)) {
        return ExitCode::from(2);
    }
    // SAFETY : simple lecture du PID du parent.
    let principal = unsafe { libc::getppid() };
    // Principal déjà mort : le faucheur a été adopté par launchd (PID 1), rien à lancer.
    if principal <= 1 || !shut_down_when_gone(principal) {
        return ExitCode::from(3);
    }
    // Dossier de travail neutre, hérité par les fils : aucun lien avec celui du principal.
    if std::env::set_current_dir("/").is_err() {
        return ExitCode::from(3);
    }
    let Ok(null) = File::open("/dev/null") else { return ExitCode::from(3) };
    let mut children = Children { alive: BTreeSet::new(), null };
    // Fin de fichier (principal mort) ou message invalide : dans les deux cas, plus rien ne doit tourner.
    while let Ok((request, fds)) = protocol::receive_request(control) {
        let reply = children.handle(request, &fds);
        if protocol::send_reply(control, &reply).is_err() {
            break;
        }
    }
    ExitCode::SUCCESS
}

/// Coupe le canal de commande dès que le principal est mort, ou si sa surveillance est impossible.
fn shut_down_when_gone(principal: libc::pid_t) -> bool {
    std::thread::Builder::new()
        .spawn(move || {
            let _ = os::wait_exit_of(principal);
            // SAFETY : descripteur vérifié par `reaper_main` et ouvert jusqu'à la fin du processus.
            os::shut_down(unsafe { BorrowedFd::borrow_raw(CONTROL_FD) });
        })
        .is_ok()
}

/// Les fils non récoltés : leurs PID ne peuvent pas être réutilisés. Tous sont tués quand la structure est détruite,
/// panique comprise.
struct Children {
    alive: BTreeSet<libc::pid_t>,
    null: File,
}

impl Children {
    fn handle(&mut self, request: Request, fds: &[OwnedFd]) -> Reply {
        match request {
            Request::Spawn { role, exe, args } => {
                let [input, output, control] = fds else { return Reply::Failed(None) };
                const { assert!(SPAWN_FDS == 3) };
                let map =
                    [(input.as_fd(), 0), (output.as_fd(), 1), (self.null.as_fd(), 2), (control.as_fd(), CONTROL_FD)];
                match os::spawn(&exe, &args, &map, role.memory_limit(), SessionOf::Parent) {
                    Ok(pid) => {
                        self.alive.insert(pid);
                        Reply::Spawned(pid)
                    }
                    Err(e) => Reply::Failed(e.raw_os_error()),
                }
            }
            Request::Kill(pid) if self.alive.contains(&pid) => {
                os::kill(pid);
                Reply::Killed
            }
            Request::Poll(pid) if self.alive.contains(&pid) => self.poll(pid),
            Request::Kill(_) | Request::Poll(_) => Reply::UnknownChild,
        }
    }

    fn poll(&mut self, pid: libc::pid_t) -> Reply {
        match os::try_reap(pid) {
            Ok(None) => Reply::Running,
            Ok(Some(end)) => {
                self.alive.remove(&pid);
                Reply::Ended(end)
            }
            Err(e) => self.forget_if_not_a_child(pid, &e),
        }
    }

    fn forget_if_not_a_child(&mut self, pid: libc::pid_t, error: &io::Error) -> Reply {
        if error.raw_os_error() == Some(libc::ECHILD) {
            self.alive.remove(&pid);
            return Reply::UnknownChild;
        }
        Reply::Failed(error.raw_os_error())
    }
}

impl Drop for Children {
    fn drop(&mut self) {
        // Tous tués d'abord, récoltés ensuite : la fin lente de l'un ne retarde pas l'arrêt des autres.
        self.alive.iter().for_each(|&pid| os::kill(pid));
        for &pid in &self.alive {
            let _ = os::reap(pid);
        }
    }
}
