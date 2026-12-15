//! Sortie audio WASAPI partagée côté processus principal (`cpal`, lot son S.2 / Q3).
//!
//! - Tampon circulaire SPSC borné pré-alloué (aucune allocation ni verrou bloquant dans le rappel WASAPI).
//! - Compteurs atomiques : `frames_played`, `underruns`, `device_lost` (détection de déconnexion ou changement
//!   de périphérique audio avec tentative de réouverture propre via [`WasapiOutput::check_and_recover`]).

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, Stream, StreamConfig};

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

/// Tampon circulaire SPSC lock-free (1 producteur principal, 1 consommateur rappel WASAPI).
/// Les accès sont synchronisés par `Acquire`/`Release` sur `read_idx` et `write_idx`.
pub(crate) struct SpscPcmQueue {
    buf: Box<[std::cell::UnsafeCell<f32>]>,
    read_idx: AtomicUsize,
    write_idx: AtomicUsize,
    frames_played: AtomicU64,
    underruns: AtomicU64,
    device_lost: AtomicBool,
}

// SAFETY : un seul fil producteur écrit entre `write_idx` et `read_idx + cap`, et un seul fil consommateur
// (le rappel WASAPI) lit entre `read_idx` et `write_idx`, synchronisés par `Acquire`/`Release`.
unsafe impl Sync for SpscPcmQueue {}
unsafe impl Send for SpscPcmQueue {}

impl SpscPcmQueue {
    pub(crate) fn new() -> Self {
        let mut v = Vec::with_capacity(QUEUE_CAPACITY_SAMPLES);
        for _ in 0..QUEUE_CAPACITY_SAMPLES {
            v.push(std::cell::UnsafeCell::new(0.0f32));
        }
        Self {
            buf: v.into_boxed_slice(),
            read_idx: AtomicUsize::new(0),
            write_idx: AtomicUsize::new(0),
            frames_played: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            device_lost: AtomicBool::new(false),
        }
    }

    /// Pousse autant d'échantillons finis que possible dans la file ; renvoie le nombre effectivement poussé.
    pub(crate) fn push(&self, samples: &[f32]) -> usize {
        let write = self.write_idx.load(Ordering::Relaxed);
        let read = self.read_idx.load(Ordering::Acquire);
        let used = write.wrapping_sub(read);
        let free = QUEUE_CAPACITY_SAMPLES.saturating_sub(used);
        let to_write = samples.len().min(free);
        for (i, &s) in samples[..to_write].iter().enumerate() {
            let clean = if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 };
            let slot = (write.wrapping_add(i)) & QUEUE_MASK;
            // SAFETY : cet emplacement appartient exclusivement au producteur jusqu'au `store(Release)`.
            unsafe {
                *self.buf[slot].get() = clean;
            }
        }
        self.write_idx.store(write.wrapping_add(to_write), Ordering::Release);
        to_write
    }

    /// Consomme des échantillons depuis le rappel WASAPI ; complète avec 0.0 et incrémente `underruns` si vide.
    pub(crate) fn pop_into(&self, out: &mut [f32], channels: usize) {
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

    pub(crate) fn clear(&self) {
        let write = self.write_idx.load(Ordering::Acquire);
        self.read_idx.store(write, Ordering::Release);
    }

    pub(crate) fn queued_samples(&self) -> usize {
        let write = self.write_idx.load(Ordering::Acquire);
        let read = self.read_idx.load(Ordering::Acquire);
        write.wrapping_sub(read)
    }
}

/// Sortie WASAPI partagée gérée côté processus principal.
pub struct WasapiOutput {
    stream: Option<Stream>,
    queue: Arc<SpscPcmQueue>,
    sample_rate: u32,
    channels: u16,
    playing: bool,
}

impl WasapiOutput {
    /// Ouvre le périphérique de sortie WASAPI par défaut en mode partagé (f32 stéréo à la fréquence native).
    pub fn open_default() -> Result<Self, AudioOutputError> {
        let queue = Arc::new(SpscPcmQueue::new());
        let (stream, sample_rate, channels) = build_default_stream(Arc::clone(&queue))?;
        Ok(Self { stream: Some(stream), queue, sample_rate, channels, playing: false })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// Pousse des échantillons PCM f32 entrelacés vers la sortie (renvoie le nombre d'échantillons acceptés).
    pub fn push_interleaved(&self, samples: &[f32]) -> usize {
        self.queue.push(samples)
    }

    pub fn queued_samples(&self) -> usize {
        self.queue.queued_samples()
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
        self.queue.clear();
    }

    pub fn frames_played(&self) -> u64 {
        self.queue.frames_played.load(Ordering::Relaxed)
    }

    pub fn underruns(&self) -> u64 {
        self.queue.underruns.load(Ordering::Relaxed)
    }

    pub fn is_device_lost(&self) -> bool {
        self.queue.device_lost.load(Ordering::Acquire)
    }

    /// Si le périphérique audio a été débranché ou invalidé par Windows, tente une réouverture sur le
    /// périphérique par défaut courant ; renvoie `Ok(true)` si le flux a été recréé (fréquence peut changer).
    pub fn check_and_recover(&mut self) -> Result<bool, AudioOutputError> {
        if !self.is_device_lost() {
            return Ok(false);
        }
        let was_playing = self.playing;
        self.stream = None;
        self.queue.device_lost.store(false, Ordering::Release);
        let (stream, rate, ch) = build_default_stream(Arc::clone(&self.queue))?;
        self.sample_rate = rate;
        self.channels = ch;
        if was_playing {
            stream.play().map_err(|e| AudioOutputError::StreamPlay(e.to_string()))?;
        }
        self.stream = Some(stream);
        Ok(true)
    }
}

fn build_default_stream(queue: Arc<SpscPcmQueue>) -> Result<(Stream, u32, u16), AudioOutputError> {
    let host = cpal::default_host();
    let device = host.default_output_device().ok_or(AudioOutputError::DeviceUnavailable)?;
    let default_cfg = device.default_output_config().map_err(|e| AudioOutputError::StreamOpen(e.to_string()))?;
    let sample_rate = default_cfg.sample_rate();
    let channels = default_cfg.channels().clamp(1, 2);
    let config = StreamConfig { channels, sample_rate, buffer_size: BufferSize::Default };

    let q_data = Arc::clone(&queue);
    let q_err = Arc::clone(&queue);
    let ch_usize = usize::from(channels);

    let stream = device
        .build_output_stream(
            config,
            move |data: &mut [f32], _info: &cpal::OutputCallbackInfo| {
                q_data.pop_into(data, ch_usize);
            },
            move |_err| {
                q_err.device_lost.store(true, Ordering::Release);
            },
            None,
        )
        .map_err(|e| AudioOutputError::StreamOpen(e.to_string()))?;

    Ok((stream, sample_rate, channels))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spsc_queue_push_pop_et_detection_underrun() {
        let q = SpscPcmQueue::new();
        assert_eq!(q.push(&[0.25, -0.25, f32::NAN, 2.0]), 4);
        assert_eq!(q.queued_samples(), 4);

        let mut out = [0.0f32; 4];
        q.pop_into(&mut out, 2);
        assert_eq!(out, [0.25, -0.25, 0.0, 1.0]);
        assert_eq!(q.underruns.load(Ordering::Relaxed), 0);
        assert_eq!(q.frames_played.load(Ordering::Relaxed), 2);

        // File vide -> zéro + incrément underrun.
        let mut empty = [1.0f32; 4];
        q.pop_into(&mut empty, 2);
        assert_eq!(empty, [0.0; 4]);
        assert_eq!(q.underruns.load(Ordering::Relaxed), 1);
    }
}
