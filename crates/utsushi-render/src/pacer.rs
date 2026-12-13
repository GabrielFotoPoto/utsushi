//! Présentation cadencée : décide, pour chaque image, de l'afficher, de l'attendre ou de la jeter, d'après
//! son horodatage (`pts_us`) et une horloge monotone fournie par l'appelant (microsecondes). Vidéo seule au
//! lot 1 : la première image fixe l'origine ; l'audio n'est pas pris en compte.

use std::time::Duration;

/// Retard au-delà duquel une image est jetée plutôt qu'affichée (3 images à 60 i/s).
pub const DEFAULT_MAX_LATE_US: u64 = 50_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// À afficher maintenant.
    Show,
    /// Trop tôt : attendre cette durée puis afficher.
    Wait(Duration),
    /// Trop tard : ne pas l'afficher (l'emplacement est rendu au décodeur sans avoir été lu).
    Drop,
}

#[derive(Clone, Debug)]
pub struct Pacer {
    /// (horodatage de l'image d'origine, instant où elle a été montrée), en microsecondes.
    anchor: Option<(i64, u64)>,
    rate_percent: u32,
    max_late_us: u64,
}

impl Default for Pacer {
    fn default() -> Self {
        Pacer::new(DEFAULT_MAX_LATE_US)
    }
}

impl Pacer {
    pub fn new(max_late_us: u64) -> Pacer {
        Pacer { anchor: None, rate_percent: 100, max_late_us }
    }

    pub fn set_rate_percent(&mut self, percent: u32) {
        self.rate_percent = percent.clamp(25, 400);
        self.reset();
    }

    /// Mesure sur une seconde de lecture continue, en amont de la décision de jeter une image tardive.
    pub fn sustainable_rate(&self, pts: i64, now: u64) -> Option<u32> {
        let (first_pts, first_now) = self.anchor?;
        let elapsed = now.checked_sub(first_now)?;
        if elapsed < 1_000_000 || self.rate_percent <= 100 {
            return None;
        }
        let measured = (i128::from(pts) - i128::from(first_pts)) * 100 / i128::from(elapsed);
        let measured = u32::try_from(measured).ok()?.clamp(25, 400);
        (measured * 105 < self.rate_percent * 100).then_some(measured)
    }

    /// Oublie l'origine : à appeler après un seek, une pause ou une reprise, pour que la prochaine
    /// image soit montrée aussitôt et devienne la nouvelle origine.
    pub fn reset(&mut self) {
        self.anchor = None;
    }

    /// `now_us` : horloge monotone de l'appelant. La première image après `reset` est toujours montrée.
    pub fn decide(&mut self, pts_us: i64, now_us: u64) -> Decision {
        let Some((anchor_pts, anchor_now)) = self.anchor else {
            self.anchor = Some((pts_us, now_us));
            return Decision::Show;
        };
        // Instant visé, en i128 : un horodatage hostile (borné par le contrat, mais pas ici) ne déborde pas.
        let due = i128::from(anchor_now)
            + (i128::from(pts_us) - i128::from(anchor_pts)) * 100 / i128::from(self.rate_percent);
        let now = i128::from(now_us);
        if due > now {
            Decision::Wait(Duration::from_micros(u64::try_from(due - now).unwrap_or(u64::MAX)))
        } else if now - due > i128::from(self.max_late_us) {
            Decision::Drop
        } else {
            Decision::Show
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: i64 = 16_667;

    #[test]
    fn dix_secondes_de_video_a_vitesse_double_durent_cinq_secondes() {
        let mut pacer = Pacer::default();
        pacer.set_rate_percent(200);
        assert_eq!(pacer.decide(0, 0), Decision::Show);
        for n in 1..=600 {
            let pts = n * 1_000_000 / 60;
            assert_eq!(pacer.decide(pts, 0), Decision::Wait(Duration::from_micros(pts as u64 / 2)));
            assert_eq!(pacer.decide(pts, pts as u64 / 2), Decision::Show);
        }
    }

    #[test]
    fn mesure_la_cadence_reelle_sur_une_seconde_continue() {
        let mut p = Pacer::default();
        p.set_rate_percent(400);
        p.decide(0, 0);
        assert_eq!(p.sustainable_rate(500_000, 250_000), None);
        assert_eq!(p.sustainable_rate(2_000_000, 1_000_000), Some(200));
        assert_eq!(p.sustainable_rate(4_000_000, 1_000_000), None);
    }

    #[test]
    fn la_premiere_image_est_montree_et_fixe_l_origine() {
        let mut p = Pacer::default();
        assert_eq!(p.decide(5_000_000, 1_000), Decision::Show);
        assert_eq!(p.decide(5_000_000 + FRAME, 1_000), Decision::Wait(Duration::from_micros(FRAME as u64)));
    }

    #[test]
    fn une_image_a_l_heure_est_montree() {
        let mut p = Pacer::default();
        p.decide(0, 100);
        assert_eq!(p.decide(FRAME, 100 + FRAME as u64), Decision::Show);
        assert_eq!(p.decide(2 * FRAME, 100 + 2 * FRAME as u64 + 10_000), Decision::Show);
    }

    #[test]
    fn une_image_trop_tot_attend_le_reste() {
        let mut p = Pacer::default();
        p.decide(0, 0);
        assert_eq!(p.decide(40_000, 10_000), Decision::Wait(Duration::from_micros(30_000)));
    }

    #[test]
    fn une_image_trop_en_retard_est_jetee_une_en_retard_tolerable_est_montree() {
        let mut p = Pacer::new(50_000);
        p.decide(0, 0);
        assert_eq!(p.decide(100_000, 150_001), Decision::Drop);
        assert_eq!(p.decide(100_000, 150_000), Decision::Show);
    }

    #[test]
    fn apres_reset_l_image_suivante_est_montree_meme_tres_en_avance_ou_en_retard() {
        let mut p = Pacer::default();
        p.decide(0, 0);
        p.reset();
        assert_eq!(p.decide(90_000_000, 5_000_000), Decision::Show);
        assert_eq!(p.decide(90_000_000 + FRAME, 5_000_000 + FRAME as u64), Decision::Show);
    }

    #[test]
    fn un_horodatage_en_arriere_est_jete_sans_debordement() {
        let mut p = Pacer::default();
        p.decide(1_000_000, 0);
        assert_eq!(p.decide(0, 500_000), Decision::Drop);
        assert_eq!(p.decide(i64::MIN, u64::MAX), Decision::Drop);
        assert!(matches!(p.decide(i64::MAX, 0), Decision::Wait(_)));
    }

    #[test]
    fn soixante_images_par_seconde_a_cadence_reelle_aucune_n_est_jetee() {
        let mut p = Pacer::default();
        let mut dropped = 0;
        for n in 0..600i64 {
            let pts = n * 1_000_000 / 60;
            // Horloge parfaite : chaque image arrive à l'instant visé.
            if p.decide(pts, 10_000 + pts as u64) == Decision::Drop {
                dropped += 1;
            }
        }
        assert_eq!(dropped, 0);
    }
}
