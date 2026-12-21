//! Second dispositif d'arrêt : si le faucheur est tué, tombe en panne ou se fige, le principal tue lui-même les fils
//! (réserve 3 de l'issue #198). En temps normal, le principal arrête les fils un par un, et le faucheur les tue tous à la
//! mort du principal.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::os::{self, Identity};

/// Les fils en vie, tels que le principal les connaît.
#[derive(Debug, Default)]
pub(super) struct Registry(Mutex<State>);

#[derive(Debug, Default)]
struct State {
    reaper_lost: bool,
    children: Vec<Identity>,
    /// Tués alors que le faucheur était occupé : à récolter dès qu'il est libre, sinon ils restent zombies.
    unreaped: Vec<Identity>,
}

impl Registry {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Inscrit un fils ; il est tué aussitôt si le faucheur vient de disparaître.
    pub(super) fn add(&self, child: Identity) {
        let mut state = self.state();
        if state.reaper_lost {
            os::kill_if_same(child);
        } else {
            state.children.push(child);
        }
    }

    pub(super) fn remove(&self, child: Identity) {
        self.state().children.retain(|&known| known != child);
    }

    pub(super) fn reap_later(&self, child: Identity) {
        self.state().unreaped.push(child);
    }

    pub(super) fn take_unreaped(&self) -> Vec<Identity> {
        std::mem::take(&mut self.state().unreaped)
    }

    #[cfg(all(feature = "test-faults", debug_assertions))]
    pub(super) fn forget(&self) {
        self.state().children.clear();
    }

    /// Le faucheur ne protège plus rien : tue tous les fils connus, et tout fils inscrit ensuite.
    pub(super) fn reaper_lost(&self) {
        let mut state = self.state();
        state.reaper_lost = true;
        state.children.drain(..).for_each(os::kill_if_same);
    }
}

/// Attend que `child` ne tourne plus, au plus `limit`.
pub(super) fn wait_gone(child: Identity, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    while os::identity(child.pid) == Some(child) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sleeper() -> Identity {
        let pid = os::spawn(c"/bin/sleep", &[c"30".into()], &[], None, os::SessionOf::Parent).unwrap();
        os::identity(pid).unwrap()
    }

    #[test]
    fn losing_the_reaper_kills_known_children_and_late_ones() {
        let registry = Registry::default();
        let (known, forgotten, late) = (sleeper(), sleeper(), sleeper());
        registry.add(known);
        registry.add(forgotten);
        registry.remove(forgotten);
        registry.reaper_lost();
        assert!(wait_gone(known, Duration::from_secs(2)));
        assert!(!wait_gone(forgotten, Duration::from_millis(50)), "retiré du registre, il n'est plus visé");
        registry.add(late);
        assert!(wait_gone(late, Duration::from_secs(2)), "inscrit après la perte du faucheur");
        os::kill(forgotten.pid);
        for child in [known, forgotten, late] {
            os::reap(child.pid).unwrap();
        }
    }

    #[test]
    fn a_reused_pid_is_never_killed() {
        let child = sleeper();
        os::kill_if_same(Identity { started: (0, 0), ..child });
        assert!(!wait_gone(child, Duration::from_millis(50)), "même PID, autre processus : épargné");
        os::kill_if_same(child);
        os::reap(child.pid).unwrap();
    }
}
