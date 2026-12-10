//! Briques de traitement du signal communes : biquad, dB, bruit.

pub fn db_to_lin(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

pub fn lin_to_db(x: f32) -> f32 {
    20.0 * x.max(1e-9).log10()
}

/// Filtre du second ordre (recettes RBJ), etat en f64.
#[derive(Clone)]
pub struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    fn new(b: [f64; 3], a: [f64; 3]) -> Self {
        Self {
            b: [b[0] / a[0], b[1] / a[0], b[2] / a[0]],
            a: [a[1] / a[0], a[2] / a[0]],
            z: [0.0; 2],
        }
    }

    pub fn highpass(f: f64, q: f64, rate: u32) -> Self {
        let (s, c, alpha) = Self::trig(f, q, rate);
        let _ = s;
        Self::new([(1.0 + c) / 2.0, -(1.0 + c), (1.0 + c) / 2.0], [1.0 + alpha, -2.0 * c, 1.0 - alpha])
    }

    pub fn bandpass(f: f64, q: f64, rate: u32) -> Self {
        let (_, c, alpha) = Self::trig(f, q, rate);
        Self::new([alpha, 0.0, -alpha], [1.0 + alpha, -2.0 * c, 1.0 - alpha])
    }

    fn trig(f: f64, q: f64, rate: u32) -> (f64, f64, f64) {
        let w0 = 2.0 * std::f64::consts::PI * f / rate as f64;
        (w0.sin(), w0.cos(), w0.sin() / (2.0 * q))
    }

    pub fn tick(&mut self, x: f32) -> f32 {
        let x = x as f64;
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y as f32
    }
}

/// Bruit uniforme [-1, 1) reproductible (xorshift64*), pour des signaux de test deterministes.
pub struct Rng(pub u64);

impl Rng {
    pub fn uniform(&mut self) -> f32 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        let v = self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40;
        (v as f32 / (1u64 << 23) as f32) - 1.0
    }
}

/// Bruit rose (filtre de Paul Kellet, precision ~ 0,5 dB).
pub struct Pink {
    rng: Rng,
    b: [f32; 7],
}

impl Pink {
    pub fn new(seed: u64) -> Self {
        Self {
            rng: Rng(seed | 1),
            b: [0.0; 7],
        }
    }

    pub fn sample(&mut self) -> f32 {
        let w = self.rng.uniform();
        let b = &mut self.b;
        b[0] = 0.99886 * b[0] + w * 0.0555179;
        b[1] = 0.99332 * b[1] + w * 0.0750759;
        b[2] = 0.96900 * b[2] + w * 0.153852;
        b[3] = 0.86650 * b[3] + w * 0.3104856;
        b[4] = 0.55000 * b[4] + w * 0.5329522;
        b[5] = -0.7616 * b[5] - w * 0.0168980;
        let out = b[0] + b[1] + b[2] + b[3] + b[4] + b[5] + b[6] + w * 0.5362;
        b[6] = w * 0.115926;
        out * 0.11
    }
}

pub fn rms(x: &[f32]) -> f32 {
    (x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len().max(1) as f64).sqrt() as f32
}
