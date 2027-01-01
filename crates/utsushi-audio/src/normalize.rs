//! Gain de normalisation (#7) : un gain constant par fichier, calculé à partir d'une mesure de sonie, appliqué avec une rampe.

/// Volume visé par défaut.
pub const DEFAULT_TARGET_LUFS: f32 = -18.0;
/// Bornes du volume visé.
pub const MIN_TARGET_LUFS: f32 = -23.0;
pub const MAX_TARGET_LUFS: f32 = -16.0;
/// Gains extrêmes, en dB.
pub const MAX_BOOST_DB: f32 = 12.0;
pub const MAX_CUT_DB: f32 = 15.0;

/// Mesure d'un fichier, reçue d'un processus ou d'une balise : jamais crue sans revalidation.
#[derive(Clone, Copy, Debug)]
pub struct LoudnessMeasure {
    pub integrated_lufs: f32,
    pub true_peak_dbtp: f32,
}

/// Sonie et crête acceptées d'une mesure ; hors de ces bornes, elle est fausse.
const LOUDNESS_RANGE_LUFS: std::ops::RangeInclusive<f32> = -70.0..=0.0;
const PEAK_RANGE_DBTP: std::ops::RangeInclusive<f32> = -90.0..=20.0;
/// En dessous, le fichier est presque silencieux : le relever ne ferait que monter son bruit.
const QUIET_LUFS: f32 = -50.0;
/// Crête après gain tolérée à la montée : le plafond du limiteur (-1 dBTP) plus 3 dB.
const BOOSTED_PEAK_DBTP: f32 = 2.0;
/// Vitesses de la rampe : un fichier trop fort gêne tout de suite, une montée lente s'entend moins.
const FALL_DB_PER_SECOND: f64 = 6.0;
const RISE_DB_PER_SECOND: f64 = 1.0;

/// Gain en dB qui amène le fichier au volume visé, ou 0 si la mesure n'est pas exploitable.
#[must_use]
pub fn normalization_gain_db(measure: LoudnessMeasure, target_lufs: f32) -> f32 {
    let LoudnessMeasure { integrated_lufs, true_peak_dbtp } = measure;
    // Un intervalle ne contient ni NaN ni infini.
    let usable = LOUDNESS_RANGE_LUFS.contains(&integrated_lufs) && PEAK_RANGE_DBTP.contains(&true_peak_dbtp);
    if !usable || integrated_lufs < QUIET_LUFS {
        return 0.0;
    }
    let target =
        if target_lufs.is_finite() { target_lufs.clamp(MIN_TARGET_LUFS, MAX_TARGET_LUFS) } else { DEFAULT_TARGET_LUFS };
    let gain = (target - integrated_lufs).clamp(-MAX_CUT_DB, MAX_BOOST_DB);
    if gain > 0.0 { gain.min((BOOSTED_PEAK_DBTP - true_peak_dbtp).max(0.0)) } else { gain }
}

/// Étage de gain, indépendant du format : sans cible, il ne touche à aucun échantillon.
#[derive(Debug, Default)]
pub struct NormalizationGain {
    current_db: f64,
    target_db: f64,
    started: bool,
}

impl NormalizationGain {
    /// Change la cible, bornée ; une valeur non finie vaut 0 dB. Immédiat tant qu'aucun son n'est passé.
    pub fn set_target_db(&mut self, gain_db: f32) {
        let gain_db = if gain_db.is_finite() { gain_db.clamp(-MAX_CUT_DB, MAX_BOOST_DB) } else { 0.0 };
        self.target_db = f64::from(gain_db);
        if !self.started {
            self.current_db = self.target_db;
        }
    }

    #[must_use]
    pub fn current_db(&self) -> f32 {
        self.current_db as f32
    }

    /// Vrai tant que le gain peut relever des crêtes : le limiteur doit alors être engagé.
    #[must_use]
    pub fn may_boost(&self) -> bool {
        self.current_db > 0.0 || self.target_db > 0.0
    }

    pub fn process_in_place(&mut self, samples: &mut [f32], sample_rate: u32, channels: u8) {
        if samples.is_empty() {
            return;
        }
        self.started = true;
        if self.current_db == 0.0 && self.target_db == 0.0 {
            return;
        }
        let rate = f64::from(sample_rate.max(1));
        let mut gain = linear(self.current_db);
        for frame in samples.chunks_mut(usize::from(channels.max(1))) {
            if self.current_db != self.target_db {
                self.current_db = if self.target_db < self.current_db {
                    (self.current_db - FALL_DB_PER_SECOND / rate).max(self.target_db)
                } else {
                    (self.current_db + RISE_DB_PER_SECOND / rate).min(self.target_db)
                };
                gain = linear(self.current_db);
            }
            for sample in frame {
                *sample *= gain;
            }
        }
    }
}

fn linear(gain_db: f64) -> f32 {
    10f64.powf(gain_db / 20.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gain(lufs: f32, peak: f32, target: f32) -> f32 {
        normalization_gain_db(LoudnessMeasure { integrated_lufs: lufs, true_peak_dbtp: peak }, target)
    }

    #[test]
    fn given_a_measure_when_computing_the_gain_then_it_reaches_the_target() {
        assert_eq!(gain(-30.0, -20.0, -18.0), 12.0);
        assert_eq!(gain(-12.0, -1.0, -18.0), -6.0);
        assert_eq!(gain(-24.0, -12.0, -16.0), 8.0);
        assert_eq!(gain(-18.0, 0.0, -18.0), 0.0);
    }

    #[test]
    fn given_an_extreme_file_when_computing_the_gain_then_it_stays_within_the_limits() {
        assert_eq!(gain(-45.0, -40.0, -18.0), 12.0);
        assert_eq!(gain(0.0, 0.0, -23.0), -15.0);
    }

    #[test]
    fn given_high_peaks_when_boosting_then_the_peaks_limit_the_boost() {
        assert_eq!(gain(-30.0, -4.0, -18.0), 6.0);
        assert_eq!(gain(-30.0, 5.0, -18.0), 0.0);
        // Une baisse n'est pas concernée par la crête.
        assert_eq!(gain(-12.0, 20.0, -18.0), -6.0);
    }

    #[test]
    fn given_silence_or_a_very_quiet_file_when_computing_the_gain_then_nothing_is_raised() {
        assert_eq!(gain(-50.1, -40.0, -18.0), 0.0);
        assert_eq!(gain(-70.0, -90.0, -18.0), 0.0);
        assert_eq!(gain(-50.0, -40.0, -18.0), 12.0);
    }

    #[test]
    fn given_a_non_finite_or_out_of_range_measure_when_computing_the_gain_then_it_is_zero() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(gain(bad, -10.0, -18.0), 0.0, "sonie {bad}");
            assert_eq!(gain(-30.0, bad, -18.0), 0.0, "crête {bad}");
        }
        for lufs in [-70.1, 0.1, 500.0] {
            assert_eq!(gain(lufs, -10.0, -18.0), 0.0, "sonie {lufs}");
        }
        for peak in [-90.1, 20.1] {
            assert_eq!(gain(-12.0, peak, -18.0), 0.0, "crête {peak}");
        }
    }

    #[test]
    fn given_a_bad_target_when_computing_the_gain_then_it_is_bounded_or_the_default() {
        assert_eq!(gain(-12.0, -1.0, 0.0), -4.0);
        assert_eq!(gain(-12.0, -1.0, -99.0), -11.0);
        assert_eq!(gain(-12.0, -1.0, f32::NAN), -6.0);
    }

    /// Une seconde de son mono à 1 000 Hz d'échantillonnage : la rampe se lit directement en dB par seconde.
    fn second(stage: &mut NormalizationGain) -> Vec<f32> {
        let mut samples = vec![0.5; 1_000];
        stage.process_in_place(&mut samples, 1_000, 1);
        samples
    }

    #[test]
    fn given_no_target_when_processing_then_the_samples_are_bit_exact() {
        const INPUT: [f32; 6] = [22.0, -22.0, 1.0, -0.0, 0.123, f32::MIN_POSITIVE];
        let mut stage = NormalizationGain::default();
        for target in [None, Some(0.0), Some(f32::NAN), Some(f32::INFINITY), Some(f32::NEG_INFINITY)] {
            if let Some(target) = target {
                stage.set_target_db(target);
            }
            let mut samples = INPUT;
            stage.process_in_place(&mut samples, 48_000, 2);
            assert_eq!(samples.map(f32::to_bits), INPUT.map(f32::to_bits), "{target:?}");
            assert!(!stage.may_boost());
        }
    }

    #[test]
    fn given_a_target_before_the_first_sound_when_processing_then_it_applies_at_once() {
        let mut stage = NormalizationGain::default();
        stage.set_target_db(-6.0);
        let heard = second(&mut stage);
        assert!((heard[0] - 0.5 * 10f32.powf(-0.3)).abs() < 1e-6, "{}", heard[0]);
        assert_eq!(heard[0], heard[999]);
    }

    #[test]
    fn given_sound_already_playing_when_the_target_changes_then_it_falls_6_db_and_rises_1_db_per_second() {
        let mut stage = NormalizationGain::default();
        second(&mut stage);
        stage.set_target_db(-12.0);
        second(&mut stage);
        assert!((stage.current_db() + 6.0).abs() < 0.01, "{}", stage.current_db());
        second(&mut stage);
        second(&mut stage);
        assert_eq!(stage.current_db(), -12.0);
        stage.set_target_db(0.0);
        second(&mut stage);
        assert!((stage.current_db() + 11.0).abs() < 0.01, "{}", stage.current_db());
    }

    #[test]
    fn given_a_ramp_when_processing_stereo_then_both_channels_share_the_gain_without_a_step() {
        let mut stage = NormalizationGain::default();
        stage.process_in_place(&mut [0.0; 2], 1_000, 2);
        stage.set_target_db(-6.0);
        let mut samples = vec![0.5; 2_000];
        stage.process_in_place(&mut samples, 1_000, 2);
        for frames in samples.chunks(2).collect::<Vec<_>>().windows(2) {
            assert_eq!(frames[1][0], frames[1][1]);
            assert!(frames[0][0] - frames[1][0] < 0.001);
            assert!(frames[1][0] <= frames[0][0]);
        }
    }

    #[test]
    fn given_an_out_of_range_target_when_set_then_it_is_bounded() {
        for (asked, applied) in [(40.0, 12.0), (-40.0, -15.0)] {
            let mut stage = NormalizationGain::default();
            stage.set_target_db(asked);
            assert_eq!(stage.current_db(), applied);
        }
    }

    #[test]
    fn given_a_boost_when_coming_back_to_zero_then_the_limiter_is_needed_until_the_ramp_ends() {
        let mut stage = NormalizationGain::default();
        stage.set_target_db(2.0);
        assert!(stage.may_boost());
        second(&mut stage);
        stage.set_target_db(0.0);
        assert!(stage.may_boost());
        second(&mut stage);
        assert!(!stage.may_boost());
        stage.set_target_db(-3.0);
        assert!(!stage.may_boost());
    }
}
