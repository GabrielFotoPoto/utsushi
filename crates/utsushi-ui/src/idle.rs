//! Masquage après inactivité : la barre de commandes du plein écran et le curseur de la souris (C37, C40).
//!
//! Logique pure : le temps est un paramètre (durée depuis un instant d'origine choisi par l'appelant), donc les
//! tests n'attendent jamais. Règle validée sur la maquette (choix 2, 2026-12-11) : visible au mouvement de souris ou à
//! une touche, masqué après 3 s d'inactivité, **sauf** si un contrôle de la barre a le focus clavier (aucune
//! exception pour un lecteur d'écran : décision du même jour).

use std::time::Duration;

/// Délai d'inactivité avant masquage (C37, C40).
pub const IDLE_DELAY: Duration = Duration::from_secs(3);

#[derive(Debug, Clone)]
pub struct IdleTimer {
    delay: Duration,
    last_activity: Duration,
    hidden: bool,
}

impl IdleTimer {
    /// Un élément visible, dont la dernière activité date de `now`.
    pub fn new(delay: Duration, now: Duration) -> IdleTimer {
        IdleTimer { delay, last_activity: now, hidden: false }
    }

    pub fn is_hidden(&self) -> bool {
        self.hidden
    }

    /// Mouvement de souris ou touche pressée. Renvoie `true` si l'élément réapparaît.
    pub fn activity(&mut self, now: Duration) -> bool {
        self.last_activity = self.last_activity.max(now);
        std::mem::replace(&mut self.hidden, false)
    }

    /// À appeler à intervalle régulier. `keep_visible` : un contrôle de la barre a le focus clavier (l'inactivité
    /// ne compte alors pas). Renvoie `true` si l'élément vient d'être masqué.
    pub fn poll(&mut self, now: Duration, keep_visible: bool) -> bool {
        if self.hidden {
            return false;
        }
        if keep_visible {
            // Le focus compte comme une activité : le délai repart quand le focus est perdu.
            self.last_activity = self.last_activity.max(now);
            return false;
        }
        if now.saturating_sub(self.last_activity) >= self.delay {
            self.hidden = true;
            return true;
        }
        false
    }

    /// Entrée en plein écran ou nouvel affichage : visible, délai remis à zéro.
    pub fn reset(&mut self, now: Duration) {
        self.last_activity = now;
        self.hidden = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(seconds: f32) -> Duration {
        Duration::from_secs_f32(seconds)
    }

    #[test]
    fn given_fullscreen_when_the_mouse_stays_still_for_3_seconds_then_it_hides() {
        let mut timer = IdleTimer::new(IDLE_DELAY, s(0.0));
        assert!(!timer.poll(s(2.9), false));
        assert!(!timer.is_hidden());
        assert!(timer.poll(s(3.0), false));
        assert!(timer.is_hidden());
        // Une fois masqué, plus de changement signalé.
        assert!(!timer.poll(s(10.0), false));
    }

    #[test]
    fn given_a_hidden_element_when_the_mouse_moves_then_it_reappears_at_the_first_movement_only() {
        let mut timer = IdleTimer::new(IDLE_DELAY, s(0.0));
        timer.poll(s(3.5), false);
        assert!(timer.activity(s(4.0)));
        assert!(!timer.activity(s(4.1)));
        assert!(!timer.is_hidden());
    }

    #[test]
    fn given_movements_when_they_keep_coming_then_the_delay_restarts_each_time() {
        let mut timer = IdleTimer::new(IDLE_DELAY, s(0.0));
        for step in 1..=10 {
            let now = s(step as f32 * 2.0);
            timer.activity(now);
            assert!(!timer.poll(now + s(2.5), false), "masqué trop tôt à l'étape {step}");
        }
    }

    #[test]
    fn given_a_control_with_the_keyboard_focus_when_idle_for_long_then_the_bar_stays_and_hides_3s_after_the_focus_leaves()
     {
        let mut timer = IdleTimer::new(IDLE_DELAY, s(0.0));
        assert!(!timer.poll(s(5.0), true));
        assert!(!timer.poll(s(60.0), true));
        assert!(!timer.is_hidden());
        // Le focus part à 60 s : le délai repart de là.
        assert!(!timer.poll(s(62.0), false));
        assert!(timer.poll(s(63.1), false));
    }

    #[test]
    fn given_a_reset_when_the_fullscreen_is_entered_then_the_element_is_visible_for_a_full_delay() {
        let mut timer = IdleTimer::new(IDLE_DELAY, s(0.0));
        timer.poll(s(4.0), false);
        timer.reset(s(10.0));
        assert!(!timer.is_hidden());
        assert!(!timer.poll(s(12.0), false));
        assert!(timer.poll(s(13.0), false));
    }

    #[test]
    fn given_a_clock_that_goes_back_when_polled_then_nothing_hides_or_panics() {
        let mut timer = IdleTimer::new(IDLE_DELAY, s(10.0));
        assert!(!timer.poll(s(1.0), false));
        assert!(!timer.activity(s(2.0)));
    }
}
