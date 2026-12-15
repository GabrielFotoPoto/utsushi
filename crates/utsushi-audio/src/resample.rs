//! Rééchantillonnage PCM f32 haute qualité côté processus principal (`rubato`, lot son S.2 / Q3).
//!
//! - Passe-plat sans copie ni latence quand `from_rate == to_rate`.
//! - Rééchantillonnage FFT synchrone (`rubato::Fft<f32>`) quand la fréquence du flux diffère de celle du
//!   périphérique WASAPI (ex. 44,1 kHz -> 48 kHz ou 96 kHz).

use std::fmt;

use rubato::{Fft, FixedSync, Resampler, audioadapter_buffers::owned::InterleavedOwned};

use crate::pcm::{PcmError, PcmFormat, ValidatedPcmBlock};

const CHUNK_FRAMES: usize = 1024;

#[derive(Debug)]
pub enum ResampleError {
    InvalidParam(&'static str),
    Pcm(PcmError),
    Rubato(String),
}

impl fmt::Display for ResampleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ResampleError::InvalidParam(p) => write!(f, "paramètre de rééchantillonnage invalide : {p}"),
            ResampleError::Pcm(err) => write!(f, "frontière PCM : {err}"),
            ResampleError::Rubato(msg) => write!(f, "erreur rubato : {msg}"),
        }
    }
}

impl std::error::Error for ResampleError {}

/// Rééchantillonneur streaming d'échantillons PCM f32 entrelacés.
pub struct PcmResampler {
    input_format: PcmFormat,
    output_format: PcmFormat,
    inner: Option<Fft<f32>>,
    /// Tampon d'entrée en attente d'un bloc complet (`input_frames_next`).
    input_fifo: Vec<f32>,
}

impl PcmResampler {
    pub fn new(from_rate: u32, to_rate: u32, channels: u8) -> Result<Self, ResampleError> {
        let input_format = PcmFormat::new(from_rate, channels).map_err(ResampleError::Pcm)?;
        let output_format = PcmFormat::new(to_rate, channels).map_err(ResampleError::Pcm)?;
        let ch = usize::from(channels);
        let inner = if from_rate == to_rate {
            None
        } else {
            let r = Fft::<f32>::new(from_rate as usize, to_rate as usize, CHUNK_FRAMES, ch, FixedSync::Input)
                .map_err(|e| ResampleError::Rubato(e.to_string()))?;
            Some(r)
        };
        Ok(Self { input_format, output_format, inner, input_fifo: Vec::new() })
    }

    pub fn from_rate(&self) -> u32 {
        self.input_format.sample_rate()
    }

    pub fn to_rate(&self) -> u32 {
        self.output_format.sample_rate()
    }

    pub fn channels(&self) -> usize {
        usize::from(self.input_format.channels())
    }

    pub fn input_format(&self) -> PcmFormat {
        self.input_format
    }

    pub fn output_format(&self) -> PcmFormat {
        self.output_format
    }

    /// Latence introduite par le rééchantillonneur en trames de sortie (0 si passe-plat).
    pub fn output_delay_frames(&self) -> usize {
        self.inner.as_ref().map_or(0, Resampler::output_delay)
    }

    /// Réinitialise les tampons internes (ex. après `Seek`).
    pub fn reset(&mut self) {
        self.input_fifo.clear();
        if let Some(r) = &mut self.inner {
            r.reset();
        }
    }

    /// Alimente le rééchantillonneur avec des échantillons f32 entrelacés validés à la frontière PCM.
    pub fn process(&mut self, interleaved: &[f32]) -> Result<Vec<f32>, ResampleError> {
        let block = ValidatedPcmBlock::validate(self.input_format, interleaved).map_err(ResampleError::Pcm)?;
        self.process_validated(block)
    }

    /// Alimente le rééchantillonneur avec un [`ValidatedPcmBlock`] déjà contrôlé à la frontière PCM.
    pub fn process_validated(&mut self, block: ValidatedPcmBlock<'_>) -> Result<Vec<f32>, ResampleError> {
        if block.format() != self.input_format {
            return Err(ResampleError::InvalidParam("format"));
        }
        let interleaved = block.samples();
        let ch = usize::from(self.input_format.channels());
        let output_format = self.output_format;
        let Some(resampler) = &mut self.inner else {
            return Ok(interleaved.to_vec());
        };

        self.input_fifo.extend_from_slice(interleaved);
        let mut out = Vec::new();

        loop {
            let needed_frames = resampler.input_frames_next();
            let needed_samples = needed_frames * ch;
            if self.input_fifo.len() < needed_samples {
                break;
            }
            let block: Vec<f32> = self.input_fifo.drain(..needed_samples).collect();
            let in_buf = InterleavedOwned::new_from(block, ch, needed_frames)
                .map_err(|e| ResampleError::Rubato(e.to_string()))?;
            let max_out = resampler.output_frames_max();
            let mut out_buf = InterleavedOwned::new(0.0f32, ch, max_out);
            let (_, out_frames) = resampler
                .process_into_buffer(&in_buf, &mut out_buf, None)
                .map_err(|e| ResampleError::Rubato(e.to_string()))?;
            let data = out_buf.take_data();
            out.extend_from_slice(&data[..(out_frames * ch)]);
        }
        // Revalide aussi la sortie avant livraison à `cpal`.
        ValidatedPcmBlock::validate(output_format, &out).map_err(ResampleError::Pcm)?;
        Ok(out)
    }

    /// Vide le reliquat en fin de flux (`Eos`).
    pub fn flush(&mut self) -> Result<Vec<f32>, ResampleError> {
        let ch = usize::from(self.input_format.channels());
        let from_rate = self.input_format.sample_rate();
        let to_rate = self.output_format.sample_rate();
        let output_format = self.output_format;
        let Some(resampler) = &mut self.inner else {
            return Ok(Vec::new());
        };
        if self.input_fifo.is_empty() {
            return Ok(Vec::new());
        }
        let rem_frames = self.input_fifo.len() / ch;
        let needed_frames = resampler.input_frames_next();
        let mut padded = std::mem::take(&mut self.input_fifo);
        padded.resize(needed_frames * ch, 0.0);

        let in_buf =
            InterleavedOwned::new_from(padded, ch, needed_frames).map_err(|e| ResampleError::Rubato(e.to_string()))?;
        let max_out = resampler.output_frames_max();
        let mut out_buf = InterleavedOwned::new(0.0f32, ch, max_out);
        let (_, out_frames) = resampler
            .process_into_buffer(&in_buf, &mut out_buf, None)
            .map_err(|e| ResampleError::Rubato(e.to_string()))?;
        // Tronque au nombre de trames réellement issues du reliquat.
        let expected_out = ((rem_frames as u64) * u64::from(to_rate) / u64::from(from_rate)) as usize;
        let keep = out_frames.min(expected_out.max(1));
        let data = out_buf.take_data();
        let out = data[..(keep * ch)].to_vec();
        ValidatedPcmBlock::validate(output_format, &out).map_err(ResampleError::Pcm)?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passe_plat_identite_sans_latence() {
        let mut r = PcmResampler::new(48_000, 48_000, 2).expect("création");
        assert_eq!(r.output_delay_frames(), 0);
        let src = vec![0.25f32, -0.25, 0.5, -0.5];
        assert_eq!(r.process(&src).expect("process"), src);
        assert!(r.flush().expect("flush").is_empty());
    }

    #[test]
    fn rejette_parametres_hors_bornes_et_nan() {
        assert!(PcmResampler::new(1000, 48_000, 2).is_err());
        assert!(PcmResampler::new(48_000, 48_000, 0).is_err());
        let mut r = PcmResampler::new(44_100, 48_000, 2).expect("création");
        assert!(r.process(&[f32::NAN, 0.0]).is_err());
        assert!(r.process(&[0.0]).is_err());
    }
}
