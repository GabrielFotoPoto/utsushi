//! Présentation cadencée : décide, pour chaque image, de l'afficher, de l'attendre ou de la jeter, d'après
//! son horodatage (`pts_us`) et une horloge fournie par l'appelant (microsecondes). Sans audio, l'horloge
//! murale est ancrée sur la première image (`decide`) ; avec une piste audio active, l'horloge audio maître
//! est la référence absolue, sans ancre (`decide_master`).

use std::time::Duration;

/// Retard au-delà duquel une image est jetée plutôt qu'affichée (3 images à 60 i/s).
pub const DEFAULT_MAX_LATE_US: u64 = 50_000;
/// Borne de retard des images montrées sur l'horloge audio maître : le P99 exigé est de 40 ms.
const MASTER_MAX_LATE_US: u64 = 40_000;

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

    /// Position du média à `now_us` d'après l'origine et la vitesse ; `None` tant qu'aucune image ne l'a fixée.
    pub fn media_time_us(&self, now_us: u64) -> Option<i64> {
        let (anchor_pts, anchor_now) = self.anchor?;
        let elapsed = i128::from(now_us.saturating_sub(anchor_now)) * i128::from(self.rate_percent) / 100;
        i64::try_from(i128::from(anchor_pts) + elapsed).ok()
    }

    /// Comme [`Self::sustainable_rate`], quand c'est l'horloge du son qui cadence et qu'une image arrive en retard.
    pub fn late_rate(&mut self, pts: i64, now: u64) -> Option<u32> {
        if self.window.is_none() {
            self.window = Some((pts, now));
            return None;
        }
        self.sustainable_rate(pts, now)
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
        } else if now - due > i128::from(self.max_late_us.min(MASTER_MAX_LATE_US)) {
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
    fn l_heure_du_media_suit_l_horloge_et_la_vitesse_depuis_la_premiere_image() {
        let mut pacer = Pacer::default();
        assert_eq!(pacer.media_time_us(0), None);
        pacer.decide(5_000_000, 1_000);
        assert_eq!(pacer.media_time_us(301_000), Some(5_300_000));
        pacer.set_rate_percent(200);
        assert_eq!(pacer.media_time_us(400_000), None, "la nouvelle vitesse attend son image");
        pacer.decide(6_000_000, 400_000);
        assert_eq!(pacer.media_time_us(500_000), Some(6_200_000));
    }

    #[test]
    fn sur_l_horloge_du_son_un_decodeur_trop_lent_est_aussi_ramene_a_sa_vitesse() {
        let mut pacer = Pacer::default();
        pacer.set_rate_percent(200);
        // Des images en retard qui n'avancent que de 1,2 s par seconde.
        let answers: Vec<_> = (0..4).map(|n| pacer.late_rate(n * 1_200_000, n as u64 * 1_000_000)).collect();
        assert_eq!(answers[..3], [None, None, Some(120)]);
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
        assert_eq!(p.decide_master(100_000, 140_000), Decision::Show);
        assert_eq!(p.decide_master(100_000, 140_001), Decision::Drop);
        assert_eq!(p.decide_master(100_000, 149_000), Decision::Drop, "49 ms de retard dépasse le P99 de 40 ms");
        assert_eq!(p.decide_master(100_000, 100_000), Decision::Show, "aucune ancre ne décale les images suivantes");
    }

    fn audio_clock_at(wall_us: u64, drift_ppm: i64, jitter: impl Fn(u64) -> i64) -> i64 {
        let scaled = i128::from(wall_us) * i128::from(1_000_000 + drift_ppm) / 1_000_000;
        i64::try_from(scaled).unwrap_or(i64::MAX).saturating_add(jitter(wall_us))
    }

    /// Gigue déterministe dans [-15 ms, +15 ms], lente pour ne pas faire reculer l'horloge simulée.
    fn triangle_jitter(wall_us: u64) -> i64 {
        let pos = i64::try_from(wall_us % 500_000).unwrap_or(0);
        if pos < 250_000 { -15_000 + pos * 30_000 / 250_000 } else { 15_000 - (pos - 250_000) * 30_000 / 250_000 }
    }

    struct MasterRun {
        errors_us: Vec<u64>,
        dropped: u32,
        wall_end_us: u64,
    }

    /// Rejoue une boucle de présentation : l'horloge audio est la maîtresse, elle dérive réellement
    /// (`drift_ppm`), et chaque attente se termine avec un retard de réveil simulé (`wake_lateness`).
    /// Mesure l'écart absolu `|pts - horloge audio|` de chaque image montrée. Les GOP et les PTS restent
    /// simulés : aucun fichier VFR/B-frames réel ni réordonnancement du décodeur n'est exercé ici.
    fn run_master(
        pts: &[i64],
        drift_ppm: i64,
        jitter: impl Fn(u64) -> i64,
        wake_lateness: impl Fn(usize) -> u64,
    ) -> MasterRun {
        let mut p = Pacer::default();
        let mut wall = 0_u64;
        let mut errors = Vec::with_capacity(pts.len());
        let mut dropped = 0_u32;
        for (index, &frame_pts) in pts.iter().enumerate() {
            loop {
                let clock = audio_clock_at(wall, drift_ppm, &jitter);
                match p.decide_master(frame_pts, clock) {
                    Decision::Wait(wait) => {
                        wall = wall.saturating_add(u64::try_from(wait.as_micros()).unwrap_or(u64::MAX));
                        // L'horloge réveille la boucle après l'attente avec un retard supplémentaire.
                        wall = wall.saturating_add(wake_lateness(index));
                    }
                    Decision::Drop => {
                        dropped += 1;
                        break;
                    }
                    Decision::Show => {
                        errors.push(clock.abs_diff(frame_pts));
                        // Coût de la présentation d'une image.
                        wall = wall.saturating_add(500);
                        break;
                    }
                }
            }
        }
        MasterRun { errors_us: errors, dropped, wall_end_us: wall }
    }

    fn p99(errors: &[u64]) -> u64 {
        let mut sorted = errors.to_vec();
        sorted.sort_unstable();
        let index = (sorted.len() * 99).div_ceil(100).saturating_sub(1);
        sorted[index]
    }

    fn vfr_pts() -> Vec<i64> {
        let mut pts = Vec::with_capacity(81_000);
        let mut current = 0_i64;
        for n in 0..81_000 {
            let step = if n % 3 == 2 { 33_332 } else { 16_667 };
            current += step;
            pts.push(current);
        }
        pts
    }

    /// Retard de réveil déterministe [0, 12 ms] appliqué après chaque attente.
    fn wake_lateness(index: usize) -> u64 {
        [0, 2_000, 12_000, 5_000, 8_000][index % 5]
    }

    #[test]
    fn given_variable_frame_rate_with_real_audio_drift_then_p99_stays_under_40ms_without_drops() {
        let pts = vfr_pts();
        let media_span = *pts.last().expect("images");
        for drift_ppm in [-1_000_i64, 1_000] {
            let run = run_master(&pts, drift_ppm, triangle_jitter, wake_lateness);
            let baseline = run_master(&pts, drift_ppm, triangle_jitter, |_| 0);
            assert!(
                p99(&run.errors_us) > p99(&baseline.errors_us) + 3_000,
                "dérive {drift_ppm} ppm : le retard de réveil doit dégrader le P99 (sans retard {}, avec {})",
                p99(&baseline.errors_us),
                p99(&run.errors_us)
            );
            assert_eq!(run.dropped, 0, "dérive {drift_ppm} ppm : aucune image ne doit être jetée");
            assert_eq!(run.errors_us.len(), pts.len());
            assert!(p99(&run.errors_us) <= 40_000, "dérive {drift_ppm} ppm : P99 = {} us", p99(&run.errors_us));
            let mut sorted = run.errors_us.clone();
            sorted.sort_unstable();
            assert!(sorted[sorted.len() / 2] <= 20_000, "dérive {drift_ppm} ppm : médiane hors 20 ms");
            // 0,1 % de dérive sur 30 min décale réellement l'horloge murale d'environ 1,8 s.
            assert!(
                run.wall_end_us.abs_diff(u64::try_from(media_span).unwrap_or(0)) > 1_000_000,
                "dérive {drift_ppm} ppm non simulée : mur {} us, média {media_span} us",
                run.wall_end_us
            );
        }
        assert!(media_span.abs_diff(1_800_000_000) <= 20_000, "30 min simulées : {media_span} us");
    }

    #[test]
    fn given_bframe_reordered_gop_with_real_audio_drift_then_p99_stays_under_40ms() {
        // Ordre de décodage d'un GOP à B-frames : I(0), P(66,7 ms), B(33,3 ms) ; le décodeur rend
        // les images en ordre d'affichage croissant [I, B, P].
        let mut decode_order = Vec::with_capacity(54_000);
        let mut display_order = Vec::with_capacity(54_000);
        for group in 0..18_000_i64 {
            let base = group * 100_000;
            let decoded = [base, base + 66_667, base + 33_333];
            decode_order.extend(decoded);
            let mut display = decoded;
            display.sort_unstable();
            display_order.extend(display);
        }
        assert!(
            decode_order.windows(2).any(|pair| pair[0] > pair[1]),
            "le flux simulé doit bien inverser des PTS à la réception"
        );
        assert!(display_order.windows(2).all(|pair| pair[0] < pair[1]), "PTS d'affichage strictement croissants");
        for drift_ppm in [-1_000_i64, 1_000] {
            let run = run_master(&display_order, drift_ppm, triangle_jitter, wake_lateness);
            let baseline = run_master(&display_order, drift_ppm, triangle_jitter, |_| 0);
            assert!(
                p99(&run.errors_us) > p99(&baseline.errors_us) + 3_000,
                "B-frames, dérive {drift_ppm} ppm : le retard de réveil doit dégrader le P99 (sans retard {}, avec {})",
                p99(&baseline.errors_us),
                p99(&run.errors_us)
            );
            assert_eq!(run.dropped, 0, "B-frames, dérive {drift_ppm} ppm : aucune image jetée");
            assert!(
                p99(&run.errors_us) <= 40_000,
                "B-frames, dérive {drift_ppm} ppm : P99 = {} us",
                p99(&run.errors_us)
            );
            let end_us = u64::try_from(display_order.last().copied().unwrap_or(0)).unwrap_or(0);
            assert!(run.wall_end_us.abs_diff(end_us) > 1_000_000);
        }
    }

    #[test]
    fn given_frames_late_by_45ms_when_audio_is_master_then_they_are_dropped_and_p99_respects_40ms() {
        let pts: Vec<i64> = (0..3_000_i64).map(|n| n * 1_000_000 / 60).collect();
        let run = run_master(&pts, 1_000, triangle_jitter, |index| if index % 50 == 0 { 45_000 + 16_667 } else { 0 });
        assert!(run.dropped > 0, "une image en retard de 45 ms doit être jetée pour tenir le P99 de 40 ms");
        assert!(
            run.errors_us.iter().all(|error| *error <= 40_000),
            "horloge maître : erreur maximale {:?}",
            run.errors_us.iter().max()
        );
        assert!(p99(&run.errors_us) <= 40_000, "P99 = {} us", p99(&run.errors_us));
    }
}
