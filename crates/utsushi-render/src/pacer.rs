//! Présentation cadencée : décide, pour chaque image, de l'afficher, de l'attendre ou de la jeter, d'après
//! son horodatage (`pts_us`) et une horloge fournie par l'appelant (microsecondes). Sans audio, l'horloge
//! murale est ancrée sur la première image (`decide`) ; avec une piste audio active, l'horloge audio maître
//! est la référence absolue, sans ancre (`decide_master`).

use std::time::Duration;

/// Retard au-delà duquel une image est jetée plutôt qu'affichée (3 images à 60 i/s).
pub const DEFAULT_MAX_LATE_US: u64 = 50_000;

/// Durée d'une fenêtre de mesure de la cadence réelle (C72).
const WINDOW_US: u64 = 1_000_000;

/// Fenêtres lentes de suite avant de ramener la vitesse (C72) : une seule serait déclenchée par un à-coup isolé.
const SLOW_WINDOWS_TO_LIMIT: u8 = 2;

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
    /// Début de la fenêtre de mesure de la cadence (même forme que `anchor`), avancée à chaque mesure.
    window: Option<(i64, u64)>,
    /// Fenêtres de mesure consécutives sous le seuil.
    slow_windows: u8,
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
        Pacer { anchor: None, window: None, slow_windows: 0, rate_percent: 100, max_late_us }
    }

    /// Vitesse appliquée, en pour cent de la vitesse normale.
    pub fn rate_percent(&self) -> u32 {
        self.rate_percent
    }

    /// Fixe la vitesse (25 - 400 %) et oublie l'origine : la prochaine image la fixe de nouveau.
    pub fn set_rate_percent(&mut self, percent: u32) {
        self.rate_percent = percent.clamp(25, 400);
        self.reset();
    }

    /// Mesure par fenêtres d'au moins une seconde de lecture continue, en amont de la décision de jeter une image
    /// tardive. Au-dessus de 1x, si les images arrivent à une cadence qui tient moins de 95 % de la vitesse appliquée
    /// pendant `SLOW_WINDOWS_TO_LIMIT` fenêtres de suite, rend la vitesse que le décodeur tient réellement, en pour
    /// cent, mesurée sur la dernière fenêtre. Un à-coup isolé (une fenêtre lente entre deux bonnes) ne déclenche rien,
    /// et la mesure ne s'accumule pas depuis le début de la lecture.
    pub fn sustainable_rate(&mut self, pts: i64, now: u64) -> Option<u32> {
        let (start_pts, start_now) = self.window?;
        let elapsed = now.checked_sub(start_now)?;
        if elapsed < WINDOW_US || self.rate_percent <= 100 {
            return None;
        }
        self.window = Some((pts, now));
        let measured = (i128::from(pts) - i128::from(start_pts)) * 100 / i128::from(elapsed);
        let measured = u32::try_from(measured).ok()?.clamp(25, 400);
        if measured * 105 >= self.rate_percent * 100 {
            self.slow_windows = 0;
            return None;
        }
        self.slow_windows += 1;
        (self.slow_windows >= SLOW_WINDOWS_TO_LIMIT).then_some(measured)
    }

    /// Oublie l'origine : à appeler après un seek, une pause ou une reprise, pour que la prochaine
    /// image soit montrée aussitôt et devienne la nouvelle origine.
    pub fn reset(&mut self) {
        self.anchor = None;
        self.window = None;
        self.slow_windows = 0;
    }

    /// `now_us` : horloge monotone de l'appelant. La première image après `reset` est toujours montrée.
    pub fn decide(&mut self, pts_us: i64, now_us: u64) -> Decision {
        let Some((anchor_pts, anchor_now)) = self.anchor else {
            self.anchor = Some((pts_us, now_us));
            self.window = self.anchor;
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

    /// Décision sur une horloge audio maître absolue (même échelle médias que `pts_us`) : la date visée est
    /// directement `pts_us`, sans ancre ni dérive cumulative. La vitesse reste portée par `rate_percent` côté
    /// appelant (l'horloge audio maître n'est utilisée qu'à 1x tant que S.8 n'ajuste pas le son).
    pub fn decide_master(&mut self, pts_us: i64, clock_us: i64) -> Decision {
        let due = i128::from(pts_us);
        let now = i128::from(clock_us);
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

    /// Joue `seconds` secondes de vidéo à `fps` images par seconde sur une horloge simulée : chaque image est attendue
    /// jusqu'à son échéance, plus `lateness(n)` microsecondes de retard de l'appelant. Rend la durée réelle écoulée
    /// jusqu'à la dernière image montrée, et le nombre d'images jetées.
    fn play(rate: u32, seconds: i64, fps: i64, lateness: impl Fn(i64) -> u64) -> (u64, u32) {
        let mut pacer = Pacer::default();
        pacer.set_rate_percent(rate);
        let (mut now, mut last_shown, mut dropped) = (0_u64, 0_u64, 0);
        for n in 0..seconds * fps {
            let pts = n * 1_000_000 / fps;
            loop {
                match pacer.decide(pts, now) {
                    Decision::Wait(wait) => now += wait.as_micros() as u64 + lateness(n),
                    Decision::Show => {
                        last_shown = now;
                        break;
                    }
                    Decision::Drop => {
                        dropped += 1;
                        break;
                    }
                }
            }
        }
        (last_shown, dropped)
    }

    /// C70 (docs/LOT-2.md, 2.11) : tolérance de 5 % sur la durée, et au plus 1 image jetée sur 100 (borne choisie ici,
    /// le cadrage dit seulement « sous une borne »).
    const RATE_TOLERANCE_PERCENT: u64 = 5;
    const MAX_DROPPED_PERCENT: u32 = 1;

    #[test]
    fn dix_secondes_de_video_a_vitesse_double_durent_cinq_secondes_a_5_pour_cent_pres_sans_images_jetees() {
        let (elapsed, dropped) = play(200, 10, 60, |_| 0);
        let expected = 5_000_000_u64;
        assert!(
            elapsed.abs_diff(expected) * 100 <= expected * RATE_TOLERANCE_PERCENT,
            "durée {elapsed} us au lieu de {expected} us à 5 % près"
        );
        assert_eq!(dropped, 0, "une horloge sans retard ne jette rien");
    }

    #[test]
    fn dix_secondes_de_video_a_vitesse_double_restent_dans_la_tolerance_avec_un_appelant_en_retard_de_quelques_ms() {
        // Un appelant qui se réveille 2 ms trop tard à chaque attente : l'ancre est la première image, le retard ne
        // s'accumule donc pas et la durée totale reste dans la tolérance, sans dépasser la borne d'images jetées.
        let (elapsed, dropped) = play(200, 10, 60, |n| 1_000 + (n as u64 % 3) * 500);
        let expected = 5_000_000_u64;
        assert!(elapsed.abs_diff(expected) * 100 <= expected * RATE_TOLERANCE_PERCENT, "durée {elapsed} us");
        assert!(dropped * 100 <= 600 * MAX_DROPPED_PERCENT, "{dropped} images jetées sur 600");
    }

    #[test]
    fn les_autres_vitesses_de_la_liste_tiennent_aussi_la_tolerance() {
        for rate in [25_u32, 50, 75, 100, 125, 150, 200, 300, 400] {
            let (elapsed, dropped) = play(rate, 10, 60, |_| 0);
            let expected = 10_000_000 * 100 / u64::from(rate);
            assert!(elapsed.abs_diff(expected) * 100 <= expected * RATE_TOLERANCE_PERCENT, "{rate} % : {elapsed} us");
            assert_eq!(dropped, 0, "{rate} %");
        }
    }

    #[test]
    fn la_vitesse_est_ramenee_aux_bornes_25_et_400() {
        let mut pacer = Pacer::default();
        pacer.set_rate_percent(1);
        assert_eq!(pacer.rate_percent(), 25);
        pacer.set_rate_percent(10_000);
        assert_eq!(pacer.rate_percent(), 400);
    }

    /// Un décodeur simulé : chaque seconde d'horloge, il livre `content_us` de vidéo de plus.
    struct Feed {
        pacer: Pacer,
        content_end: i64,
    }

    impl Feed {
        fn at(rate: u32) -> Feed {
            let mut pacer = Pacer::default();
            pacer.set_rate_percent(rate);
            pacer.decide(0, 0);
            Feed { pacer, content_end: 0 }
        }

        fn second(&mut self, window: u64, content_us: i64) -> Option<u32> {
            self.content_end += content_us;
            self.pacer.sustainable_rate(self.content_end, window * 1_000_000)
        }
    }

    #[test]
    fn mesure_la_cadence_reelle_sur_une_seconde_continue() {
        let mut feed = Feed::at(400);
        assert_eq!(feed.pacer.sustainable_rate(500_000, 250_000), None, "pas encore une seconde");
        // Deux secondes de suite à 2x : la première mesure alerte seulement, la seconde déclenche le repli.
        let mut feed = Feed::at(400);
        assert_eq!(feed.second(1, 2_000_000), None);
        assert_eq!(feed.second(2, 2_000_000), Some(200));
        // La cadence que le décodeur tient (4x) ne déclenche rien, même longtemps.
        let mut holds = Feed::at(400);
        for window in 1..=5 {
            assert_eq!(holds.second(window, 4_000_000), None, "seconde {window}");
        }
    }

    #[test]
    fn un_a_coup_isole_apres_la_premiere_seconde_ne_declenche_pas_le_repli() {
        let mut feed = Feed::at(400);
        assert_eq!(feed.second(1, 4_000_000), None);
        // Une seconde à 3x (arrêt de disque, ordonnancement) entre des secondes à 4x : rien ne change.
        assert_eq!(feed.second(2, 3_000_000), None);
        for window in 3..=6 {
            assert_eq!(feed.second(window, 4_000_000), None, "seconde {window}");
        }
        // Deux à-coups séparés par une bonne seconde ne s'additionnent pas non plus.
        assert_eq!(feed.second(7, 3_000_000), None);
        assert_eq!(feed.second(8, 4_000_000), None);
        assert_eq!(feed.second(9, 3_000_000), None);
        assert_eq!(feed.second(10, 4_000_000), None);
    }

    #[test]
    fn une_saturation_durable_declenche_toujours_le_repli_a_la_vitesse_mesuree_apres_une_bonne_periode() {
        let mut feed = Feed::at(400);
        for window in 1..=5 {
            assert_eq!(feed.second(window, 4_000_000), None);
        }
        assert_eq!(feed.second(6, 1_500_000), None, "première seconde lente : on attend");
        assert_eq!(feed.second(7, 1_500_000), Some(150), "seconde seconde lente : repli à la vitesse mesurée");
    }

    #[test]
    fn un_changement_de_vitesse_efface_la_mesure_en_cours_et_a_1x_ou_moins_il_n_y_a_pas_de_repli() {
        let mut feed = Feed::at(400);
        assert_eq!(feed.second(1, 2_000_000), None);
        feed.pacer.set_rate_percent(200);
        feed.pacer.decide(feed.content_end, 1_000_000);
        assert_eq!(feed.second(2, 1_000_000), None, "la mesure repart de zéro après un changement de vitesse");
        let mut normal = Feed::at(100);
        for window in 1..=4 {
            assert_eq!(normal.second(window, 300_000), None, "à 1x, un décodeur lent n'est pas un repli de vitesse");
        }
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

    #[test]
    fn given_audio_clock_master_when_frame_pts_is_ahead_or_behind_then_decision_is_absolute() {
        let mut p = Pacer::new(50_000);
        assert_eq!(p.decide_master(100_000, 50_000), Decision::Wait(Duration::from_micros(50_000)));
        assert_eq!(p.decide_master(100_000, 100_000), Decision::Show);
        assert_eq!(p.decide_master(100_000, 149_000), Decision::Show);
        assert_eq!(p.decide_master(100_000, 150_001), Decision::Drop);
        assert_eq!(p.decide_master(100_000, 100_000), Decision::Show, "aucune ancre ne décale les images suivantes");
    }

    #[test]
    fn given_thirty_minutes_of_variable_frame_rate_with_audio_clock_then_no_decision_drifts_or_drops() {
        let mut p = Pacer::default();
        let mut pts = 0_i64;
        let mut audio = 0_i64;
        // 30 min à cadence variable (16,7 / 33,3 ms) : chaque image est comparée directement à l'horloge audio,
        // avec un jitter d'au plus 20 ms, sans dérive cumulative.
        for n in 0..81_000 {
            let step = if n % 3 == 2 { 33_332 } else { 16_667 };
            pts += step;
            audio += step;
            let jitter = if n % 2 == 0 { 15_000 } else { -15_000 };
            match p.decide_master(pts, audio + jitter) {
                Decision::Show => {}
                Decision::Wait(wait) => assert!(wait <= Duration::from_micros(20_000), "image {n} : {wait:?}"),
                Decision::Drop => panic!("image {n} jetée malgré un jitter de 15 ms"),
            }
        }
        assert!(pts.abs_diff(1_800_000_000) <= 20_000, "30 min simulées : {pts} us");
    }
}
