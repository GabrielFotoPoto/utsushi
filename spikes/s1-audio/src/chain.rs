//! Chaine complete : downmix -> (compression) -> gain de sonie -> limiteur vrai-crete.

use crate::{
    downmix::{Downmixer, Params, compressor_gains},
    limiter::limit_all,
};
use ebur128::{EbuR128, Mode};

#[derive(Clone, Copy, Debug)]
pub struct Meas {
    pub lufs: f64,
    pub lra: f64,
    pub true_peak_dbtp: f64,
}

pub fn measure(x: &[[f32; 2]], rate: u32) -> Meas {
    let mut m = EbuR128::new(2, rate, Mode::I | Mode::LRA | Mode::TRUE_PEAK).expect("ebur128");
    m.add_frames_f32(x.as_flattened()).expect("add_frames");
    let tp = (0..2).map(|c| m.true_peak(c).unwrap_or(0.0)).fold(0.0f64, f64::max);
    Meas {
        lufs: m.loudness_global().unwrap_or(f64::NEG_INFINITY),
        lra: m.loudness_range().unwrap_or(0.0),
        true_peak_dbtp: 20.0 * tp.max(1e-9).log10(),
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub target_lufs: f64,
    pub ceiling_dbtp: f32,
    /// Compression : seuil relatif a la sonie integree (dB) et rapport ; None = sans.
    pub compression: Option<(f32, f32)>,
}

impl Config {
    pub fn default_for(target_lufs: f64) -> Self {
        // Marge de 0,1 dB : l'estimateur de vraie crete du limiteur est plus court que celui d'ebur128.
        Self {
            target_lufs,
            ceiling_dbtp: -1.1,
            compression: None,
        }
    }
}

pub struct Rendered {
    pub out: Vec<[f32; 2]>,
    pub before: Meas,
    pub gain_db: f64,
}

pub fn downmix_all(input: &[f32], channels: usize, rate: u32, p: Params) -> Result<Vec<[f32; 2]>, String> {
    let mut d = Downmixer::new(channels, rate, p)?;
    let mut y = Vec::with_capacity(input.len() / channels);
    d.process(input, &mut y);
    Ok(y)
}

pub fn render(input: &[f32], channels: usize, rate: u32, p: Params, cfg: Config) -> Result<Rendered, String> {
    let mut y = downmix_all(input, channels, rate, p)?;
    let before = measure(&y, rate);
    if let Some((thr_rel, ratio)) = cfg.compression {
        let gains = compressor_gains(&y, rate, before.lufs as f32 + thr_rel, ratio);
        y.iter_mut().zip(&gains).for_each(|(s, g)| s.iter_mut().for_each(|v| *v *= g));
    }
    let after_comp = measure(&y, rate);
    let gain_db = cfg.target_lufs - after_comp.lufs;
    let g = 10f32.powf(gain_db as f32 / 20.0);
    y.iter_mut().for_each(|s| s.iter_mut().for_each(|v| *v *= g));
    Ok(Rendered {
        out: limit_all(&y, cfg.ceiling_dbtp, 3.0, rate),
        before,
        gain_db,
    })
}
