//! Changement de vitesse du son à hauteur constante (WSOLA, lot S.8 / D17), commun à Windows et macOS.
//!
//! Le signal avance par pas de 15 ms en sortie. À chaque pas, l'entrée est lue 15 ms x vitesse plus loin, puis le point
//! de reprise est ajusté (à 12 ms près) sur le segment qui ressemble le plus à la suite naturelle du précédent, et les
//! deux sont fondus. La hauteur ne change pas et la durée de sortie vaut la durée d'entrée divisée par la vitesse.
//! À 1x les échantillons passent tels quels, et un changement de vitesse se raccorde sans coupure.
//!
//! La mémoire retenue est bornée et allouée à la création : l'entrée est traitée par tranches.
#![forbid(unsafe_code)]

use crate::pcm::{PcmError, PcmFormat, ValidatedPcmBlock};

pub const MIN_RATE_PERMILLE: u16 = 250;
pub const MAX_RATE_PERMILLE: u16 = 4000;

/// Pas de sortie et longueur du fondu.
const HOP_MS: usize = 15;
/// Écart de recherche autour du point visé : plus d'une période d'une voix grave (80 Hz).
const RADIUS_MS: usize = 12;
/// Trames ajoutées au tampon d'un coup.
const CHUNK_FRAMES: usize = 4096;
/// La première passe de recherche travaille à cette cadence environ, la seconde affine.
const COARSE_HZ: usize = 12_000;

pub struct TimeStretch {
    format: PcmFormat,
    rate_permille: u16,
    hop: usize,
    radius: usize,
    stride: usize,
    /// Entrée retenue, entrelacée.
    input: Vec<f32>,
    /// Trame du tampon qui prolonge sans coupure ce qui a été écrit.
    natural: usize,
    /// Trame visée pour le prochain pas, en millièmes pour que la durée ne dérive pas.
    nominal_milli: u64,
    fade_in: Vec<f32>,
}

impl TimeStretch {
    pub fn new(sample_rate: u32, channels: u8) -> Result<Self, PcmError> {
        let format = PcmFormat::new(sample_rate, channels)?;
        let frames = |ms: usize| sample_rate as usize * ms / 1000;
        let (hop, radius) = (frames(HOP_MS), frames(RADIUS_MS));
        // Au pire (4x) la trame visée devance la suite naturelle de quatre pas.
        let capacity = 5 * hop + 3 * radius + CHUNK_FRAMES;
        let fade_in =
            (0..hop).map(|i| 0.5 - 0.5 * (std::f32::consts::PI * (i as f32 + 0.5) / hop as f32).cos()).collect();
        Ok(Self {
            format,
            rate_permille: 1000,
            hop,
            radius,
            stride: (sample_rate as usize / COARSE_HZ).max(1),
            input: Vec::with_capacity(capacity * usize::from(channels)),
            natural: 0,
            nominal_milli: 0,
            fade_in,
        })
    }

    /// Vitesse en millièmes, ramenée dans `[250, 4000]` ; elle vaut à partir du pas suivant.
    pub fn set_rate_permille(&mut self, rate_permille: u16) {
        self.rate_permille = rate_permille.clamp(MIN_RATE_PERMILLE, MAX_RATE_PERMILLE);
    }

    /// Octets réservés par les tampons internes, fixes après la création.
    pub fn buffer_bytes(&self) -> usize {
        (self.input.capacity() + self.fade_in.capacity()) * size_of::<f32>()
    }

    /// Oublie le signal retenu (saut, changement de piste) ; la vitesse reste.
    pub fn reset(&mut self) {
        self.input.clear();
        self.natural = 0;
        self.nominal_milli = 0;
    }

    /// Alimente en échantillons entrelacés et ajoute à `out` ce qui est prêt. Un bloc refusé ne change rien.
    pub fn process(&mut self, interleaved: &[f32], out: &mut Vec<f32>) -> Result<(), PcmError> {
        let block = ValidatedPcmBlock::validate(self.format, interleaved)?;
        for chunk in block.samples().chunks(CHUNK_FRAMES * self.channels()) {
            self.input.extend_from_slice(chunk);
            if self.rate_permille == 1000 {
                self.pass_through(out);
            } else {
                while self.has_next_step() {
                    self.step(out);
                }
            }
            self.compact();
        }
        Ok(())
    }

    /// Fin de flux : ajoute à `out` ce qui restait en attente, puis repart de zéro.
    pub fn finish(&mut self, out: &mut Vec<f32>) {
        if self.rate_permille == 1000 {
            self.pass_through(out);
        } else {
            let end = self.frames();
            let silence = 2 * self.hop + self.radius;
            self.input.resize(self.input.len() + silence * self.channels(), 0.0);
            while self.nominal() < end && self.has_next_step() {
                self.step(out);
            }
        }
        self.reset();
    }

    fn channels(&self) -> usize {
        usize::from(self.format.channels())
    }

    fn nominal(&self) -> usize {
        (self.nominal_milli / 1000) as usize
    }

    /// Trames retenues.
    fn frames(&self) -> usize {
        self.input.len() / self.channels()
    }

    fn pass_through(&mut self, out: &mut Vec<f32>) {
        out.extend_from_slice(&self.input[self.natural * self.channels()..]);
        self.natural = self.frames();
        self.nominal_milli = self.natural as u64 * 1000;
    }

    fn has_next_step(&self) -> bool {
        self.frames() >= (self.natural + self.hop).max(self.nominal() + self.radius + self.hop)
    }

    /// Fond la suite naturelle dans le segment le plus ressemblant autour de la trame visée.
    fn step(&mut self, out: &mut Vec<f32>) {
        let best = self.best_match();
        let channels = self.channels();
        let from = &self.input[self.natural * channels..][..self.hop * channels];
        let to = &self.input[best * channels..][..self.hop * channels];
        for ((a, b), &weight) in from.chunks_exact(channels).zip(to.chunks_exact(channels)).zip(&self.fade_in) {
            // Bornés comme à la sortie : des flottants finis mais énormes donneraient l'infini au fondu.
            out.extend(a.iter().zip(b).map(|(&a, &b)| {
                let (a, b) = (a.clamp(-1.0, 1.0), b.clamp(-1.0, 1.0));
                a + (b - a) * weight
            }));
        }
        self.natural = best + self.hop;
        self.nominal_milli += self.hop as u64 * u64::from(self.rate_permille);
    }

    fn best_match(&self) -> usize {
        let nominal = self.nominal();
        let (low, high) = (nominal.saturating_sub(self.radius), nominal + self.radius);
        // La trame visée l'emporte à égalité (silence).
        let coarse = self.search(nominal, (low..=high).step_by(self.stride), self.stride);
        let around = coarse.saturating_sub(self.stride).max(low)..=(coarse + self.stride).min(high);
        self.search(coarse, around, 1)
    }

    /// Candidat dont la corrélation normalisée avec la suite naturelle est la plus forte, une trame sur `stride`. Les
    /// canaux sont comparés un à un : deux canaux en opposition de phase ne s'annulent pas.
    fn search(&self, start: usize, candidates: impl Iterator<Item = usize>, stride: usize) -> usize {
        let channels = self.channels();
        let reference = &self.input[self.natural * channels..][..self.hop * channels];
        let score = |at: usize| {
            let (mut dot, mut energy) = (0.0_f32, 1e-9_f32);
            let candidate = self.input[at * channels..][..self.hop * channels].chunks_exact(channels);
            for (r, c) in reference.chunks_exact(channels).zip(candidate).step_by(stride) {
                for (&r, &c) in r.iter().zip(c) {
                    dot += r * c;
                    energy += c * c;
                }
            }
            dot / energy.sqrt()
        };
        let mut best = (start, score(start));
        for candidate in candidates {
            let value = score(candidate);
            if value > best.1 {
                best = (candidate, value);
            }
        }
        best.0
    }

    /// Jette ce que plus aucun pas ne lira.
    fn compact(&mut self) {
        let used = self.natural.min(self.nominal().saturating_sub(self.radius)).min(self.frames());
        self.input.drain(..used * self.channels());
        self.natural -= used;
        self.nominal_milli -= used as u64 * 1000;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;
    /// Taille d'un bloc du fils audio (20 ms).
    const BLOCK: usize = 960;

    fn sine(frequency: f64, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|n| (0.5 * (std::f64::consts::TAU * frequency * n as f64 / f64::from(RATE)).sin()) as f32)
            .collect()
    }

    fn stretch(input: &[f32], channels: u8, permille: u16) -> Vec<f32> {
        let mut stretcher = TimeStretch::new(RATE, channels).expect("format");
        stretcher.set_rate_permille(permille);
        let mut out = Vec::new();
        for block in input.chunks(BLOCK * usize::from(channels)) {
            stretcher.process(block, &mut out).expect("bloc");
        }
        stretcher.finish(&mut out);
        out
    }

    /// Fréquence mesurée par les passages montants par zéro, interpolés.
    fn frequency(signal: &[f32]) -> f64 {
        let crossings: Vec<f64> = signal
            .windows(2)
            .enumerate()
            .filter(|(_, pair)| pair[0] < 0.0 && pair[1] >= 0.0)
            .map(|(n, pair)| n as f64 + f64::from(pair[0] / (pair[0] - pair[1])))
            .collect();
        let span = crossings[crossings.len() - 1] - crossings[0];
        (crossings.len() - 1) as f64 * f64::from(RATE) / span
    }

    fn largest_jump(signal: &[f32]) -> f32 {
        signal.windows(2).map(|pair| (pair[1] - pair[0]).abs()).fold(0.0, f32::max)
    }

    #[test]
    fn la_duree_suit_la_vitesse_a_1_pour_cent_pres() {
        let input = sine(440.0, 10 * RATE as usize);
        for permille in [250_u16, 500, 1250, 1500, 2000, 4000] {
            let expected = input.len() * 1000 / usize::from(permille);
            let got = stretch(&input, 1, permille).len();
            assert!(got.abs_diff(expected) * 100 <= expected, "{permille} : {got} au lieu de {expected}");
        }
    }

    #[test]
    fn un_440_hz_reste_a_440_hz_sans_claquement() {
        let input = sine(440.0, 5 * RATE as usize);
        for permille in [250_u16, 500, 1250, 1500, 2000, 4000] {
            let out = stretch(&input, 1, permille);
            let body = &out[BLOCK..out.len() - 2 * BLOCK];
            let measured = frequency(body);
            assert!((measured - 440.0).abs() <= 440.0 * 0.02, "{permille} : {measured} Hz");
            assert!(largest_jump(body) <= largest_jump(&input) * 1.2, "{permille} : saut {}", largest_jump(body));
        }
    }

    #[test]
    fn a_1x_les_echantillons_passent_au_bit_pres_sans_retard() {
        let input = sine(440.0, RATE as usize);
        let mut stretcher = TimeStretch::new(RATE, 1).expect("format");
        let mut out = Vec::new();
        stretcher.process(&input[..BLOCK], &mut out).expect("bloc");
        assert_eq!(out, input[..BLOCK]);
        assert_eq!(stretch(&input, 1, 1000), input);
    }

    #[test]
    fn les_changements_de_vitesse_se_raccordent_sans_claquement() {
        let input = sine(440.0, 6 * RATE as usize);
        let mut stretcher = TimeStretch::new(RATE, 1).expect("format");
        let mut out = Vec::new();
        for (index, block) in input.chunks(BLOCK).enumerate() {
            stretcher.set_rate_permille([1000, 2000, 1000, 500, 4000, 1000, 250][index / 40 % 7]);
            stretcher.process(block, &mut out).expect("bloc");
        }
        assert!(largest_jump(&out) <= largest_jump(&input) * 1.2, "saut {}", largest_jump(&out));
    }

    #[test]
    fn les_deux_canaux_restent_separes_et_alignes() {
        let left = sine(440.0, 3 * RATE as usize);
        let input: Vec<f32> = left.iter().flat_map(|&s| [s, -0.5 * s]).collect();
        let out = stretch(&input, 2, 1500);
        assert!(!out.is_empty() && out.len().is_multiple_of(2));
        for frame in out.as_chunks::<2>().0 {
            assert!((frame[1] + 0.5 * frame[0]).abs() < 1e-6, "{frame:?}");
        }
    }

    /// La somme des deux canaux est nulle : la recherche de raccord ne doit pas pour autant s'aveugler.
    #[test]
    fn une_stereo_en_opposition_de_phase_garde_sa_hauteur_sans_claquement() {
        let input: Vec<f32> = sine(440.0, 3 * RATE as usize).iter().flat_map(|&s| [s, -s]).collect();
        for permille in [500_u16, 1500, 2000] {
            let left: Vec<f32> = stretch(&input, 2, permille).iter().step_by(2).copied().collect();
            let body = &left[BLOCK..left.len() - 2 * BLOCK];
            let measured = frequency(body);
            assert!((measured - 440.0).abs() <= 440.0 * 0.02, "{permille} : {measured} Hz");
            assert!(largest_jump(body) <= largest_jump(&sine(440.0, BLOCK)) * 1.2, "{permille}");
        }
    }

    /// CS26 : rien ne grossit sous une rafale de changements, même avec de gros blocs.
    #[test]
    fn une_rafale_de_changements_de_vitesse_garde_une_memoire_bornee() {
        let mut stretcher = TimeStretch::new(RATE, 2).expect("format");
        let reserved = stretcher.buffer_bytes();
        assert!(reserved > 0 && reserved <= 256 * 1024, "{reserved} octets");
        let block: Vec<f32> = sine(220.0, 50_000).iter().flat_map(|&s| [s, s]).collect();
        let mut out = Vec::new();
        let mut seed = 0x2026_u32;
        for round in 0..2_000 {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            stretcher.set_rate_permille((seed >> 8) as u16);
            let frames = if round % 100 == 0 { 50_000 } else { (seed % 1_000) as usize };
            out.clear();
            stretcher.process(&block[..frames * 2], &mut out).expect("bloc");
            assert!(out.iter().all(|s| s.is_finite() && s.abs() <= 0.6));
            assert!(out.len() <= frames * 2 * 4 + 16_384, "sortie {} pour {frames} trames", out.len());
        }
        assert_eq!(stretcher.buffer_bytes(), reserved);
    }

    /// Des flottants finis mais énormes ne doivent pas devenir infinis au fondu.
    #[test]
    fn des_echantillons_enormes_restent_finis() {
        let input: Vec<f32> =
            sine(440.0, RATE as usize).iter().flat_map(|&s| [s * f32::MAX * 2.0, -s * f32::MAX * 2.0]).collect();
        assert!(input.iter().all(|s| s.is_finite()));
        for permille in [500_u16, 1500, 2000] {
            let out = stretch(&input, 2, permille);
            assert!(!out.is_empty());
            let bad = out.iter().filter(|s| !(s.is_finite() && s.abs() <= 1.0)).count();
            assert_eq!(bad, 0, "{permille} : {bad} échantillons hors bornes");
        }
    }

    #[test]
    fn une_entree_invalide_est_refusee() {
        assert!(TimeStretch::new(1_000, 2).is_err());
        assert!(TimeStretch::new(RATE, 0).is_err());
        let mut stretcher = TimeStretch::new(RATE, 2).expect("format");
        let mut out = Vec::new();
        assert!(stretcher.process(&[0.0], &mut out).is_err());
        assert!(stretcher.process(&[f32::NAN, 0.0], &mut out).is_err());
        assert!(out.is_empty());
    }
}
