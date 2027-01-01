//! Égaliseur 5 bandes (lot E1 de l'égaliseur 0.6) : filtres en cloche, marge automatique, sans dépendance.
//!
//! Place dans la chaîne : mixage stéréo (Voix claires) → égaliseur → Mode nuit → limiteur → volume.
//! La marge baisse tout du plus fort gain positif avant les filtres ; les cloches voisines pouvant encore
//! s'additionner, l'appelant engage le limiteur dès que [`Equalizer::is_bypassed`] est faux.
//! À plat, le bloc n'est pas touché (identité au bit près).
#![forbid(unsafe_code)]

use std::f64::consts::PI;

use crate::pcm::{PcmError, PcmFormat};

/// Nombre de bandes.
pub const EQ_BANDS: usize = 5;
/// Fréquences centrales des bandes (Hz).
pub const EQ_BAND_FREQUENCIES_HZ: [f32; EQ_BANDS] = [60.0, 250.0, 1_000.0, 4_000.0, 12_000.0];
/// Gain maximal d'une bande, en valeur absolue (dB).
pub const EQ_MAX_GAIN_DB: f32 = 12.0;

const Q: f64 = 1.0;
/// Une bande au-dessus de cette part de la fréquence d'échantillonnage est ignorée.
const MAX_BAND_RATIO: f64 = 0.45;
/// Durée de la transition lors d'un changement de réglage en cours de lecture.
const RAMP_MS: f64 = 10.0;
/// Les coefficients sont recalculés toutes les `STEP_FRAMES` trames pendant la transition.
const STEP_FRAMES: u32 = 8;
/// Sous ce niveau, l'écart laissé par un filtre revenu à 0 dB est inaudible : le court-circuit peut reprendre.
const SILENT_STATE: f64 = 1e-7;

/// Préréglages proposés (valeurs de départ, à ajuster à l'écoute).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EqualizerPreset {
    #[default]
    Flat,
    Voice,
    Bass,
    SoftTreble,
    SmallSpeakers,
}

impl EqualizerPreset {
    /// Gains des bandes, dans l'ordre de [`EQ_BAND_FREQUENCIES_HZ`].
    pub fn gains(self) -> [f32; EQ_BANDS] {
        match self {
            Self::Flat => [0.0; EQ_BANDS],
            Self::Voice => [-3.0, -2.0, 2.0, 3.0, 0.0],
            Self::Bass => [5.0, 3.0, 0.0, 0.0, 0.0],
            Self::SoftTreble => [0.0, 0.0, 0.0, -2.0, -4.0],
            Self::SmallSpeakers => [-6.0, 3.0, 1.0, 2.0, 1.0],
        }
    }
}

/// Filtre en cloche (formules « Audio EQ Cookbook »), coefficients normalisés.
#[derive(Debug, Clone, Copy)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

impl Biquad {
    const IDENTITY: Self = Self { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0 };

    fn peaking(freq: f64, rate: f64, gain_db: f64) -> Self {
        let a = 10.0f64.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * freq / rate;
        let alpha = w0.sin() / (2.0 * Q);
        let a0 = 1.0 + alpha / a;
        Self {
            b0: (1.0 + alpha * a) / a0,
            b1: -2.0 * w0.cos() / a0,
            b2: (1.0 - alpha * a) / a0,
            a1: -2.0 * w0.cos() / a0,
            a2: (1.0 - alpha / a) / a0,
        }
    }

    /// Forme directe I : la mémoire est faite de sons passés, qui restent justes quand les coefficients changent.
    #[inline]
    fn run(&self, m: &mut Memory, x: f64) -> f64 {
        let y = self.b0 * x + self.b1 * m.x1 + self.b2 * m.x2 - self.a1 * m.y1 - self.a2 * m.y2;
        *m = Memory { x1: x, x2: m.x1, y1: y, y2: m.y1 };
        y
    }
}

/// Deux dernières entrées et sorties d'un filtre.
#[derive(Debug, Clone, Copy, Default)]
struct Memory {
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

type ChannelMemory = [Memory; EQ_BANDS];

/// Égaliseur pour flux mono (1 ch) ou stéréo (2 ch) entrelacé.
pub struct Equalizer {
    format: PcmFormat,
    /// Fréquence du fichier avant rééchantillonnage : au-delà de sa moitié, il n'y a rien à régler.
    source_rate: u32,
    /// Gains demandés, bornés.
    target: [f32; EQ_BANDS],
    /// Gains appliqués en ce moment (différents de `target` pendant la transition).
    current: [f64; EQ_BANDS],
    filters: [Biquad; EQ_BANDS],
    memory: [ChannelMemory; 2],
    preamp: f64,
    preamp_step: f64,
    steps_left: u32,
    frames_left_in_step: u32,
    /// Faux tant qu'aucune trame n'a été traitée : un réglage s'applique alors sans transition.
    started: bool,
}

impl Equalizer {
    pub fn new(sample_rate: u32, channels: u8) -> Result<Self, PcmError> {
        let mut eq = Self {
            format: Self::checked_format(sample_rate, channels)?,
            source_rate: u32::MAX,
            target: [0.0; EQ_BANDS],
            current: [0.0; EQ_BANDS],
            filters: [Biquad::IDENTITY; EQ_BANDS],
            memory: Default::default(),
            preamp: 1.0,
            preamp_step: 0.0,
            steps_left: 0,
            frames_left_in_step: 0,
            started: false,
        };
        eq.reset();
        Ok(eq)
    }

    fn checked_format(sample_rate: u32, channels: u8) -> Result<PcmFormat, PcmError> {
        if channels != 1 && channels != 2 {
            return Err(PcmError::InvalidChannels(channels));
        }
        PcmFormat::new(sample_rate, channels)
    }

    /// Déclare la fréquence du fichier quand le flux traité a été rééchantillonné, et remet à zéro.
    pub fn set_source_rate(&mut self, source_rate: u32) {
        self.source_rate = source_rate;
        self.reset();
    }

    /// Fréquence au-delà de laquelle une bande est ignorée.
    fn band_limit_hz(&self) -> f64 {
        MAX_BAND_RATIO * f64::from(self.format.sample_rate().min(self.source_rate))
    }

    /// Change de fréquence ou de nombre de canaux et remet à zéro ; les gains demandés sont conservés.
    pub fn set_format(&mut self, sample_rate: u32, channels: u8) -> Result<(), PcmError> {
        self.format = Self::checked_format(sample_rate, channels)?;
        self.reset();
        Ok(())
    }

    /// Efface la mémoire des filtres (saut, changement de piste) et applique d'emblée les gains demandés.
    pub fn reset(&mut self) {
        self.memory = Default::default();
        self.started = false;
        self.jump_to_target();
    }

    /// Gains demandés en dB ; une valeur hors bornes est ramenée à la borne, une valeur non finie à 0.
    pub fn set_gains(&mut self, gains_db: [f32; EQ_BANDS]) {
        self.target = gains_db.map(|g| if g.is_finite() { g.clamp(-EQ_MAX_GAIN_DB, EQ_MAX_GAIN_DB) } else { 0.0 });
        if !self.started {
            self.jump_to_target();
            return;
        }
        if self.steps_left == 0 && self.current == self.effective_target() {
            return;
        }
        if self.is_bypassed() {
            self.memory = Default::default();
        }
        let ramp_frames = RAMP_MS * 1e-3 * f64::from(self.format.sample_rate());
        self.steps_left = (ramp_frames / f64::from(STEP_FRAMES)).ceil().max(1.0) as u32;
        self.frames_left_in_step = 0;
    }

    pub fn gains(&self) -> [f32; EQ_BANDS] {
        self.target
    }

    /// Marge appliquée avant les filtres une fois le réglage établi (dB, négative ou nulle).
    pub fn margin_db(&self) -> f32 {
        -self.effective_target().iter().fold(0.0f64, |max, &g| max.max(g)) as f32
    }

    /// Vrai quand le son traverse l'étage sans être touché.
    pub fn is_bypassed(&self) -> bool {
        self.steps_left == 0
            && self.current == [0.0; EQ_BANDS]
            && self
                .memory
                .iter()
                .flatten()
                .all(|m| (m.y1 - m.x1).abs() < SILENT_STATE && (m.y2 - m.x2).abs() < SILENT_STATE)
    }

    /// Gains demandés, les bandes trop hautes pour la fréquence du flux étant ramenées à 0.
    fn effective_target(&self) -> [f64; EQ_BANDS] {
        let limit = self.band_limit_hz();
        std::array::from_fn(
            |i| {
                if f64::from(EQ_BAND_FREQUENCIES_HZ[i]) <= limit { f64::from(self.target[i]) } else { 0.0 }
            },
        )
    }

    fn preamp_for(gains: &[f64; EQ_BANDS]) -> f64 {
        10.0f64.powf(-gains.iter().fold(0.0f64, |max, &g| max.max(g)) / 20.0)
    }

    fn update_filters(&mut self) {
        let rate = f64::from(self.format.sample_rate());
        let limit = self.band_limit_hz();
        // Une bande revenue à 0 dB garde ses pôles : sa mémoire s'éteint sans claquement.
        self.filters = std::array::from_fn(|i| {
            let freq = f64::from(EQ_BAND_FREQUENCIES_HZ[i]);
            if freq <= limit { Biquad::peaking(freq, rate, self.current[i]) } else { Biquad::IDENTITY }
        });
    }

    fn jump_to_target(&mut self) {
        self.current = self.effective_target();
        self.preamp = Self::preamp_for(&self.current);
        self.preamp_step = 0.0;
        self.steps_left = 0;
        self.frames_left_in_step = 0;
        self.update_filters();
    }

    /// Avance d'un pas de transition : nouveaux coefficients, et marge interpolée trame par trame.
    fn next_step(&mut self) {
        let target = self.effective_target();
        let left = f64::from(self.steps_left);
        for (current, goal) in self.current.iter_mut().zip(target) {
            *current = if self.steps_left == 1 { goal } else { *current + (goal - *current) / left };
        }
        self.preamp_step = (Self::preamp_for(&self.current) - self.preamp) / f64::from(STEP_FRAMES);
        self.steps_left -= 1;
        self.frames_left_in_step = STEP_FRAMES;
        self.update_filters();
    }

    /// Traite un bloc PCM entrelacé en place, sans allocation.
    /// Un bloc invalide (`NaN`, `Inf`, non aligné) est rejeté sans modifier ni le tampon ni l'état interne.
    pub fn process_in_place(&mut self, interleaved: &mut [f32]) -> Result<(), PcmError> {
        let channels = usize::from(self.format.channels());
        if !interleaved.len().is_multiple_of(channels) {
            return Err(PcmError::UnalignedBlock);
        }
        if interleaved.iter().any(|s| !s.is_finite()) {
            return Err(PcmError::NonFiniteSample);
        }
        if interleaved.is_empty() {
            return Ok(());
        }
        self.started = true;
        if self.is_bypassed() {
            return Ok(());
        }
        for frame in interleaved.chunks_exact_mut(channels) {
            if self.frames_left_in_step == 0 {
                if self.steps_left > 0 {
                    self.next_step();
                } else {
                    self.preamp = Self::preamp_for(&self.current);
                    self.preamp_step = 0.0;
                }
            }
            if self.frames_left_in_step > 0 {
                self.frames_left_in_step -= 1;
                self.preamp += self.preamp_step;
            }
            for (sample, memories) in frame.iter_mut().zip(self.memory.iter_mut()) {
                let mut x = f64::from(*sample) * self.preamp;
                for (filter, memory) in self.filters.iter().zip(memories.iter_mut()) {
                    x = filter.run(memory, x);
                }
                *sample = x.clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32;
            }
        }
        Ok(())
    }
}
