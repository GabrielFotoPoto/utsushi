//! Molette : transforme les déplacements bruts (en pixels logiques, par Slint) en crans entiers (C40).
//!
//! Une molette à crans livre 60 par cran ; un pavé tactile livre de petites valeurs en rafale. On accumule et on
//! ne rend un cran que lorsque le total atteint le seuil, pour que le pas reste de 5 s par cran quel que soit le
//! périphérique.

use crate::actions::Gesture;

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
            notches.push(if forward { Gesture::WheelForward } else { Gesture::WheelBackward });
        }
        if notches.len() == 64 {
            self.total = 0.0;
        }
        notches
    }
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
}
