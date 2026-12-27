//! Limiteur vraie crête à anticipation (sur-échantillonnage x4), promu depuis `spikes/s1-audio/src/limiter.rs`.
//!
//! Gain requis `r[i] = plafond / crête_estimée` ; `m[i] = min(r[i .. i + look])` (file monotone O(1)) ;
//! gain appliqué `g[i] = moyenne glissante de m sur look échantillons` (O(1)).
//! Comme chaque `m[k]` de la fenêtre vaut `<= r[i]`, `g[i] <= r[i]` : le plafond tient par construction.
//! Latence fixe = `AHEAD + look - 1` trames (151 trames ~= 3,15 ms à 48 kHz).
//!
//! Commun Windows et macOS, sans `unsafe`, zéro allocation par bloc après création.
#![forbid(unsafe_code)]

use std::f32::consts::PI;

use crate::pcm::{PcmError, PcmFormat};

/// Plafond vraie crête par défaut (-1,0 dBTP).
pub const DEFAULT_CEILING_DBTP: f32 = -1.0;

/// Anticipation par défaut (3,0 ms, soit ~3,15 ms de latence totale à 48 kHz).
pub const DEFAULT_LOOKAHEAD_MS: f32 = 3.0;

const MIN_CEILING_DBTP: f32 = -24.0;
const MAX_CEILING_DBTP: f32 = 0.0;
const MIN_LOOKAHEAD_MS: f32 = 1.0;
const MAX_LOOKAHEAD_MS: f32 = 10.0;
/// Marge interne de sécurité pour compenser la légère atténuation en haute fréquence du FIR 16 taps
/// par rapport à un filtre BS.1770-4 48 taps.
const DETECTOR_GUARD_DB: f32 = 0.05;

const BEHIND: usize = 7;
const AHEAD: usize = 8;
const TAPS: usize = BEHIND + AHEAD + 1;

/// Limiteur vraie crête à anticipation x4 pour flux mono (1 ch) ou stéréo (2 ch) entrelacé.
pub struct TruePeakLimiter {
    format: PcmFormat,
    ceiling_dbtp: f32,
    lookahead_ms: f32,
    ceiling: f32,
    look: usize,
    phases: [[f32; TAPS]; 3],
    /// Ligne à retard circulaire des entrées (taille fixe >= max(latency + 1, TAPS)).
    x_ring: Vec<[f32; 2]>,
    /// File monotone circulaire des `(indice_r, gain_r)` pour `m[i] = min(r[i..i+look])` en O(1).
    deque: Vec<(u64, f32)>,
    dq_head: usize,
    dq_tail: usize,
    dq_len: usize,
    /// Historique circulaire de `m` pour la moyenne glissante `g` en O(1).
    m_hist: Vec<f32>,
    m_pos: usize,
    m_sum: f64,
    m_primed: bool,
    /// Nombre total de trames poussées depuis la création ou le dernier `reset`.
    pushed: u64,
    /// Rampe d'engagement depuis le court-circuit (`0..engage_len`) pour éviter tout claquement.
    engage_pos: usize,
    engage_len: usize,
}

impl TruePeakLimiter {
    /// Crée un limiteur au plafond par défaut (`-1,0 dBTP`, anticipation `3,0 ms`).
    pub fn new(sample_rate: u32, channels: u8) -> Result<Self, PcmError> {
        Self::with_params(sample_rate, channels, DEFAULT_CEILING_DBTP, DEFAULT_LOOKAHEAD_MS)
    }

    /// Crée un limiteur avec plafond (`[-24,0 ; 0,0]` dBTP) et anticipation (`[1,0 ; 10,0]` ms) bornés.
    pub fn with_params(sample_rate: u32, channels: u8, ceiling_dbtp: f32, lookahead_ms: f32) -> Result<Self, PcmError> {
        if channels != 1 && channels != 2 {
            return Err(PcmError::InvalidChannels(channels));
        }
        let format = PcmFormat::new(sample_rate, channels)?;
        let ceiling_dbtp = if ceiling_dbtp.is_finite() {
            ceiling_dbtp.clamp(MIN_CEILING_DBTP, MAX_CEILING_DBTP)
        } else {
            DEFAULT_CEILING_DBTP
        };
        let lookahead_ms = if lookahead_ms.is_finite() {
            lookahead_ms.clamp(MIN_LOOKAHEAD_MS, MAX_LOOKAHEAD_MS)
        } else {
            DEFAULT_LOOKAHEAD_MS
        };

        let sinc = |t: f32| if t.abs() < 1e-6 { 1.0 } else { (PI * t).sin() / (PI * t) };
        let phases = std::array::from_fn(|p| {
            std::array::from_fn(|j| {
                let t = j as f32 - BEHIND as f32 - (p + 1) as f32 / 4.0;
                sinc(t) * 0.5 * (1.0 + (PI * t / 8.0).cos())
            })
        });

        let look = Self::compute_look(lookahead_ms, sample_rate);
        let x_cap = (AHEAD + look).max(TAPS);
        Ok(Self {
            format,
            ceiling_dbtp,
            lookahead_ms,
            ceiling: 10.0f32.powf((ceiling_dbtp - DETECTOR_GUARD_DB) / 20.0),
            look,
            phases,
            x_ring: vec![[0.0; 2]; x_cap],
            deque: vec![(0, 1.0); look + 1],
            dq_head: 0,
            dq_tail: 0,
            dq_len: 0,
            m_hist: vec![1.0; look],
            m_pos: 0,
            m_sum: 0.0,
            m_primed: false,
            pushed: 0,
            engage_pos: 0,
            engage_len: 0,
        })
    }

    fn compute_look(lookahead_ms: f32, sample_rate: u32) -> usize {
        ((lookahead_ms * 1e-3 * sample_rate as f32).round() as usize).max(2)
    }

    pub fn sample_rate(&self) -> u32 {
        self.format.sample_rate()
    }

    pub fn channels(&self) -> u8 {
        self.format.channels()
    }

    pub fn ceiling_dbtp(&self) -> f32 {
        self.ceiling_dbtp
    }

    /// Reconfigure la fréquence d'échantillonnage et/ou le nombre de canaux (1 ou 2) et remet à zéro.
    pub fn set_format(&mut self, sample_rate: u32, channels: u8) -> Result<(), PcmError> {
        if channels != 1 && channels != 2 {
            return Err(PcmError::InvalidChannels(channels));
        }
        let format = PcmFormat::new(sample_rate, channels)?;
        let new_look = Self::compute_look(self.lookahead_ms, sample_rate);
        self.format = format;
        if new_look != self.look {
            self.look = new_look;
            let x_cap = (AHEAD + new_look).max(TAPS);
            self.x_ring = vec![[0.0; 2]; x_cap];
            self.deque = vec![(0, 1.0); new_look + 1];
            self.m_hist = vec![1.0; new_look];
        }
        self.reset();
        Ok(())
    }

    /// Latence fixe du limiteur en trames (échantillons par canal).
    pub fn latency_frames(&self) -> usize {
        AHEAD + self.look - 1
    }

    /// Latence fixe du limiteur en microsecondes (arrondie à la microseconde la plus proche),
    /// destinée à être retranchée de l'horloge audio.
    pub fn latency_us(&self) -> u64 {
        let sr = u64::from(self.format.sample_rate());
        (self.latency_frames() as u64 * 1_000_000 + sr / 2) / sr
    }

    /// Mémoire interne réservée par les tampons circulaires (fixe après création ou `set_format`).
    pub fn buffer_bytes(&self) -> usize {
        self.x_ring.capacity() * size_of::<[f32; 2]>()
            + self.deque.capacity() * size_of::<(u64, f32)>()
            + self.m_hist.capacity() * size_of::<f32>()
    }

    /// Efface la ligne à retard et l'historique de gain (saut, changement de piste), sans allocation.
    pub fn reset(&mut self) {
        self.x_ring.fill([0.0; 2]);
        self.dq_head = 0;
        self.dq_tail = 0;
        self.dq_len = 0;
        self.m_hist.fill(1.0);
        self.m_pos = 0;
        self.m_sum = 0.0;
        self.m_primed = false;
        self.pushed = 0;
        self.engage_pos = 0;
        self.engage_len = 0;
    }

    /// Vrai lorsque des trames sont en attente dans la ligne à retard du limiteur.
    pub fn has_buffered_frames(&self) -> bool {
        self.pushed > 0
    }

    /// Prépare l'entrée en service du limiteur depuis un court-circuit : efface l'état et lisse
    /// le gain de `1,0` vers le gain limité sur `latency_frames()` (~3 ms) pour éviter tout claquement.
    pub fn engage_from_bypass(&mut self) {
        self.reset();
        self.engage_len = self.latency_frames().max(1);
    }

    /// Traite un bloc PCM entrelacé (1 ou 2 ch) et écrit dans `out` les trames prêtes (en retard de
    /// `latency_frames()`). Un bloc invalide (`NaN`, `Inf`, non aligné) ne modifie pas l'état interne.
    pub fn process_interleaved(&mut self, input: &[f32], out: &mut Vec<f32>) -> Result<(), PcmError> {
        out.clear();
        let ch = usize::from(self.format.channels());
        if !input.len().is_multiple_of(ch) {
            return Err(PcmError::UnalignedBlock);
        }
        if input.iter().any(|s| !s.is_finite()) {
            return Err(PcmError::NonFiniteSample);
        }
        if input.is_empty() {
            return Ok(());
        }
        let frames = input.len() / ch;
        out.reserve(frames.saturating_mul(ch));
        if ch == 2 {
            for &frame in input.as_chunks::<2>().0 {
                if let Some(y) = self.push_frame(frame, 2) {
                    out.push(y[0]);
                    out.push(y[1]);
                }
            }
        } else {
            for &s in input {
                if let Some(y) = self.push_frame([s, 0.0], 1) {
                    out.push(y[0]);
                }
            }
        }
        Ok(())
    }

    /// Vide la fin de la ligne à retard en fin de flux (EOS) puis remet le limiteur à zéro.
    pub fn flush_interleaved(&mut self, out: &mut Vec<f32>) {
        out.clear();
        if self.pushed == 0 {
            return;
        }
        let ch = usize::from(self.format.channels());
        let to_push = self.latency_frames();
        let expected_out = (self.pushed.min(to_push as u64) as usize).saturating_mul(ch);
        out.reserve(expected_out);
        for _ in 0..to_push {
            if let Some(y) = self.push_frame([0.0, 0.0], ch) {
                out.push(y[0]);
                if ch == 2 {
                    out.push(y[1]);
                }
            }
        }
        self.reset();
    }

    /// Vide la ligne à retard pour repasser en court-circuit sans perte de trame ni claquement :
    /// le gain appliqué remonte linéairement vers `1,0` sur les trames vidangées, puis remet à zéro.
    pub fn flush_to_bypass(&mut self, out: &mut Vec<f32>) {
        out.clear();
        if self.pushed == 0 {
            self.reset();
            return;
        }
        let ch = usize::from(self.format.channels());
        let to_push = self.latency_frames();
        let total_emitted = (self.pushed.min(to_push as u64) as usize).max(1);
        out.reserve(total_emitted.saturating_mul(ch));
        let mut emitted = 0usize;
        for _ in 0..to_push {
            let will_emit = self.pushed >= self.latency_frames() as u64;
            let bypass_alpha = if will_emit {
                emitted += 1;
                emitted as f32 / total_emitted as f32
            } else {
                0.0
            };
            if let Some(y) = self.push_frame_with_blend([0.0, 0.0], ch, bypass_alpha) {
                out.push(y[0]);
                if ch == 2 {
                    out.push(y[1]);
                }
            }
        }
        self.reset();
    }

    #[inline]
    fn required_gain(&self, write_pos: usize, ch_count: usize) -> f32 {
        let x_cap = self.x_ring.len();
        // `write_pos` contient `x[t]`. Le filtre centré sur `i = t - AHEAD` lit `t - (TAPS - 1) ..= t`.
        let base = (write_pos + x_cap - (TAPS - 1)) % x_cap;
        let center_pos = (base + BEHIND) % x_cap;
        let mut peak = 0.0f32;
        for ch in 0..ch_count {
            peak = peak.max(self.x_ring[center_pos][ch].abs());
            for ph in &self.phases {
                let mut acc = 0.0f32;
                let mut idx = base;
                for &coef in ph {
                    acc += self.x_ring[idx][ch] * coef;
                    idx += 1;
                    if idx == x_cap {
                        idx = 0;
                    }
                }
                peak = peak.max(acc.abs());
            }
        }
        if peak > self.ceiling { self.ceiling / peak } else { 1.0 }
    }

    #[inline]
    fn push_frame(&mut self, frame: [f32; 2], ch_count: usize) -> Option<[f32; 2]> {
        self.push_frame_with_blend(frame, ch_count, 0.0)
    }

    #[inline]
    fn push_frame_with_blend(&mut self, frame: [f32; 2], ch_count: usize, bypass_alpha: f32) -> Option<[f32; 2]> {
        let t = self.pushed;
        let x_cap = self.x_ring.len();
        let write_pos = (t % x_cap as u64) as usize;
        self.x_ring[write_pos] = frame;
        self.pushed = t + 1;

        if t < AHEAD as u64 {
            return None;
        }
        let i = t - AHEAD as u64;
        let r_i = self.required_gain(write_pos, ch_count);

        // Mise à jour O(1) amorti de la file monotone des minima.
        let dq_cap = self.deque.len();
        while self.dq_len > 0 {
            let back = if self.dq_tail == 0 { dq_cap - 1 } else { self.dq_tail - 1 };
            if self.deque[back].1 >= r_i {
                self.dq_tail = back;
                self.dq_len -= 1;
            } else {
                break;
            }
        }
        self.deque[self.dq_tail] = (i, r_i);
        self.dq_tail = if self.dq_tail + 1 == dq_cap { 0 } else { self.dq_tail + 1 };
        self.dq_len += 1;

        let latency = self.latency_frames() as u64;
        if t < latency {
            return None;
        }

        let e = t - latency;
        while self.dq_len > 0 && self.deque[self.dq_head].0 < e {
            self.dq_head = if self.dq_head + 1 == dq_cap { 0 } else { self.dq_head + 1 };
            self.dq_len -= 1;
        }
        let m_e = self.deque[self.dq_head].1;

        // Moyenne glissante O(1) de `m` sur `look` trames ; avant le début du flux `m[k<0] = m[0]`.
        if !self.m_primed {
            self.m_hist.fill(m_e);
            self.m_sum = f64::from(m_e) * self.look as f64;
            self.m_pos = 0;
            self.m_primed = true;
        } else {
            let old = self.m_hist[self.m_pos];
            self.m_hist[self.m_pos] = m_e;
            self.m_pos = if self.m_pos + 1 == self.look { 0 } else { self.m_pos + 1 };
            self.m_sum += f64::from(m_e) - f64::from(old);
        }
        let mut g = ((self.m_sum / self.look as f64) as f32).clamp(0.0, 1.0);
        if self.engage_pos < self.engage_len {
            self.engage_pos += 1;
            let alpha = self.engage_pos as f32 / self.engage_len as f32;
            g = 1.0 + alpha * (g - 1.0);
        }
        if bypass_alpha > 0.0 {
            g += bypass_alpha * (1.0 - g);
        }
        let e_pos = (e % x_cap as u64) as usize;
        let s = self.x_ring[e_pos];
        Some([s[0] * g, s[1] * g])
    }
}
