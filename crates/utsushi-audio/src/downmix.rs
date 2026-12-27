//! Downmix 5.1 / 7.1 vers stéréo (BS.775), issu de `spikes/s1-audio/src/downmix.rs`.
//!
//! Ordre d'entrée : `FL FR FC LFE BL BR [SL SR]` (ordre WAVE / FLAC).
//! Exécuté côté processus principal avant `rubato`, fonction pure sans `unsafe`.
//!
//! Niveau : BS.775 pur sans normalisation, avec écrêtage doux simple au-delà du coude
//! (`SOFT_CLIP_KNEE = 0.9`) en attendant le limiteur vraie crête de S.4.
//! Les flux mono (1 ch) et stéréo (2 ch) ne passent jamais par ce module (inchangés au bit près, B6).
#![forbid(unsafe_code)]

use crate::pcm::PcmError;

/// Coefficient -3 dB (`1 / sqrt(2) ~= 0,7071`) de la matrice ITU-R BS.775.
pub const M3DB: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// Coude de l'écrêtage doux : identité linéaire exacte jusqu'à `0.9` (-0,9 dBFS),
/// puis compression douce `tanh` vers `1.0` sans jamais dépasser `[-1.0, 1.0]`.
pub const SOFT_CLIP_KNEE: f32 = 0.9;

pub use utsushi_ipc::is_supported_channel_count;

/// Écrêtage doux simple pour les sommes multicanal BS.775 (en attendant le limiteur vraie crête S.4).
///
/// Identité exacte pour `|x| <= SOFT_CLIP_KNEE` (préserve les coefficients 1,0 / 0,707 / 0,5
/// en régime nominal) et saturation continue C1 vers `[-1.0, 1.0]` au-delà.
#[inline]
pub fn soft_clip(x: f32) -> f32 {
    let ax = x.abs();
    if ax <= SOFT_CLIP_KNEE {
        x
    } else {
        let headroom = 1.0 - SOFT_CLIP_KNEE;
        let y = SOFT_CLIP_KNEE + headroom * ((ax - SOFT_CLIP_KNEE) / headroom).tanh();
        y.copysign(x)
    }
}

/// Renfort minimal actif du canal central (dB) ; 0 = désactivé (BS.775 neutre).
pub const CENTER_BOOST_MIN_DB: u8 = 1;
/// Renfort maximal du canal central (dB).
pub const CENTER_BOOST_MAX_DB: u8 = 9;
/// Renfort par défaut du canal central (dB).
pub const CENTER_BOOST_DEFAULT_DB: u8 = 4;
/// Durée de la rampe linéaire du renfort central lors d'un changement à la volée (10 ms < 50 ms, CC1).
const CENTER_BOOST_RAMP_MS: f32 = 10.0;

/// Downmixer BS.775 pur (5.1 et 7.1 -> stéréo), repris de `spikes/s1-audio/src/downmix.rs`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Downmixer {
    channels: usize,
    center: f32,
    center_boost_db: f32,
    current_center: f32,
    ramp_step: f32,
    ramp_remaining: u32,
}

impl Downmixer {
    pub fn new(channels: u8) -> Result<Self, PcmError> {
        if channels != 6 && channels != 8 {
            return Err(PcmError::InvalidChannels(channels));
        }
        Ok(Self {
            channels: usize::from(channels),
            center: M3DB,
            center_boost_db: 0.0,
            current_center: M3DB,
            ramp_step: 0.0,
            ramp_remaining: 0,
        })
    }

    pub fn with_center_boost_db(channels: u8, boost_db: f32) -> Result<Self, PcmError> {
        let mut dm = Self::new(channels)?;
        dm.set_center_boost_db(boost_db);
        Ok(dm)
    }

    pub fn set_center_boost_db(&mut self, boost_db: f32) {
        let clamped = if boost_db.is_finite() { boost_db.clamp(0.0, f32::from(CENTER_BOOST_MAX_DB)) } else { 0.0 };
        self.center_boost_db = clamped;
        self.center = if clamped == 0.0 { M3DB } else { M3DB * 10.0f32.powf(clamped / 20.0) };
        self.current_center = self.center;
        self.ramp_step = 0.0;
        self.ramp_remaining = 0;
    }

    /// Met à jour le renfort central avec une rampe linéaire courte (~10 ms < 50 ms, sans claquement).
    pub fn set_center_boost_db_ramped(&mut self, boost_db: f32, sample_rate: u32) {
        let clamped = if boost_db.is_finite() { boost_db.clamp(0.0, f32::from(CENTER_BOOST_MAX_DB)) } else { 0.0 };
        let target_center = if clamped == 0.0 { M3DB } else { M3DB * 10.0f32.powf(clamped / 20.0) };
        self.center_boost_db = clamped;
        self.center = target_center;
        if (target_center - self.current_center).abs() == 0.0 {
            self.ramp_step = 0.0;
            self.ramp_remaining = 0;
            return;
        }
        let sr = sample_rate.max(8_000) as f32;
        let frames = ((CENTER_BOOST_RAMP_MS * 1e-3 * sr).round() as u32).max(1);
        self.ramp_remaining = frames;
        self.ramp_step = (target_center - self.current_center) / frames as f32;
    }

    /// Vrai tant que la rampe du renfort central n'a pas atteint sa cible.
    pub fn is_ramping(&self) -> bool {
        self.ramp_remaining > 0
    }

    /// Termine immédiatement la rampe en cours (utilisé sur saut, changement de piste ou de vitesse).
    pub fn reset_ramp(&mut self) {
        self.current_center = self.center;
        self.ramp_step = 0.0;
        self.ramp_remaining = 0;
    }

    pub fn center_boost_db(&self) -> f32 {
        self.center_boost_db
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Comme `process_interleaved`, mais sans `soft_clip` prématuré (pour chaînage avec `TruePeakLimiter`).
    pub fn process_interleaved_unclipped(&self, input: &[f32], out: &mut Vec<f32>) -> Result<(), PcmError> {
        self.mix_interleaved(input, out, false)
    }

    /// Mixage non écrêté avec suivi de la rampe de renfort central (0 dB bit-exact une fois la rampe achevée).
    pub fn process_interleaved_unclipped_mut(&mut self, input: &[f32], out: &mut Vec<f32>) -> Result<(), PcmError> {
        if self.ramp_remaining == 0 {
            return self.mix_interleaved(input, out, false);
        }
        out.clear();
        if !input.len().is_multiple_of(self.channels) {
            return Err(PcmError::UnalignedBlock);
        }
        if input.iter().any(|s| !s.is_finite()) {
            return Err(PcmError::NonFiniteSample);
        }
        let frames = input.len() / self.channels;
        out.reserve(frames.saturating_mul(2));
        let surround_gain = if self.channels == 8 { 0.5 } else { M3DB };
        for f in input.chunks_exact(self.channels) {
            if self.ramp_remaining > 0 {
                self.ramp_remaining -= 1;
                if self.ramp_remaining == 0 {
                    self.current_center = self.center;
                    self.ramp_step = 0.0;
                } else {
                    self.current_center += self.ramp_step;
                }
            }
            let c = self.current_center;
            let (mut l, mut r) = (f[0] + c * f[2] + surround_gain * f[4], f[1] + c * f[2] + surround_gain * f[5]);
            if self.channels == 8 {
                l += surround_gain * f[6];
                r += surround_gain * f[7];
            }
            out.push(l);
            out.push(r);
        }
        Ok(())
    }

    /// 5.1 : `Lo = L + center * C + 0,707 Ls`, `Ro = R + center * C + 0,707 Rs`, LFE écarté.
    /// 7.1 : `Lo = L + center * C + 0,5 BL + 0,5 SL`, `Ro = R + center * C + 0,5 BR + 0,5 SR`, LFE écarté.
    /// Applique `soft_clip` sur la sortie stéréo pour éviter l'écrêtage dur lors de pics simultanés.
    pub fn process_interleaved(&self, input: &[f32], out: &mut Vec<f32>) -> Result<(), PcmError> {
        self.mix_interleaved(input, out, true)
    }

    fn mix_interleaved(&self, input: &[f32], out: &mut Vec<f32>, apply_soft_clip: bool) -> Result<(), PcmError> {
        out.clear();
        if !input.len().is_multiple_of(self.channels) {
            return Err(PcmError::UnalignedBlock);
        }
        if input.iter().any(|s| !s.is_finite()) {
            return Err(PcmError::NonFiniteSample);
        }
        let frames = input.len() / self.channels;
        out.reserve(frames.saturating_mul(2));
        let surround_gain = if self.channels == 8 { 0.5 } else { M3DB };
        for f in input.chunks_exact(self.channels) {
            let (mut l, mut r) =
                (f[0] + self.center * f[2] + surround_gain * f[4], f[1] + self.center * f[2] + surround_gain * f[5]);
            if self.channels == 8 {
                l += surround_gain * f[6];
                r += surround_gain * f[7];
            }
            if apply_soft_clip {
                out.push(soft_clip(l));
                out.push(soft_clip(r));
            } else {
                out.push(l);
                out.push(r);
            }
        }
        Ok(())
    }
}

/// Fonction pure de downmix BS.775 5.1 (6 ch) ou 7.1 (8 ch) vers stéréo entrelacé (2 ch).
pub fn downmix_to_stereo(input: &[f32], in_ch: u8, out: &mut Vec<f32>) -> Result<(), PcmError> {
    let dm = Downmixer::new(in_ch)?;
    dm.process_interleaved(input, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bs775_51_coefficients_et_lfe_ecarte() {
        let mut out = Vec::new();
        // Ordre : FL, FR, FC, LFE, Ls, Rs
        let frames = [
            0.5, 0.0, 0.0, 0.0, 0.0, 0.0, // FL seul
            0.0, 0.5, 0.0, 0.0, 0.0, 0.0, // FR seul
            0.0, 0.0, 0.5, 0.0, 0.0, 0.0, // FC seul -> 0.5 * 0.707 sur L et R
            0.0, 0.0, 0.0, 0.9, 0.0, 0.0, // LFE seul -> 0 sur L et R
            0.0, 0.0, 0.0, 0.0, 0.5, 0.0, // Ls seul -> 0.5 * 0.707 sur L
            0.0, 0.0, 0.0, 0.0, 0.0, 0.5, // Rs seul -> 0.5 * 0.707 sur R
        ];
        downmix_to_stereo(&frames, 6, &mut out).expect("downmix 5.1");
        assert_eq!(out.len(), 12);
        assert!((out[0] - 0.5).abs() < 1e-6 && out[1] == 0.0);
        assert!(out[2] == 0.0 && (out[3] - 0.5).abs() < 1e-6);
        assert!((out[4] - 0.5 * M3DB).abs() < 1e-6 && (out[5] - 0.5 * M3DB).abs() < 1e-6);
        assert_eq!(out[6], 0.0);
        assert_eq!(out[7], 0.0);
        assert!((out[8] - 0.5 * M3DB).abs() < 1e-6 && out[9] == 0.0);
        assert!(out[10] == 0.0 && (out[11] - 0.5 * M3DB).abs() < 1e-6);
    }

    #[test]
    fn bs775_71_arriere_et_lateraux_a_0_5() {
        let mut out = Vec::new();
        // Ordre : FL, FR, FC, LFE, BL, BR, SL, SR
        let frames = [
            0.0, 0.0, 0.0, 0.0, 0.6, 0.0, 0.0, 0.0, // BL -> 0.3 sur L
            0.0, 0.0, 0.0, 0.0, 0.0, 0.6, 0.0, 0.0, // BR -> 0.3 sur R
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.6, 0.0, // SL -> 0.3 sur L
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.6, // SR -> 0.3 sur R
        ];
        downmix_to_stereo(&frames, 8, &mut out).expect("downmix 7.1");
        assert_eq!(out.len(), 8);
        assert!((out[0] - 0.3).abs() < 1e-6 && out[1] == 0.0);
        assert!(out[2] == 0.0 && (out[3] - 0.3).abs() < 1e-6);
        assert!((out[4] - 0.3).abs() < 1e-6 && out[5] == 0.0);
        assert!(out[6] == 0.0 && (out[7] - 0.3).abs() < 1e-6);
    }

    #[test]
    fn soft_clip_borne_les_pics_sans_alterer_le_regime_nominal() {
        assert_eq!(soft_clip(0.0).to_bits(), 0.0f32.to_bits());
        assert_eq!(soft_clip(0.5).to_bits(), 0.5f32.to_bits());
        assert_eq!(soft_clip(-0.9).to_bits(), (-0.9f32).to_bits());
        let peak = soft_clip(1.0 + M3DB + M3DB);
        assert!((SOFT_CLIP_KNEE..=1.0).contains(&peak) && peak > SOFT_CLIP_KNEE, "pic borné attendu, reçu {peak}");
        let neg = soft_clip(-(1.0 + M3DB + M3DB));
        assert!((-1.0..-SOFT_CLIP_KNEE).contains(&neg), "pic négatif borné attendu, reçu {neg}");
    }

    #[test]
    fn rejette_canaux_invalides_alignement_et_nan_inf() {
        let mut out = Vec::new();
        for ch in [0u8, 1, 2, 3, 4, 5, 7, 9] {
            assert_eq!(downmix_to_stereo(&[], ch, &mut out), Err(PcmError::InvalidChannels(ch)));
        }
        assert_eq!(downmix_to_stereo(&[0.0; 5], 6, &mut out), Err(PcmError::UnalignedBlock));
        assert_eq!(
            downmix_to_stereo(&[f32::NAN, 0.0, 0.0, 0.0, 0.0, 0.0], 6, &mut out),
            Err(PcmError::NonFiniteSample)
        );
        assert_eq!(
            downmix_to_stereo(&[0.0, f32::INFINITY, 0.0, 0.0, 0.0, 0.0], 6, &mut out),
            Err(PcmError::NonFiniteSample)
        );
    }
}
