//! Anti-veille pendant la lecture seulement (C41).
//!
//! Le module passe par l'interface [`ExecutionState`] : le vrai système (`SetThreadExecutionState`) en production,
//! un faux qui enregistre les appels dans les tests. [`SleepGuard::update`] n'appelle le système **que sur un
//! changement d'état** (un appel par changement), et toujours depuis le même fil : `SetThreadExecutionState`
//! agit sur le fil appelant, donc le garde ne se déplace pas d'un fil à l'autre (il n'est pas `Send`). Si le
//! principal meurt, l'inhibition disparaît avec son fil (comportement du système, rien à nettoyer).

use std::marker::PhantomData;

/// Ce qu'on demande au système.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Lecture : écran et poste ne se mettent pas en veille (`ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED`).
    KeepAwake,
    /// Tout autre cas : seul `ES_CONTINUOUS` est rétabli, c'est-à-dire plus aucune demande.
    Release,
}

/// Le système qui reçoit les demandes.
pub trait ExecutionState {
    fn set(&mut self, mode: Mode);
}

/// Garde l'état courant et n'appelle le système que lorsqu'il change.
#[derive(Debug)]
pub struct SleepGuard<E: ExecutionState> {
    system: E,
    awake: bool,
    _same_thread: PhantomData<*const ()>,
}

impl<E: ExecutionState> SleepGuard<E> {
    pub fn new(system: E) -> SleepGuard<E> {
        SleepGuard { system, awake: false, _same_thread: PhantomData }
    }

    /// `playing` : la lecture avance (ni pause, ni fin de flux, ni erreur, ni fichier fermé).
    pub fn update(&mut self, playing: bool) {
        if playing != self.awake {
            self.awake = playing;
            self.system.set(if playing { Mode::KeepAwake } else { Mode::Release });
        }
    }

    pub fn is_keeping_awake(&self) -> bool {
        self.awake
    }
}

impl<E: ExecutionState> Drop for SleepGuard<E> {
    /// Fermeture de la fenêtre : l'inhibition est rétablie.
    fn drop(&mut self) {
        self.update(false);
    }
}

/// `SetThreadExecutionState` : le système réel.
#[cfg(windows)]
#[derive(Debug, Default)]
pub struct WindowsExecutionState;

#[cfg(windows)]
#[allow(unsafe_code)]
impl ExecutionState for WindowsExecutionState {
    fn set(&mut self, mode: Mode) {
        use windows::Win32::System::Power::{
            ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
        };
        let flags = match mode {
            Mode::KeepAwake => ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED,
            Mode::Release => ES_CONTINUOUS,
        };
        // SAFETY : appel sans pointeur, qui agit sur le fil appelant ; la valeur rendue (ancien état) ne sert pas.
        let _ = unsafe { SetThreadExecutionState(flags) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Clone, Default)]
    struct Recorder(Rc<RefCell<Vec<Mode>>>);

    impl ExecutionState for Recorder {
        fn set(&mut self, mode: Mode) {
            self.0.borrow_mut().push(mode);
        }
    }

    #[test]
    fn given_play_pause_resume_eos_when_updated_then_one_call_per_change() {
        let recorder = Recorder::default();
        let calls = recorder.0.clone();
        let mut guard = SleepGuard::new(recorder);
        guard.update(true); // lecture
        guard.update(true);
        guard.update(false); // pause
        guard.update(false);
        guard.update(true); // reprise
        guard.update(false); // fin du flux (Eos)
        assert_eq!(*calls.borrow(), [Mode::KeepAwake, Mode::Release, Mode::KeepAwake, Mode::Release]);
    }

    #[test]
    fn given_a_killed_child_when_playback_stops_then_the_inhibition_is_released_once() {
        let recorder = Recorder::default();
        let calls = recorder.0.clone();
        let mut guard = SleepGuard::new(recorder);
        guard.update(true);
        guard.update(false); // fils tué : plus de lecture
        guard.update(false);
        assert_eq!(*calls.borrow(), [Mode::KeepAwake, Mode::Release]);
        assert!(!guard.is_keeping_awake());
    }

    #[test]
    fn given_a_closed_window_when_the_guard_is_dropped_during_playback_then_the_inhibition_is_released() {
        let recorder = Recorder::default();
        let calls = recorder.0.clone();
        {
            let mut guard = SleepGuard::new(recorder);
            guard.update(true);
        }
        assert_eq!(*calls.borrow(), [Mode::KeepAwake, Mode::Release]);
    }

    #[test]
    fn given_a_guard_never_playing_when_dropped_then_the_system_is_never_called() {
        let recorder = Recorder::default();
        let calls = recorder.0.clone();
        drop(SleepGuard::new(recorder));
        assert!(calls.borrow().is_empty());
    }
}
