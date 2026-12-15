//! Frontière PCM validée côté processus principal (lot son S.1 / S.2, CS2 / CS4).
//!
//! Tout consommateur (`PcmRingReader`, `PcmResampler`, `WasapiOutput`) traverse cette validation :
//! - fréquence d'échantillonnage dans `[MIN_AUDIO_SAMPLE_RATE, MAX_AUDIO_SAMPLE_RATE]` ;
//! - nombre de canaux dans `1..=MAX_AUDIO_CHANNELS` ;
//! - alignement exact sur le nombre de canaux et rejet strict de tout échantillon `NaN` ou infini.

use std::fmt;

use utsushi_ipc::limits::{MAX_AUDIO_CHANNELS, MAX_AUDIO_SAMPLE_RATE, MIN_AUDIO_SAMPLE_RATE};

/// Erreur de validation d'un format ou d'un bloc PCM à la frontière du principal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PcmError {
    /// Fréquence d'échantillonnage hors `[MIN_AUDIO_SAMPLE_RATE, MAX_AUDIO_SAMPLE_RATE]`.
    InvalidSampleRate(u32),
    /// Nombre de canaux hors `1..=MAX_AUDIO_CHANNELS`.
    InvalidChannels(u8),
    /// Longueur du bloc non multiple du nombre de canaux.
    UnalignedBlock,
    /// Échantillon `NaN`, `+Inf` ou `-Inf` rejeté avant `rubato` et `cpal`.
    NonFiniteSample,
}

impl fmt::Display for PcmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PcmError::InvalidSampleRate(r) => write!(f, "fréquence d'échantillonnage PCM hors bornes : {r} Hz"),
            PcmError::InvalidChannels(c) => write!(f, "nombre de canaux PCM hors bornes : {c}"),
            PcmError::UnalignedBlock => f.write_str("bloc PCM non aligné sur le nombre de canaux"),
            PcmError::NonFiniteSample => f.write_str("échantillon PCM NaN ou infini rejeté"),
        }
    }
}

impl std::error::Error for PcmError {}

/// Format PCM validé (fréquence et canaux bornés par le contrat IPC v4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PcmFormat {
    sample_rate: u32,
    channels: u8,
}

impl PcmFormat {
    pub fn new(sample_rate: u32, channels: u8) -> Result<Self, PcmError> {
        if !(MIN_AUDIO_SAMPLE_RATE..=MAX_AUDIO_SAMPLE_RATE).contains(&sample_rate) {
            return Err(PcmError::InvalidSampleRate(sample_rate));
        }
        if channels == 0 || channels > MAX_AUDIO_CHANNELS {
            return Err(PcmError::InvalidChannels(channels));
        }
        Ok(Self { sample_rate, channels })
    }

    pub fn sample_rate(self) -> u32 {
        self.sample_rate
    }

    pub fn channels(self) -> u8 {
        self.channels
    }
}

/// Vue empruntée d'un bloc PCM f32 entrelacé garanti aligné et composé uniquement de flottants finis.
#[derive(Debug, Clone, Copy)]
pub struct ValidatedPcmBlock<'a> {
    format: PcmFormat,
    samples: &'a [f32],
}

impl<'a> ValidatedPcmBlock<'a> {
    /// Valide l'alignement et la finitude de chaque échantillon avant toute consommation (`rubato`, `cpal`).
    pub fn validate(format: PcmFormat, samples: &'a [f32]) -> Result<Self, PcmError> {
        let ch = usize::from(format.channels);
        if !samples.len().is_multiple_of(ch) {
            return Err(PcmError::UnalignedBlock);
        }
        if samples.iter().any(|s| !s.is_finite()) {
            return Err(PcmError::NonFiniteSample);
        }
        Ok(Self { format, samples })
    }

    pub fn format(&self) -> PcmFormat {
        self.format
    }

    pub fn samples(&self) -> &'a [f32] {
        self.samples
    }

    pub fn frames(&self) -> usize {
        self.samples.len() / usize::from(self.format.channels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valide_format_et_bloc_pcm_et_rejette_hors_bornes_nan_inf() {
        assert_eq!(PcmFormat::new(7_999, 2), Err(PcmError::InvalidSampleRate(7_999)));
        assert_eq!(PcmFormat::new(384_001, 2), Err(PcmError::InvalidSampleRate(384_001)));
        assert_eq!(PcmFormat::new(48_000, 0), Err(PcmError::InvalidChannels(0)));
        assert_eq!(PcmFormat::new(48_000, 9), Err(PcmError::InvalidChannels(9)));

        let fmt = PcmFormat::new(48_000, 2).expect("format valide");
        assert_eq!(ValidatedPcmBlock::validate(fmt, &[0.1, 0.2, 0.3]).unwrap_err(), PcmError::UnalignedBlock);
        assert_eq!(ValidatedPcmBlock::validate(fmt, &[f32::NAN, 0.0]).unwrap_err(), PcmError::NonFiniteSample);
        assert_eq!(ValidatedPcmBlock::validate(fmt, &[f32::INFINITY, 0.0]).unwrap_err(), PcmError::NonFiniteSample);
        assert_eq!(ValidatedPcmBlock::validate(fmt, &[f32::NEG_INFINITY, 0.0]).unwrap_err(), PcmError::NonFiniteSample);

        let block = ValidatedPcmBlock::validate(fmt, &[0.25, -0.25, 0.5, -0.5]).expect("bloc valide");
        assert_eq!(block.frames(), 2);
        assert_eq!(block.samples(), &[0.25, -0.25, 0.5, -0.5]);
    }
}
