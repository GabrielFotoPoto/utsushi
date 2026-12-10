//! Limiteur a anticipation, vrai-crete (detection sur-echantillonnee x4), flux par blocs.
//!
//! Gain requis r[i] = plafond / crete estimee ; m[i] = min des `look` r suivants ; gain applique
//! g[i] = moyenne glissante de m sur `look` echantillons. Comme chaque m[k] de la fenetre est <= r[i],
//! g[i] <= r[i] : le plafond tient par construction. Latence = AHEAD + look - 1 echantillons.

use std::{collections::VecDeque, f32::consts::PI};

const BEHIND: usize = 7;
const AHEAD: usize = 8;
const TAPS: usize = BEHIND + AHEAD + 1;

pub struct Limiter {
    ceiling: f32,
    look: usize,
    phases: [[f32; TAPS]; 3],
    /// (indice absolu du premier element, valeurs) pour les entrees, gains requis et minima.
    x: (usize, VecDeque<[f32; 2]>),
    r: (usize, VecDeque<f32>),
    m: (usize, VecDeque<f32>),
    emitted: usize,
}

impl Limiter {
    /// `ceiling_dbtp` : plafond de vraie crete ; `look_ms` : anticipation (1,5 a 5 ms).
    pub fn new(ceiling_dbtp: f32, look_ms: f32, rate: u32) -> Self {
        let sinc = |t: f32| if t.abs() < 1e-6 { 1.0 } else { (PI * t).sin() / (PI * t) };
        let phases = std::array::from_fn(|p| {
            std::array::from_fn(|j| {
                let t = j as f32 - BEHIND as f32 - (p + 1) as f32 / 4.0;
                sinc(t) * 0.5 * (1.0 + (PI * t / 8.0).cos())
            })
        });
        let look = ((look_ms * 1e-3 * rate as f32) as usize).max(2);
        Self {
            ceiling: 10f32.powf(ceiling_dbtp / 20.0),
            look,
            phases,
            x: (0, VecDeque::new()),
            r: (0, VecDeque::new()),
            m: (0, VecDeque::new()),
            emitted: 0,
        }
    }

    pub fn latency(&self) -> usize {
        AHEAD + self.look - 1
    }

    fn sample(&self, i: isize) -> [f32; 2] {
        if i < 0 { [0.0; 2] } else { self.x.1[i as usize - self.x.0] }
    }

    fn required_gain(&self, i: usize) -> f32 {
        let mut peak = 0.0f32;
        for ch in 0..2 {
            peak = peak.max(self.sample(i as isize)[ch].abs());
            for ph in &self.phases {
                let v: f32 = (0..TAPS)
                    .map(|j| self.sample(i as isize + j as isize - BEHIND as isize)[ch] * ph[j])
                    .sum();
                peak = peak.max(v.abs());
            }
        }
        if peak > self.ceiling { self.ceiling / peak } else { 1.0 }
    }

    /// Ajoute `input` et ajoute a `out` les echantillons maintenant disponibles (en retard de `latency()`).
    pub fn process(&mut self, input: &[[f32; 2]], out: &mut Vec<[f32; 2]>) {
        self.x.1.extend(input);
        while self.r.0 + self.r.1.len() + AHEAD < self.x.0 + self.x.1.len() {
            let g = self.required_gain(self.r.0 + self.r.1.len());
            self.r.1.push_back(g);
        }
        while self.m.0 + self.m.1.len() + self.look <= self.r.0 + self.r.1.len() {
            let i = self.m.0 + self.m.1.len() - self.r.0;
            self.m.1.push_back(self.r.1.range(i..i + self.look).fold(1.0f32, |a, b| a.min(*b)));
        }
        while self.emitted < self.m.0 + self.m.1.len() {
            let e = self.emitted;
            // avant le debut du flux, m[k<0] vaut m[0] (strict : pas de montee depuis 1,0 sur la 1re fenetre)
            let g: f32 = (0..self.look).map(|k| self.m.1[e.saturating_sub(k) - self.m.0]).sum::<f32>() / self.look as f32;
            let s = self.x.1[e - self.x.0];
            out.push([s[0] * g, s[1] * g]);
            self.emitted += 1;
        }
        Self::drop_before(&mut self.x, self.emitted);
        Self::drop_before(&mut self.r, self.m.0 + self.m.1.len());
        Self::drop_before(&mut self.m, (self.emitted + 1).saturating_sub(self.look));
    }

    fn drop_before<T>(q: &mut (usize, VecDeque<T>), keep_from: usize) {
        while q.0 < keep_from && !q.1.is_empty() {
            q.1.pop_front();
            q.0 += 1;
        }
    }
}

/// Utilitaire hors ligne : passe le signal puis `latency()` echantillons de silence pour vider la file ; out[i] correspond a x[i].
pub fn limit_all(x: &[[f32; 2]], ceiling_dbtp: f32, look_ms: f32, rate: u32) -> Vec<[f32; 2]> {
    let mut lim = Limiter::new(ceiling_dbtp, look_ms, rate);
    let lat = lim.latency();
    let mut out = Vec::with_capacity(x.len() + lat);
    lim.process(x, &mut out);
    lim.process(&vec![[0.0; 2]; lat], &mut out);
    out
}
