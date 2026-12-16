//! Molette : transforme les déplacements bruts (en pixels logiques, par Slint) en crans entiers, puis en entrées
//! de la table d'actions : molette verticale pour le volume, Maj+molette ou molette horizontale pour le saut (2.13).
//!
//! Une molette à crans livre 60 par cran ; un pavé tactile livre de petites valeurs en rafale. On accumule et on
//! ne rend un cran que lorsque le total atteint le seuil, pour que le pas reste le même quel que soit le
//! périphérique.

use crate::actions::{Gesture, Input, Modifiers};

/// Déplacement correspondant à un cran (valeur livrée par Slint pour un cran de molette).
pub const NOTCH: f32 = 60.0;

#[derive(Debug, Default, Clone)]
pub struct WheelAccumulator {
    total: f32,
}

impl WheelAccumulator {
    pub fn new() -> WheelAccumulator {
        WheelAccumulator::default()
    }

    /// Ajoute `delta` (positif : vers l'avant) et rend les crans atteints, dans l'ordre. Une valeur non finie est
    /// ignorée.
    pub fn push(&mut self, delta: f32) -> Vec<Gesture> {
        self.take_notches(delta)
            .into_iter()
            .map(|forward| if forward { Gesture::WheelForward } else { Gesture::WheelBackward })
            .collect()
    }

    /// Comme [`Self::push`], pour la molette horizontale. Le delta reçu de Slint est négatif quand la molette est
    /// physiquement inclinée vers la droite : winit inverse le signe de `WM_MOUSEHWHEEL` (event_loop.rs:1751) et
    /// Slint garde ce signe (winitwindowadapter.rs:1715) ; positif vers la gauche.
    pub fn push_horizontal(&mut self, delta: f32) -> Vec<Gesture> {
        self.take_notches(-delta)
            .into_iter()
            .map(|right| if right { Gesture::WheelRight } else { Gesture::WheelLeft })
            .collect()
    }

    fn take_notches(&mut self, delta: f32) -> Vec<bool> {
        if !delta.is_finite() {
            return Vec::new();
        }
        // Un changement de sens oublie le reste de l'autre sens.
        if self.total != 0.0 && (self.total > 0.0) != (delta > 0.0) {
            self.total = 0.0;
        }
        self.total += delta;
        let mut notches = Vec::new();
        while self.total.abs() >= NOTCH && notches.len() < 64 {
            let forward = self.total > 0.0;
            self.total -= if forward { NOTCH } else { -NOTCH };
            notches.push(forward);
        }
        if notches.len() == 64 {
            self.total = 0.0;
        }
        notches
    }
}

/// Convertit un événement de défilement Slint en entrées de la table : l'axe horizontal (molette inclinée ou
/// glissement latéral d'un pavé tactile, y compris Maj+molette converti par Windows) saute de 5 s et consomme le
/// modificateur ; l'axe vertical garde Maj pour le saut et règle le volume sans Maj.
pub fn scroll_inputs(
    vertical: &mut WheelAccumulator,
    vertical_shift: &mut WheelAccumulator,
    horizontal: &mut WheelAccumulator,
    delta_x: f32,
    delta_y: f32,
    shift: bool,
) -> Vec<Input> {
    // Axe dominant : un léger bruit latéral d'un pavé tactile ne doit pas détourner un défilement vertical.
    if delta_x != 0.0 && delta_x.abs() >= delta_y.abs() {
        return horizontal.push_horizontal(delta_x).into_iter().map(Input::gesture).collect();
    }
    let (accumulator, modifiers) = if shift {
        (vertical_shift, Modifiers { ctrl: false, alt: false, shift: true })
    } else {
        (vertical, Modifiers::NONE)
    };
    accumulator.push(delta_y).into_iter().map(|gesture| Input::Gesture(gesture, modifiers)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_one_notch_when_pushed_then_one_gesture_in_the_right_direction() {
        let mut wheel = WheelAccumulator::new();
        assert_eq!(wheel.push(60.0), [Gesture::WheelForward]);
        assert_eq!(wheel.push(-60.0), [Gesture::WheelBackward]);
    }

    #[test]
    fn given_small_touchpad_deltas_when_pushed_then_a_notch_comes_only_when_the_total_reaches_it() {
        let mut wheel = WheelAccumulator::new();
        assert!(wheel.push(20.0).is_empty());
        assert!(wheel.push(20.0).is_empty());
        assert_eq!(wheel.push(20.0), [Gesture::WheelForward]);
        assert!(wheel.push(10.0).is_empty());
    }

    #[test]
    fn given_a_fast_wheel_when_pushed_then_several_notches_come_at_once() {
        let mut wheel = WheelAccumulator::new();
        assert_eq!(wheel.push(180.0), [Gesture::WheelForward; 3]);
    }

    #[test]
    fn given_a_change_of_direction_when_pushed_then_the_leftover_of_the_other_direction_is_forgotten() {
        let mut wheel = WheelAccumulator::new();
        assert!(wheel.push(50.0).is_empty());
        assert!(wheel.push(-50.0).is_empty());
        assert_eq!(wheel.push(-10.0), [Gesture::WheelBackward]);
    }

    #[test]
    fn given_hostile_values_when_pushed_then_nothing_blows_up() {
        let mut wheel = WheelAccumulator::new();
        assert!(wheel.push(f32::NAN).is_empty());
        assert!(wheel.push(f32::INFINITY).is_empty());
        assert_eq!(wheel.push(f32::MAX).len(), 64, "borné");
        assert!(wheel.push(1.0).is_empty());
    }

    #[test]
    fn given_a_horizontal_notch_when_pushed_horizontal_then_it_is_a_right_or_left_gesture() {
        let mut wheel = WheelAccumulator::new();
        assert_eq!(wheel.push_horizontal(-60.0), [Gesture::WheelRight], "inclinaison à droite : delta_x négatif");
        assert_eq!(wheel.push_horizontal(60.0), [Gesture::WheelLeft], "inclinaison à gauche : delta_x positif");
        assert!(wheel.push_horizontal(-20.0).is_empty());
        assert!(wheel.push_horizontal(-20.0).is_empty());
        assert_eq!(wheel.push_horizontal(-20.0), [Gesture::WheelRight], "pavé tactile accumulé");
    }

    #[test]
    fn given_a_scroll_event_when_converted_then_vertical_moves_volume_and_shift_or_horizontal_seeks() {
        use crate::actions::{Input, Modifiers};

        let shift = Modifiers { ctrl: false, alt: false, shift: true };
        let mut vertical = WheelAccumulator::new();
        let mut vertical_shift = WheelAccumulator::new();
        let mut horizontal = WheelAccumulator::new();
        assert_eq!(
            scroll_inputs(&mut vertical, &mut vertical_shift, &mut horizontal, 0.0, 60.0, false),
            [Input::gesture(Gesture::WheelForward)]
        );
        assert_eq!(
            scroll_inputs(&mut vertical, &mut vertical_shift, &mut horizontal, 0.0, -60.0, false),
            [Input::gesture(Gesture::WheelBackward)]
        );
        assert_eq!(
            scroll_inputs(&mut vertical, &mut vertical_shift, &mut horizontal, 0.0, 60.0, true),
            [Input::Gesture(Gesture::WheelForward, shift)],
            "Maj+molette verticale : même saut que l'ancienne molette"
        );
        assert_eq!(
            scroll_inputs(&mut vertical, &mut vertical_shift, &mut horizontal, -60.0, 0.0, true),
            [Input::gesture(Gesture::WheelRight)],
            "inclinaison physique à droite (delta_x négatif reçu de Slint) : le modificateur est consommé"
        );
        assert_eq!(
            scroll_inputs(&mut vertical, &mut vertical_shift, &mut horizontal, 60.0, 0.0, false),
            [Input::gesture(Gesture::WheelLeft)],
            "inclinaison à gauche ou glissement latéral : même saut"
        );
        assert_eq!(
            scroll_inputs(&mut vertical, &mut vertical_shift, &mut horizontal, 1.0, 60.0, false),
            [Input::gesture(Gesture::WheelForward)],
            "bruit latéral faible : l'axe vertical reste le volume"
        );
        assert!(
            scroll_inputs(&mut vertical, &mut vertical_shift, &mut horizontal, f32::NAN, f32::NAN, false).is_empty()
        );
    }

    #[test]
    fn given_vertical_leftovers_when_shift_is_toggled_then_volume_and_shift_seek_do_not_share_them() {
        use crate::actions::{Input, Modifiers};

        let shift = Modifiers { ctrl: false, alt: false, shift: true };
        let mut vertical = WheelAccumulator::new();
        let mut vertical_shift = WheelAccumulator::new();
        let mut horizontal = WheelAccumulator::new();
        assert!(scroll_inputs(&mut vertical, &mut vertical_shift, &mut horizontal, 0.0, 40.0, false).is_empty());
        assert!(
            scroll_inputs(&mut vertical, &mut vertical_shift, &mut horizontal, 0.0, 20.0, true).is_empty(),
            "le geste Maj n'a pas atteint un cran"
        );
        assert_eq!(
            scroll_inputs(&mut vertical, &mut vertical_shift, &mut horizontal, 0.0, 40.0, true),
            [Input::Gesture(Gesture::WheelForward, shift)],
            "le geste Maj accumule ses propres crans"
        );
        assert_eq!(
            scroll_inputs(&mut vertical, &mut vertical_shift, &mut horizontal, 0.0, 20.0, false),
            [Input::gesture(Gesture::WheelForward)],
            "le reliquat du volume est resté à 40"
        );
    }
}
