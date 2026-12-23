//! Vitesse du son sans changer sa hauteur (lot S.8), par WSOLA : le son est découpé en trames qui se recouvrent de moitié,
//! prises plus espacées pour accélérer, plus serrées pour ralentir. Chacune est choisie, autour de sa place prévue, pour
//! prolonger au mieux la précédente : les ondes se raccordent sans clic. Méthode retenue à l'écoute (spike S.8a).

/// Moitié d'une trame, donc durée d'un fondu entre deux trames.
const HOP_MS: usize = 20;
/// Écart cherché de part et d'autre de la place prévue : l'erreur de position ne le dépasse jamais.
const SEARCH_MS: usize = 10;
/// Pas de la recherche grossière, en trames audio, avant l'affinage autour du meilleur candidat.
const COARSE_STEP: usize = 8;
/// Échantillons comparés pendant l'affinage : un sur deux suffit à départager des voisins.
const FINE_STRIDE: usize = 2;

pub struct TimeStretcher {
    channels: usize,
    hop: usize,
    search: usize,
    /// Avance dans le son d'origine à chaque trame produite.
    advance: f64,
    fade_in: Vec<f32>,
    /// Son reçu et pas encore consommé, entrelacé ; `mono` est sa somme par trame, pour la recherche.
    input: Vec<f32>,
    mono: Vec<f32>,
    /// Place prévue de la prochaine trame dans `input`.
    nominal: f64,
    /// Suite exacte de la trame précédente dans `input`, et sa seconde moitié encore à fondre.
    continuation: Option<usize>,
    tail: Vec<f32>,
}

impl TimeStretcher {
    /// `percent` : vitesse en pour cent de la normale, supposée déjà bornée et non nulle.
    pub fn new(sample_rate: u32, channels: usize, percent: i32) -> Self {
        let sample_rate = sample_rate as usize;
        let hop = (sample_rate * HOP_MS / 1000).max(1);
        let fade_in =
            (0..hop).map(|i| 0.5 - 0.5 * (std::f32::consts::PI * (i as f32 + 0.5) / hop as f32).cos()).collect();
        Self {
            channels: channels.max(1),
            hop,
            search: sample_rate * SEARCH_MS / 1000,
            advance: hop as f64 * f64::from(percent.max(1)) / 100.0,
            fade_in,
            input: Vec::new(),
            mono: Vec::new(),
            nominal: 0.0,
            continuation: None,
            tail: Vec::new(),
        }
    }

    /// Reçoit du son entrelacé et rend ce qui est prêt, parfois rien : il faut un peu d'avance pour choisir une trame.
    pub fn process(&mut self, interleaved: &[f32]) -> Vec<f32> {
        self.input.extend_from_slice(interleaved);
        self.mono.extend(interleaved.chunks_exact(self.channels).map(|frame| frame.iter().sum::<f32>()));
        let mut out = Vec::new();
        while let Some(start) = self.next_start() {
            self.produce(start, &mut out);
        }
        out
    }

    /// Fin de la piste : rend le son encore en réserve, complété par du silence.
    pub fn finish(mut self) -> Vec<f32> {
        let padding = 4 * self.hop + 2 * self.search;
        self.input.resize(self.input.len() + padding * self.channels, 0.0);
        self.mono.resize(self.mono.len() + padding, 0.0);
        let mut out = Vec::new();
        while self.nominal + (padding as f64) < self.mono.len() as f64 {
            let Some(start) = self.next_start() else { break };
            self.produce(start, &mut out);
        }
        out
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    fn produce(&mut self, start: usize, out: &mut Vec<f32>) {
        self.emit(start, out);
        self.nominal += self.advance;
        self.continuation = Some(start + self.hop);
        self.drop_consumed();
    }

    /// Début de la prochaine trame ; `None` tant que le son reçu ne va pas assez loin.
    fn next_start(&self) -> Option<usize> {
        let nominal = self.nominal.round() as usize;
        let furthest = self.continuation.unwrap_or(0).max(nominal + self.search);
        if self.mono.len() < furthest + 2 * self.hop {
            return None;
        }
        let Some(wanted) = self.continuation else { return Some(nominal) };
        let (low, high) = (nominal.saturating_sub(self.search), nominal + self.search);
        let coarse = self.closest((low..=high).step_by(COARSE_STEP), wanted, COARSE_STEP);
        let around = coarse.saturating_sub(COARSE_STEP).max(low)..=(coarse + COARSE_STEP).min(high);
        Some(self.closest(around, wanted, FINE_STRIDE))
    }

    /// Le candidat qui ressemble le plus à la suite exacte (corrélation normalisée).
    fn closest(&self, candidates: impl Iterator<Item = usize>, wanted: usize, stride: usize) -> usize {
        let reference = &self.mono[wanted..wanted + self.hop];
        let likeness = |start: usize| {
            let candidate = &self.mono[start..start + self.hop];
            let (mut product, mut energy) = (0.0_f32, f32::EPSILON);
            for (a, b) in candidate.iter().step_by(stride).zip(reference.iter().step_by(stride)) {
                product += a * b;
                energy += a * a;
            }
            product / energy.sqrt()
        };
        candidates
            .map(|start| (start, likeness(start)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map_or(wanted, |(start, _)| start)
    }

    fn emit(&mut self, start: usize, out: &mut Vec<f32>) {
        let frame = &self.input[start * self.channels..(start + 2 * self.hop) * self.channels];
        let (head, tail) = frame.split_at(self.hop * self.channels);
        if self.tail.is_empty() {
            out.extend_from_slice(head);
        } else {
            out.extend(head.iter().zip(&self.tail).enumerate().map(|(i, (new, old))| {
                let gain = self.fade_in[i / self.channels];
                new * gain + old * (1.0 - gain)
            }));
        }
        self.tail.clear();
        self.tail.extend_from_slice(tail);
    }

    fn drop_consumed(&mut self) {
        let next = (self.nominal.round() as usize).saturating_sub(self.search);
        let consumed = next.min(self.continuation.unwrap_or(0)).min(self.mono.len());
        self.mono.drain(..consumed);
        self.input.drain(..consumed * self.channels);
        self.nominal -= consumed as f64;
        self.continuation = self.continuation.map(|start| start - consumed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;
    const SPEEDS: [i32; 8] = [25, 50, 75, 125, 150, 200, 300, 400];

    /// Son pur, 440 Hz à gauche et 660 Hz à droite.
    fn tones(seconds: usize) -> Vec<f32> {
        let sample = |i: usize, hz: f64| (i as f64 * hz * std::f64::consts::TAU / f64::from(RATE)).sin() as f32 * 0.5;
        (0..RATE as usize * seconds).flat_map(|i| [sample(i, 440.0), sample(i, 660.0)]).collect()
    }

    fn stretch(input: &[f32], percent: i32, block: usize) -> Vec<f32> {
        let mut stretcher = TimeStretcher::new(RATE, 2, percent);
        input.chunks(block).flat_map(|samples| stretcher.process(samples)).collect()
    }

    fn channel(samples: &[f32], index: usize) -> Vec<f32> {
        samples.iter().skip(index).step_by(2).copied().collect()
    }

    fn pitch_hz(samples: &[f32]) -> f64 {
        let rising = samples.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        rising as f64 * f64::from(RATE) / samples.len() as f64
    }

    #[test]
    fn given_any_speed_when_stretched_then_the_duration_follows_and_the_pitch_of_each_channel_stays() {
        let input = tones(4);
        for percent in SPEEDS {
            let out = stretch(&input, percent, 1_920);
            let seconds = out.len() as f64 / 2.0 / f64::from(RATE);
            let expected = 4.0 * 100.0 / f64::from(percent);
            // Le reste gardé pour la trame suivante : moins de 60 ms du son d'origine.
            let kept = 0.060 * 100.0 / f64::from(percent) + 0.020;
            assert!((expected - seconds).abs() <= kept, "{percent} % : {seconds} s au lieu de {expected} s");
            for (index, hz) in [(0, 440.0), (1, 660.0)] {
                let measured = pitch_hz(&channel(&out, index));
                assert!((measured - hz).abs() < hz * 0.01, "{percent} % : {measured} Hz au lieu de {hz} Hz");
            }
        }
    }

    #[test]
    fn given_any_speed_when_frames_are_joined_then_no_step_is_larger_than_in_the_original() {
        let input = tones(2);
        let largest = |samples: &[f32]| samples.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0_f32, f32::max);
        let original = largest(&channel(&input, 0));
        for percent in SPEEDS {
            let out = largest(&channel(&stretch(&input, percent, 1_920), 0));
            assert!(out < original * 1.5, "{percent} % : saut de {out} pour {original} à l'origine");
        }
    }

    #[test]
    fn given_the_same_sound_when_it_comes_in_other_block_sizes_then_the_result_is_the_same() {
        let input = tones(1);
        assert_eq!(stretch(&input, 150, 1_920), stretch(&input, 150, 334));
    }

    #[test]
    fn given_a_long_sound_when_stretched_then_what_is_kept_stays_small() {
        for percent in SPEEDS {
            let mut stretcher = TimeStretcher::new(RATE, 2, percent);
            for block in tones(3).chunks(1_920) {
                stretcher.process(block);
                assert!(stretcher.mono.len() < RATE as usize / 5, "{percent} % : {} trames", stretcher.mono.len());
            }
        }
    }

    #[test]
    fn given_a_sound_of_any_length_when_finished_then_nothing_is_lost() {
        let input = tones(1);
        for percent in SPEEDS {
            for frames in (0..48_000).step_by(1_237) {
                let mut stretcher = TimeStretcher::new(RATE, 2, percent);
                let mut out = stretcher.process(&input[..frames * 2]);
                out.extend(stretcher.finish());
                let expected = frames * 100 / percent as usize;
                let made = out.len() / 2;
                assert!(
                    (expected..expected + 962).contains(&made),
                    "{percent} %, {frames} trames : {made} pour {expected}"
                );
            }
        }
    }

    #[test]
    fn given_silence_or_nothing_when_stretched_then_it_stays_silent() {
        assert!(TimeStretcher::new(RATE, 1, 200).process(&[]).is_empty());
        assert!(stretch(&vec![0.0; 96_000], 50, 1_920).iter().all(|sample| *sample == 0.0));
    }
}
