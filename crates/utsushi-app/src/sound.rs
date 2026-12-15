//! Le son d'une lecture (lot son S.3a) : lance le fils `utsushi-audio` confiné (profil `utsushi.audio`), lit ses blocs
//! PCM revalidés, les rééchantillonne vers le périphérique et les pousse à la sortie WASAPI. Un fil du principal porte
//! tout cela : le moteur vidéo ne l'attend jamais, et une panne du son ne lui arrive que comme un avis ([`SoundNotice`]).
//!
//! Le fils décode le fichier lui-même (poignée en lecture seule, jamais un chemin) : il ne reçoit pas les paquets de la
//! vidéo. Pause, reprise et saut du moteur arrivent ici comme des [`Command`] ; sans `AudioBlockRelease`, le fils
//! s'arrête de lui-même (contre-pression), ce qui fait la pause. Fermer le son (le laisser tomber) arrête le fil, tue le
//! fils et libère la section PCM : aucun processus orphelin.

use std::fs::File;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::JoinHandle;
use std::time::Duration;

use utsushi_audio::{PcmResampler, PcmRingReader, WasapiOutput};
use utsushi_ipc::{ErrorCode, Message, Peer, SeekMode};
use utsushi_process::{
    AppContainerProfile, Child, ChildSpec, Confinement, Event as ChildEvent, Failure, Policies, Supervisor, Timeouts,
};

/// Capacité de la section PCM partagée avec le fils (`MAX_AUDIO_RING_BYTES` est 4 Mio ; 256 Kio couvrent plusieurs
/// blocs de 20 ms).
const RING_CAPACITY_BYTES: u32 = 256 * 1024;
/// Attente d'un événement du fils quand rien n'est en cours : borne la latence des commandes.
const POLL: Duration = Duration::from_millis(5);
/// Son tenu en file avant de lancer la sortie (un dixième de seconde) : évite un manque dès le départ.
const PREFILL_DIVISOR: usize = 10;

/// Ce que l'utilisateur apprend du son quand il n'est pas lu. La vidéo continue dans tous les cas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoundNotice {
    /// Piste AC-3 ou E-AC-3 (pas encore décodée, S.2b).
    UnsupportedAc3,
    /// Autre format audio non pris en charge (DTS, TrueHD, Opus, plus de deux canaux...).
    Unsupported,
    /// Aucun périphérique de sortie audio.
    NoDevice,
    /// Le son s'est arrêté (fils tombé, flux invalide, périphérique perdu).
    Failed,
}

impl SoundNotice {
    /// Identifiant stable, traduit par l'interface (`Texts.sound-notice`).
    pub fn id(self) -> &'static str {
        match self {
            SoundNotice::UnsupportedAc3 => "ac3",
            SoundNotice::Unsupported => "unsupported",
            SoundNotice::NoDevice => "no-device",
            SoundNotice::Failed => "failed",
        }
    }

    /// Ce que dit un arrêt du fils audio : refus de format ou panne.
    pub fn of_failure(failure: &Failure) -> SoundNotice {
        match failure {
            Failure::Reported(ErrorCode::UnsupportedAudioAc3) => SoundNotice::UnsupportedAc3,
            Failure::Reported(ErrorCode::UnsupportedAudio | ErrorCode::UnsupportedFormat) => SoundNotice::Unsupported,
            _ => SoundNotice::Failed,
        }
    }
}

/// Ce que la sortie sonore doit savoir faire. `WasapiOutput` en production, un enregistreur dans les tests.
pub trait SoundOutput {
    fn sample_rate(&self) -> u32;
    fn channels(&self) -> u8;
    /// Pousse des échantillons entrelacés ; rend combien ont été acceptés (file pleine : moins que donné).
    fn push(&mut self, samples: &[f32]) -> usize;
    fn queued_samples(&self) -> usize;
    fn play(&mut self) -> bool;
    fn pause(&mut self);
    /// Jette le son déjà en file (saut dans le fichier).
    fn flush(&mut self);
    fn is_lost(&self) -> bool;
    /// Tente de rouvrir le périphérique perdu : `Some(true)` si la sortie a été recréée, `Some(false)` si elle n'avait
    /// rien à refaire, `None` si c'est impossible.
    fn recover(&mut self) -> Option<bool>;
}

impl SoundOutput for WasapiOutput {
    fn sample_rate(&self) -> u32 {
        WasapiOutput::sample_rate(self)
    }

    fn channels(&self) -> u8 {
        u8::try_from(WasapiOutput::channels(self)).unwrap_or(2)
    }

    fn push(&mut self, samples: &[f32]) -> usize {
        self.push_interleaved(samples).unwrap_or(0)
    }

    fn queued_samples(&self) -> usize {
        WasapiOutput::queued_samples(self)
    }

    fn play(&mut self) -> bool {
        WasapiOutput::play(self).is_ok()
    }

    fn pause(&mut self) {
        let _ = WasapiOutput::pause(self);
    }

    fn flush(&mut self) {
        WasapiOutput::flush(self);
    }

    fn is_lost(&self) -> bool {
        self.is_device_lost()
    }

    fn recover(&mut self) -> Option<bool> {
        self.check_and_recover().ok()
    }
}

/// Ordres du moteur au fil du son.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Command {
    Play,
    Pause,
    Seek(i64),
    Stop,
}

/// Le son d'une lecture : se laisse tomber pour l'arrêter.
pub struct Sound {
    commands: Sender<Command>,
    reports: Receiver<SoundNotice>,
    thread: Option<JoinHandle<()>>,
    pid: u32,
}

impl Sound {
    /// Lance le fils audio confiné sur `file` (cloné ici : le fils en reçoit une copie en lecture seule) et le fil qui le
    /// sert. Le son démarre en pause : [`Sound::play`] le lance quand la première image est prête. `make_output` s'exécute
    /// sur le fil du son (la sortie WASAPI ne change pas de fil).
    pub fn launch<O: SoundOutput + 'static>(
        supervisor: &Supervisor,
        exe: PathBuf,
        file: &File,
        start_us: i64,
        timeouts: Timeouts,
        make_output: impl FnOnce() -> Result<O, SoundNotice> + Send + 'static,
    ) -> Result<Sound, SoundNotice> {
        let file = file.try_clone().map_err(|_| SoundNotice::Failed)?;
        let reader = PcmRingReader::create(RING_CAPACITY_BYTES).map_err(|_| SoundNotice::Failed)?;
        let spec = ChildSpec {
            exe,
            args: Vec::new(),
            work_dir: None,
            policies: Policies::STRICT,
            confinement: Confinement::AppContainer(AppContainerProfile::AUDIO),
        };
        let (child, expected_handle) = supervisor
            .spawn_with_section(&spec, Peer::Audio, reader.section_handle(), reader.capacity_bytes(), timeouts)
            .map_err(|_| SoundNotice::Failed)?;
        let pid = child.pid();
        let (commands, inbox) = mpsc::channel();
        let (outbox, reports) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("utsushi-sound".into())
            .spawn(move || {
                let notice = match make_output() {
                    Ok(output) => Pump::new(child, reader, expected_handle, file, start_us, output).run(&inbox),
                    Err(notice) => Some(notice),
                };
                if let Some(notice) = notice {
                    let _ = outbox.send(notice);
                }
            })
            .map_err(|_| SoundNotice::Failed)?;
        Ok(Sound { commands, reports, thread: Some(thread), pid })
    }

    /// Identifiant du processus audio (diagnostic et tests).
    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn play(&self) {
        let _ = self.commands.send(Command::Play);
    }

    pub fn pause(&self) {
        let _ = self.commands.send(Command::Pause);
    }

    pub fn seek(&self, target_us: i64) {
        let _ = self.commands.send(Command::Seek(target_us));
    }

    /// L'avis du son, s'il y en a un. Après lui le son est arrêté pour de bon : la lecture continue sans.
    pub fn poll(&self) -> Option<SoundNotice> {
        self.reports.try_recv().ok()
    }

    #[cfg(test)]
    pub(crate) fn scripted(notice: Option<SoundNotice>) -> (Sound, Receiver<Command>) {
        let (commands, seen) = mpsc::channel();
        let (outbox, reports) = mpsc::channel();
        if let Some(notice) = notice {
            let _ = outbox.send(notice);
        }
        (Sound { commands, reports, thread: None, pid: 0 }, seen)
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Un bloc que le fils a livré et que la sortie n'a pas encore pris en entier.
struct Held {
    epoch: u32,
    offset_bytes: u32,
    frames: u32,
}

/// Le fil du son : conduit le fils, convertit et pousse le PCM.
struct Pump<O: SoundOutput> {
    child: Child,
    reader: PcmRingReader,
    expected_handle: u64,
    file: File,
    output: O,
    epoch: u32,
    start_us: i64,
    /// Fréquence et canaux du flux du fils, connus à `AudioRingInit`.
    stream: Option<(u32, u8)>,
    resampler: Option<PcmResampler>,
    scratch: Vec<f32>,
    pending: Vec<f32>,
    pending_at: usize,
    held: Option<Held>,
    /// Saut demandé avant que le fils soit prêt : appliqué dès `AudioRingInit`.
    deferred_seek: Option<i64>,
    /// Lecture demandée par le moteur (faux : pause, vitesse différente, image par image).
    wanted: bool,
    playing: bool,
    eos: bool,
}

impl<O: SoundOutput> Pump<O> {
    fn new(child: Child, reader: PcmRingReader, expected_handle: u64, file: File, start_us: i64, output: O) -> Self {
        Pump {
            child,
            reader,
            expected_handle,
            file,
            output,
            epoch: 1,
            start_us,
            stream: None,
            resampler: None,
            scratch: Vec::new(),
            pending: Vec::new(),
            pending_at: 0,
            held: None,
            deferred_seek: None,
            wanted: false,
            playing: false,
            eos: false,
        }
    }

    /// Tourne jusqu'à l'arrêt demandé (`None`) ou jusqu'à une panne (`Some(avis)`, le fils est alors tué en le lâchant).
    fn run(mut self, inbox: &Receiver<Command>) -> Option<SoundNotice> {
        loop {
            loop {
                match inbox.try_recv() {
                    Ok(Command::Stop) | Err(TryRecvError::Disconnected) => return None,
                    Ok(command) => {
                        if let Err(notice) = self.on_command(command) {
                            return Some(notice);
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                }
            }
            if let Err(notice) = self.step() {
                return Some(notice);
            }
        }
    }

    fn on_command(&mut self, command: Command) -> Result<(), SoundNotice> {
        match command {
            Command::Play => self.wanted = true,
            Command::Pause => self.wanted = false,
            Command::Seek(target_us) => self.seek(target_us)?,
            Command::Stop => {}
        }
        self.sync_output();
        Ok(())
    }

    fn seek(&mut self, target_us: i64) -> Result<(), SoundNotice> {
        self.pending.clear();
        self.pending_at = 0;
        self.held = None;
        self.eos = false;
        self.output.flush();
        // L'ancien son est jeté : la sortie repart par un nouveau remplissage, jamais sur une file vide.
        self.stop_output();
        let Some(_) = self.stream else {
            self.deferred_seek = Some(target_us);
            return Ok(());
        };
        self.epoch = self.epoch.wrapping_add(1);
        self.child.seek(self.epoch, SeekMode::Precise, target_us.max(0)).map_err(|_| SoundNotice::Failed)?;
        self.reader.reset_pts();
        self.rebuild_resampler()
    }

    fn step(&mut self) -> Result<(), SoundNotice> {
        if self.output.is_lost() {
            match self.output.recover() {
                Some(true) => {
                    self.stop_output();
                    self.rebuild_resampler()?;
                }
                Some(false) => {}
                None => return Err(SoundNotice::Failed),
            }
        }
        self.drain_pending();
        if self.pending_at >= self.pending.len()
            && let Some(held) = self.held.take()
        {
            self.pending.clear();
            self.pending_at = 0;
            let release =
                Message::AudioBlockRelease { epoch: held.epoch, offset_bytes: held.offset_bytes, frames: held.frames };
            self.child.send(release).map_err(|_| SoundNotice::Failed)?;
        }
        self.sync_output();
        // Pas d'événement lu tant qu'un bloc attend de la place : le fils est de toute façon arrêté (contre-pression).
        let wait = if self.held.is_some() { Duration::from_millis(2) } else { POLL };
        match self.child.next_event(wait) {
            None => Ok(()),
            Some(ChildEvent::Failed(failure)) => Err(SoundNotice::of_failure(&failure)),
            Some(ChildEvent::Message(message)) => self.on_message(message),
        }
    }

    fn on_message(&mut self, message: Message) -> Result<(), SoundNotice> {
        match message {
            Message::Hello { .. } => self.child.open(&self.file, 1, self.start_us).map_err(|_| SoundNotice::Failed),
            Message::AudioRingInit(init) => {
                let format = self.reader.accept_init(&init, self.expected_handle).map_err(|_| SoundNotice::Failed)?;
                // Plus de deux canaux : le mélange vers la stéréo est le lot S.4 ; jamais un son tronqué en silence.
                if format.channels() > 2 {
                    return Err(SoundNotice::Unsupported);
                }
                self.stream = Some((format.sample_rate(), format.channels()));
                self.rebuild_resampler()?;
                match self.deferred_seek.take() {
                    Some(target_us) => self.seek(target_us),
                    None => Ok(()),
                }
            }
            Message::AudioBlockReady { epoch, offset_bytes, frames, pts_us } => {
                if self.held.is_some() {
                    return Err(SoundNotice::Failed);
                }
                let block = self
                    .reader
                    .read_validated_block(offset_bytes, frames, pts_us, &mut self.scratch)
                    .map_err(|_| SoundNotice::Failed)?;
                let (_, in_channels) = self.stream.ok_or(SoundNotice::Failed)?;
                let adapted = adapt_channels(block.samples(), in_channels, self.output.channels());
                let resampler = self.resampler.as_mut().ok_or(SoundNotice::Failed)?;
                self.pending = resampler.process(&adapted).map_err(|_| SoundNotice::Failed)?;
                self.pending_at = 0;
                self.held = Some(Held { epoch, offset_bytes, frames });
                Ok(())
            }
            Message::Eos { .. } => {
                self.eos = true;
                if let Some(resampler) = self.resampler.as_mut() {
                    self.pending = resampler.flush().map_err(|_| SoundNotice::Failed)?;
                    self.pending_at = 0;
                }
                Ok(())
            }
            Message::StatsReply { .. } => Ok(()),
            _ => Err(SoundNotice::Failed),
        }
    }

    fn rebuild_resampler(&mut self) -> Result<(), SoundNotice> {
        let Some((rate, _)) = self.stream else { return Ok(()) };
        let resampler = PcmResampler::new(rate, self.output.sample_rate(), self.output.channels())
            .map_err(|_| SoundNotice::Failed)?;
        self.resampler = Some(resampler);
        Ok(())
    }

    fn drain_pending(&mut self) {
        if self.pending_at >= self.pending.len() {
            return;
        }
        let accepted = self.output.push(&self.pending[self.pending_at..]);
        self.pending_at += accepted;
    }

    /// Lance la sortie quand le moteur le veut et que la file est assez remplie (ou le fichier fini), l'arrête sinon.
    fn sync_output(&mut self) {
        let prefill = usize::try_from(self.output.sample_rate()).unwrap_or(0) * usize::from(self.output.channels())
            / PREFILL_DIVISOR;
        let ready = self.output.queued_samples() >= prefill || (self.eos && self.pending_at >= self.pending.len());
        if self.wanted && !self.playing && ready {
            self.playing = self.output.play();
        } else if !self.wanted && self.playing {
            self.stop_output();
        }
    }

    fn stop_output(&mut self) {
        if self.playing {
            self.output.pause();
            self.playing = false;
        }
    }
}

/// Ramène des échantillons entrelacés à `to` canaux (1 ou 2) : le mono est dupliqué, la stéréo est moyennée.
fn adapt_channels(samples: &[f32], from: u8, to: u8) -> Vec<f32> {
    match (from, to) {
        (1, 2) => samples.iter().flat_map(|s| [*s, *s]).collect(),
        (2, 1) => samples.as_chunks::<2>().0.iter().map(|pair| (pair[0] + pair[1]) / 2.0).collect(),
        _ => samples.to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_mono_block_when_adapted_to_stereo_then_each_sample_is_doubled() {
        assert_eq!(adapt_channels(&[0.5, -0.25], 1, 2), [0.5, 0.5, -0.25, -0.25]);
    }

    #[test]
    fn given_a_stereo_block_when_adapted_to_mono_then_pairs_are_averaged() {
        assert_eq!(adapt_channels(&[0.5, -0.5, 1.0, 0.0], 2, 1), [0.0, 0.5]);
    }

    #[test]
    fn given_a_matching_layout_when_adapted_then_the_block_is_unchanged() {
        assert_eq!(adapt_channels(&[0.1, 0.2], 2, 2), [0.1, 0.2]);
    }

    #[test]
    fn given_the_child_failures_when_mapped_then_refusals_are_not_faults() {
        let reported = |code| Failure::Reported(code);
        assert_eq!(SoundNotice::of_failure(&reported(ErrorCode::UnsupportedAudioAc3)), SoundNotice::UnsupportedAc3);
        assert_eq!(SoundNotice::of_failure(&reported(ErrorCode::UnsupportedAudio)), SoundNotice::Unsupported);
        assert_eq!(SoundNotice::of_failure(&reported(ErrorCode::CorruptMedia)), SoundNotice::Failed);
        assert_eq!(SoundNotice::of_failure(&Failure::Exited(3)), SoundNotice::Failed);
        assert_eq!(SoundNotice::of_failure(&Failure::NoFrame), SoundNotice::Failed);
    }

    #[test]
    fn given_the_notices_when_identified_then_ids_are_stable_and_distinct() {
        let ids = [
            SoundNotice::UnsupportedAc3.id(),
            SoundNotice::Unsupported.id(),
            SoundNotice::NoDevice.id(),
            SoundNotice::Failed.id(),
        ];
        assert_eq!(ids, ["ac3", "unsupported", "no-device", "failed"]);
    }
}
