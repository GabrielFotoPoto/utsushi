//! Sortie audio WASAPI partagée côté processus principal (`cpal`, lot son S.2 / Q3) ; CoreAudio sur macOS, par la même
//! crate (M.10).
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
/// Latence de sortie au-delà de laquelle la valeur du pilote est jugée fausse et ignorée (1 s).
pub const MAX_OUTPUT_LATENCY_US: u64 = 1_000_000;

const CLOCK_FRAMES_MASK: u64 = (1_u64 << 44) - 1;
const CLOCK_LATENCY_MASK: u64 = (1_u64 << 20) - 1;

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

/// Drapeau d'arrêt atomique sans verrou partagé entre le pilote audio, la sortie WASAPI et `AudioThread::drop`.
///
/// - `stop` pose `flag` en `Release` sans jamais attendre ni prendre de verrou.
/// - `is_stopped` lit `flag` en `Acquire` (rappel WASAPI, producteur SPSC et pilote).
#[derive(Debug, Default)]
pub struct StopGate {
    flag: AtomicBool,
}

impl StopGate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Lève le drapeau atomique sans verrou (`Release`) : ne bloque jamais.
    pub fn stop(&self) {
        self.flag.store(true, Ordering::Release);
    }

    /// Lecture sans verrou (`Acquire`).
    pub fn is_stopped(&self) -> bool {
        self.flag.load(Ordering::Acquire)
    }
}

/// Tampon circulaire SPSC lock-free (1 producteur unique, 1 consommateur unique dans le rappel WASAPI).
/// Les accès aux cellules sont synchronisés par `Acquire`/`Release` sur `read_idx` et `write_idx`,
/// et l'unicité producteur/consommateur est imposée par les types [`SpscProducer`] et [`SpscConsumer`]
/// (non `Clone`, `Send` sans être `Sync`).
struct SpscPcmQueue {
    buf: Box<[UnsafeCell<f32>]>,
    read_idx: AtomicUsize,
    write_idx: AtomicUsize,
    clear_target: AtomicUsize,
    /// Incrémentée à chaque vidage : un ancien rappel ne publie pas ses trames après un seek.
    clear_generation: AtomicU64,
    /// État complet de l'horloge (génération pleine, trames, latence), écrit sous ce verrou court.
    clock: std::sync::Mutex<ClockState>,
    /// Cache lisible sans verrou : paire (trames jouées, latence) atomique.
    clock_pair: AtomicU64,
    /// Barrière d'arrêt prioritaire partagée (le rappel WASAPI ne lit que le drapeau atomique, sans verrou).
    stop_gate: Arc<StopGate>,
    underruns: AtomicU64,
    #[cfg(test)]
    pop_pause: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
    #[cfg(test)]
    pop_pause_after_write: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
    #[cfg(test)]
    publish_pause: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

#[derive(Default)]
struct ClockState {
    generation: u64,
    frames_played: u64,
    latency_us: u64,
}

// SAFETY : seul l'unique `SpscProducer` appelle `push_unchecked` et seul l'unique `SpscConsumer` appelle
// `pop_into`, chacun avec `&mut self` (et aucun n'est `Clone` ni `Sync`). Le vidage optimiste du consommateur
// n'avance `read_idx` qu'après validation de la génération ; les indices `Acquire`/`Release` garantissent
// qu'aucun emplacement n'est lu et écrit en même temps.
unsafe impl Sync for SpscPcmQueue {}
unsafe impl Send for SpscPcmQueue {}

impl SpscPcmQueue {
    fn new_with_stop(stop_gate: Arc<StopGate>) -> Self {
        let mut v = Vec::with_capacity(QUEUE_CAPACITY_SAMPLES);
        for _ in 0..QUEUE_CAPACITY_SAMPLES {
            v.push(UnsafeCell::new(0.0f32));
        }
        Self {
            buf: v.into_boxed_slice(),
            read_idx: AtomicUsize::new(0),
            write_idx: AtomicUsize::new(0),
            clear_target: AtomicUsize::new(0),
            clear_generation: AtomicU64::new(0),
            clock: std::sync::Mutex::new(ClockState::default()),
            clock_pair: AtomicU64::new(0),
            stop_gate,
            underruns: AtomicU64::new(0),
            #[cfg(test)]
            pop_pause: std::sync::Mutex::new(None),
            #[cfg(test)]
            pop_pause_after_write: std::sync::Mutex::new(None),
            #[cfg(test)]
            publish_pause: std::sync::Mutex::new(None),
        }
    }

    /// # Safety
    /// Doit être appelé exclusivement par l'unique producteur (`SpscProducer`).
    unsafe fn push_unchecked(&self, samples: &[f32]) -> usize {
        if self.stop_gate.is_stopped() {
            return 0;
        }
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

    fn queued_samples(&self) -> usize {
        let write = self.write_idx.load(Ordering::Acquire);
        let read = self.read_idx.load(Ordering::Acquire);
        write.wrapping_sub(read)
    }

    /// Publie la paire (trames, latence) pour l'époque `generation`.
    ///
    /// Le verrou court est partagé avec le vidage et jamais par le lecteur : si un vidage le détient,
    /// la publication d'ancienne époque est rejetée sans bloquer le rappel. La génération pleine est
    /// contrôlée sous le verrou, ce qui ferme l'ABA. Le compteur de trames sature à 2^44 - 1 sans
    /// rebouclage (environ 11,6 ans à 48 kHz sans vidage), puis le moteur bascule sur son repli mural
    /// borné (500 ms). Une latence annoncée au-delà de 1 s est remplacée par 0.
    fn publish_clock_if_generation(&self, generation: u64, frames_popped: u64, latency_us: u64) {
        if self.clear_generation.load(Ordering::Acquire) != generation {
            return;
        }
        #[cfg(test)]
        if let Some(pause) = self.publish_pause.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            pause();
        }
        let Ok(mut clock) = self.clock.try_lock() else {
            // Un vidage tient le verrou : les trames de ce rappel appartiennent à l'ancienne époque.
            return;
        };
        if self.clear_generation.load(Ordering::Acquire) != generation || clock.generation != generation {
            return;
        }
        clock.frames_played = clock.frames_played.saturating_add(frames_popped).min(CLOCK_FRAMES_MASK);
        clock.latency_us = sanitize_latency_us(latency_us);
        self.clock_pair.store(pack_clock(clock.frames_played, clock.latency_us), Ordering::Release);
    }

    fn clock_snapshot(&self) -> (u64, u64) {
        unpack_clock(self.clock_pair.load(Ordering::Acquire))
    }
}

fn sanitize_latency_us(latency_us: u64) -> u64 {
    if latency_us <= MAX_OUTPUT_LATENCY_US { latency_us } else { 0 }
}

fn pack_clock(frames: u64, latency_us: u64) -> u64 {
    ((frames & CLOCK_FRAMES_MASK) << 20) | (latency_us & CLOCK_LATENCY_MASK)
}

fn unpack_clock(raw: u64) -> (u64, u64) {
    let frames = (raw >> 20) & CLOCK_FRAMES_MASK;
    let latency_us = raw & CLOCK_LATENCY_MASK;
    (frames, latency_us)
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
    latency_us: u64,
    /// Dernière génération de vidage appliquée par ce consommateur.
    applied_clear_generation: u64,
    _not_sync: PhantomData<Cell<()>>,
}

#[cfg(test)]
pub(crate) fn spsc_channel() -> (SpscProducer, SpscConsumer) {
    spsc_channel_with_stop(Arc::new(StopGate::new()))
}

pub(crate) fn spsc_channel_with_stop(stop_gate: Arc<StopGate>) -> (SpscProducer, SpscConsumer) {
    let queue = Arc::new(SpscPcmQueue::new_with_stop(stop_gate));
    let consumer =
        SpscConsumer { queue: Arc::clone(&queue), latency_us: 0, applied_clear_generation: 0, _not_sync: PhantomData };
    let producer = SpscProducer { queue, _not_sync: PhantomData };
    (producer, consumer)
}

impl SpscProducer {
    /// Pousse un bloc PCM déjà validé (échantillons finis, alignés) ; renvoie le nombre d'échantillons acceptés.
    pub(crate) fn push(&mut self, block: ValidatedPcmBlock<'_>) -> usize {
        // SAFETY : `SpscProducer` est unique (non `Clone`), non `Sync` et pris par `&mut self`.
        unsafe { self.queue.push_unchecked(block.samples()) }
    }

    /// Demande le vidage de la file jusqu'à l'index d'écriture courant.
    ///
    /// Si aucun consommateur n'existe (`Arc::get_mut` prouve l'exclusivité même en release),
    /// réinitialise immédiatement ; sinon poste une demande atomique que seul `SpscConsumer`
    /// applique sur `read_idx`.
    pub(crate) fn clear(&mut self) {
        if let Some(queue) = Arc::get_mut(&mut self.queue) {
            let write = *queue.write_idx.get_mut();
            *queue.read_idx.get_mut() = write;
            let mut clock = queue.clock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            queue.clear_target.store(write, Ordering::Release);
            let generation = queue.clear_generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
            clock.generation = generation;
            clock.frames_played = 0;
            clock.latency_us = 0;
            queue.clock_pair.store(pack_clock(0, 0), Ordering::Release);
        } else {
            let mut clock = self.queue.clock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let write = self.queue.write_idx.load(Ordering::Relaxed);
            self.queue.clear_target.store(write, Ordering::Release);
            let generation = self.queue.clear_generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
            clock.generation = generation;
            clock.frames_played = 0;
            clock.latency_us = 0;
            self.queue.clock_pair.store(pack_clock(0, 0), Ordering::Release);
        }
    }

    /// Crée un nouveau consommateur unique après destruction du précédent (réouverture WASAPI).
    pub(crate) fn reattach_consumer(&mut self) -> SpscConsumer {
        assert_eq!(Arc::strong_count(&self.queue), 1, "un seul SpscConsumer autorisé à la fois");
        SpscConsumer {
            queue: Arc::clone(&self.queue),
            latency_us: 0,
            applied_clear_generation: 0,
            _not_sync: PhantomData,
        }
    }

    /// L'ancien consommateur a disparu.
    fn is_alone(&self) -> bool {
        Arc::strong_count(&self.queue) == 1
    }

    pub(crate) fn mark_stopped(&self) {
        self.queue.stop_gate.stop();
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.queue.stop_gate.is_stopped()
    }

    pub(crate) fn queued_samples(&self) -> usize {
        self.queue.queued_samples()
    }

    pub(crate) fn frames_played(&self) -> u64 {
        self.clock_snapshot().0
    }

    pub(crate) fn latency_us(&self) -> u64 {
        self.clock_snapshot().1
    }

    pub(crate) fn clock_snapshot(&self) -> (u64, u64) {
        self.queue.clock_snapshot()
    }

    pub(crate) fn underruns(&self) -> u64 {
        self.queue.underruns.load(Ordering::Relaxed)
    }
}

impl SpscConsumer {
    pub(crate) fn pop_into(&mut self, out: &mut [f32], channels: usize) {
        if self.queue.stop_gate.is_stopped() {
            out.fill(0.0);
            return;
        }
        let generation = self.queue.clear_generation.load(Ordering::Acquire);
        #[cfg(test)]
        if let Some(pause) = self.queue.pop_pause.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            pause();
        }
        let write = self.queue.write_idx.load(Ordering::Acquire);
        #[cfg(test)]
        if let Some(pause) =
            self.queue.pop_pause_after_write.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
        {
            pause();
        }
        let mut read = self.queue.read_idx.load(Ordering::Relaxed);
        if generation != self.applied_clear_generation {
            let target = self.queue.clear_target.load(Ordering::Acquire);
            let avail = write.wrapping_sub(read);
            let skip = target.wrapping_sub(read);
            if skip > avail {
                // Le target lu appartient à un vidage plus récent que le snapshot `write` : ne rien
                // consommer, ne pas avancer read_idx ni la génération appliquée.
                out.fill(0.0);
                return;
            }
            read = target;
        }
        let avail = write.wrapping_sub(read);
        let take = out.len().min(avail);
        for (i, dst) in out[..take].iter_mut().enumerate() {
            let slot = (read.wrapping_add(i)) & QUEUE_MASK;
            // SAFETY : cet emplacement a été publié par le producteur avant `write_idx.store(Release)`.
            *dst = unsafe { *self.queue.buf[slot].get() };
        }
        if take < out.len() {
            out[take..].fill(0.0);
            self.queue.underruns.fetch_add(1, Ordering::Relaxed);
        }
        // Un vidage survenu pendant la copie aborde une autre époque : on annule sans consommer le nouveau PCM.
        if self.queue.clear_generation.load(Ordering::Acquire) != generation {
            out.fill(0.0);
            return;
        }
        self.queue.read_idx.store(read.wrapping_add(take), Ordering::Release);
        self.applied_clear_generation = generation;
        let frames = take.checked_div(channels).map_or(0, |frames| frames as u64);
        self.queue.publish_clock_if_generation(generation, frames, self.latency_us);
    }

    /// Latence estimée par le dispositif de sortie entre l'appel au rappel et la lecture du bloc.
    pub(crate) fn set_latency_us(&mut self, latency_us: u64) {
        self.latency_us = latency_us;
    }
}

trait OutputStream {
    fn play(&self) -> Result<(), AudioOutputError>;
    fn pause(&self) -> Result<(), AudioOutputError>;
}

impl OutputStream for Stream {
    fn play(&self) -> Result<(), AudioOutputError> {
        StreamTrait::play(self).map_err(|e| AudioOutputError::StreamPlay(e.to_string()))
    }

    fn pause(&self) -> Result<(), AudioOutputError> {
        StreamTrait::pause(self).map_err(|e| AudioOutputError::StreamPlay(e.to_string()))
    }
}

struct OutputState<S: OutputStream> {
    stream: Option<S>,
    producer: SpscProducer,
    device_lost: Arc<AtomicBool>,
    format: PcmFormat,
    playing: bool,
}

impl<S: OutputStream> OutputState<S> {
    fn is_device_lost(&self) -> bool {
        self.device_lost.load(Ordering::Acquire)
    }

    fn play(&mut self) -> Result<(), AudioOutputError> {
        if self.producer.is_stopped() {
            self.stop();
            return Ok(());
        }
        let Some(stream) = &self.stream else {
            // Sur macOS, la sortie est peut-être en train de changer : la reprise suivante lancera la nouvelle.
            if cfg!(target_os = "macos") && self.is_device_lost() {
                self.playing = true;
                return Ok(());
            }
            return Err(AudioOutputError::DeviceUnavailable);
        };
        let res = OutputStream::play(stream);
        if self.producer.is_stopped() {
            self.stop();
            return Ok(());
        }
        res?;
        self.playing = true;
        Ok(())
    }

    fn stop(&mut self) {
        self.producer.mark_stopped();
        self.playing = false;
        self.stream = None;
        self.producer.clear();
    }

    fn check_and_recover_with<F>(&mut self, open: F) -> Result<bool, AudioOutputError>
    where
        F: FnOnce(SpscConsumer, Arc<AtomicBool>) -> Result<(S, PcmFormat), AudioOutputError>,
    {
        if !self.is_device_lost() {
            return Ok(false);
        }
        if self.producer.is_stopped() {
            self.playing = false;
            self.stream = None;
            self.producer.clear();
            return Ok(false);
        }
        let was_playing = self.playing;
        self.stream = None;
        self.producer.clear();
        if !self.producer.is_alone() {
            // Sur macOS, cpal peut tenir encore l'ancien flux un instant : l'appelant réessaie.
            return Err(AudioOutputError::DeviceUnavailable);
        }
        let new_device_lost = Arc::new(AtomicBool::new(false));
        let consumer = self.producer.reattach_consumer();
        let (stream, format) = open(consumer, Arc::clone(&new_device_lost))?;
        if self.producer.is_stopped() {
            drop(stream);
            self.playing = false;
            self.producer.clear();
            return Ok(false);
        }
        if was_playing {
            let res = stream.play();
            if self.producer.is_stopped() {
                drop(stream);
                self.playing = false;
                self.producer.clear();
                return Ok(false);
            }
            if let Err(e) = res {
                drop(stream);
                return Err(e);
            }
        }
        self.format = format;
        self.device_lost = new_device_lost;
        self.stream = Some(stream);
        Ok(true)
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
    state: OutputState<Stream>,
}

impl WasapiOutput {
    /// Ouvre le périphérique de sortie WASAPI par défaut en mode partagé (f32 stéréo à la fréquence native).
    pub fn open_default() -> Result<Self, AudioOutputError> {
        Self::open_default_with_stop(Arc::new(StopGate::new()))
    }

    /// Comme [`Self::open_default`], mais associe un drapeau d'arrêt atomique qui coupe le son immédiatement
    /// dans le rappel WASAPI et empêche le flux de rester actif après arrêt.
    /// Une ouverture WASAPI déjà en cours peut se terminer en arrière-plan, mais le flux est aussitôt détruit.
    pub fn open_default_with_stop(stop_gate: Arc<StopGate>) -> Result<Self, AudioOutputError> {
        if stop_gate.is_stopped() {
            return Err(AudioOutputError::DeviceUnavailable);
        }
        let (producer, consumer) = spsc_channel_with_stop(stop_gate);
        let device_lost = Arc::new(AtomicBool::new(false));
        let (stream, format) = build_default_stream(consumer, Arc::clone(&device_lost))?;
        if producer.is_stopped() {
            drop(stream);
            return Err(AudioOutputError::DeviceUnavailable);
        }
        Ok(Self { state: OutputState { stream: Some(stream), producer, device_lost, format, playing: false } })
    }

    pub fn format(&self) -> PcmFormat {
        self.state.format
    }

    pub fn sample_rate(&self) -> u32 {
        self.state.format.sample_rate()
    }

    pub fn channels(&self) -> u16 {
        u16::from(self.state.format.channels())
    }

    /// Valide puis pousse un bloc PCM f32 entrelacé vers la sortie (rejette `NaN`/`Inf` et désalignement).
    pub fn push_interleaved(&mut self, samples: &[f32]) -> Result<usize, PcmError> {
        let validated = ValidatedPcmBlock::validate(self.state.format, samples)?;
        Ok(self.state.producer.push(validated))
    }

    /// Pousse un bloc PCM déjà validé dont le format correspond à la sortie WASAPI.
    pub fn push_validated(&mut self, block: ValidatedPcmBlock<'_>) -> Result<usize, PcmError> {
        if block.format().sample_rate() != self.state.format.sample_rate() {
            return Err(PcmError::InvalidSampleRate(block.format().sample_rate()));
        }
        if block.format().channels() != self.state.format.channels() {
            return Err(PcmError::InvalidChannels(block.format().channels()));
        }
        Ok(self.state.producer.push(block))
    }

    pub fn queued_samples(&self) -> usize {
        self.state.producer.queued_samples()
    }

    pub fn play(&mut self) -> Result<(), AudioOutputError> {
        self.state.play()
    }

    pub fn pause(&mut self) -> Result<(), AudioOutputError> {
        if let Some(stream) = &self.state.stream {
            OutputStream::pause(stream)?;
        }
        self.state.playing = false;
        Ok(())
    }

    /// Vide immédiatement les échantillons en attente sans détruire le flux WASAPI (ex. lors d'un `Seek`).
    pub fn clear(&mut self) {
        self.state.producer.clear();
    }

    pub fn stop(&mut self) {
        self.state.stop();
    }

    pub fn frames_played(&self) -> u64 {
        self.state.producer.frames_played()
    }

    /// Latence de sortie estimée par le dernier rappel WASAPI (0 tant qu'aucun rappel n'en a fourni).
    pub fn latency_us(&self) -> u64 {
        self.state.producer.latency_us()
    }

    /// Instantané atomique `(trames jouées, latence)` issus du même rappel WASAPI.
    pub fn clock_snapshot(&self) -> (u64, u64) {
        self.state.producer.clock_snapshot()
    }

    pub fn underruns(&self) -> u64 {
        self.state.producer.underruns()
    }

    pub fn is_device_lost(&self) -> bool {
        self.state.is_device_lost()
    }

    /// Si le périphérique audio a été débranché ou invalidé par Windows, tente une réouverture sur le
    /// périphérique par défaut courant ; renvoie `Ok(true)` si le flux a été recréé (fréquence peut changer).
    pub fn check_and_recover(&mut self) -> Result<bool, AudioOutputError> {
        self.state.check_and_recover_with(build_default_stream)
    }
}

/// CoreAudio signale aussi par ce rappel chaque retard passager de la sortie, qui continue : ce n'est pas une perte du
/// périphérique. Sous Windows, toute erreur reste une perte.
fn is_mere_glitch(error: &cpal::Error) -> bool {
    cfg!(target_os = "macos") && matches!(error.kind(), cpal::ErrorKind::Xrun | cpal::ErrorKind::RealtimeDenied)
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
            move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
                let ts = info.timestamp();
                let latency = ts.playback.saturating_duration_since(ts.callback).as_micros();
                consumer.set_latency_us(u64::try_from(latency).unwrap_or(u64::MAX));
                consumer.pop_into(data, ch_usize);
            },
            move |error| {
                if !is_mere_glitch(&error) {
                    device_lost.store(true, Ordering::Release);
                }
            },
            None,
        )
        .map_err(|e| AudioOutputError::StreamOpen(e.to_string()))?;

    Ok((stream, format))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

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

    #[test]
    fn given_samples_far_above_full_scale_when_queued_then_they_come_out_at_full_scale() {
        let fmt = PcmFormat::new(48_000, 2).expect("format valide");
        let (mut prod, mut cons) = spsc_channel();
        let block = ValidatedPcmBlock::validate(fmt, &[22.0, -22.0, f32::MAX, f32::MIN]).expect("bloc valide");
        assert_eq!(prod.push(block), 4);
        let mut out = [0.0f32; 4];
        cons.pop_into(&mut out, 2);
        assert_eq!(out, [1.0, -1.0, 1.0, -1.0]);
    }

    #[test]
    fn spsc_latence_du_rappel_est_publiee_au_producteur() {
        let fmt = PcmFormat::new(48_000, 2).expect("format valide");
        let (mut prod, mut cons) = spsc_channel();
        assert_eq!((prod.frames_played(), prod.latency_us()), (0, 0));
        cons.set_latency_us(12_345);
        assert_eq!(
            (prod.frames_played(), prod.latency_us()),
            (0, 0),
            "la latence n'est publiée qu'avec le compteur, au rappel suivant"
        );
        let block = ValidatedPcmBlock::validate(fmt, &[0.25, -0.25, 0.5, -0.5]).expect("bloc valide");
        assert_eq!(prod.push(block), 4);
        let mut out = [0.0f32; 4];
        cons.pop_into(&mut out, 2);
        assert_eq!((prod.frames_played(), prod.latency_us()), (2, 12_345));
        assert_eq!(prod.clock_snapshot(), (2, 12_345), "compteur et latence forment une paire atomique");
    }

    #[test]
    fn spsc_pop_started_before_clear_does_not_publish_frames_after_clear() {
        let fmt = PcmFormat::new(48_000, 2).expect("format valide");
        let (mut prod, mut cons) = spsc_channel();
        let old = ValidatedPcmBlock::validate(fmt, &[0.25, -0.25, 0.5, -0.5]).expect("bloc valide");
        assert_eq!(prod.push(old), 4);
        // Un ancien rappel a capturé sa génération avant le seek...
        let generation = prod.queue.clear_generation.load(Ordering::Acquire);
        // ... le seek vide la file et incrémente la génération avant que ce rappel ne publie son compteur.
        prod.clear();
        cons.queue.publish_clock_if_generation(generation, 2, 0);
        assert_eq!(prod.clock_snapshot(), (0, 0), "les trames de l'ancien rappel ne comptent pas après le seek");

        let fresh = ValidatedPcmBlock::validate(fmt, &[0.75, -0.75]).expect("bloc valide");
        assert_eq!(prod.push(fresh), 2);
        let mut out2 = [0.0f32; 2];
        cons.set_latency_us(7_000);
        cons.pop_into(&mut out2, 2);
        assert_eq!(out2, [0.75, -0.75]);
        assert_eq!(prod.clock_snapshot(), (1, 7_000), "seules les trames de la nouvelle époque comptent");
    }

    #[test]
    fn spsc_callback_suspended_after_old_generation_does_not_consume_new_pcm() {
        let fmt = PcmFormat::new(48_000, 2).expect("format valide");
        let (mut prod, mut cons) = spsc_channel();
        let old = ValidatedPcmBlock::validate(fmt, &[0.25, -0.25, 0.5, -0.5]).expect("bloc valide");
        assert_eq!(prod.push(old), 4);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        cons.queue.pop_pause.lock().expect("pause").replace(Box::new(move || {
            entered_tx.send(()).expect("entered");
            release_rx.recv_timeout(std::time::Duration::from_secs(1)).expect("release");
        }));
        let mut first_out = [1.0f32; 4];
        let handle = std::thread::spawn(move || {
            cons.pop_into(&mut first_out, 2);
            (cons, first_out)
        });
        entered_rx.recv_timeout(std::time::Duration::from_secs(1)).expect("rappel en pause");

        // Le seek vide et pousse le nouveau PCM pendant que le rappel est suspendu après l'ancienne génération.
        prod.clear();
        let fresh = ValidatedPcmBlock::validate(fmt, &[0.75, -0.75]).expect("bloc valide");
        assert_eq!(prod.push(fresh), 2);
        release_tx.send(()).expect("release");
        let (mut cons, first_out) = handle.join().expect("rappel");
        assert_eq!(first_out, [0.0; 4], "le rappel suspendu ne joue pas le nouveau PCM sous l'ancienne époque");

        let mut fresh_out = [0.0f32; 2];
        cons.pop_into(&mut fresh_out, 2);
        assert_eq!(fresh_out, [0.75, -0.75], "le nouveau PCM reste disponible pour le rappel suivant");
        assert_eq!(prod.clock_snapshot(), (1, 0), "la trame du nouveau PCM est comptée");
    }

    #[test]
    fn spsc_double_clear_target_ahead_of_write_snapshot_aborts_without_playing_old_pcm() {
        let fmt = PcmFormat::new(48_000, 2).expect("format valide");
        let (mut prod, mut cons) = spsc_channel();
        let old = ValidatedPcmBlock::validate(fmt, &[0.25, -0.25, 0.35, -0.35]).expect("bloc valide");
        assert_eq!(prod.push(old), 4);
        prod.clear();

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        cons.queue.pop_pause_after_write.lock().expect("pause").replace(Box::new(move || {
            entered_tx.send(()).expect("entered");
            release_rx.recv_timeout(std::time::Duration::from_secs(1)).expect("release");
        }));
        let mut first_out = [1.0f32; 4];
        let handle = std::thread::spawn(move || {
            cons.pop_into(&mut first_out, 2);
            (cons, first_out)
        });
        entered_rx.recv_timeout(std::time::Duration::from_secs(1)).expect("rappel après write");

        // Deuxième vidage : target publié, mais incrément interrompu ; le rappel a déjà lu write=4.
        let fresh = ValidatedPcmBlock::validate(fmt, &[0.5, -0.5, 0.6, -0.6]).expect("bloc valide");
        assert_eq!(prod.push(fresh), 4);
        prod.queue.clear_target.store(8, Ordering::Release);
        release_tx.send(()).expect("release");
        let (mut cons, first_out) = handle.join().expect("rappel");
        assert_eq!(first_out, [0.0; 4], "le rappel ne doit pas jouer le PCM antérieur au premier seek");
        assert_eq!(prod.clock_snapshot(), (0, 0));

        prod.clear();
        let third = ValidatedPcmBlock::validate(fmt, &[0.75, -0.75, 0.85, -0.85]).expect("bloc valide");
        assert_eq!(prod.push(third), 4);
        let mut out = [0.0f32; 4];
        cons.pop_into(&mut out, 2);
        assert_eq!(out, [0.75, -0.75, 0.85, -0.85], "seul le PCM de la troisième génération est lu");
        assert_eq!(prod.clock_snapshot(), (2, 0));
    }

    #[test]
    fn spsc_aba_after_256_clears_does_not_contaminate_new_epoch_clock() {
        let (mut prod, cons) = spsc_channel();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        cons.queue.publish_pause.lock().expect("pause").replace(Box::new(move || {
            entered_tx.send(()).expect("entered");
            release_rx.recv_timeout(std::time::Duration::from_secs(1)).expect("release");
        }));
        let reader_queue = Arc::clone(&prod.queue);
        let reader_done = Arc::new(AtomicBool::new(false));
        let reader_done_thread = Arc::clone(&reader_done);
        let bad_reads = Arc::new(AtomicUsize::new(0));
        let bad_reads_thread = Arc::clone(&bad_reads);
        let reader = std::thread::spawn(move || {
            while !reader_done_thread.load(Ordering::Acquire) {
                if reader_queue.clock_snapshot() != (0, 0) {
                    bad_reads_thread.fetch_add(1, Ordering::Relaxed);
                }
                std::thread::yield_now();
            }
        });
        let handle = std::thread::spawn(move || {
            cons.queue.publish_clock_if_generation(0, 2, 7_000);
            cons
        });
        entered_rx.recv_timeout(std::time::Duration::from_secs(1)).expect("publication en pause");
        for _ in 0..256 {
            prod.clear();
        }
        release_tx.send(()).expect("release");
        let _cons = handle.join().expect("publication");
        reader_done.store(true, Ordering::Release);
        reader.join().expect("lecteur");
        assert_eq!(
            bad_reads.load(Ordering::Relaxed),
            0,
            "un lecteur ne doit jamais voir l'ancienne paire pendant le vidage"
        );
        assert_eq!(
            prod.clock_snapshot(),
            (0, 0),
            "une publication d'ancienne génération ne doit pas survivre à 256 vidages (ABA)"
        );
    }

    #[test]
    fn spsc_clear_est_applique_par_le_consommateur_sans_course() {
        let fmt = PcmFormat::new(48_000, 2).expect("format valide");
        let (mut prod, mut cons) = spsc_channel();

        let old = ValidatedPcmBlock::validate(fmt, &[0.25, -0.25, 0.5, -0.5]).expect("bloc valide");
        assert_eq!(prod.push(old), 4);
        // Demande de vidage alors que le consommateur est encore actif : ne doit pas paniquer ni avancer read_idx.
        prod.clear();
        let fresh = ValidatedPcmBlock::validate(fmt, &[0.75, -0.75]).expect("bloc valide");
        assert_eq!(prod.push(fresh), 2);

        let mut out = [0.0f32; 2];
        cons.pop_into(&mut out, 2);
        assert_eq!(out, [0.75, -0.75]);
    }

    #[test]
    fn spsc_clear_et_push_concurrents_avec_pop_en_stress() {
        let fmt = PcmFormat::new(48_000, 2).expect("format valide");
        let (mut prod, mut cons) = spsc_channel();
        let start = Arc::new(std::sync::Barrier::new(2));
        let start_reader = Arc::clone(&start);
        let done = Arc::new(AtomicBool::new(false));
        let done_reader = Arc::clone(&done);
        let pops = Arc::new(AtomicUsize::new(0));
        let pops_reader = Arc::clone(&pops);

        let reader = std::thread::spawn(move || {
            let mut out = [0.0f32; 64];
            let mut last_tag = 0.0f32;
            start_reader.wait();
            while !done_reader.load(Ordering::Acquire) {
                cons.pop_into(&mut out, 2);
                check_generation(&out, &mut last_tag);
                pops_reader.fetch_add(1, Ordering::Release);
            }
            // Vidage final.
            cons.pop_into(&mut out, 2);
            check_generation(&out, &mut last_tag);
            assert!(pops_reader.load(Ordering::Acquire) > 0);
        });

        start.wait();
        let mut generation = 0u32;
        for i in 0..10_000u32 {
            let tag = (generation as f32 + 1.0) / 20_000.0;
            let payload = [tag; 64];
            let block = ValidatedPcmBlock::validate(fmt, &payload).expect("bloc valide");
            let _ = prod.push(block);
            if i % 7 == 0 {
                prod.clear();
                generation += 1;
            }
        }
        // Garantir au moins un pop_into avant de signaler la fin (sans bloquer si le consommateur a paniqué).
        while pops.load(Ordering::Acquire) == 0 && !reader.is_finished() {
            std::thread::yield_now();
        }
        done.store(true, Ordering::Release);
        reader.join().expect("fil consommateur sans panique");
    }

    fn check_generation(out: &[f32; 64], last_tag: &mut f32) {
        let mut tag: Option<f32> = None;
        for &s in out {
            assert!(s.is_finite() && (0.0..=1.0).contains(&s), "échantillon corrompu : {s}");
            if s != 0.0 {
                if let Some(previous) = tag {
                    assert!((s - previous).abs() < 1e-6, "mélange de générations dans un rappel : {previous} et {s}");
                } else {
                    tag = Some(s);
                }
            }
        }
        if let Some(tag) = tag {
            assert!(tag >= *last_tag, "génération antérieure relue après une plus récente : {tag} < {}", *last_tag);
            *last_tag = tag;
        }
    }

    #[test]
    fn spsc_paire_trames_latence_lue_par_un_fil_concurrent_reste_coherente() {
        let stop = Arc::new(StopGate::new());
        let queue = Arc::new(SpscPcmQueue::new_with_stop(Arc::clone(&stop)));
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let done = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicBool::new(true));
        let concurrent_reads = Arc::new(AtomicU64::new(0));
        let writer_queue = Arc::clone(&queue);
        let writer_done = Arc::clone(&done);
        let writer_barrier = Arc::clone(&barrier);
        let writer_active = Arc::clone(&active);
        let writer_concurrent = Arc::clone(&concurrent_reads);
        let writer = std::thread::spawn(move || {
            writer_barrier.wait();
            let mut epoch = 0u64;
            while writer_concurrent.load(Ordering::Acquire) < 1_000 && epoch < 10_000 {
                epoch += 1;
                let generation = {
                    let mut clock = writer_queue.clock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    let generation = writer_queue.clear_generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
                    clock.generation = generation;
                    clock.frames_played = 0;
                    clock.latency_us = 0;
                    writer_queue.clock_pair.store(pack_clock(0, 0), Ordering::Release);
                    generation
                };
                for frames in 1..=100u64 {
                    // Chaque publication porte la même valeur pour les trames et la latence : une lecture
                    // concurrente ne doit jamais voir un mélange des deux.
                    writer_queue.publish_clock_if_generation(generation, 1, frames);
                    if writer_concurrent.load(Ordering::Acquire) >= 1_000 {
                        break;
                    }
                }
                if epoch.is_multiple_of(10) {
                    std::thread::yield_now();
                }
            }
            writer_active.store(false, Ordering::Release);
            writer_done.store(true, Ordering::Release);
        });
        let reader_done = Arc::clone(&done);
        let reader_queue = Arc::clone(&queue);
        let reader_barrier = Arc::clone(&barrier);
        let reader_active = Arc::clone(&active);
        let reader_concurrent = Arc::clone(&concurrent_reads);
        let reader = std::thread::spawn(move || {
            let mut reads = 0u32;
            reader_barrier.wait();
            while !reader_done.load(Ordering::Acquire) || reads < 100 {
                let (frames, latency) = reader_queue.clock_snapshot();
                assert_eq!(frames, latency, "paire (trames, latence) déchirée");
                assert!(frames <= 100 && latency <= 100, "valeur hors époque : ({frames}, {latency})");
                if reader_active.load(Ordering::Acquire) && frames > 0 {
                    reader_concurrent.fetch_add(1, Ordering::AcqRel);
                }
                reads = reads.saturating_add(1);
            }
            reads
        });
        writer.join().expect("publicateur");
        let reads = reader.join().expect("lecteur concurrent");
        assert!(reads >= 100, "lectures concurrentes suffisantes");
        assert!(concurrent_reads.load(Ordering::Acquire) >= 1_000, "lectures pendant les publications et vidages");
        let (frames, latency) = queue.clock_snapshot();
        assert_eq!(frames, latency);
        assert!(frames <= 100);
        consumed_clock_snapshot_bounded();
    }

    #[test]
    fn spsc_clock_saturates_safely_and_ignores_absurd_latency() {
        let queue = SpscPcmQueue::new_with_stop(Arc::new(StopGate::new()));
        {
            let mut clock = queue.clock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            clock.frames_played = CLOCK_FRAMES_MASK - 2;
            queue.clock_pair.store(pack_clock(clock.frames_played, 0), Ordering::Release);
        }
        queue.publish_clock_if_generation(0, 5, 10_000_000);
        assert_eq!(
            queue.clock_snapshot(),
            (CLOCK_FRAMES_MASK, 0),
            "saturation sans rebouclage, et latence pilote absurde ignorée"
        );
        queue.publish_clock_if_generation(0, 0, 7_000);
        assert_eq!(queue.clock_snapshot(), (CLOCK_FRAMES_MASK, 7_000));
    }

    fn consumed_clock_snapshot_bounded() {
        let queue = SpscPcmQueue::new_with_stop(Arc::new(StopGate::new()));
        let start = std::time::Instant::now();
        for _ in 0..100_000 {
            let _ = queue.clock_snapshot();
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(1), "la lecture de l'horloge reste bornée");
    }

    struct FakeStream {
        _consumer: SpscConsumer,
        play_calls: Arc<AtomicUsize>,
        fail_play: bool,
    }

    impl OutputStream for FakeStream {
        fn play(&self) -> Result<(), AudioOutputError> {
            self.play_calls.fetch_add(1, Ordering::Relaxed);
            if self.fail_play {
                return Err(AudioOutputError::StreamPlay("échec simulé".to_owned()));
            }
            Ok(())
        }

        fn pause(&self) -> Result<(), AudioOutputError> {
            Ok(())
        }
    }

    #[test]
    fn check_and_recover_conserve_perte_si_reouverture_echoue_puis_reussit() {
        let fmt_48 = PcmFormat::new(48_000, 2).expect("48 kHz");
        let fmt_44 = PcmFormat::new(44_100, 2).expect("44.1 kHz");
        let (producer, consumer) = spsc_channel();
        let device_lost = Arc::new(AtomicBool::new(false));
        let initial_plays = Arc::new(AtomicUsize::new(0));
        let mut state = OutputState {
            stream: Some(FakeStream { _consumer: consumer, play_calls: initial_plays, fail_play: false }),
            producer,
            device_lost: Arc::clone(&device_lost),
            format: fmt_48,
            playing: true,
        };

        // Perte de périphérique signalée par le rappel d'erreur.
        device_lost.store(true, Ordering::Release);
        assert!(state.is_device_lost());

        // 1re tentative : périphérique encore indisponible -> erreur, état de perte conservé.
        let err = state
            .check_and_recover_with(|_c, _lost| Err(AudioOutputError::DeviceUnavailable))
            .expect_err("réouverture doit échouer");
        assert!(matches!(err, AudioOutputError::DeviceUnavailable));
        assert!(state.is_device_lost(), "device_lost doit rester vrai tant que la réouverture échoue");

        // 2e tentative : ouverture réussit mais play() échoue -> état de perte toujours conservé.
        let failed_plays = Arc::new(AtomicUsize::new(0));
        let failed_plays_ref = Arc::clone(&failed_plays);
        let err_play = state
            .check_and_recover_with(move |c, _lost| {
                Ok((FakeStream { _consumer: c, play_calls: failed_plays_ref, fail_play: true }, fmt_44))
            })
            .expect_err("play() doit échouer");
        assert!(matches!(err_play, AudioOutputError::StreamPlay(_)));
        assert!(state.is_device_lost(), "device_lost doit rester vrai si play() échoue");

        // L'ancien flux tient encore son consommateur : on réessaiera, sans rien ouvrir.
        let still_held = Arc::clone(&state.producer.queue);
        let err_held = state.check_and_recover_with(|_c, _lost| panic!("ne doit pas ouvrir")).expect_err("trop tôt");
        assert!(matches!(err_held, AudioOutputError::DeviceUnavailable) && state.is_device_lost());
        drop(still_held);
        // Une reprise de lecture demandée entre-temps n'est pas une faute.
        state.playing = false;
        assert_eq!(state.play().is_ok(), cfg!(target_os = "macos"));
        state.playing = true;

        // 3e tentative : périphérique revenu -> réouverture réussie, play() relancé, format mis à jour.
        let ok_plays = Arc::new(AtomicUsize::new(0));
        let ok_plays_ref = Arc::clone(&ok_plays);
        let recovered = state
            .check_and_recover_with(move |c, _lost| {
                Ok((FakeStream { _consumer: c, play_calls: ok_plays_ref, fail_play: false }, fmt_44))
            })
            .expect("réouverture doit réussir");
        assert!(recovered);
        assert!(!state.is_device_lost(), "device_lost doit être effacé après réouverture réussie");
        assert_eq!(state.format.sample_rate(), 44_100);
        assert_eq!(ok_plays.load(Ordering::Relaxed), 1, "play() doit être rappelé si was_playing");

        // 4e appel : plus rien à récupérer.
        let again =
            state.check_and_recover_with(|_c, _lost| panic!("ne doit pas tenter de rouvrir")).expect("pas de perte");
        assert!(!again);
    }

    #[test]
    fn given_stop_flag_set_when_consumer_pops_then_output_is_immediately_muted() {
        let stop_gate = Arc::new(StopGate::new());
        let (mut producer, mut consumer) = spsc_channel_with_stop(Arc::clone(&stop_gate));
        let fmt = PcmFormat::new(48_000, 2).expect("48 kHz");
        let block = ValidatedPcmBlock::validate(fmt, &[0.5, -0.5, 0.25, -0.25]).expect("bloc valide");
        assert_eq!(producer.push(block), 4);

        stop_gate.stop();
        assert_eq!(producer.push(block), 0, "aucun push ne doit passer après le signal d'arrêt");
        let mut out = [1.0f32; 4];
        consumer.pop_into(&mut out, 2);
        assert_eq!(out, [0.0, 0.0, 0.0, 0.0], "la sortie doit être coupée immédiatement dès le signal d'arrêt");
    }

    #[test]
    fn given_stop_flag_set_during_recover_then_stream_dropped_and_not_played() {
        let fmt_48 = PcmFormat::new(48_000, 2).expect("48 kHz");
        let fmt_44 = PcmFormat::new(44_100, 2).expect("44.1 kHz");
        let stop_gate = Arc::new(StopGate::new());
        let (producer, consumer) = spsc_channel_with_stop(Arc::clone(&stop_gate));
        let device_lost = Arc::new(AtomicBool::new(false));
        let initial_plays = Arc::new(AtomicUsize::new(0));
        let mut state = OutputState {
            stream: Some(FakeStream { _consumer: consumer, play_calls: initial_plays, fail_play: false }),
            producer,
            device_lost: Arc::clone(&device_lost),
            format: fmt_48,
            playing: true,
        };

        device_lost.store(true, Ordering::Release);

        let recover_plays = Arc::new(AtomicUsize::new(0));
        let recover_plays_ref = Arc::clone(&recover_plays);
        let stop_during_open = Arc::clone(&stop_gate);
        let recovered = state
            .check_and_recover_with(move |c, _lost| {
                // `drop` s'intercale pendant la réouverture lente du flux WASAPI (hors verrou).
                stop_during_open.stop();
                Ok((FakeStream { _consumer: c, play_calls: recover_plays_ref, fail_play: false }, fmt_44))
            })
            .expect("réouverture interrompue par stop ne doit pas échouer");
        assert!(!recovered, "aucune récupération ne doit être validée après stop");
        assert!(state.stream.is_none(), "le flux ouvert pendant le stop doit être libéré immédiatement");
        assert!(!state.playing, "l'état ne doit plus être en lecture après stop");
        assert_eq!(recover_plays.load(Ordering::Relaxed), 0, "play() ne doit pas être appelé après stop");
    }

    #[test]
    fn given_concurrent_stop_and_play_then_no_play_occurs_after_stop_returns() {
        struct GatedStream {
            _consumer: SpscConsumer,
            stop_returned: Arc<AtomicBool>,
            play_calls: Arc<AtomicUsize>,
            play_after_stop: Arc<AtomicUsize>,
            entered_play: Arc<Mutex<Option<std::sync::mpsc::Sender<()>>>>,
            release_play: Arc<Mutex<Option<std::sync::mpsc::Receiver<()>>>>,
        }

        impl OutputStream for GatedStream {
            fn play(&self) -> Result<(), AudioOutputError> {
                self.play_calls.fetch_add(1, Ordering::Relaxed);
                if let Some(tx) = self.entered_play.lock().expect("entered").take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = self.release_play.lock().expect("release").take() {
                    let _ = rx.recv_timeout(std::time::Duration::from_secs(2));
                }
                if self.stop_returned.load(Ordering::Acquire) {
                    self.play_after_stop.fetch_add(1, Ordering::Relaxed);
                }
                Ok(())
            }

            fn pause(&self) -> Result<(), AudioOutputError> {
                Ok(())
            }
        }

        let fmt = PcmFormat::new(48_000, 2).expect("48 kHz");

        // Cas 1 : stop concurrent d'un play() en cours dans check_and_recover_with, suivi d'un play() après stop.
        {
            let stop_gate = Arc::new(StopGate::new());
            let (producer, consumer) = spsc_channel_with_stop(Arc::clone(&stop_gate));
            let stop_returned = Arc::new(AtomicBool::new(false));
            let play_calls = Arc::new(AtomicUsize::new(0));
            let play_after_stop = Arc::new(AtomicUsize::new(0));
            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();

            let mut state = OutputState {
                stream: Some(GatedStream {
                    _consumer: consumer,
                    stop_returned: Arc::clone(&stop_returned),
                    play_calls: Arc::clone(&play_calls),
                    play_after_stop: Arc::clone(&play_after_stop),
                    entered_play: Arc::new(Mutex::new(None)),
                    release_play: Arc::new(Mutex::new(None)),
                }),
                producer,
                device_lost: Arc::new(AtomicBool::new(true)),
                format: fmt,
                playing: true,
            };

            let stop_returned_for_open = Arc::clone(&stop_returned);
            let play_calls_for_open = Arc::clone(&play_calls);
            let play_after_stop_for_open = Arc::clone(&play_after_stop);
            let entered_play = Arc::new(Mutex::new(Some(entered_tx)));
            let release_play = Arc::new(Mutex::new(Some(release_rx)));
            let worker = std::thread::spawn(move || {
                let _ = state.check_and_recover_with(move |c, _lost| {
                    Ok((
                        GatedStream {
                            _consumer: c,
                            stop_returned: stop_returned_for_open,
                            play_calls: play_calls_for_open,
                            play_after_stop: play_after_stop_for_open,
                            entered_play,
                            release_play,
                        },
                        fmt,
                    ))
                });
                state
            });

            assert_eq!(entered_rx.recv_timeout(std::time::Duration::from_secs(1)), Ok(()));
            let stop_gate_stopper = Arc::clone(&stop_gate);
            let stop_returned_stopper = Arc::clone(&stop_returned);
            let stopper = std::thread::spawn(move || {
                stop_gate_stopper.stop();
                stop_returned_stopper.store(true, Ordering::Release);
            });
            // stop() ne bloque jamais sur un play() en cours : stopper rend la main immédiatement.
            stopper.join().expect("stopper");
            assert!(stop_returned.load(Ordering::Acquire), "stop() doit rendre la main sans attendre play()");

            let _ = release_tx.send(());
            let mut state = worker.join().expect("worker");
            assert!(state.stream.is_none(), "le flux doit être détruit dès le retour de play()");

            // Après le retour de stop(), aucun appel play() ne doit plus passer.
            let before = play_calls.load(Ordering::Relaxed);
            state.play().expect("play après stop ignoré proprement");
            assert_eq!(play_calls.load(Ordering::Relaxed), before, "aucun play() ne doit suivre stop()");
        }

        // Cas 2 : course concurrente répétée entre OutputState::play() et StopGate::stop().
        for _ in 0..100 {
            let stop_gate = Arc::new(StopGate::new());
            let (producer, consumer) = spsc_channel_with_stop(Arc::clone(&stop_gate));
            let stop_returned = Arc::new(AtomicBool::new(false));
            let play_calls = Arc::new(AtomicUsize::new(0));
            let play_after_stop = Arc::new(AtomicUsize::new(0));
            let mut state = OutputState {
                stream: Some(GatedStream {
                    _consumer: consumer,
                    stop_returned: Arc::clone(&stop_returned),
                    play_calls: Arc::clone(&play_calls),
                    play_after_stop: Arc::clone(&play_after_stop),
                    entered_play: Arc::new(Mutex::new(None)),
                    release_play: Arc::new(Mutex::new(None)),
                }),
                producer,
                device_lost: Arc::new(AtomicBool::new(false)),
                format: fmt,
                playing: false,
            };
            let barrier = Arc::new(std::sync::Barrier::new(2));
            let b_worker = Arc::clone(&barrier);
            let worker = std::thread::spawn(move || {
                b_worker.wait();
                let _ = state.play();
                state
            });
            barrier.wait();
            stop_gate.stop();
            stop_returned.store(true, Ordering::Release);
            let mut state = worker.join().expect("worker");
            let before = play_calls.load(Ordering::Relaxed);
            state.play().expect("play après stop ignoré");
            assert_eq!(play_calls.load(Ordering::Relaxed), before, "aucun nouveau play() après stop()");
            assert!(state.stream.is_none(), "le flux doit être détruit après stop()");
        }
    }

    /// GIVEN un play() qui bloque 500 ms et un SpscConsumer rempli de PCM non nul
    /// WHEN Drop survient pendant play()
    /// THEN Drop rend la main en moins de 20 ms, tout pop_into après Drop renvoie uniquement 0.0,
    /// et le flux est détruit dès le retour de play().
    #[test]
    fn given_blocking_play_500ms_when_drop_occurs_then_drop_under_20ms_silence_strict_and_stream_dropped() {
        struct BlockingPlayStream {
            entered_play: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            dropped: Arc<AtomicBool>,
        }

        impl OutputStream for BlockingPlayStream {
            fn play(&self) -> Result<(), AudioOutputError> {
                if let Some(tx) = self.entered_play.lock().expect("entered").take() {
                    let _ = tx.send(());
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
                Ok(())
            }

            fn pause(&self) -> Result<(), AudioOutputError> {
                Ok(())
            }
        }

        impl Drop for BlockingPlayStream {
            fn drop(&mut self) {
                self.dropped.store(true, Ordering::Release);
            }
        }

        struct DropGate(Arc<StopGate>);
        impl Drop for DropGate {
            fn drop(&mut self) {
                self.0.stop();
            }
        }

        let fmt = PcmFormat::new(48_000, 2).expect("48 kHz");
        let stop_gate = Arc::new(StopGate::new());
        let (mut producer, mut consumer) = spsc_channel_with_stop(Arc::clone(&stop_gate));
        let block = ValidatedPcmBlock::validate(fmt, &[0.5, -0.5, 0.25, -0.25]).expect("bloc valide");
        assert_eq!(producer.push(block), 4);

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let stream_dropped = Arc::new(AtomicBool::new(false));
        let mut state = OutputState {
            stream: Some(BlockingPlayStream {
                entered_play: Mutex::new(Some(entered_tx)),
                dropped: Arc::clone(&stream_dropped),
            }),
            producer,
            device_lost: Arc::new(AtomicBool::new(false)),
            format: fmt,
            playing: false,
        };

        let drop_gate = DropGate(Arc::clone(&stop_gate));
        let worker = std::thread::spawn(move || {
            let _ = state.play();
            state
        });

        assert_eq!(entered_rx.recv_timeout(std::time::Duration::from_secs(1)), Ok(()));

        let drop_start = std::time::Instant::now();
        drop(drop_gate);
        let drop_elapsed = drop_start.elapsed();
        assert!(
            drop_elapsed < std::time::Duration::from_millis(20),
            "Drop doit rendre la main en < 20 ms pendant un play() bloquant, mesuré {drop_elapsed:?}"
        );

        let mut out = [1.0f32; 4];
        consumer.pop_into(&mut out, 2);
        assert_eq!(out, [0.0, 0.0, 0.0, 0.0], "tout pop_into après Drop doit renvoyer 0.0");

        let mut state = worker.join().expect("worker");
        assert!(stream_dropped.load(Ordering::Acquire), "le flux doit être détruit dès le retour de play()");
        assert!(state.stream.is_none(), "state.stream doit valoir None après arrêt");
        assert!(!state.playing, "state.playing doit valoir false après arrêt");

        let extra = ValidatedPcmBlock::validate(fmt, &[0.75, -0.75]).expect("bloc valide");
        assert_eq!(state.producer.push(extra), 0, "push après arrêt doit retourner 0");
        let mut out2 = [1.0f32; 4];
        consumer.pop_into(&mut out2, 2);
        assert_eq!(out2, [0.0, 0.0, 0.0, 0.0], "silence strict maintenu après retour de play()");
    }

    /// GIVEN check_and_recover_with avec le gate partagé
    /// WHEN stop() arrive entre open() et play(), ou pendant play()
    /// THEN stop() ne bloque pas, le silence suit, et stream vaut None.
    #[test]
    fn given_check_and_recover_when_stop_between_open_and_play_or_during_play_then_non_blocking_silence_and_none() {
        struct RecoverStream {
            _consumer: Option<SpscConsumer>,
            play_calls: Arc<AtomicUsize>,
            entered_play: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            release_play: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
            dropped: Arc<AtomicBool>,
        }

        impl OutputStream for RecoverStream {
            fn play(&self) -> Result<(), AudioOutputError> {
                self.play_calls.fetch_add(1, Ordering::Relaxed);
                if let Some(tx) = self.entered_play.lock().expect("entered").take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = self.release_play.lock().expect("release").take() {
                    let _ = rx.recv_timeout(std::time::Duration::from_secs(2));
                }
                Ok(())
            }

            fn pause(&self) -> Result<(), AudioOutputError> {
                Ok(())
            }
        }

        impl Drop for RecoverStream {
            fn drop(&mut self) {
                self.dropped.store(true, Ordering::Release);
            }
        }

        let fmt = PcmFormat::new(48_000, 2).expect("48 kHz");

        // Sous-cas A : stop() arrive entre open() et play().
        {
            let stop_gate = Arc::new(StopGate::new());
            let (mut producer, consumer) = spsc_channel_with_stop(Arc::clone(&stop_gate));
            let block = ValidatedPcmBlock::validate(fmt, &[0.5, -0.5, 0.25, -0.25]).expect("bloc valide");
            assert_eq!(producer.push(block), 4);

            let recovered_dropped = Arc::new(AtomicBool::new(false));
            let mut state = OutputState {
                stream: Some(RecoverStream {
                    _consumer: Some(consumer),
                    play_calls: Arc::new(AtomicUsize::new(0)),
                    entered_play: Mutex::new(None),
                    release_play: Mutex::new(None),
                    dropped: Arc::new(AtomicBool::new(false)),
                }),
                producer,
                device_lost: Arc::new(AtomicBool::new(true)),
                format: fmt,
                playing: true,
            };

            let (opened_tx, opened_rx) = std::sync::mpsc::channel();
            let (proceed_tx, proceed_rx) = std::sync::mpsc::channel();
            let (consumer_tx, consumer_rx) = std::sync::mpsc::channel();
            let play_calls = Arc::new(AtomicUsize::new(0));
            let play_calls_w = Arc::clone(&play_calls);
            let dropped_w = Arc::clone(&recovered_dropped);

            let worker = std::thread::spawn(move || {
                let res = state.check_and_recover_with(move |c, _lost| {
                    let _ = consumer_tx.send(c);
                    let _ = opened_tx.send(());
                    let _ = proceed_rx.recv_timeout(std::time::Duration::from_secs(2));
                    Ok((
                        RecoverStream {
                            _consumer: None,
                            play_calls: play_calls_w,
                            entered_play: Mutex::new(None),
                            release_play: Mutex::new(None),
                            dropped: dropped_w,
                        },
                        fmt,
                    ))
                });
                (state, res)
            });

            let mut recovered_consumer = consumer_rx.recv_timeout(std::time::Duration::from_secs(1)).expect("consumer");
            assert_eq!(opened_rx.recv_timeout(std::time::Duration::from_secs(1)), Ok(()));

            let t0 = std::time::Instant::now();
            stop_gate.stop();
            let elapsed = t0.elapsed();
            assert!(elapsed < std::time::Duration::from_millis(20), "stop() ne doit pas bloquer, mesuré {elapsed:?}");

            let mut out = [1.0f32; 4];
            recovered_consumer.pop_into(&mut out, 2);
            assert_eq!(out, [0.0, 0.0, 0.0, 0.0], "silence immédiat après stop()");

            let _ = proceed_tx.send(());
            let (state, res) = worker.join().expect("worker");
            assert!(!res.expect("pas d'erreur"));
            assert!(state.stream.is_none(), "stream doit valoir None");
            assert_eq!(play_calls.load(Ordering::Relaxed), 0, "play() ne doit pas être appelé");
            assert!(recovered_dropped.load(Ordering::Acquire), "le flux ouvert doit être détruit");
        }

        // Sous-cas B : stop() arrive pendant play().
        {
            let stop_gate = Arc::new(StopGate::new());
            let (mut producer, consumer) = spsc_channel_with_stop(Arc::clone(&stop_gate));
            let block = ValidatedPcmBlock::validate(fmt, &[0.5, -0.5, 0.25, -0.25]).expect("bloc valide");
            assert_eq!(producer.push(block), 4);

            let mut state = OutputState {
                stream: Some(RecoverStream {
                    _consumer: Some(consumer),
                    play_calls: Arc::new(AtomicUsize::new(0)),
                    entered_play: Mutex::new(None),
                    release_play: Mutex::new(None),
                    dropped: Arc::new(AtomicBool::new(false)),
                }),
                producer,
                device_lost: Arc::new(AtomicBool::new(true)),
                format: fmt,
                playing: true,
            };

            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let (consumer_tx, consumer_rx) = std::sync::mpsc::channel();
            let play_calls = Arc::new(AtomicUsize::new(0));
            let play_calls_w = Arc::clone(&play_calls);
            let stream_dropped = Arc::new(AtomicBool::new(false));
            let dropped_w = Arc::clone(&stream_dropped);

            let worker = std::thread::spawn(move || {
                let res = state.check_and_recover_with(move |c, _lost| {
                    let _ = consumer_tx.send(c);
                    Ok((
                        RecoverStream {
                            _consumer: None,
                            play_calls: play_calls_w,
                            entered_play: Mutex::new(Some(entered_tx)),
                            release_play: Mutex::new(Some(release_rx)),
                            dropped: dropped_w,
                        },
                        fmt,
                    ))
                });
                (state, res)
            });

            let mut recovered_consumer = consumer_rx.recv_timeout(std::time::Duration::from_secs(1)).expect("consumer");
            assert_eq!(entered_rx.recv_timeout(std::time::Duration::from_secs(1)), Ok(()));

            let t0 = std::time::Instant::now();
            stop_gate.stop();
            let elapsed = t0.elapsed();
            assert!(
                elapsed < std::time::Duration::from_millis(20),
                "stop() ne doit pas bloquer pendant play(), mesuré {elapsed:?}"
            );

            let mut out = [1.0f32; 4];
            recovered_consumer.pop_into(&mut out, 2);
            assert_eq!(out, [0.0, 0.0, 0.0, 0.0], "silence immédiat après stop() pendant play()");

            let _ = release_tx.send(());
            let (state, res) = worker.join().expect("worker");
            assert!(!res.expect("pas d'erreur"));
            assert!(state.stream.is_none(), "stream doit valoir None après play() interrompu par stop()");
            assert!(stream_dropped.load(Ordering::Acquire), "le flux doit être détruit dès le retour de play()");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_passing_delay_does_not_count_as_a_lost_device() {
        assert!(is_mere_glitch(&cpal::Error::new(cpal::ErrorKind::Xrun)));
        for lost in
            [cpal::ErrorKind::DeviceNotAvailable, cpal::ErrorKind::DeviceChanged, cpal::ErrorKind::StreamInvalidated]
        {
            assert!(!is_mere_glitch(&cpal::Error::new(lost)), "{lost:?}");
        }
    }
}
