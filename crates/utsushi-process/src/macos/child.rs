//! Un fils confiné et supervisé : la session IPC, les délais, deux fils d'exécution pour les tubes, et l'arrêt du
//! processus à la première faute. Mêmes règles et mêmes noms que sous Windows (`src/child.rs`) :
//! **le principal ne s'arrête jamais à cause d'un fils**, et un fils muet, sourd ou qui inonde est tué.

use std::fs::File;
use std::io::{self, BufReader, Write};
use std::os::fd::BorrowedFd;
use std::os::unix::process::ExitStatusExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::thread;
use std::time::{Duration, Instant};

use utsushi_ipc::limits::MAX_POOL_SLOTS;
use utsushi_ipc::{Codec, IpcError, Message, Peer, Role, SeekMode, Session, State, Verdict};

use super::child_side::{FILE_FROM_CHANNEL, RING_FROM_CHANNEL};
use super::images::{Contract, Image, ImageReceiver};
use super::launcher::{ChildSpec, ConfinedChild, LaunchStage, Launcher, SpawnError};
use super::os;
use super::packets::PacketEnd;
use super::profile::ChildRole;
use crate::failure::Failure;
use crate::watchdog::{Timeouts, Trigger, Watchdog};

/// Messages en attente d'écriture vers un fils : au-delà, il ne lit plus et il est tué.
const OUTBOX_LEN: usize = 256;
/// Messages reçus d'un fils en attente de validation : borne la mémoire du principal face à un fils qui inonde.
const INBOX_LEN: usize = 128;
/// Attente du code de sortie d'un fils dont le tube vient de se fermer.
const EXIT_WAIT: Duration = Duration::from_millis(500);
/// Intervalle de surveillance de la mort du processus. Elle ferme d'ordinaire le tube, sauf si un programme lancé au même
/// instant par un autre fil du principal en a hérité une copie (voir `os::socketpair`).
const GONE_CHECK: Duration = Duration::from_millis(250);

/// Ce qui sort d'un fils.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Message valide, dans la séquence, à traiter.
    Message(Message),
    /// Le fils est arrêté (il a été tué si besoin) ; plus aucun événement ne viendra.
    Failed(Failure),
}

/// Pourquoi un envoi n'a pas eu lieu.
#[derive(Debug)]
pub enum SendError {
    /// Le message est hors contrat (faute du principal) : rien n'est parti, le fils continue.
    Refused(IpcError),
    /// Le fils est déjà arrêté (ou vient de l'être pendant l'envoi).
    Dead(Failure),
    /// Le fichier ne peut pas être transmis : rien n'est parti, le fils continue.
    Handoff(io::Error),
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SendError::Refused(error) => write!(f, "message refusé : {error}"),
            SendError::Dead(failure) => write!(f, "{failure}"),
            SendError::Handoff(error) => write!(f, "fichier non transmis : {error}"),
        }
    }
}

impl std::error::Error for SendError {}

#[derive(Debug)]
enum ReaderEvent {
    Message(Message, Instant),
    /// Erreur de lecture ou de décodage ; `Io` signifie que le tube est fermé.
    Broken(IpcError),
    Eof,
}

/// Un fils supervisé. Il est tué quand cette valeur est détruite.
#[derive(Debug)]
pub struct Child {
    process: ConfinedChild,
    session: Session,
    watchdog: Watchdog,
    events: Receiver<ReaderEvent>,
    inbox_overflow: Arc<AtomicBool>,
    outbox: SyncSender<Vec<u8>>,
    file_sent: bool,
    images: Option<ImageReceiver>,
    /// Ce que le pool annoncé impose à chaque image.
    contract: Option<Contract>,
    /// Images tenues par le principal, par emplacement.
    held: [Option<Image>; MAX_POOL_SLOTS],
    /// Depuis quand le processus est vu mort alors que son tube reste ouvert.
    gone_since: Option<Instant>,
    failure: Option<Failure>,
    stopped: bool,
}

/// Ce qui est remis au fils avec le premier `Open`.
enum Source<'a> {
    File(&'a File),
    Packets(&'a mut Option<PacketEnd>),
}

impl Launcher {
    /// Lance un fils confiné et lui envoie la poignée de main du principal. Sa réponse arrive comme un événement
    /// ([`Child::next_event`]).
    pub fn supervise(&self, spec: &ChildSpec, timeouts: Timeouts) -> Result<Child, SpawnError> {
        self.supervise_with(spec, timeouts, |_| Ok(()))
    }

    /// Lance le fils audio et lui remet `ring`, la mémoire partagée où il écrit son PCM. Rend aussi la valeur que
    /// `AudioRingInit::handle` doit porter.
    pub fn supervise_audio(
        &self,
        spec: &ChildSpec,
        ring: BorrowedFd<'_>,
        timeouts: Timeouts,
    ) -> Result<(Child, u64), SpawnError> {
        if spec.role != ChildRole::Audio {
            return Err(SpawnError::InvalidExecutable);
        }
        let child = self.supervise_with(spec, timeouts, |process| process.send_ring(ring))?;
        Ok((child, RING_FROM_CHANNEL))
    }

    /// Lance le fils audio en mode mesure de volume (#7, sans anneau PCM partagé).
    pub fn supervise_audio_measure(&self, spec: &ChildSpec, timeouts: Timeouts) -> Result<Child, SpawnError> {
        if spec.role != ChildRole::Audio {
            return Err(SpawnError::InvalidExecutable);
        }
        let mut process = self.spawn(spec)?;
        let (to_child, from_child) = process.take_io().ok_or(SpawnError::NotReady)?;
        Child::start(process, to_child, from_child, Peer::AudioMeasure, timeouts)
    }

    /// `prepare` s'exécute une fois le fils prouvé confiné, avant la poignée de main.
    pub(super) fn supervise_with(
        &self,
        spec: &ChildSpec,
        timeouts: Timeouts,
        prepare: impl FnOnce(&mut ConfinedChild) -> Result<(), SpawnError>,
    ) -> Result<Child, SpawnError> {
        let mut process = self.spawn(spec)?;
        prepare(&mut process)?;
        let (to_child, from_child) = process.take_io().ok_or(SpawnError::NotReady)?;
        Child::start(process, to_child, from_child, spec.role.peer(), timeouts)
    }

    /// Comme [`Launcher::supervise`], mais une copie de la sortie du fils reste ouverte ailleurs : sa mort ne ferme
    /// pas le tube.
    #[cfg(all(feature = "test-faults", debug_assertions))]
    pub fn supervise_with_leaked_output(
        &self,
        spec: &ChildSpec,
        timeouts: Timeouts,
    ) -> Result<(Child, io::PipeWriter), SpawnError> {
        let mut process = self.spawn(spec)?;
        let (to_child, mut from_child) = process.take_io().ok_or(SpawnError::NotReady)?;
        let (reader, mut writer) = io::pipe().map_err(|_| SpawnError::NotReady)?;
        let leaked = writer.try_clone().map_err(|_| SpawnError::NotReady)?;
        thread::spawn(move || io::copy(&mut from_child, &mut writer));
        let reader = File::from(std::os::fd::OwnedFd::from(reader));
        Ok((Child::start(process, to_child, reader, spec.role.peer(), timeouts)?, leaked))
    }
}

impl Child {
    fn start(
        mut process: ConfinedChild,
        to_child: File,
        from_child: File,
        peer: Peer,
        timeouts: Timeouts,
    ) -> Result<Child, SpawnError> {
        let (events_tx, events) = mpsc::sync_channel(INBOX_LEN);
        let (outbox, outbox_rx) = mpsc::sync_channel(OUTBOX_LEN);
        let inbox_overflow = Arc::new(AtomicBool::new(false));
        let overflow = Arc::clone(&inbox_overflow);
        // Un refus du système est une erreur de lancement, pas une panique ; `process`, détruit, tue alors le fils.
        let failed = |e: io::Error| SpawnError::LaunchFailed { stage: LaunchStage::Threads, code: e.raw_os_error() };
        thread::Builder::new().spawn(move || read_loop(from_child, &events_tx, &overflow)).map_err(failed)?;
        thread::Builder::new().spawn(move || write_loop(to_child, &outbox_rx)).map_err(failed)?;

        let mut child = Child {
            images: process.take_images(),
            process,
            session: Session::new(peer),
            watchdog: Watchdog::new(peer, timeouts),
            events,
            inbox_overflow,
            outbox,
            file_sent: false,
            contract: None,
            held: std::array::from_fn(|_| None),
            gone_since: None,
            failure: None,
            stopped: false,
        };
        child.send(Message::Hello { role: Role::Main }).map_err(|_| SpawnError::NotReady)?;
        Ok(child)
    }

    pub fn pid(&self) -> i32 {
        self.process.pid()
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    /// `true` tant que le fils n'a ni échoué ni été arrêté.
    pub fn is_running(&self) -> bool {
        self.failure.is_none() && !self.stopped
    }

    /// Le processus est-il terminé, même si l'événement `Failed` n'a pas encore été lu ?
    pub fn has_exited(&self) -> bool {
        !self.is_running() || self.process.is_gone()
    }

    /// La cause de l'arrêt, si le fils a échoué.
    pub fn failure(&self) -> Option<&Failure> {
        self.failure.as_ref()
    }

    /// Premier `Open` : transmet `file` en lecture seule, puis envoie l'`Open`. Aucun chemin n'est transmis (C14). Refusé
    /// pour un fils de décodage, qui ne reçoit que des paquets ([`Child::open_packets`]).
    pub fn open(&mut self, file: &File, epoch: u32, start_us: i64) -> Result<(), SendError> {
        self.open_with(Source::File(file), Message::Open { epoch, file_handle: FILE_FROM_CHANNEL, start_us }, None)
    }

    /// Premier `Open` d'un fils de décodage : il reçoit sa liaison avec le fils d'analyse, jamais le fichier. `packets`
    /// n'est pris que si rien ne s'y oppose : après un `Refused`, l'autre fils n'a rien vu et l'appel peut être refait.
    pub fn open_packets(
        &mut self,
        packets: &mut Option<PacketEnd>,
        epoch: u32,
        start_us: i64,
    ) -> Result<(), SendError> {
        let message = Message::Open { epoch, file_handle: FILE_FROM_CHANNEL, start_us };
        self.open_with(Source::Packets(packets), message, Some(Peer::Decode))
    }

    /// Comme [`Child::open`] pour le fils audio, en désignant la piste `track_id` du conteneur.
    pub fn open_audio(&mut self, file: &File, epoch: u32, start_us: i64, track_id: u32) -> Result<(), SendError> {
        let message = Message::OpenAudio { epoch, file_handle: FILE_FROM_CHANNEL, start_us, track_id };
        self.open_with(Source::File(file), message, Some(Peer::Audio))
    }

    /// Comme [`Child::open`] pour le mode mesure de volume (#7).
    pub fn open_measure(&mut self, file: &File, epoch: u32, track_id: Option<u32>) -> Result<(), SendError> {
        let message = Message::MeasureAudio { epoch, file_handle: FILE_FROM_CHANNEL, track_id: track_id.unwrap_or(0) };
        self.open_with(Source::File(file), message, Some(Peer::AudioMeasure))
    }

    /// Comme [`Child::open`] pour le fils de sous-titres : piste `track_id` du conteneur, 0 pour un fichier externe.
    pub fn open_subtitles(
        &mut self,
        file: &File,
        epoch: u32,
        track_id: u32,
        format_hint: Codec,
    ) -> Result<(), SendError> {
        let file_handle = FILE_FROM_CHANNEL;
        let message = Message::OpenSubtitles { epoch, file_handle, aux_handle: 0, track_id, format_hint };
        self.open_with(Source::File(file), message, Some(Peer::Subtitles))
    }

    /// Tout refus prévisible se décide avant de transmettre : un fichier parti ne se reprend pas.
    fn open_with(&mut self, source: Source<'_>, message: Message, only_for: Option<Peer>) -> Result<(), SendError> {
        self.check_running()?;
        if self.file_sent {
            return Err(SendError::Refused(IpcError::DifferentFile));
        }
        let (state, peer) = (self.session.state(), self.session.peer());
        let fits = matches!(source, Source::Packets(_)) == (peer == Peer::Decode);
        if state != State::Idle || !fits || only_for.is_some_and(|expected| expected != peer) {
            return Err(SendError::Refused(IpcError::OutOfSequence { message: message.kind(), state }));
        }
        message.validate().map_err(SendError::Refused)?;
        let sent = match source {
            Source::File(file) => {
                let file = os::reopen_read_only(file).map_err(SendError::Handoff)?;
                self.process.send_file(&file)
            }
            Source::Packets(packets) => {
                let packets = packets.take().ok_or(SendError::Refused(IpcError::InvalidField("packets")))?;
                self.process.send_packets(packets)
            }
        };
        if sent.is_err() {
            return Err(SendError::Dead(self.unreachable()));
        }
        self.file_sent = true;
        self.send(message)
    }

    /// Seek sous une époque supérieure à la courante, une fois le pool annoncé.
    pub fn seek(&mut self, epoch: u32, mode: SeekMode, target_us: i64) -> Result<(), SendError> {
        self.send(Message::Seek { epoch, mode, target_us })
    }

    /// Envoie un message du principal vers le fils, après l'avoir fait passer par l'automate. Ne bloque jamais sur un
    /// fils qui ne lit plus : il est tué quand la file est pleine.
    pub fn send(&mut self, msg: Message) -> Result<(), SendError> {
        self.check_running()?;
        self.session.send(&msg).map_err(SendError::Refused)?;
        // Un emplacement rendu, ou tous après un saut : le fils peut réécrire ces images.
        match msg {
            Message::FrameRelease { slot, .. } => self.held[slot as usize] = None,
            Message::Seek { .. } => self.held.fill(None),
            _ => {}
        }
        // Lue avant l'envoi : la réponse peut arriver avant que ce fil ne reprenne la main.
        let sent_at = Instant::now();
        self.post(&msg)?;
        self.watchdog.observe(Trigger::Sent(&msg), &self.session, sent_at);
        Ok(())
    }

    /// Met un message dans la file d'envoi, sans l'automate.
    pub(super) fn post(&mut self, msg: &Message) -> Result<(), SendError> {
        self.check_running()?;
        let mut frame = Vec::new();
        utsushi_ipc::encode_frame(msg, &mut frame).map_err(SendError::Refused)?;
        match self.outbox.try_send(frame) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(SendError::Dead(self.fail(Failure::Overloaded))),
            Err(TrySendError::Disconnected(_)) => Err(SendError::Dead(self.unreachable())),
        }
    }

    /// L'image annoncée dans cet emplacement par le dernier `FrameReady`, jusqu'à son `FrameRelease` ou au prochain
    /// `Seek` : l'appelant doit alors avoir fini de la lire.
    pub fn image(&self, slot: u32) -> Option<&Image> {
        self.held.get(slot as usize)?.as_ref()
    }

    /// Le GPU a atteint `fence_val` : le délai cesse pour cette valeur et les précédentes.
    pub fn fence_signaled(&mut self, fence_val: u64) {
        self.watchdog.fence_signaled(fence_val);
    }

    /// Prochain événement, au plus `wait` d'attente. `None` si rien n'est arrivé, ou si le fils est déjà arrêté (la
    /// cause est dans [`Child::failure`]). Les échéances sont vérifiées ici : appeler souvent.
    pub fn next_event(&mut self, wait: Duration) -> Option<Event> {
        let limit = Instant::now() + wait;
        while self.is_running() {
            if let Some(failure) = self.overflow() {
                return Some(Event::Failed(self.fail(failure)));
            }
            // Un message déjà reçu passe avant les échéances : l'appelant a pu tarder, pas le fils.
            if let Ok(event) = self.events.try_recv() {
                match self.handle(event) {
                    Some(event) => return Some(event),
                    None => continue,
                }
            }
            let now = Instant::now();
            if let Some(failure) = self.watchdog.expired(now) {
                return Some(Event::Failed(self.fail(failure)));
            }
            let until = limit.min(now + GONE_CHECK);
            let until = self.watchdog.next_deadline().map_or(until, |deadline| deadline.min(until));
            match self.events.recv_timeout(until.saturating_duration_since(now)) {
                Ok(event) => {
                    if let Some(event) = self.handle(event) {
                        return Some(event);
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return Some(Event::Failed(self.lost())),
                Err(RecvTimeoutError::Timeout) if self.gone_for_long() => return Some(Event::Failed(self.lost())),
                Err(RecvTimeoutError::Timeout) if Instant::now() >= limit => return None,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        None
    }

    fn handle(&mut self, event: ReaderEvent) -> Option<Event> {
        match event {
            ReaderEvent::Message(msg, at) => self.receive(msg, at),
            // Trame illisible : la session n'a rien vu, on la ferme (C15).
            ReaderEvent::Broken(error) if !matches!(error, IpcError::Io(_)) => {
                Some(Event::Failed(self.fail(Failure::Ipc(error))))
            }
            ReaderEvent::Broken(_) | ReaderEvent::Eof => Some(Event::Failed(self.lost())),
        }
    }

    /// Le fils est mort depuis assez longtemps pour que ses derniers messages aient été lus.
    fn gone_for_long(&mut self) -> bool {
        self.process.is_gone() && self.gone_since.get_or_insert_with(Instant::now).elapsed() >= EXIT_WAIT
    }

    fn overflow(&self) -> Option<Failure> {
        self.inbox_overflow.load(Ordering::Acquire).then_some(Failure::Ipc(IpcError::ReceiveQueueFull))
    }

    /// Valide un message ; `None` s'il est périmé (époque d'avant un seek).
    fn receive(&mut self, msg: Message, at: Instant) -> Option<Event> {
        // Le débordement a pu survenir pendant l'attente : il prime sur les messages déjà en file.
        // Un message arrivé après l'échéance ne la rattrape pas.
        if let Some(failure) = self.overflow().or_else(|| self.watchdog.expired(at)) {
            return Some(Event::Failed(self.fail(failure)));
        }
        let verdict = self.session.receive(&msg).and_then(|verdict| {
            self.receive_image(&msg, verdict)?;
            Ok(verdict)
        });
        match verdict {
            Err(error) => Some(Event::Failed(self.fail(Failure::Ipc(error)))),
            Ok(Verdict::Stale) => None,
            Ok(Verdict::Deliver) => {
                self.watchdog.observe(Trigger::Received(&msg), &self.session, at);
                if let Message::Error { code } = msg {
                    return Some(Event::Failed(self.fail(Failure::Reported(code))));
                }
                Some(Event::Message(msg))
            }
        }
    }

    /// Prend la surface qui accompagne chaque `FrameReady`, même périmé, et la vérifie contre le pool annoncé.
    fn receive_image(&mut self, msg: &Message, verdict: Verdict) -> Result<(), IpcError> {
        match msg {
            Message::PoolInit(pool) => self.contract = Contract::of(pool),
            Message::FrameReady { slot, fence_val, .. } => {
                let missing = IpcError::InvalidField("surface");
                let surface = self.images.as_ref().and_then(|images| images.take(*fence_val).ok()).ok_or(missing)?;
                if verdict == Verdict::Deliver {
                    let contract = self.contract.as_ref().ok_or(IpcError::InvalidField("surface_format"))?;
                    let image = Image::verified(surface, contract).map_err(IpcError::InvalidField)?;
                    // Rendre l'autre emplacement laisserait le fils réécrire l'image encore affichée (CM14).
                    if self.held.iter().flatten().any(|held| held.is_same_surface(&image)) {
                        return Err(IpcError::InvalidField("surface_in_use"));
                    }
                    self.held[*slot as usize] = Some(image);
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Arrête le fils à la demande du principal (fermeture, nouveau fichier). Sans effet s'il est arrêté.
    pub fn stop(&mut self) {
        if self.is_running() {
            self.kill();
        }
        self.stopped = true;
    }

    fn kill(&mut self) {
        self.session.close();
        self.held.fill(None);
        // Les images encore dans la file du port retiendraient leur mémoire jusqu'à la destruction de `self`.
        self.images = None;
        // Une erreur dit seulement que sa fin n'est pas connue : le fils est mort.
        let _ = self.process.stop();
    }

    pub(super) fn check_running(&self) -> Result<(), SendError> {
        match &self.failure {
            Some(failure) => Err(SendError::Dead(failure.clone())),
            None if self.stopped => Err(SendError::Dead(Failure::Lost)),
            None => Ok(()),
        }
    }

    fn fail(&mut self, failure: Failure) -> Failure {
        self.kill();
        self.failure = Some(failure.clone());
        failure
    }

    /// Le fils ne reçoit plus rien. S'il a annoncé la cause avant de s'arrêter, elle est encore dans la file de
    /// réception : c'est elle qui compte.
    fn unreachable(&mut self) -> Failure {
        let deadline = Instant::now() + EXIT_WAIT;
        // L'échéance est relue à chaque tour : `recv_timeout(0)` rend encore un message présent, et un fils hostile peut
        // en envoyer sans fin.
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            let Ok(event) = self.events.recv_timeout(left) else { break };
            if let Some(Event::Failed(failure)) = self.handle(event) {
                return failure;
            }
        }
        self.lost()
    }

    /// Le tube est fermé, ou le processus est mort : code de sortie, 128 + signal, ou `Lost` si le fils tourne encore (il
    /// est tué) ou si sa fin n'est pas connue. Une sortie volontaire avant la réponse au `Hello` désigne un composant
    /// d'une autre version, comme sous Windows (sauf le code 2, erreur d'usage).
    fn lost(&mut self) -> Failure {
        let failure = match self.process.wait(EXIT_WAIT) {
            Ok(Some(end)) => match (end.status.code(), end.status.signal()) {
                (Some(code), _) if self.session.state() == State::AwaitPeerHello && code != 2 => {
                    Failure::IncompatibleHandshake(Some(code.cast_unsigned()))
                }
                (Some(code), _) => Failure::Exited(code.cast_unsigned()),
                (None, Some(signal)) => Failure::Exited(128 + signal.cast_unsigned()),
                (None, None) => Failure::Lost,
            },
            Ok(None) | Err(_) => Failure::Lost,
        };
        self.fail(failure)
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        self.stop();
    }
}

fn read_loop(pipe: File, events: &SyncSender<ReaderEvent>, overflow: &AtomicBool) {
    let mut reader = BufReader::new(pipe);
    loop {
        let event = match utsushi_ipc::read_message(&mut reader) {
            Ok(Some(msg)) => ReaderEvent::Message(msg, Instant::now()),
            Ok(None) => ReaderEvent::Eof,
            Err(error) => ReaderEvent::Broken(error),
        };
        let last = !matches!(event, ReaderEvent::Message(..));
        match events.try_send(event) {
            Ok(()) if !last => {}
            Ok(()) | Err(TrySendError::Disconnected(_)) => return,
            Err(TrySendError::Full(_)) => {
                overflow.store(true, Ordering::Release);
                return;
            }
        }
    }
}

fn write_loop(mut pipe: File, outbox: &Receiver<Vec<u8>>) {
    while let Ok(frame) = outbox.recv() {
        if pipe.write_all(&frame).is_err() {
            return;
        }
    }
}
