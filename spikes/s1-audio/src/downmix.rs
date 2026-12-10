//! Downmix 5.1 / 7.1 vers stereo (BS.775 maison), option « voix claires », compresseur leger.
//! Ordre d'entree : FL FR FC LFE BL BR [SL SR].

use crate::dsp::{Biquad, db_to_lin, lin_to_db};

const M3DB: f32 = std::f32::consts::FRAC_1_SQRT_2;

#[derive(Clone, Copy, Debug)]
pub struct Params {
    /// Gain additionnel sur le canal central (0 = BS.775 neutre).
    pub center_db: f32,
    /// LFE ajoute au mixage avec ce gain (None = ecarte, comme BS.775).
    pub lfe_db: Option<f32>,
    /// Frequence du passe-haut applique au LFE quand il est conserve.
    pub lfe_highpass_hz: f64,
}

impl Params {
    pub fn neutral() -> Self {
        Self {
            center_db: 0.0,
            lfe_db: None,
            lfe_highpass_hz: 120.0,
        }
    }
    pub fn voices(center_db: f32) -> Self {
        Self {
            center_db,
            ..Self::neutral()
        }
    }
}

pub struct Downmixer {
    channels: usize,
    center: f32,
    lfe: Option<(f32, [Biquad; 1])>,
}

impl Downmixer {
    pub fn new(channels: usize, rate: u32, p: Params) -> Result<Self, String> {
        if channels != 6 && channels != 8 {
            return Err(format!("disposition a {channels} canaux non geree (5.1 et 7.1 seulement)"));
        }
        let lfe = p.lfe_db.map(|g| (db_to_lin(g), [Biquad::highpass(p.lfe_highpass_hz, 0.707, rate)]));
        Ok(Self {
            channels,
            center: M3DB * db_to_lin(p.center_db),
            lfe,
        })
    }

    /// 5.1 : Lo = L + 0,707 C + 0,707 Ls. 7.1 : les deux canaux arriere et lateral pesent 0,5
    /// chacun (meme puissance qu'un Ls a 0,707 si les deux sont decorreles).
    pub fn process(&mut self, input: &[f32], out: &mut Vec<[f32; 2]>) {
        let surround_gain = if self.channels == 8 { 0.5 } else { M3DB };
        for f in input.chunks_exact(self.channels) {
            let (mut l, mut r) = (
                f[0] + self.center * f[2] + surround_gain * f[4],
                f[1] + self.center * f[2] + surround_gain * f[5],
            );
            if self.channels == 8 {
                l += surround_gain * f[6];
                r += surround_gain * f[7];
            }
            if let Some((g, hp)) = &mut self.lfe {
                let v = hp[0].tick(f[3]) * *g;
                l += v;
                r += v;
            }
            out.push([l, r]);
        }
    }
}

/// Compresseur leger lie sur les deux canaux (2:1, attaque 5 ms, relachement 250 ms).
/// Calcule la trajectoire de gain ; on l'applique ensuite au melange ou a ses pistes separees.
pub fn compressor_gains(x: &[[f32; 2]], rate: u32, threshold_dbfs: f32, ratio: f32) -> Vec<f32> {
    let coef = |ms: f32| (-1.0 / (ms * 1e-3 * rate as f32)).exp();
    let (att, rel) = (coef(5.0), coef(250.0));
    let mut env = 0.0f32;
    x.iter()
        .map(|s| {
            let level = s[0].abs().max(s[1].abs());
            env = if level > env {
                att * env + (1.0 - att) * level
            } else {
                rel * env + (1.0 - rel) * level
            };
            let over = lin_to_db(env) - threshold_dbfs;
            db_to_lin(if over > 0.0 { -over * (1.0 - 1.0 / ratio) } else { 0.0 })
        })
        .collect()
}
