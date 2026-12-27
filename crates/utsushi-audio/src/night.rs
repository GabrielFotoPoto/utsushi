//! Compresseur dynamique « Mode nuit » (besoin D, `cadrage-son-0-5.md`).
//!
//! Détecteur d'enveloppe stéréo lié (attaque 5 ms, relâchement 250 ms), gain de rattrapage borné
//! (`<= 6,0 dB`) avec porte douce sous le bruit de fond (`-60` à `-50 dBFS` pour ne pas remonter
//! le souffle sur le silence), et lissage du gain appliqué (`10 ms`) pour garantir des bascules
//! marche/arrêt et changements de force sans clic.
//!
//! Quand le mode est inactif et la rampe revenue à 1,0, les échantillons ne sont pas touchés
//! (transparence bit-à-bit). Commun Windows et macOS, sans `unsafe`, zéro allocation par bloc.
#![forbid(unsafe_code)]

use crate::pcm::{PcmError, PcmFormat};

/// Gain de rattrapage maximal autorisé (+6,0 dB).
pub const MAX_MAKEUP_DB: f32 = 6.0;

const ATTACK_MS: f32 = 5.0;
const RELEASE_MS: f32 = 250.0;
const GAIN_SMOOTH_MS: f32 = 10.0;
/// Porte douce du rattrapage sur le silence / bruit de fond : 0 dB sous -60 dBFS, plein au-delà de -50 dBFS.
const NOISE_FLOOR_LOW_DBFS: f32 = -60.0;
const NOISE_FLOOR_HIGH_DBFS: f32 = -50.0;
const BYPASS_SNAP_EPS: f32 = 1e-5;

/// Force du mode nuit : trois réglages fixes du cadrage (`cadrage-son-0-5.md`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NightStrength {
    /// Légère : seuil -18 dBFS, ratio 2,0:1.
    Light,
    /// Moyenne (défaut) : seuil -20 dBFS, ratio 3,0:1.
    #[default]
    Medium,
    /// Forte : seuil -24 dBFS, ratio 4,5:1.
    Strong,
}

impl NightStrength {
    pub const fn threshold_dbfs(self) -> f32 {
        match self {
            NightStrength::Light => -18.0,
            NightStrength::Medium => -20.0,
            NightStrength::Strong => -24.0,
        }
    }

    pub const fn ratio(self) -> f32 {
        match self {
            NightStrength::Light => 2.0,
            NightStrength::Medium => 3.0,
            NightStrength::Strong => 4.5,
        }
    }

    pub const fn max_makeup_db(self) -> f32 {
        match self {
            NightStrength::Light => 2.0,
            NightStrength::Medium => 4.0,
            NightStrength::Strong => MAX_MAKEUP_DB,
        }
    }
}

/// Compresseur stéréo lié (ou mono) avec lissage de gain sans clic.
pub struct NightCompressor {
    format: PcmFormat,
    enabled: bool,
    strength: NightStrength,
    att_coef: f32,
    rel_coef: f32,
    smooth_coef: f32,
    env: f32,
    current_gain: f32,
}

impl NightCompressor {
    pub fn new(sample_rate: u32, channels: u8) -> Result<Self, PcmError> {
        if channels != 1 && channels != 2 {
            return Err(PcmError::InvalidChannels(channels));
        }
        let format = PcmFormat::new(sample_rate, channels)?;
        let (att_coef, rel_coef, smooth_coef) = Self::coefs(sample_rate);
        Ok(Self {
            format,
            enabled: false,
            strength: NightStrength::Medium,
            att_coef,
            rel_coef,
            smooth_coef,
            env: 0.0,
            current_gain: 1.0,
        })
    }

    fn coefs(sample_rate: u32) -> (f32, f32, f32) {
        let rate = sample_rate as f32;
        let tau = |ms: f32| (-1.0 / (ms * 1e-3 * rate)).exp();
        (tau(ATTACK_MS), tau(RELEASE_MS), tau(GAIN_SMOOTH_MS))
    }

    pub fn sample_rate(&self) -> u32 {
        self.format.sample_rate()
    }

    pub fn channels(&self) -> u8 {
        self.format.channels()
    }

    /// Reconfigure la fréquence d'échantillonnage et/ou le nombre de canaux (1 ou 2) et remet à zéro.
    pub fn set_format(&mut self, sample_rate: u32, channels: u8) -> Result<(), PcmError> {
        if channels != 1 && channels != 2 {
            return Err(PcmError::InvalidChannels(channels));
        }
        self.format = PcmFormat::new(sample_rate, channels)?;
        let (att, rel, smooth) = Self::coefs(sample_rate);
        self.att_coef = att;
        self.rel_coef = rel;
        self.smooth_coef = smooth;
        self.reset();
        Ok(())
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Vrai quand le compresseur est inactif et que la rampe est revenue à l'identité (court-circuit bit-exact).
    pub fn is_bypassed(&self) -> bool {
        !self.enabled && self.current_gain == 1.0
    }

    pub fn set_strength(&mut self, strength: NightStrength) {
        self.strength = strength;
    }

    pub fn strength(&self) -> NightStrength {
        self.strength
    }

    /// Remet à zéro l'enveloppe et le gain courant (saut, changement de piste) ; conserve `enabled` et `strength`.
    pub fn reset(&mut self) {
        self.env = 0.0;
        self.current_gain = 1.0;
    }

    /// Traite un bloc PCM entrelacé (1 ou 2 ch) en place, sans allocation.
    /// Un bloc invalide (`NaN`, `Inf`, non aligné) est rejeté sans modifier ni le tampon ni l'état interne.
    pub fn process_in_place(&mut self, interleaved: &mut [f32]) -> Result<(), PcmError> {
        let ch = usize::from(self.format.channels());
        if !interleaved.len().is_multiple_of(ch) {
            return Err(PcmError::UnalignedBlock);
        }
        if interleaved.iter().any(|s| !s.is_finite()) {
            return Err(PcmError::NonFiniteSample);
        }
        if interleaved.is_empty() || self.is_bypassed() {
            return Ok(());
        }

        let threshold = self.strength.threshold_dbfs();
        let slope = 1.0 - 1.0 / self.strength.ratio();
        let max_makeup = self.strength.max_makeup_db();
        let att = self.att_coef;
        let rel = self.rel_coef;
        let smooth = self.smooth_coef;

        if ch == 2 {
            for frame in interleaved.as_chunks_mut::<2>().0 {
                let level = frame[0].abs().max(frame[1].abs());
                let g = self.step_gain(level, threshold, slope, max_makeup, att, rel, smooth);
                frame[0] *= g;
                frame[1] *= g;
            }
        } else {
            for s in interleaved.iter_mut() {
                let g = self.step_gain(s.abs(), threshold, slope, max_makeup, att, rel, smooth);
                *s *= g;
            }
        }

        if !self.enabled && (self.current_gain - 1.0).abs() < BYPASS_SNAP_EPS {
            self.current_gain = 1.0;
        }
        Ok(())
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn step_gain(
        &mut self,
        level: f32,
        threshold: f32,
        slope: f32,
        max_makeup: f32,
        att: f32,
        rel: f32,
        smooth: f32,
    ) -> f32 {
        let coef = if level > self.env { att } else { rel };
        self.env = coef * self.env + (1.0 - coef) * level;

        let target_gain = if self.enabled {
            let env_db = 20.0 * self.env.max(1e-9).log10();
            let over = env_db - threshold;
            let gr_db = if over > 0.0 { -over * slope } else { 0.0 };
            let makeup_weight =
                ((env_db - NOISE_FLOOR_LOW_DBFS) / (NOISE_FLOOR_HIGH_DBFS - NOISE_FLOOR_LOW_DBFS)).clamp(0.0, 1.0);
            let total_db = gr_db + max_makeup * makeup_weight;
            10.0f32.powf(total_db / 20.0)
        } else {
            1.0
        };

        self.current_gain = smooth * self.current_gain + (1.0 - smooth) * target_gain;
        self.current_gain
    }
}
