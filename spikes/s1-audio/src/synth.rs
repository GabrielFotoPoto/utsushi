//! Signaux de test generes par le code (aucun fichier externe) : voix synthetique, bruit rose,
//! sinus, programme 5.1 en trois scenes (dialogue / action / dialogue). Ordre des canaux WAV :
//! FL FR FC LFE BL BR.

use crate::dsp::{Biquad, Pink, db_to_lin, rms};
use std::{f32::consts::PI, io::Write, path::Path};

/// Pistes separees du programme, pour mesurer voix et effets chacun de leur cote.
pub struct Stems {
    pub rate: u32,
    pub voice: Vec<f32>,
    /// Effets : L, R, Ls, Rs.
    pub fx: [Vec<f32>; 4],
    pub lfe: Vec<f32>,
}

/// Voix synthetique : train d'impulsions (120 Hz, vibrato) filtre par trois formants (voyelle /a/),
/// decoupe en syllabes a 3,5 Hz avec des pauses. Mise a l'echelle a `rms_dbfs` sur les parties actives.
pub fn voice(seconds: f32, rate: u32, rms_dbfs: f32) -> Vec<f32> {
    let n = (seconds * rate as f32) as usize;
    let mut formants = [(700.0, 8.0, 1.0), (1220.0, 10.0, 0.5), (2600.0, 12.0, 0.25)].map(|(f, q, g)| (Biquad::bandpass(f, q, rate), g));
    let (mut phase, mut out) = (0.0f32, Vec::with_capacity(n));
    for i in 0..n {
        let t = i as f32 / rate as f32;
        phase = (phase + 120.0 * (1.0 + 0.03 * (2.0 * PI * 5.0 * t).sin()) / rate as f32).fract();
        let source = 2.0 * phase - 1.0;
        let syllable = (2.0 * PI * 3.5 * t).sin().max(0.0).powf(0.5);
        let pause = if (t * 0.4).fract() > 0.8 { 0.0 } else { 1.0 };
        let y: f32 = formants.iter_mut().map(|(f, g)| f.tick(source) * *g).sum();
        out.push(y * syllable * pause);
    }
    let active: Vec<f32> = out.iter().copied().filter(|v| v.abs() > 1e-4).collect();
    let k = db_to_lin(rms_dbfs) / rms(&active);
    out.iter_mut().for_each(|v| *v *= k);
    out
}

/// Programme de `seconds` secondes : tiers 1 et 3 = dialogue sur ambiance (-40 dBFS), tiers 2 = action
/// (effets a -16 dBFS RMS par canal, LFE a -18). Voix a -24 dBFS RMS partout. C'est le cas dont se
/// plaint l'utilisateur : en stereo, les effets couvrent les voix.
pub fn scenario(seconds: f32, rate: u32) -> Stems {
    let n = (seconds * rate as f32) as usize;
    let envelope = |i: usize| {
        let x = i as f32 / n as f32;
        let ramp = |a: f32| ((x - a) * seconds / 0.05).clamp(0.0, 1.0); // fondu 50 ms
        let action = ramp(1.0 / 3.0) - ramp(2.0 / 3.0);
        db_to_lin(-40.0) * (1.0 - action) + db_to_lin(-16.0) * action
    };
    let fx = std::array::from_fn(|c| {
        let mut pink = Pink::new(0x9E37_79B9 + c as u64 * 7919);
        let mut buf: Vec<f32> = (0..n).map(|_| pink.sample()).collect();
        let norm = 1.0 / rms(&buf);
        for (i, v) in buf.iter_mut().enumerate() {
            let burst = 0.6 + 0.4 * (2.0 * PI * (0.7 + 0.1 * c as f32) * i as f32 / rate as f32).sin().abs();
            *v *= norm * envelope(i) * burst;
        }
        buf
    });
    let lfe = (0..n)
        .map(|i| envelope(i) * 1.1 * (2.0 * PI * 50.0 * i as f32 / rate as f32).sin())
        .collect();
    Stems {
        rate,
        voice: voice(seconds, rate, -24.0),
        fx,
        lfe,
    }
}

/// Entrelace en 5.1 (FL FR FC LFE BL BR). `with_voice` / `with_rest` isolent les pistes.
pub fn interleave51(s: &Stems, with_voice: bool, with_rest: bool) -> Vec<f32> {
    let n = s.voice.len();
    let mut out = vec![0.0; n * 6];
    for i in 0..n {
        if with_rest {
            let f = |k: usize| s.fx[k][i];
            out[i * 6..i * 6 + 6].copy_from_slice(&[f(0), f(1), 0.0, s.lfe[i], f(2), f(3)]);
        }
        if with_voice {
            out[i * 6 + 2] += s.voice[i];
        }
    }
    out
}

/// Ecrit un WAV flottant 32 bits (WAVE_FORMAT_EXTENSIBLE au-dela de 2 canaux).
pub fn write_wav(path: &Path, channels: u16, rate: u32, data: &[f32]) -> std::io::Result<()> {
    let ext = channels > 2;
    let mask: u32 = match channels {
        6 => 0x3F,
        8 => 0x63F,
        _ => 0,
    };
    let fmt_len: u32 = if ext { 40 } else { 16 };
    let data_len = (data.len() * 4) as u32;
    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    f.write_all(b"RIFF")?;
    f.write_all(&(4 + 8 + fmt_len + 8 + data_len).to_le_bytes())?;
    f.write_all(b"WAVEfmt ")?;
    f.write_all(&fmt_len.to_le_bytes())?;
    f.write_all(&(if ext { 0xFFFEu16 } else { 3 }).to_le_bytes())?;
    f.write_all(&channels.to_le_bytes())?;
    f.write_all(&rate.to_le_bytes())?;
    f.write_all(&(rate * channels as u32 * 4).to_le_bytes())?;
    f.write_all(&(channels * 4).to_le_bytes())?;
    f.write_all(&32u16.to_le_bytes())?;
    if ext {
        f.write_all(&22u16.to_le_bytes())?;
        f.write_all(&32u16.to_le_bytes())?;
        f.write_all(&mask.to_le_bytes())?;
        // GUID KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
        f.write_all(&[3, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71])?;
    }
    f.write_all(b"data")?;
    f.write_all(&data_len.to_le_bytes())?;
    for v in data {
        f.write_all(&v.to_le_bytes())?;
    }
    f.flush()
}
