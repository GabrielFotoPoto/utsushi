//! Branchement du processus audio confiné (`utsushi-audio.exe`, lot son S.3).
//!
//! - Confinement strict AppContainer `utsushi.audio` (`Policies::STRICT`, aucune capacité supplémentaire).
//! - Section mémoire partagée PCM anonyme créée par le principal (`PcmRingReader`, lecture seule) et
//!   accordée au fils en écriture seule via `Supervisor::spawn_with_section`.
//! - Rééchantillonnage `rubato` (`PcmResampler`) et sortie WASAPI partagée (`WasapiOutput`) côté principal.
//! - Isolation complète : toute erreur ou panne du fils audio (AC-3, DTS, crash, trame invalide,
//!   `NaN`/`Inf`) arrête proprement le fils audio et remonte un `ErrorKind` attribué au son, sans jamais
//!   interrompre la lecture vidéo.

use std::fs::File;
use std::path::PathBuf;
use std::time::Duration;

use utsushi_audio::{
    AudioOutputError, PcmError, PcmFormat, PcmResampler, PcmRingReader, RingError, ValidatedPcmBlock, WasapiOutput,
};
use utsushi_ipc::{AudioRingInit, ErrorCode, Message, Peer, SeekMode};
use utsushi_process::{
    AppContainerProfile, Child, ChildSpec, Confinement, Event as ChildEvent, Failure, Policies, SendError, SpawnError,
    Supervisor, Timeouts,
};
use utsushi_ui::ErrorKind;

/// Capacité de la section mémoire partagée PCM (256 Kio, bornée sous `MAX_AUDIO_RING_BYTES` = 4 Mio).
pub const AUDIO_RING_CAPACITY_BYTES: u32 = 256 * 1024;

/// Nombre maximal de messages audio drainés par tour du moteur pour ne jamais affamer la vidéo.
const MAX_AUDIO_EVENTS_PER_POLL: usize = 8;

/// Descripteur de lancement du fils audio : profil AppContainer dédié `utsushi.audio`, `Policies::STRICT`,
/// sans capacité ni élargissement de droits (D10, CS3).
pub fn audio_child_spec(exe: PathBuf) -> ChildSpec {
    ChildSpec {
        exe,
        args: Vec::new(),
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::AUDIO),
    }
}

/// Attribue une défaillance du fils audio au son (jamais une erreur vidéo générique).
pub fn audio_error_kind(failure: &Failure) -> ErrorKind {
    match failure {
        Failure::Reported(ErrorCode::UnsupportedAudioAc3) => ErrorKind::UnsupportedAudioAc3,
        Failure::Reported(ErrorCode::UnsupportedAudio) => ErrorKind::UnsupportedAudio,
        Failure::IncompatibleHandshake(_) => ErrorKind::Incompatible,
        failure if failure.is_incompatible() => ErrorKind::Incompatible,
        _ => ErrorKind::AudioStopped,
    }
}

pub fn audio_send_error_kind(error: &SendError) -> ErrorKind {
    match error {
        SendError::Dead(failure) => audio_error_kind(failure),
        SendError::Refused(_) | SendError::Handoff(_) => ErrorKind::AudioStopped,
    }
}

pub fn audio_spawn_error_kind(error: &SpawnError) -> ErrorKind {
    match error {
        SpawnError::ExecutableUnreadableByAppContainer => ErrorKind::SandboxFolderUnreadable,
        _ => ErrorKind::AudioStopped,
    }
}

/// Adapte le nombre de canaux d'un flux PCM f32 entrelacé vers le format de la sortie WASAPI (1 ou 2 canaux).
pub fn adapt_channels(samples: &[f32], in_ch: u8, out_ch: u8, dst: &mut Vec<f32>) {
    dst.clear();
    if in_ch == 0 || out_ch == 0 {
        return;
    }
    if in_ch == out_ch {
        dst.extend_from_slice(samples);
        return;
    }
    let in_c = usize::from(in_ch);
    let out_c = usize::from(out_ch);
    let frames = samples.len() / in_c;
    dst.reserve(frames.saturating_mul(out_c));
    match (in_ch, out_ch) {
        (1, 2) => {
            for &s in &samples[..frames] {
                dst.push(s);
                dst.push(s);
            }
        }
        (2, 1) => {
            for frame in samples[..frames * 2].as_chunks::<2>().0 {
                dst.push(0.5 * (frame[0] + frame[1]));
            }
        }
        (_, 2) => {
            for frame in samples[..frames * in_c].chunks_exact(in_c) {
                dst.push(frame[0]);
                dst.push(frame[1]);
            }
        }
        (_, 1) => {
            for frame in samples[..frames * in_c].chunks_exact(in_c) {
                let sum: f32 = frame.iter().copied().sum();
                dst.push(sum / (in_c as f32));
            }
        }
        _ => {}
    }
}

/// Interface du processus fils audio, mockable pour les tests unitaires du moteur.
pub trait AudioPeer {
    fn next_event(&mut self, wait: Duration) -> Option<ChildEvent>;
    fn open(&mut self, file: &File, epoch: u32, start_us: i64) -> Result<(), SendError>;
    fn seek(&mut self, epoch: u32, mode: SeekMode, target_us: i64) -> Result<(), SendError>;
    fn send(&mut self, message: Message) -> Result<(), SendError>;
    fn stop(&mut self);
}

impl AudioPeer for Child {
    fn next_event(&mut self, wait: Duration) -> Option<ChildEvent> {
        Child::next_event(self, wait)
    }

    fn open(&mut self, file: &File, epoch: u32, start_us: i64) -> Result<(), SendError> {
        Child::open(self, file, epoch, start_us)
    }

    fn seek(&mut self, epoch: u32, mode: SeekMode, target_us: i64) -> Result<(), SendError> {
        Child::seek(self, epoch, mode, target_us)
    }

    fn send(&mut self, message: Message) -> Result<(), SendError> {
        Child::send(self, message)
    }

    fn stop(&mut self) {
        Child::stop(self);
    }
}

/// Source de blocs PCM validés (tampon circulaire partagé réel ou doublure de test).
pub trait AudioRing {
    fn accept_init(&mut self, ring: &AudioRingInit, expected_handle: u64) -> Result<PcmFormat, RingError>;
    fn read_block<'a>(
        &mut self,
        offset_bytes: u32,
        frames: u32,
        pts_us: i64,
        out: &'a mut Vec<f32>,
    ) -> Result<ValidatedPcmBlock<'a>, RingError>;
    fn reset_pts(&mut self);
}

impl AudioRing for PcmRingReader {
    fn accept_init(&mut self, ring: &AudioRingInit, expected_handle: u64) -> Result<PcmFormat, RingError> {
        PcmRingReader::accept_init(self, ring, expected_handle)
    }

    fn read_block<'a>(
        &mut self,
        offset_bytes: u32,
        frames: u32,
        pts_us: i64,
        out: &'a mut Vec<f32>,
    ) -> Result<ValidatedPcmBlock<'a>, RingError> {
        PcmRingReader::read_validated_block(self, offset_bytes, frames, pts_us, out)
    }

    fn reset_pts(&mut self) {
        PcmRingReader::reset_pts(self);
    }
}

/// Sortie audio côté principal (WASAPI réel ou doublure de test).
pub trait AudioOutput {
    fn sample_rate(&self) -> u32;
    fn channels(&self) -> u8;
    fn push_interleaved(&mut self, samples: &[f32]) -> Result<usize, PcmError>;
    fn play(&mut self) -> Result<(), AudioOutputError>;
    fn pause(&mut self) -> Result<(), AudioOutputError>;
    fn clear(&mut self);
    fn stop(&mut self);
    fn is_device_lost(&self) -> bool;
    fn check_and_recover(&mut self) -> Result<bool, AudioOutputError>;
}

impl AudioOutput for WasapiOutput {
    fn sample_rate(&self) -> u32 {
        WasapiOutput::sample_rate(self)
    }

    fn channels(&self) -> u8 {
        WasapiOutput::channels(self) as u8
    }

    fn push_interleaved(&mut self, samples: &[f32]) -> Result<usize, PcmError> {
        WasapiOutput::push_interleaved(self, samples)
    }

    fn play(&mut self) -> Result<(), AudioOutputError> {
        WasapiOutput::play(self)
    }

    fn pause(&mut self) -> Result<(), AudioOutputError> {
        WasapiOutput::pause(self)
    }

    fn clear(&mut self) {
        WasapiOutput::clear(self);
    }

    fn stop(&mut self) {
        WasapiOutput::stop(self);
    }

    fn is_device_lost(&self) -> bool {
        WasapiOutput::is_device_lost(self)
    }

    fn check_and_recover(&mut self) -> Result<bool, AudioOutputError> {
        WasapiOutput::check_and_recover(self)
    }
}

/// Pipeline audio complet attaché à une lecture vidéo (`Play`).
///
/// Son `Drop` arrête systématiquement la sortie WASAPI et le fils `utsushi-audio.exe`
/// (aucun processus orphelin, aucune fuite de poignée).
pub struct AudioPipeline<A: AudioPeer = Child, R: AudioRing = PcmRingReader, O: AudioOutput = WasapiOutput> {
    child: A,
    ring: R,
    expected_handle: u64,
    output: Option<O>,
    open_output: fn() -> Result<O, AudioOutputError>,
    resampler: Option<PcmResampler>,
    input_format: Option<PcmFormat>,
    /// Époque propre au fils audio : reste strictement croissante même si le décodeur vidéo est recyclé.
    epoch: u32,
    open_start_us: i64,
    ring_ready: bool,
    paused: bool,
    eos: bool,
    pending_seek: Option<i64>,
    pending_release: Option<(u32, u32)>,
    pending_pcm: Vec<f32>,
    pending_pos: usize,
    scratch: Vec<f32>,
    blocks_received: u64,
}

impl AudioPipeline<Child, PcmRingReader, WasapiOutput> {
    /// Crée la section PCM anonyme et lance `utsushi-audio.exe` confiné en AppContainer `utsushi.audio`.
    pub fn spawn(
        supervisor: &Supervisor,
        audio_exe: PathBuf,
        timeouts: Timeouts,
        start_us: i64,
        paused: bool,
    ) -> Result<Self, ErrorKind> {
        let ring = PcmRingReader::create(AUDIO_RING_CAPACITY_BYTES).map_err(|_| ErrorKind::AudioStopped)?;
        let spec = audio_child_spec(audio_exe);
        let (child, expected_handle) = supervisor
            .spawn_with_section(&spec, Peer::Audio, ring.section_handle(), ring.capacity_bytes(), timeouts)
            .map_err(|e| audio_spawn_error_kind(&e))?;
        Ok(Self::from_parts(child, ring, expected_handle, WasapiOutput::open_default, start_us, paused))
    }
}

impl<A: AudioPeer, R: AudioRing, O: AudioOutput> AudioPipeline<A, R, O> {
    pub fn from_parts(
        child: A,
        ring: R,
        expected_handle: u64,
        open_output: fn() -> Result<O, AudioOutputError>,
        start_us: i64,
        paused: bool,
    ) -> Self {
        Self {
            child,
            ring,
            expected_handle,
            output: None,
            open_output,
            resampler: None,
            input_format: None,
            epoch: 1,
            open_start_us: start_us.max(0),
            ring_ready: false,
            paused,
            eos: false,
            pending_seek: None,
            pending_release: None,
            pending_pcm: Vec::new(),
            pending_pos: 0,
            scratch: Vec::new(),
            blocks_received: 0,
        }
    }

    pub fn blocks_received(&self) -> u64 {
        self.blocks_received
    }

    pub fn is_eos(&self) -> bool {
        self.eos
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Synchronise l'état pause/reprise de la sortie audio.
    pub fn set_paused(&mut self, paused: bool) {
        if self.paused == paused {
            return;
        }
        self.paused = paused;
        if let Some(output) = &mut self.output {
            let _ = if paused { output.pause() } else { output.play() };
        }
    }

    /// Synchronise un saut vidéo vers le fils audio (vide la sortie et réinitialise le rééchantillonneur).
    pub fn seek(&mut self, target_us: i64) -> Result<(), ErrorKind> {
        let target = target_us.max(0);
        self.pending_pcm.clear();
        self.pending_pos = 0;
        self.pending_release = None;
        if let Some(resampler) = &mut self.resampler {
            resampler.reset();
        }
        if let Some(output) = &mut self.output {
            output.clear();
        }
        self.ring.reset_pts();
        self.eos = false;

        if !self.ring_ready {
            self.pending_seek = Some(target);
            return Ok(());
        }
        self.send_seek(target)
    }

    fn send_seek(&mut self, target_us: i64) -> Result<(), ErrorKind> {
        self.epoch = self.epoch.wrapping_add(1);
        self.child.seek(self.epoch, SeekMode::Precise, target_us).map_err(|e| audio_send_error_kind(&e))
    }

    /// Fait avancer le dialogue avec le fils audio et l'alimentation de la sortie WASAPI sans jamais bloquer.
    pub fn poll(&mut self, file: &File) -> Result<(), ErrorKind> {
        if let Some(output) = &mut self.output
            && output.is_device_lost()
        {
            match output.check_and_recover() {
                Ok(true) => {
                    if let Some(fmt) = self.input_format {
                        let resampler = PcmResampler::new(fmt.sample_rate(), output.sample_rate(), fmt.channels())
                            .map_err(|_| ErrorKind::AudioStopped)?;
                        self.resampler = Some(resampler);
                    }
                }
                Ok(false) => {}
                Err(_) => return Err(ErrorKind::AudioStopped),
            }
        }

        if !self.paused {
            self.flush_pending()?;
        }

        for _ in 0..MAX_AUDIO_EVENTS_PER_POLL {
            if self.pending_release.is_some() {
                break;
            }
            let Some(event) = self.child.next_event(Duration::ZERO) else {
                break;
            };
            match event {
                ChildEvent::Message(Message::Hello { .. }) => {
                    self.child.open(file, self.epoch, self.open_start_us).map_err(|e| audio_send_error_kind(&e))?;
                }
                ChildEvent::Message(Message::AudioRingInit(init)) => {
                    self.on_ring_init(&init)?;
                }
                ChildEvent::Message(Message::AudioBlockReady { offset_bytes, frames, pts_us, .. }) => {
                    self.on_block_ready(offset_bytes, frames, pts_us)?;
                }
                ChildEvent::Message(Message::Eos { .. }) => {
                    self.eos = true;
                }
                ChildEvent::Message(Message::StatsReply { .. }) => {}
                ChildEvent::Message(_) => return Err(ErrorKind::AudioStopped),
                ChildEvent::Failed(failure) => return Err(audio_error_kind(&failure)),
            }
        }
        Ok(())
    }

    fn on_ring_init(&mut self, init: &AudioRingInit) -> Result<(), ErrorKind> {
        let format = self.ring.accept_init(init, self.expected_handle).map_err(|_| ErrorKind::AudioStopped)?;
        self.input_format = Some(format);
        self.ring_ready = true;

        if self.output.is_none() {
            match (self.open_output)() {
                Ok(mut output) => {
                    let resampler = PcmResampler::new(format.sample_rate(), output.sample_rate(), format.channels())
                        .map_err(|_| ErrorKind::AudioStopped)?;
                    if !self.paused {
                        let _ = output.play();
                    }
                    self.resampler = Some(resampler);
                    self.output = Some(output);
                }
                Err(AudioOutputError::DeviceUnavailable) => {
                    // Aucun périphérique de sortie audio disponible (ex. machine sans carte son) :
                    // on laisse le fils audio fonctionner sans crasher ni bloquer la vidéo.
                }
                Err(_) => return Err(ErrorKind::AudioStopped),
            }
        }

        if let Some(target_us) = self.pending_seek.take() {
            self.send_seek(target_us)?;
        }
        Ok(())
    }

    fn on_block_ready(&mut self, offset_bytes: u32, frames: u32, pts_us: i64) -> Result<(), ErrorKind> {
        let block = self
            .ring
            .read_block(offset_bytes, frames, pts_us, &mut self.scratch)
            .map_err(|_| ErrorKind::AudioStopped)?;
        self.blocks_received = self.blocks_received.saturating_add(1);

        if let (Some(output), Some(resampler)) = (&mut self.output, &mut self.resampler) {
            let resampled = resampler.process_validated(block).map_err(|_| ErrorKind::AudioStopped)?;
            let in_ch = block.format().channels();
            let out_ch = output.channels();
            adapt_channels(&resampled, in_ch, out_ch, &mut self.pending_pcm);
            self.pending_pos = 0;
            self.pending_release = Some((offset_bytes, frames));
            if !self.paused {
                self.flush_pending()?;
            }
        } else if self.paused {
            self.pending_pcm.clear();
            self.pending_pos = 0;
            self.pending_release = Some((offset_bytes, frames));
        } else {
            self.release_block(offset_bytes, frames)?;
        }
        Ok(())
    }

    fn flush_pending(&mut self) -> Result<(), ErrorKind> {
        let Some((offset_bytes, frames)) = self.pending_release else {
            return Ok(());
        };
        if let Some(output) = &mut self.output {
            while self.pending_pos < self.pending_pcm.len() {
                let remaining = &self.pending_pcm[self.pending_pos..];
                let pushed = output.push_interleaved(remaining).map_err(|_| ErrorKind::AudioStopped)?;
                if pushed == 0 {
                    // Tampon WASAPI plein : on reprendra au prochain tour du moteur (contre-pression).
                    return Ok(());
                }
                self.pending_pos += pushed;
            }
        }
        self.pending_pcm.clear();
        self.pending_pos = 0;
        self.pending_release = None;
        self.release_block(offset_bytes, frames)
    }

    fn release_block(&mut self, offset_bytes: u32, frames: u32) -> Result<(), ErrorKind> {
        self.child
            .send(Message::AudioBlockRelease { epoch: self.epoch, offset_bytes, frames })
            .map_err(|e| audio_send_error_kind(&e))
    }
}

impl<A: AudioPeer, R: AudioRing, O: AudioOutput> Drop for AudioPipeline<A, R, O> {
    fn drop(&mut self) {
        if let Some(output) = &mut self.output {
            output.stop();
        }
        self.child.stop();
    }
}
