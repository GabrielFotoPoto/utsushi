//! Sortie audio WASAPI partagée côté processus principal (`cpal`, lot son S.2 / Q3).
//!
//! - Tampon circulaire SPSC borné pré-alloué (aucune allocation ni verrou bloquant dans le rappel WASAPI).
//! - Compteurs atomiques : `frames_played`, `underruns`, `device_lost` (détection de déconnexion ou changement
//!   de périphérique audio avec tentative de réouverture propre via [`WasapiOutput::check_and_recover`]).

use std::cell::{Cell, UnsafeCell};
use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, Stream, StreamConfig};

use crate::pcm::{PcmError, PcmFormat, ValidatedPcmBlock};

/// Capacité du tampon circulaire interne de sortie : ~500 ms en stéréo 96 kHz (en échantillons f32).
/// Puissance de deux pour masquage rapide sans modulo.
const QUEUE_CAPACITY_SAMPLES: usize = 131_072;
const QUEUE_MASK: usize = QUEUE_CAPACITY_SAMPLES - 1;

#[derive(Debug)]
pub enum AudioOutputError {
    /// Aucun périphérique de sortie WASAPI disponible (ex. casque débranché ou machine sans carte son).
    DeviceUnavailable,
    /// Échec de configuration ou d'ouverture du flux WASAPI.
    StreamOpen(String),
    /// Échec de démarrage du flux WASAPI.
    StreamPlay(String),
}

impl fmt::Display for AudioOutputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AudioOutputError::DeviceUnavailable => f.write_str("aucun périphérique de sortie audio disponible"),
            AudioOutputError::StreamOpen(e) => write!(f, "ouverture flux WASAPI impossible : {e}"),
            AudioOutputError::StreamPlay(e) => write!(f, "démarrage flux WASAPI impossible : {e}"),
        }
    }
}

impl std::error::Error for AudioOutputError {}

/// Tampon circulaire SPSC lock-free (1 producteur unique, 1 consommateur unique dans le rappel WASAPI).
/// Les accès aux cellules sont synchronisés par `Acquire`/`Release` sur `read_idx` et `write_idx`,
/// et l'unicité producteur/consommateur est imposée par les types [`SpscProducer`] et [`SpscConsumer`]
/// (non `Clone`, `Send` sans être `Sync`).
struct SpscPcmQueue {
    buf: Box<[UnsafeCell<f32>]>,
    read_idx: AtomicUsize,
    write_idx: AtomicUsize,
    frames_played: AtomicU64,
    underruns: AtomicU64,
}

// SAFETY : seul l'unique `SpscProducer` appelle `push_unchecked` et seul l'unique `SpscConsumer` appelle
// `pop_into_unchecked`, chacun avec `&mut self` (et aucun n'est `Clone` ni `Sync`). Les indices atomiques
// `Acquire`/`Release` garantissent qu'aucun emplacement n'est lu et écrit en même temps.
unsafe impl Sync for SpscPcmQueue {}
unsafe impl Send for SpscPcmQueue {}

impl SpscPcmQueue {
    fn new() -> Self {
        let mut v = Vec::with_capacity(QUEUE_CAPACITY_SAMPLES);
        for _ in 0..QUEUE_CAPACITY_SAMPLES {
            v.push(UnsafeCell::new(0.0f32));
        }
        Self {
            buf: v.into_boxed_slice(),
            read_idx: AtomicUsize::new(0),
            write_idx: AtomicUsize::new(0),
            frames_played: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
        }
    }

    /// # Safety
    /// Doit être appelé exclusivement par l'unique producteur (`SpscProducer`).
    unsafe fn push_unchecked(&self, samples: &[f32]) -> usize {
        let write = self.write_idx.load(Ordering::Relaxed);
        let read = self.read_idx.load(Ordering::Acquire);
        let used = write.wrapping_sub(read);
        let free = QUEUE_CAPACITY_SAMPLES.saturating_sub(used);
        let to_write = samples.len().min(free);
        for (i, &s) in samples[..to_write].iter().enumerate() {
            let clamped = s.clamp(-1.0, 1.0);
            let slot = (write.wrapping_add(i)) & QUEUE_MASK;
            // SAFETY : cet emplacement appartient exclusivement à l'unique producteur jusqu'au `store(Release)`.
            unsafe {
                *self.buf[slot].get() = clamped;
            }
        }
        self.write_idx.store(write.wrapping_add(to_write), Ordering::Release);
        to_write
    }

    /// # Safety
    /// Doit être appelé exclusivement par l'unique consommateur (`SpscConsumer`).
    unsafe fn pop_into_unchecked(&self, out: &mut [f32], channels: usize) {
        let read = self.read_idx.load(Ordering::Relaxed);
        let write = self.write_idx.load(Ordering::Acquire);
        let avail = write.wrapping_sub(read);
        let take = out.len().min(avail);
        for (i, dst) in out[..take].iter_mut().enumerate() {
            let slot = (read.wrapping_add(i)) & QUEUE_MASK;
            // SAFETY : cet emplacement a été publié par le producteur avant `write_idx.store(Release)`.
            *dst = unsafe { *self.buf[slot].get() };
        }
        self.read_idx.store(read.wrapping_add(take), Ordering::Release);
        if take < out.len() {
            out[take..].fill(0.0);
            self.underruns.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(frames) = take.checked_div(channels) {
            self.frames_played.fetch_add(frames as u64, Ordering::Relaxed);
        }
    }

    fn clear_when_idle(&self) {
        let write = self.write_idx.load(Ordering::Acquire);
        self.read_idx.store(write, Ordering::Release);
    }

    fn queued_samples(&self) -> usize {
        let write = self.write_idx.load(Ordering::Acquire);
        let read = self.read_idx.load(Ordering::Acquire);
        write.wrapping_sub(read)
    }
}

/// Moitié productrice unique du tampon SPSC : `Send`, non `Sync`, non `Clone`.
pub(crate) struct SpscProducer {
    queue: Arc<SpscPcmQueue>,
    /// Empêche `Sync` sans empêcher `Send` : deux fils ne peuvent jamais partager `&SpscProducer`.
    _not_sync: PhantomData<Cell<()>>,
}

/// Moitié consommatrice unique du tampon SPSC : `Send`, non `Sync`, non `Clone`.
pub(crate) struct SpscConsumer {
    queue: Arc<SpscPcmQueue>,
    _not_sync: PhantomData<Cell<()>>,
}

pub(crate) fn spsc_channel() -> (SpscProducer, SpscConsumer) {
    let queue = Arc::new(SpscPcmQueue::new());
    let consumer = SpscConsumer { queue: Arc::clone(&queue), _not_sync: PhantomData };
    let producer = SpscProducer { queue, _not_sync: PhantomData };
    (producer, consumer)
}

impl SpscProducer {
    /// Pousse un bloc PCM déjà validé (échantillons finis, alignés) ; renvoie le nombre d'échantillons acceptés.
    pub(crate) fn push(&mut self, block: ValidatedPcmBlock<'_>) -> usize {
        // SAFETY : `SpscProducer` est unique (non `Clone`), non `Sync` et pris par `&mut self`.
        unsafe { self.queue.push_unchecked(block.samples()) }
    }

    /// Vide la file une fois le consommateur détruit (flux arrêté).
    pub(crate) fn clear(&mut self) {
        debug_assert_eq!(Arc::strong_count(&self.queue), 1, "clear exige l'absence de consommateur actif");
        self.queue.clear_when_idle();
    }

    /// Crée un nouveau consommateur unique après destruction du précédent (réouverture WASAPI).
    pub(crate) fn reattach_consumer(&mut self) -> SpscConsumer {
        assert_eq!(Arc::strong_count(&self.queue), 1, "un seul SpscConsumer autorisé à la fois");
        SpscConsumer { queue: Arc::clone(&self.queue), _not_sync: PhantomData }
    }

    pub(crate) fn queued_samples(&self) -> usize {
        self.queue.queued_samples()
    }

    pub(crate) fn frames_played(&self) -> u64 {
        self.queue.frames_played.load(Ordering::Relaxed)
    }

    pub(crate) fn underruns(&self) -> u64 {
        self.queue.underruns.load(Ordering::Relaxed)
    }
}

impl SpscConsumer {
    pub(crate) fn pop_into(&mut self, out: &mut [f32], channels: usize) {
        // SAFETY : `SpscConsumer` est unique (non `Clone`), non `Sync` et pris par `&mut self`.
        unsafe { self.queue.pop_into_unchecked(out, channels) };
    }
}

/// Sortie WASAPI partagée gérée côté processus principal.
///
/// Producteur unique imposé par le type : `WasapiOutput` n'est pas `Sync` et [`WasapiOutput::push_interleaved`]
/// exige `&mut self`.
///
/// ```compile_fail
/// fn exige_sync<T: Sync>() {}
/// exige_sync::<utsushi_audio::WasapiOutput>();
/// ```
///
/// ```compile_fail
/// fn deux_producteurs(out: &utsushi_audio::WasapiOutput) {
///     let _ = out.push_interleaved(&[0.0, 0.0]);
/// }
/// ```
pub struct WasapiOutput {
    stream: Option<Stream>,
    producer: SpscProducer,
    device_lost: Arc<AtomicBool>,
    format: PcmFormat,
    playing: bool,
}

impl WasapiOutput {
    /// Ouvre le périphérique de sortie WASAPI par défaut en mode partagé (f32 stéréo à la fréquence native).
    pub fn open_default() -> Result<Self, AudioOutputError> {
        let (producer, consumer) = spsc_channel();
        let device_lost = Arc::new(AtomicBool::new(false));
        let (stream, format) = build_default_stream(consumer, Arc::clone(&device_lost))?;
        Ok(Self { stream: Some(stream), producer, device_lost, format, playing: false })
    }

    pub fn format(&self) -> PcmFormat {
        self.format
    }

    pub fn sample_rate(&self) -> u32 {
        self.format.sample_rate()
    }

    pub fn channels(&self) -> u16 {
        u16::from(self.format.channels())
    }

    /// Valide puis pousse un bloc PCM f32 entrelacé vers la sortie (rejette `NaN`/`Inf` et désalignement).
    pub fn push_interleaved(&mut self, samples: &[f32]) -> Result<usize, PcmError> {
        let validated = ValidatedPcmBlock::validate(self.format, samples)?;
        Ok(self.producer.push(validated))
    }

    /// Pousse un bloc PCM déjà validé dont le format correspond à la sortie WASAPI.
    pub fn push_validated(&mut self, block: ValidatedPcmBlock<'_>) -> Result<usize, PcmError> {
        if block.format().sample_rate() != self.format.sample_rate() {
            return Err(PcmError::InvalidSampleRate(block.format().sample_rate()));
        }
        if block.format().channels() != self.format.channels() {
            return Err(PcmError::InvalidChannels(block.format().channels()));
        }
        Ok(self.producer.push(block))
    }

    pub fn queued_samples(&self) -> usize {
        self.producer.queued_samples()
    }

    pub fn play(&mut self) -> Result<(), AudioOutputError> {
        let Some(stream) = &self.stream else {
            return Err(AudioOutputError::DeviceUnavailable);
        };
        stream.play().map_err(|e| AudioOutputError::StreamPlay(e.to_string()))?;
        self.playing = true;
        Ok(())
    }

    pub fn pause(&mut self) -> Result<(), AudioOutputError> {
        if let Some(stream) = &self.stream {
            stream.pause().map_err(|e| AudioOutputError::StreamPlay(e.to_string()))?;
        }
        self.playing = false;
        Ok(())
    }

    pub fn stop(&mut self) {
        self.playing = false;
        self.stream = None;
        self.producer.clear();
    }

    pub fn frames_played(&self) -> u64 {
        self.producer.frames_played()
    }

    pub fn underruns(&self) -> u64 {
        self.producer.underruns()
    }

    pub fn is_device_lost(&self) -> bool {
        self.device_lost.load(Ordering::Acquire)
    }

    /// Si le périphérique audio a été débranché ou invalidé par Windows, tente une réouverture sur le
    /// périphérique par défaut courant ; renvoie `Ok(true)` si le flux a été recréé (fréquence peut changer).
    pub fn check_and_recover(&mut self) -> Result<bool, AudioOutputError> {
        if !self.is_device_lost() {
            return Ok(false);
        }
        let was_playing = self.playing;
        self.stream = None;
        self.device_lost.store(false, Ordering::Release);
        let consumer = self.producer.reattach_consumer();
        let (stream, format) = build_default_stream(consumer, Arc::clone(&self.device_lost))?;
        self.format = format;
        if was_playing {
            stream.play().map_err(|e| AudioOutputError::StreamPlay(e.to_string()))?;
        }
        self.stream = Some(stream);
        Ok(true)
    }
}

fn build_default_stream(
    mut consumer: SpscConsumer,
    device_lost: Arc<AtomicBool>,
) -> Result<(Stream, PcmFormat), AudioOutputError> {
    let host = cpal::default_host();
    let device = host.default_output_device().ok_or(AudioOutputError::DeviceUnavailable)?;
    let default_cfg = device.default_output_config().map_err(|e| AudioOutputError::StreamOpen(e.to_string()))?;
    let sample_rate = default_cfg.sample_rate();
    let channels = default_cfg.channels().clamp(1, 2);
    let format =
        PcmFormat::new(sample_rate, channels as u8).map_err(|e| AudioOutputError::StreamOpen(e.to_string()))?;
    let config = StreamConfig { channels, sample_rate, buffer_size: BufferSize::Default };
    let ch_usize = usize::from(channels);

    let stream = device
        .build_output_stream(
            config,
            move |data: &mut [f32], _info: &cpal::OutputCallbackInfo| {
                consumer.pop_into(data, ch_usize);
            },
            move |_err| {
                device_lost.store(true, Ordering::Release);
            },
            None,
        )
        .map_err(|e| AudioOutputError::StreamOpen(e.to_string()))?;

    Ok((stream, format))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send<T: Send>() {}

    #[test]
    fn spsc_moities_sont_send_et_valident_frontiere_pcm() {
        assert_send::<SpscProducer>();
        assert_send::<SpscConsumer>();

        let fmt = PcmFormat::new(48_000, 2).expect("format valide");
        let (mut prod, mut cons) = spsc_channel();

        // NaN / Inf rejetés à la frontière PCM avant la file SPSC.
        assert_eq!(ValidatedPcmBlock::validate(fmt, &[0.25, f32::NAN]).unwrap_err(), PcmError::NonFiniteSample);
        assert_eq!(ValidatedPcmBlock::validate(fmt, &[f32::INFINITY, 0.0]).unwrap_err(), PcmError::NonFiniteSample);

        let block = ValidatedPcmBlock::validate(fmt, &[0.25, -0.25, 0.5, 2.0]).expect("bloc valide");
        assert_eq!(prod.push(block), 4);
        assert_eq!(prod.queued_samples(), 4);

        let mut out = [0.0f32; 4];
        cons.pop_into(&mut out, 2);
        assert_eq!(out, [0.25, -0.25, 0.5, 1.0]);
        assert_eq!(prod.underruns(), 0);
        assert_eq!(prod.frames_played(), 2);

        // File vide -> zéro + incrément underrun.
        let mut empty = [1.0f32; 4];
        cons.pop_into(&mut empty, 2);
        assert_eq!(empty, [0.0; 4]);
        assert_eq!(prod.underruns(), 1);
    }
}
