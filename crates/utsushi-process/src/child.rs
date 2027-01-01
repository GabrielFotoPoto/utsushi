//! Un fils supervisé : la session IPC, les délais, deux fils d'exécution pour les tubes, et l'arrêt du
//! processus à la première faute.
//!
//! Règle unique : **le principal ne s'arrête jamais à cause d'un fils**. Toute erreur de décodage IPC (C15),
//! tout message hors séquence, tout silence au-delà d'un délai (C13) ou toute sortie du fils tue le
//! processus, ferme la session et remonte une [`Failure`] lisible ; le principal reste libre d'en lancer un autre.
//!
//! Les écritures vers le fils passent par une file bornée : un fils qui ne lit plus ne bloque jamais
//! l'appelant, il est tué quand la file est pleine.

use std::fs::File;
use std::io::{self, BufReader};
use std::os::windows::io::{BorrowedHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError};
use std::thread;
use std::time::{Duration, Instant};

use utsushi_ipc::{IpcError, Kind, Message, Peer, Role, SeekMode, Session, State, Verdict, encode_frame, read_message};

use crate::appcontainer::{AppContainerProfile, TokenInfo};
use crate::failure::Failure;
use crate::job::Job;
use crate::launch::{self, ChildSpec, Confinement, LaunchStage, Policies, SpawnError};
use crate::pipe::DuplexPipeEnd;
use crate::watchdog::{Timeouts, Trigger, Watchdog};

/// Messages en attente d'écriture vers un fils. Les commandes sont rares (un `FrameRelease` par image) :
/// 256 en retard signifie un fils bloqué.
const OUTBOX_LEN: usize = 256;
/// Messages en attente de validation reçus d'un fils. Borne la mémoire du principal avant `Session::receive` :
/// un fils qui envoie une rafale sans attendre est coupé immédiatement.
const INBOX_LEN: usize = 128;
/// Attente de l'arrêt effectif d'un processus tué.
const KILL_WAIT_MS: u32 = 5_000;
/// Attente du code de sortie d'un fils dont le tube vient de se fermer.
const EXIT_WAIT_MS: u32 = 500;

/// Plafond mémoire (commit) imposé par Job Object au processus fils audio confiné (CS6, `docs/LOT-SON.md:103,160`).
pub const AUDIO_MEMORY_LIMIT_BYTES: usize = 32 * 1024 * 1024;

/// Plafond mémoire (commit) imposé par Job Object au fils de sous-titres confiné (lot ST.10, critère 9.4 de ST.9). Le critère
/// de la fiche dit 1 Gio, le cadrage 4.3 propose 64 Mio ; **mesuré** avec le vrai fils : SRT proche du maximum (6,4 Mio, 49 000
/// cues) : pic de **81 Mio** (et sous 64 Mio le fils est tué : arrêt sur échec d'allocation) ; SRT à fragments de style : 13 Mio ;
/// `.sup` proche du budget PGS de 32 Mio (neuf images de 3 Mpx) : 34 Mio. Les deux natures ne se cumulent pas (une session lit du
/// texte **ou** des images). 256 Mio = plus de trois fois le pire cas légitime mesuré, quatre fois moins que la fiche ; un fichier
/// hostile qui le dépasse (dix lignes courtes par cue, 500 000 fragments : tué dès 128 Mio) tue le fils, jamais le principal.
pub const SUBTITLE_MEMORY_LIMIT_BYTES: usize = 256 * 1024 * 1024;

/// Le plafond mémoire du Job Object d'un fils, ou `None` quand il partage le job du principal sans plafond propre.
pub fn memory_limit_of(peer: Peer) -> Option<usize> {
    match peer {
        Peer::Audio | Peer::AudioMeasure => Some(AUDIO_MEMORY_LIMIT_BYTES),
        Peer::Subtitles => Some(SUBTITLE_MEMORY_LIMIT_BYTES),
        Peer::Analyze | Peer::Decode => None,
    }
}

/// Le principal : son job object (C34) et les fils qu'il lance.
#[derive(Debug)]
pub struct Supervisor {
    job: Job,
}

impl Supervisor {
    pub fn new() -> io::Result<Supervisor> {
        Ok(Supervisor { job: Job::new()? })
    }

    /// Nombre de processus encore actifs dans le job object du superviseur.
    pub fn active_processes(&self) -> io::Result<u32> {
        self.job.active_processes()
    }

    /// Nombre total de processus ayant jamais été lancés dans le job de ce superviseur.
    pub fn total_processes(&self) -> io::Result<u32> {
        self.job.total_processes()
    }

    /// Lance un fils et lui envoie la poignée de main du principal. La réponse du fils arrive comme
    /// un événement ([`Child::next_event`]).
    pub fn spawn(&self, spec: &ChildSpec, peer: Peer, timeouts: Timeouts) -> Result<Child, SpawnError> {
        let memory_job = Self::maybe_memory_job(peer)?;
        let job = memory_job.as_ref().unwrap_or(&self.job);
        let launched = if peer == Peer::AudioMeasure {
            launch::launch_low_priority(job, spec)?
        } else {
            launch::launch(job, spec)?
        };
        Self::finish_spawn(launched, memory_job, peer, timeouts)
    }

    /// Lance un fils avec une section mémoire partagée anonyme créée par le principal, dupliquée avec
    /// le seul droit minimal `FILE_MAP_WRITE` (`--ring-handle` / `--ring-bytes`).
    /// Retourne le fils supervisé et la valeur numérique exacte de la poignée héritée attendue.
    pub fn spawn_with_section(
        &self,
        spec: &ChildSpec,
        peer: Peer,
        section: BorrowedHandle<'_>,
        capacity_bytes: u32,
        timeouts: Timeouts,
    ) -> Result<(Child, u64), SpawnError> {
        let memory_job = Self::maybe_memory_job(peer)?;
        let job = memory_job.as_ref().unwrap_or(&self.job);
        let launched = launch::launch_with_section(job, spec, section, capacity_bytes)?;
        let handle_value = launched.extra_handle_value.ok_or(SpawnError::HandshakeFailed)?;
        let child = Self::finish_spawn(launched, memory_job, peer, timeouts)?;
        Ok((child, handle_value))
    }

    fn maybe_memory_job(peer: Peer) -> Result<Option<Job>, SpawnError> {
        let Some(limit) = memory_limit_of(peer) else { return Ok(None) };
        let job = Job::with_memory_limit(limit)
            .map_err(|e| SpawnError::LaunchFailed { stage: LaunchStage::Attributes, code: e.raw_os_error() })?;
        Ok(Some(job))
    }

    fn finish_spawn(
        launched: launch::Launched,
        memory_job: Option<Job>,
        peer: Peer,
        timeouts: Timeouts,
    ) -> Result<Child, SpawnError> {
        let IoChannels { events, inbox_overflow, outbox } =
            start_io_threads(&launched.process, launched.from_child, launched.to_child)?;

        let mut child = Child {
            process: launched.process,
            pid: launched.pid,
            memory_job,
            session: Session::new(peer),
            watchdog: Watchdog::new(peer, timeouts),
            events,
            inbox_overflow,
            outbox,
            remote_file: None,
            failure: None,
            stopped: false,
            needs_exit_wait: false,
        };
        if child.send(Message::Hello { role: Role::Main }).is_err() {
            child.stop();
            return Err(SpawnError::HandshakeFailed);
        }
        Ok(child)
    }

    /// Lance `utsushi-decode` en mode `--packet-channel` (canal de paquets v1 F.2a),
    /// toujours confiné sous AppContainer `utsushi.decode` et `Policies::STRICT` (jamais `Unconfined`).
    ///
    /// Si l'extension Store HEVC a été préalablement vérifiée hors AppContainer via `PackageManager`,
    /// son dossier d'installation absolu (`WindowsApps`) peut être transmis via `hevc_store_dir`
    /// (le fils re-vérifie `MFTEnumEx`, la DACL non inscriptible et `AppxManifest.xml`).
    pub fn spawn_packet_decode(
        &self,
        exe: PathBuf,
        luid: u64,
        hevc_store_dir: Option<&Path>,
    ) -> Result<PacketChild, SpawnError> {
        let mut args = vec!["--luid".into(), format!("{luid:x}"), "--packet-channel".into()];
        if let Some(dir) = hevc_store_dir {
            if !dir.is_absolute() {
                return Err(SpawnError::InvalidExecutable);
            }
            let Some(dir_str) = dir.to_str() else {
                return Err(SpawnError::InvalidExecutable);
            };
            args.push("--hevc-store-dir".into());
            args.push(dir_str.to_owned());
        }
        let spec = ChildSpec {
            exe,
            args,
            work_dir: None,
            policies: Policies::STRICT,
            confinement: Confinement::AppContainer(AppContainerProfile::DECODE),
        };
        let launched = launch::launch(&self.job, &spec)?;
        Ok(PacketChild {
            process: launched.process,
            pid: launched.pid,
            to_child: Some(launched.to_child),
            from_child: Some(launched.from_child),
            stopped: false,
        })
    }

    /// Lance `utsushi-analyze-child --demux-stream` confiné sous AppContainer `utsushi.analyze` et
    /// `Policies::STRICT`, relié directement à `utsushi-decode --packet-ipc` par `packet_pipe` (#16).
    pub fn spawn_demux_stream(
        &self,
        exe: PathBuf,
        packet_pipe: &DuplexPipeEnd,
        timeouts: Timeouts,
    ) -> Result<DemuxChild, SpawnError> {
        let spec = ChildSpec {
            exe,
            args: vec!["--demux-stream".into()],
            work_dir: None,
            policies: Policies::STRICT,
            confinement: Confinement::AppContainer(AppContainerProfile::ANALYZE),
        };
        let launched = launch::launch_with_extra_pipe(&self.job, &spec, Some(packet_pipe))?;
        let IoChannels { events, inbox_overflow, outbox } =
            start_io_threads(&launched.process, launched.from_child, launched.to_child)?;

        let mut child = DemuxChild {
            process: launched.process,
            pid: launched.pid,
            state: DemuxState::AwaitHello,
            epoch: 0,
            deadline: Some((Instant::now() + timeouts.handshake, Failure::HandshakeTimeout)),
            timeouts,
            events,
            inbox_overflow,
            outbox,
            remote_file: None,
            failure: None,
            stopped: false,
        };
        if child.send_raw(&Message::Hello { role: Role::Main }).is_err() {
            child.stop();
            return Err(SpawnError::HandshakeFailed);
        }
        Ok(child)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DemuxState {
    AwaitHello,
    Idle,
    AwaitProbe,
    Streaming,
    Closed,
}

/// Processus `utsushi-analyze-child --demux-stream` supervisé (F.2d.3, #16).
///
/// Dialogue en `utsushi-ipc` v3 sur ses tubes de contrôle (`Hello`, `Open`, `Probe`, `Seek`, `Error`)
/// tandis que les paquets vidéo compressés et `Credit` v1 transitent directement vers/depuis
/// `utsushi-decode --packet-ipc` par le tube OS duplex hérité.
#[derive(Debug)]
pub struct DemuxChild {
    process: OwnedHandle,
    pid: u32,
    state: DemuxState,
    epoch: u32,
    deadline: Option<(Instant, Failure)>,
    timeouts: Timeouts,
    events: Receiver<ReaderEvent>,
    inbox_overflow: Arc<AtomicBool>,
    outbox: SyncSender<Vec<u8>>,
    remote_file: Option<u64>,
    failure: Option<Failure>,
    stopped: bool,
}

impl DemuxChild {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn is_running(&self) -> bool {
        self.failure.is_none() && !self.stopped
    }

    /// Indique si le processus OS est déjà terminé (même si son événement `Failed` n'a pas encore
    /// été consommé sur le canal de contrôle).
    pub fn has_exited(&self) -> bool {
        !self.is_running() || launch::wait_exited(&self.process, 0)
    }

    /// Code de sortie du processus s'il est déjà terminé, même si son événement `Failed` n'a pas encore été
    /// consommé : distingue une fin normale (0) d'un crash quand Windows signale la sortie avant l'événement.
    pub fn exit_code(&self) -> Option<u32> {
        launch::exit_code(&self.process, 0)
    }

    pub fn inspect_token(&self) -> io::Result<TokenInfo> {
        launch::inspect_token(&self.process)
    }

    pub fn matches_profile(&self, profile: &AppContainerProfile) -> io::Result<bool> {
        launch::matches_profile(&self.process, profile)
    }

    pub fn failure(&self) -> Option<&Failure> {
        self.failure.as_ref()
    }

    /// Duplique `file` en lecture seule (C14) et envoie `Open` au démultiplexeur.
    pub fn open(&mut self, file: &File, epoch: u32, start_us: i64) -> Result<(), SendError> {
        self.check_running()?;
        if self.remote_file.is_some() {
            return Err(SendError::Refused(IpcError::DifferentFile));
        }
        if self.state != DemuxState::Idle {
            return Err(SendError::Refused(IpcError::OutOfSequence { message: Kind::Open, state: State::Idle }));
        }
        Message::Open { epoch, file_handle: 1, start_us }.validate().map_err(SendError::Refused)?;
        let handle = launch::duplicate_read_only(file, &self.process).map_err(SendError::Handoff)?;
        self.send_raw(&Message::Open { epoch, file_handle: handle, start_us })?;
        self.remote_file = Some(handle);
        self.epoch = epoch;
        self.state = DemuxState::AwaitProbe;
        self.deadline = Some((Instant::now() + self.timeouts.probe, Failure::ProbeTimeout));
        Ok(())
    }

    /// Demande un repositionnement du démultiplexeur vers `target_us` sous une époque strictement croissante.
    pub fn seek(&mut self, epoch: u32, mode: SeekMode, target_us: i64) -> Result<(), SendError> {
        self.check_running()?;
        if self.state != DemuxState::Streaming {
            return Err(SendError::Refused(IpcError::OutOfSequence { message: Kind::Seek, state: State::Idle }));
        }
        if epoch <= self.epoch {
            return Err(SendError::Refused(IpcError::EpochNotIncreasing { current: self.epoch, got: epoch }));
        }
        let msg = Message::Seek { epoch, mode, target_us };
        msg.validate().map_err(SendError::Refused)?;
        self.send_raw(&msg)?;
        self.epoch = epoch;
        Ok(())
    }

    pub fn next_event(&mut self, wait: Duration) -> Option<Event> {
        let limit = Instant::now() + wait;
        loop {
            if !self.is_running() {
                return None;
            }
            if self.inbox_overflow.load(Ordering::Acquire) {
                return Some(Event::Failed(self.fail(Failure::Ipc(IpcError::ReceiveQueueFull))));
            }
            match self.events.try_recv() {
                Ok(event) => return Some(self.handle_reader_event(event)),
                Err(TryRecvError::Disconnected) => return Some(Event::Failed(self.lost())),
                Err(TryRecvError::Empty) => {}
            }
            let now = Instant::now();
            if let Some((at, ref failure)) = self.deadline
                && now >= at
            {
                let f = failure.clone();
                return Some(Event::Failed(self.fail(f)));
            }
            let until = self.deadline.as_ref().map_or(limit, |(at, _)| (*at).min(limit));
            match self.events.recv_timeout(until.saturating_duration_since(now)) {
                Ok(event) => return Some(self.handle_reader_event(event)),
                Err(RecvTimeoutError::Disconnected) => {
                    return Some(Event::Failed(self.lost()));
                }
                Err(RecvTimeoutError::Timeout) => {
                    if Instant::now() >= limit {
                        return None;
                    }
                }
            }
        }
    }

    fn handle_reader_event(&mut self, event: ReaderEvent) -> Event {
        match event {
            ReaderEvent::Message(msg, at) => {
                if self.inbox_overflow.load(Ordering::Acquire) {
                    return Event::Failed(self.fail(Failure::Ipc(IpcError::ReceiveQueueFull)));
                }
                if let Some((deadline_at, ref failure)) = self.deadline
                    && at >= deadline_at
                {
                    let f = failure.clone();
                    return Event::Failed(self.fail(f));
                }
                match self.handle_message(msg) {
                    Ok(ev) => ev,
                    Err(failure) => Event::Failed(self.fail(failure)),
                }
            }
            ReaderEvent::Broken(error) if !matches!(error, IpcError::Io(_)) => {
                Event::Failed(self.fail(Failure::Ipc(error)))
            }
            ReaderEvent::Broken(_) | ReaderEvent::Eof => Event::Failed(self.lost()),
        }
    }

    pub fn stop(&mut self) {
        if self.is_running() {
            self.state = DemuxState::Closed;
            self.deadline = None;
            launch::terminate(&self.process, KILL_WAIT_MS);
        }
        self.stopped = true;
    }

    fn handle_message(&mut self, msg: Message) -> Result<Event, Failure> {
        msg.validate().map_err(Failure::Ipc)?;
        match msg {
            Message::Error { code } => Err(Failure::Reported(code)),
            Message::Hello { role } if self.state == DemuxState::AwaitHello => {
                if role != Role::Analyze {
                    return Err(Failure::Ipc(IpcError::RoleMismatch));
                }
                self.state = DemuxState::Idle;
                self.deadline = None;
                Ok(Event::Message(Message::Hello { role }))
            }
            Message::Probe(info) if self.state == DemuxState::AwaitProbe => {
                self.state = DemuxState::Streaming;
                self.deadline = None;
                Ok(Event::Message(Message::Probe(info)))
            }
            other => Err(Failure::Ipc(IpcError::OutOfSequence { message: other.kind(), state: State::Idle })),
        }
    }

    fn send_raw(&mut self, msg: &Message) -> Result<(), SendError> {
        let mut frame = Vec::new();
        encode_frame(msg, &mut frame).map_err(SendError::Refused)?;
        match self.outbox.try_send(frame) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(SendError::Dead(self.fail(Failure::Overloaded))),
            Err(TrySendError::Disconnected(_)) => {
                let wait = Some(Duration::from_millis(u64::from(EXIT_WAIT_MS)));
                let failure = match drain_pending_failure(&self.events, &self.inbox_overflow, wait) {
                    Some(pending) => self.fail(pending),
                    None => self.lost(),
                };
                Err(SendError::Dead(failure))
            }
        }
    }

    fn check_running(&self) -> Result<(), SendError> {
        match &self.failure {
            Some(failure) => Err(SendError::Dead(failure.clone())),
            None if self.stopped => Err(SendError::Dead(Failure::Lost)),
            None => Ok(()),
        }
    }

    fn fail(&mut self, failure: Failure) -> Failure {
        self.state = DemuxState::Closed;
        self.deadline = None;
        launch::terminate(&self.process, KILL_WAIT_MS);
        self.failure = Some(failure.clone());
        failure
    }

    fn lost(&mut self) -> Failure {
        let code = launch::exit_code(&self.process, EXIT_WAIT_MS);
        let failure = classify_lost(self.state == DemuxState::AwaitHello, code);
        self.fail(failure)
    }
}

impl Drop for DemuxChild {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Processus `utsushi-decode --packet-channel` confiné sous AppContainer `utsushi.decode` (F.2a + D10.2).
///
/// Expose les tubes bruts (`to_child`, `from_child`) pour le protocole binaire `utsushi_ipc::packet`
/// tout en imposant le job object, `Policies::STRICT` et le profil AppContainer `utsushi.decode`.
#[derive(Debug)]
pub struct PacketChild {
    process: OwnedHandle,
    pid: u32,
    to_child: Option<File>,
    from_child: Option<File>,
    stopped: bool,
}

impl PacketChild {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Inspecte le jeton Windows du fils (CD1 : AppContainer, capacités, intégrité).
    pub fn inspect_token(&self) -> io::Result<TokenInfo> {
        launch::inspect_token(&self.process)
    }

    /// Vérifie sur le jeton noyau du fils qu'il tourne dans l'AppContainer exact `profile`.
    pub fn matches_profile(&self, profile: &AppContainerProfile) -> io::Result<bool> {
        launch::matches_profile(&self.process, profile)
    }

    /// Nombre de poignées NT actuellement ouvertes dans le fils (#124, #131).
    pub fn handle_count(&self) -> io::Result<u32> {
        launch::handle_count(&self.process)
    }

    /// Prend possession des tubes d'entrée (écriture vers le fils) et de sortie (lecture depuis le fils).
    pub fn take_io(&mut self) -> Option<(File, File)> {
        Some((self.to_child.take()?, self.from_child.take()?))
    }

    /// Attend la fin naturelle du fils jusqu'à `timeout_ms` ms et retourne son code de sortie.
    pub fn wait_exit(&mut self, timeout_ms: u32) -> Option<u32> {
        let code = launch::exit_code(&self.process, timeout_ms);
        if code.is_some() {
            self.stopped = true;
        }
        code
    }

    /// Arrête le fils immédiatement et attend sa fin.
    pub fn stop(&mut self) {
        if !self.stopped {
            self.to_child = None;
            self.from_child = None;
            launch::terminate(&self.process, KILL_WAIT_MS);
            self.stopped = true;
        }
    }
}

impl Drop for PacketChild {
    fn drop(&mut self) {
        self.stop();
    }
}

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
    /// La poignée du fichier n'a pas pu être dupliquée dans le fils.
    Handoff(io::Error),
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SendError::Refused(error) => write!(f, "message refusé : {error}"),
            SendError::Dead(failure) => write!(f, "{failure}"),
            SendError::Handoff(error) => write!(f, "poignée de fichier non transmise : {error}"),
        }
    }
}

impl std::error::Error for SendError {}

#[derive(Debug)]
enum ReaderEvent {
    Message(Message, Instant),
    /// Erreur de lecture ou de décodage ; `Io` ou fin de flux signifie que le tube est fermé.
    Broken(IpcError),
    Eof,
}

#[derive(Debug)]
pub struct Child {
    process: OwnedHandle,
    pid: u32,
    /// Job Object dédié imposant le plafond mémoire du fils audio (CS6), absent pour les profils vidéo.
    memory_job: Option<Job>,
    session: Session,
    watchdog: Watchdog,
    events: Receiver<ReaderEvent>,
    inbox_overflow: Arc<AtomicBool>,
    outbox: SyncSender<Vec<u8>>,
    /// Valeur, dans le fils, de la poignée du fichier, donnée par l'unique `Open` de la session.
    remote_file: Option<u64>,
    failure: Option<Failure>,
    stopped: bool,
    /// `true` après `fail_nowait` (`terminate(..., 0)`) : `stop()`/`Drop` attendra la fin OS du fils.
    needs_exit_wait: bool,
}

impl Child {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Pic mémoire (commit) enregistré par le noyau Windows sur le Job Object dédié au fils
    /// (`PeakProcessMemoryUsed` / `PeakJobMemoryUsed`, via `QueryInformationJobObject`).
    pub fn peak_memory_bytes(&self) -> io::Result<usize> {
        let job = self
            .memory_job
            .as_ref()
            .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "aucun Job Object mémoire dédié sur ce fils"))?;
        job.peak_memory_bytes()
    }

    /// Inspecte le jeton Windows du fils (CD1 : AppContainer, nombre de capacités, niveau d'intégrité).
    pub fn inspect_token(&self) -> io::Result<TokenInfo> {
        launch::inspect_token(&self.process)
    }

    /// Vérifie sur le jeton noyau du fils qu'il tourne dans l'AppContainer exact `profile`.
    pub fn matches_profile(&self, profile: &AppContainerProfile) -> io::Result<bool> {
        launch::matches_profile(&self.process, profile)
    }

    /// Importe dans le principal une poignée du fils (texture ou fence annoncées par `PoolInit`, 1.6), avec
    /// **exactement** l'accès `access` (jamais l'accès de la source : la valeur vient du fils, compromettable).
    /// Passe par la poignée du processus lancé, pas par un PID (un PID peut être réutilisé). Refus : valeur hors
    /// bornes, qui n'est pas une poignée du fils, ou accès supérieur à celui que le fils a lui-même.
    /// Le principal doit ensuite vérifier ce que la poignée désigne (C16) : ici, rien n'est supposé.
    pub fn import_handle(&self, value: u64, access: u32) -> io::Result<OwnedHandle> {
        launch::import_handle(&self.process, value, access)
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    /// Code de sortie du processus s'il est déjà terminé.
    pub fn exit_code(&self) -> Option<u32> {
        launch::exit_code(&self.process, 0)
    }

    /// `true` tant que le fils n'a ni échoué ni été arrêté.
    pub fn is_running(&self) -> bool {
        self.failure.is_none() && !self.stopped
    }

    /// Indique si le processus OS est déjà terminé (même si son événement `Failed` n'a pas encore
    /// été consommé sur le canal de contrôle).
    pub fn has_exited(&self) -> bool {
        !self.is_running() || launch::wait_exited(&self.process, 0)
    }

    /// `true` si la poignée OS du processus fils est signalée (fin réelle du processus) avant `wait`.
    pub fn wait_exited(&self, wait: Duration) -> bool {
        let wait_ms = u32::try_from(wait.as_millis()).unwrap_or(u32::MAX);
        launch::wait_exited(&self.process, wait_ms)
    }

    /// Nombre de poignées NT actuellement ouvertes dans le fils (lu par le principal sur sa propre poignée).
    pub fn handle_count(&self) -> io::Result<u32> {
        if !self.is_running() {
            return Err(io::Error::new(io::ErrorKind::NotConnected, "fils arrêté"));
        }
        launch::handle_count(&self.process)
    }

    /// La cause de l'arrêt, si le fils a échoué.
    pub fn failure(&self) -> Option<&Failure> {
        self.failure.as_ref()
    }

    /// Premier `Open` : duplique la poignée de `file` dans le fils en lecture seule (C14), puis envoie
    /// l'`Open` avec sa valeur. Aucun chemin n'est transmis, ni dans la ligne de commande ni dans l'IPC.
    pub fn open(&mut self, file: &File, epoch: u32, start_us: i64) -> Result<(), SendError> {
        self.open_inner(file, epoch, start_us, false, None)
    }

    /// Variante sans attente de [`Child::open_audio`] (utilisable sous barrière courte).
    pub fn open_audio_nowait(
        &mut self,
        file: &File,
        epoch: u32,
        start_us: i64,
        track_id: u32,
    ) -> Result<(), SendError> {
        self.open_inner(file, epoch, start_us, true, Some(track_id))
    }

    /// Comme [`Child::open`] pour le fils audio, en désignant la piste `track_id` du conteneur (`OpenAudio`, P.2b) :
    /// le fils n'ouvre jamais la piste par défaut avant de pouvoir en choisir une autre.
    pub fn open_audio(&mut self, file: &File, epoch: u32, start_us: i64, track_id: u32) -> Result<(), SendError> {
        self.open_inner(file, epoch, start_us, false, Some(track_id))
    }

    /// Comme [`Child::open`] pour le mode mesure de volume (#7) : duplique la poignée fichier en lecture seule
    /// (`track_id` `None` = piste par défaut, sinon piste désignée) et envoie `MeasureAudio`.
    pub fn open_measure(&mut self, file: &File, epoch: u32, track_id: Option<u32>) -> Result<(), SendError> {
        self.check_running()?;
        if self.remote_file.is_some() {
            return Err(SendError::Refused(IpcError::DifferentFile));
        }
        let state = self.session.state();
        if state != State::Idle || self.session.peer() != Peer::AudioMeasure {
            return Err(SendError::Refused(IpcError::OutOfSequence { message: Kind::MeasureAudio, state }));
        }
        let track_id = track_id.unwrap_or(0);
        Message::MeasureAudio { epoch, file_handle: 1, track_id }.validate().map_err(SendError::Refused)?;
        let handle = launch::duplicate_read_only(file, &self.process).map_err(SendError::Handoff)?;
        let sent = self.send(Message::MeasureAudio { epoch, file_handle: handle, track_id });
        if sent.is_ok() {
            self.remote_file = Some(handle);
        }
        sent
    }

    /// Comme [`Child::open`] pour le fils de sous-titres (v8, ST.9) : duplique `file` en lecture seule puis envoie
    /// `OpenSubtitles` (piste `track_id` du conteneur, 0 pour un fichier externe ; `format_hint` donne la nature de la
    /// session : image pour `Pgs` ou `VobSub`, texte sinon). Les fenêtres d'images partent ensuite par [`Child::send`].
    pub fn open_subtitles(
        &mut self,
        file: &File,
        epoch: u32,
        track_id: u32,
        format_hint: utsushi_ipc::Codec,
    ) -> Result<(), SendError> {
        self.check_running()?;
        if self.remote_file.is_some() {
            return Err(SendError::Refused(IpcError::DifferentFile));
        }
        let state = self.session.state();
        if state != State::Idle || self.session.peer() != Peer::Subtitles {
            return Err(SendError::Refused(IpcError::OutOfSequence { message: Kind::OpenSubtitles, state }));
        }
        let build =
            |file_handle: u64| Message::OpenSubtitles { epoch, file_handle, aux_handle: 0, track_id, format_hint };
        build(1).validate().map_err(SendError::Refused)?;
        let handle = launch::duplicate_read_only(file, &self.process).map_err(SendError::Handoff)?;
        let sent = self.send(build(handle));
        if sent.is_ok() {
            self.remote_file = Some(handle);
        }
        sent
    }

    /// Variante sans attente de [`Child::open`] (utilisable sous barriere courte) : ne fait que dupliquer
    /// `file` vers le fils sans `ReOpenFile` synchrone (l'appelant doit avoir prepare un `FILE_OBJECT`
    /// independant avant la barriere via [`crate::reopen_read_only`]), et en cas d'echec d'envoi tue le fils
    /// avec `terminate(..., 0)` sans attendre sa fin.
    pub fn open_nowait(&mut self, file: &File, epoch: u32, start_us: i64) -> Result<(), SendError> {
        self.open_inner(file, epoch, start_us, true, None)
    }

    fn open_inner(
        &mut self,
        file: &File,
        epoch: u32,
        start_us: i64,
        nowait: bool,
        track_id: Option<u32>,
    ) -> Result<(), SendError> {
        self.check_running()?;
        if self.remote_file.is_some() {
            return Err(SendError::Refused(IpcError::DifferentFile));
        }
        // Tout refus prévisible se décide AVANT de dupliquer : une poignée dupliquée dans le fils n'est
        // jamais reprise, un refus suivi d'un nouvel essai en laisserait une de plus.
        let state = self.session.state();
        let kind = if track_id.is_some() { Kind::OpenAudio } else { Kind::Open };
        if state != State::Idle || (track_id.is_some() && self.session.peer() != Peer::Audio) {
            return Err(SendError::Refused(IpcError::OutOfSequence { message: kind, state }));
        }
        let build = |file_handle: u64| match track_id {
            Some(track_id) => Message::OpenAudio { epoch, file_handle, start_us, track_id },
            None => Message::Open { epoch, file_handle, start_us },
        };
        build(1).validate().map_err(SendError::Refused)?;
        let handle = if nowait {
            launch::duplicate_existing_read_only(file, &self.process)
        } else {
            launch::duplicate_read_only(file, &self.process)
        }
        .map_err(SendError::Handoff)?;
        let msg = build(handle);
        let sent = if nowait { self.send_nowait(msg) } else { self.send(msg) };
        if sent.is_ok() {
            self.remote_file = Some(handle);
        }
        sent
    }

    /// Premier `Open` pour le canal de paquets v1 (`--packet-ipc`, CF2d.3-4) : vérifie que `pipe`
    /// est bien un tube OS (`FILE_TYPE_PIPE`), duplique la poignée en mode duplex lecture/écriture
    /// dans le fils (`utsushi-decode` peut ainsi émettre `Hello(Decode)` et `Credit` sur la voie
    /// retour), puis envoie `Open`. `Child::open` reste strictement en lecture seule pour les fichiers (C14).
    pub fn open_pipe_duplex(&mut self, pipe: &DuplexPipeEnd, epoch: u32, start_us: i64) -> Result<(), SendError> {
        self.check_running()?;
        if self.remote_file.is_some() {
            return Err(SendError::Refused(IpcError::DifferentFile));
        }
        let state = self.session.state();
        if state != State::Idle {
            return Err(SendError::Refused(IpcError::OutOfSequence { message: Kind::Open, state }));
        }
        Message::Open { epoch, file_handle: 1, start_us }.validate().map_err(SendError::Refused)?;
        let handle = launch::duplicate_pipe_duplex(pipe, &self.process).map_err(SendError::Handoff)?;
        let sent = self.send(Message::Open { epoch, file_handle: handle, start_us });
        if sent.is_ok() {
            self.remote_file = Some(handle);
        }
        sent
    }

    /// Seek : un `Seek` d'époque supérieure à la courante, une fois le pool annoncé. L'automate refuse un seek
    /// avant l'`Open`, avant le pool ou sous une époque non croissante (rien n'est alors émis).
    pub fn seek(&mut self, epoch: u32, mode: SeekMode, target_us: i64) -> Result<(), SendError> {
        self.send(Message::Seek { epoch, mode, target_us })
    }

    /// Variante sans attente de [`Child::seek`] (utilisable sous barrière courte).
    pub fn seek_nowait(&mut self, epoch: u32, mode: SeekMode, target_us: i64) -> Result<(), SendError> {
        self.send_nowait(Message::Seek { epoch, mode, target_us })
    }

    /// Envoie un message du principal vers le fils, après l'avoir fait passer par l'automate.
    pub fn send(&mut self, msg: Message) -> Result<(), SendError> {
        self.send_inner(msg, false)
    }

    /// Envoie un message sans jamais attendre : si la file sortante est pleine ou le canal déconnecté,
    /// enregistre l'échec, ferme la session et appelle `terminate(process, 0)` sans attendre ni les 5 s
    /// ni les 500 ms de `lost()`. L'attente de fin OS reste dans [`Child::stop`] / [`Drop`].
    pub fn send_nowait(&mut self, msg: Message) -> Result<(), SendError> {
        self.send_inner(msg, true)
    }

    fn send_inner(&mut self, msg: Message, nowait: bool) -> Result<(), SendError> {
        self.check_running()?;
        self.session.send(&msg).map_err(SendError::Refused)?;
        let mut frame = Vec::new();
        encode_frame(&msg, &mut frame).map_err(SendError::Refused)?;
        match self.outbox.try_send(frame) {
            Ok(()) => {
                self.watchdog.observe(Trigger::Sent(&msg), &self.session, Instant::now());
                Ok(())
            }
            Err(TrySendError::Full(_)) => {
                let failure =
                    if nowait { self.fail_nowait(Failure::Overloaded) } else { self.fail(Failure::Overloaded) };
                Err(SendError::Dead(failure))
            }
            Err(TrySendError::Disconnected(_)) => {
                let wait = (!nowait).then(|| Duration::from_millis(u64::from(EXIT_WAIT_MS)));
                let failure = match drain_pending_failure(&self.events, &self.inbox_overflow, wait) {
                    Some(pending) if nowait => self.fail_nowait(pending),
                    Some(pending) => self.fail(pending),
                    None if nowait => self.lost_nowait(),
                    None => self.lost(),
                };
                Err(SendError::Dead(failure))
            }
        }
    }

    /// Le GPU a atteint `fence_val` (le rendu l'a vu sur l'événement de la fence) : le délai de C13 cesse
    /// pour cette fence et les précédentes. À appeler dès que la fence est atteinte, pas à l'affichage.
    pub fn fence_signaled(&mut self, fence_val: u64) {
        self.watchdog.fence_signaled(fence_val);
    }

    /// Prochain événement, au plus `wait` d'attente. `None` si rien n'est arrivé (ou si le fils est déjà
    /// arrêté : la cause est dans [`Child::failure`]). Les échéances sont vérifiées ici : appeler souvent.
    pub fn next_event(&mut self, wait: Duration) -> Option<Event> {
        let limit = Instant::now() + wait;
        loop {
            if !self.is_running() {
                return None;
            }
            if self.inbox_overflow.load(Ordering::Acquire) {
                return Some(Event::Failed(self.fail(Failure::Ipc(IpcError::ReceiveQueueFull))));
            }
            match self.events.try_recv() {
                Ok(event) => {
                    if let Some(ev) = self.handle_reader_event(event) {
                        return Some(ev);
                    }
                    continue;
                }
                Err(TryRecvError::Disconnected) => {
                    return Some(Event::Failed(self.lost()));
                }
                Err(TryRecvError::Empty) => {}
            }
            let now = Instant::now();
            if let Some(failure) = self.watchdog.expired(now) {
                return Some(Event::Failed(self.fail(failure)));
            }
            let until = self.watchdog.next_deadline().map_or(limit, |deadline| deadline.min(limit));
            match self.events.recv_timeout(until.saturating_duration_since(now)) {
                Ok(event) => {
                    if let Some(ev) = self.handle_reader_event(event) {
                        return Some(ev);
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Some(Event::Failed(self.lost()));
                }
                Err(RecvTimeoutError::Timeout) => {
                    if Instant::now() >= limit {
                        return None;
                    }
                }
            }
        }
    }

    fn handle_reader_event(&mut self, event: ReaderEvent) -> Option<Event> {
        match event {
            ReaderEvent::Message(msg, at) => {
                if self.inbox_overflow.load(Ordering::Acquire) {
                    return Some(Event::Failed(self.fail(Failure::Ipc(IpcError::ReceiveQueueFull))));
                }
                if let Some(failure) = self.watchdog.expired(at) {
                    return Some(Event::Failed(self.fail(failure)));
                }
                match self.session.receive(&msg) {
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
            ReaderEvent::Broken(error) if !matches!(error, IpcError::Io(_)) => {
                // Trame illisible : la session n'a rien vu, on la ferme (C15).
                Some(Event::Failed(self.fail(Failure::Ipc(error))))
            }
            ReaderEvent::Broken(_) | ReaderEvent::Eof => Some(Event::Failed(self.lost())),
        }
    }

    /// Arrête le fils à la demande du principal (fermeture, nouveau fichier). Sans effet s'il est arrêté.
    pub fn stop(&mut self) {
        if self.is_running() {
            self.session.close();
            launch::terminate(&self.process, KILL_WAIT_MS);
        } else if self.needs_exit_wait {
            launch::terminate(&self.process, KILL_WAIT_MS);
        }
        self.needs_exit_wait = false;
        self.stopped = true;
    }

    fn check_running(&self) -> Result<(), SendError> {
        match &self.failure {
            Some(failure) => Err(SendError::Dead(failure.clone())),
            None if self.stopped => Err(SendError::Dead(Failure::Lost)),
            None => Ok(()),
        }
    }

    /// Enregistre la défaillance, ferme la session et tue le fils.
    fn fail(&mut self, failure: Failure) -> Failure {
        self.session.close();
        launch::terminate(&self.process, KILL_WAIT_MS);
        self.needs_exit_wait = false;
        self.failure = Some(failure.clone());
        failure
    }

    /// Enregistre la défaillance, ferme la session et envoie `TerminateProcess` sans attendre la mort du fils.
    fn fail_nowait(&mut self, failure: Failure) -> Failure {
        self.session.close();
        launch::terminate(&self.process, 0);
        self.needs_exit_wait = true;
        self.failure = Some(failure.clone());
        failure
    }

    /// Le tube est fermé : le fils s'est arrêté (code de sortie), ou il tourne encore (tué).
    /// Avant `Hello`, utilise le code de sortie comme simple indice pour distinguer une incompatibilité
    /// probable (DLL/ordinal/point d'entrée manquant ou code `1` d'un ancien fils) d'une cause
    /// indéterminée (`Failure::Exited`, dont `0`, `2`, `3`, `4` et les plantages Windows).
    fn lost(&mut self) -> Failure {
        let code = launch::exit_code(&self.process, EXIT_WAIT_MS);
        let failure = classify_lost(self.session.state() == State::AwaitPeerHello, code);
        self.fail(failure)
    }

    /// Variante sans attente de [`Child::lost`] : n'attend pas `EXIT_WAIT_MS` ni `KILL_WAIT_MS`.
    fn lost_nowait(&mut self) -> Failure {
        let code = launch::exit_code(&self.process, 0);
        let failure = classify_lost(self.session.state() == State::AwaitPeerHello, code);
        self.fail_nowait(failure)
    }
}

/// NTSTATUS Windows émis par le chargeur (`ntdll`) quand une DLL, un ordinal ou un point d'entrée
/// requis manque au démarrage du fils : indice de composant incompatible (famille défaut de liaison).
const STATUS_DLL_NOT_FOUND: u32 = 0xC000_0135;
const STATUS_ORDINAL_NOT_FOUND: u32 = 0xC000_0138;
const STATUS_ENTRYPOINT_NOT_FOUND: u32 = 0xC000_0139;

/// Classe la perte du tube d'un fils selon qu'il attendait encore son `Hello` et son code de sortie OS.
///
/// Un fils choisissant librement son code de sortie applicatif, toute déduction fondée sur ce seul
/// code reste un indice et non un verdict. Par prudence, la classification avant `Hello` fonctionne
/// en liste blanche stricte :
/// - code indisponible (`None`, fils encore vivant) -> `Failure::Lost` ;
/// - `STATUS_DLL_NOT_FOUND` (`0xC0000135`), `STATUS_ORDINAL_NOT_FOUND` (`0xC0000138`) et
///   `STATUS_ENTRYPOINT_NOT_FOUND` (`0xC0000139`) -> indice `Failure::IncompatibleHandshake` ;
/// - code `1` (indice historique C44 d'un ancien fils quittant après lecture du `Hello`)
///   -> `Failure::IncompatibleHandshake` ;
/// - tout autre code (dont `0`, `2` erreur d'usage CLI, `3` refus de confinement ou tube hérité
///   invalide dans `utsushi-decode` / `utsushi-analyze`, `4` échec de durcissement ou de confinement
///   AppContainer dans `utsushi-audio` / `utsushi-analyze`, plantages Windows `0xC0000005`,
///   `0xC00000FD`, `0x40000015`, etc.) -> cause indéterminée `Failure::Exited(code)`.
fn classify_lost(awaiting_hello: bool, code: Option<u32>) -> Failure {
    let Some(code) = code else {
        return Failure::Lost;
    };
    if !awaiting_hello {
        return Failure::Exited(code);
    }
    match code {
        STATUS_DLL_NOT_FOUND | STATUS_ORDINAL_NOT_FOUND | STATUS_ENTRYPOINT_NOT_FOUND | 1 => {
            Failure::IncompatibleHandshake(Some(code))
        }
        code => Failure::Exited(code),
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Debug)]
struct IoChannels {
    events: Receiver<ReaderEvent>,
    inbox_overflow: Arc<AtomicBool>,
    outbox: SyncSender<Vec<u8>>,
}

fn start_io_threads(process: &OwnedHandle, from_child: File, to_child: File) -> Result<IoChannels, SpawnError> {
    start_io_threads_with(process, from_child, to_child, |name, f| thread::Builder::new().name(name.into()).spawn(f))
}

fn start_io_threads_with<F>(
    process: &OwnedHandle,
    from_child: File,
    to_child: File,
    mut spawn_thread: F,
) -> Result<IoChannels, SpawnError>
where
    F: FnMut(&'static str, Box<dyn FnOnce() + Send>) -> io::Result<thread::JoinHandle<()>>,
{
    let (events_tx, events) = mpsc::sync_channel(INBOX_LEN);
    let inbox_overflow = Arc::new(AtomicBool::new(false));
    let (outbox, outbox_rx) = mpsc::sync_channel(OUTBOX_LEN);
    let overflow_reader = Arc::clone(&inbox_overflow);

    if let Err(err) =
        spawn_thread("utsushi-child-read", Box::new(move || read_loop(from_child, events_tx, overflow_reader)))
    {
        drop(to_child);
        drop(outbox);
        drop(outbox_rx);
        drop(events);
        launch::terminate(process, KILL_WAIT_MS);
        return Err(SpawnError::LaunchFailed { stage: LaunchStage::Threads, code: err.raw_os_error() });
    }

    if let Err(err) = spawn_thread("utsushi-child-write", Box::new(move || write_loop(to_child, outbox_rx))) {
        drop(outbox);
        drop(events);
        launch::terminate(process, KILL_WAIT_MS);
        return Err(SpawnError::LaunchFailed { stage: LaunchStage::Threads, code: err.raw_os_error() });
    }

    Ok(IoChannels { events, inbox_overflow, outbox })
}

/// Vide au plus `INBOX_LEN` evenements de `events` avant d'appeler `lost()` sur deconnexion d'ecriture
/// pour conserver une cause annoncee (`Reported`) ou une trame invalide (`Ipc`). `wait == None` ne fait
/// que `try_recv` (variante `nowait`) ; `wait == Some(_)` verifie aussi l'echeance a chaque tour.
fn drain_pending_failure(
    events: &Receiver<ReaderEvent>,
    inbox_overflow: &AtomicBool,
    wait: Option<Duration>,
) -> Option<Failure> {
    let deadline = wait.map(|d| Instant::now() + d);
    for _ in 0..INBOX_LEN {
        if deadline.is_some_and(|until| Instant::now() >= until) {
            break;
        }
        let next = match deadline {
            None => events.try_recv().ok(),
            Some(until) => match events.try_recv() {
                Ok(ev) => Some(ev),
                Err(TryRecvError::Disconnected) => None,
                Err(TryRecvError::Empty) => {
                    let remaining = until.saturating_duration_since(Instant::now());
                    if remaining.is_zero() { None } else { events.recv_timeout(remaining).ok() }
                }
            },
        };
        let Some(event) = next else {
            return inbox_overflow.load(Ordering::Acquire).then_some(Failure::Ipc(IpcError::ReceiveQueueFull));
        };
        match event {
            ReaderEvent::Message(msg, _) => {
                if let Err(error) = msg.validate() {
                    return Some(Failure::Ipc(error));
                }
                if let Message::Error { code } = msg {
                    return Some(Failure::Reported(code));
                }
            }
            ReaderEvent::Broken(error) if !matches!(error, IpcError::Io(_)) => {
                return Some(Failure::Ipc(error));
            }
            ReaderEvent::Broken(_) | ReaderEvent::Eof => {
                return inbox_overflow.load(Ordering::Acquire).then_some(Failure::Ipc(IpcError::ReceiveQueueFull));
            }
        }
    }
    inbox_overflow.load(Ordering::Acquire).then_some(Failure::Ipc(IpcError::ReceiveQueueFull))
}

fn read_loop(pipe: File, events: SyncSender<ReaderEvent>, overflow: Arc<AtomicBool>) {
    let mut reader = BufReader::new(pipe);
    loop {
        let event = match read_message(&mut reader) {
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

fn write_loop(mut pipe: File, outbox: Receiver<Vec<u8>>) {
    use std::io::Write;
    while let Ok(frame) = outbox.recv() {
        if pipe.write_all(&frame).and_then(|()| pipe.flush()).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod memory_tests {
    use super::*;

    /// Critère 9.4 (ST.9, fermé par ST.10) : le fils de sous-titres a son plafond mémoire, comme le fils audio ; les fils vidéo
    /// n'en ont pas (le décodage matériel dépasse largement).
    #[test]
    fn given_every_peer_when_its_memory_limit_is_read_then_audio_and_subtitles_are_capped_and_video_children_are_not() {
        assert_eq!(memory_limit_of(Peer::Audio), Some(32 * 1024 * 1024));
        assert_eq!(memory_limit_of(Peer::AudioMeasure), Some(32 * 1024 * 1024));
        assert_eq!(memory_limit_of(Peer::Subtitles), Some(256 * 1024 * 1024));
        assert_eq!(memory_limit_of(Peer::Analyze), None);
        assert_eq!(memory_limit_of(Peer::Decode), None);
    }

    #[test]
    fn given_the_subtitle_limit_when_compared_with_the_ipc_budget_then_it_leaves_room_above_the_live_indexed_bytes() {
        // Le budget d'octets indexés vivants du décodeur PGS (32 Mio) et le texte d'un fichier (8 Mio) tiennent sous le plafond.
        const { assert!(SUBTITLE_MEMORY_LIMIT_BYTES >= 32 * 1024 * 1024 + 8 * 1024 * 1024) };
    }
}

#[cfg(test)]
mod supervision_tests {
    use std::process::{Command, Stdio};

    use utsushi_ipc::ErrorCode;

    use super::*;

    fn exited_process_handle() -> OwnedHandle {
        let mut child = Command::new("cmd.exe")
            .args(["/C", "exit", "0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("lancement cmd exit 0");
        let _ = child.wait();
        OwnedHandle::from(child)
    }

    fn make_child(
        peer: Peer,
        timeouts: Timeouts,
        events: Receiver<ReaderEvent>,
        outbox: SyncSender<Vec<u8>>,
        sent_hello_at: Option<Instant>,
    ) -> Child {
        let mut session = Session::new(peer);
        let mut watchdog = Watchdog::new(peer, timeouts);
        if let Some(at) = sent_hello_at {
            let hello = Message::Hello { role: Role::Main };
            session.send(&hello).expect("send Hello");
            watchdog.observe(Trigger::Sent(&hello), &session, at);
        }
        Child {
            process: exited_process_handle(),
            pid: 0,
            memory_job: None,
            session,
            watchdog,
            events,
            inbox_overflow: Arc::new(AtomicBool::new(false)),
            outbox,
            remote_file: None,
            failure: None,
            stopped: false,
            needs_exit_wait: false,
        }
    }

    fn make_demux_child(
        state: DemuxState,
        deadline: Option<(Instant, Failure)>,
        events: Receiver<ReaderEvent>,
        outbox: SyncSender<Vec<u8>>,
    ) -> DemuxChild {
        DemuxChild {
            process: exited_process_handle(),
            pid: 0,
            state,
            epoch: 1,
            deadline,
            timeouts: Timeouts::default(),
            events,
            inbox_overflow: Arc::new(AtomicBool::new(false)),
            outbox,
            remote_file: None,
            failure: None,
            stopped: false,
        }
    }

    // Defaut 1 (Child::send) : cause annoncee conservee quand outbox est deconnecte.
    #[test]
    fn given_reported_error_in_events_when_child_send_hits_disconnected_outbox_then_reported_is_returned() {
        let (events_tx, events_rx) = mpsc::sync_channel(INBOX_LEN);
        let (outbox_tx, outbox_rx) = mpsc::sync_channel(OUTBOX_LEN);
        drop(outbox_rx);

        let mut child = make_child(Peer::Decode, Timeouts::default(), events_rx, outbox_tx, Some(Instant::now()));
        child.session.receive(&Message::Hello { role: Role::Decode }).expect("receive Hello");

        events_tx.send(ReaderEvent::Message(Message::Error { code: ErrorCode::CorruptMedia }, Instant::now())).unwrap();
        events_tx.send(ReaderEvent::Eof).unwrap();

        let err = child.send(Message::Open { epoch: 1, file_handle: 1, start_us: 0 }).expect_err("outbox deconnecte");
        assert!(
            matches!(err, SendError::Dead(Failure::Reported(ErrorCode::CorruptMedia))),
            "Reported(CorruptMedia) attendu, recu {err:?}"
        );
        assert_eq!(child.failure(), Some(&Failure::Reported(ErrorCode::CorruptMedia)));
    }

    // Defaut 1 (Child::send_nowait) : cause annoncee conservee sans attente (try_recv seulement).
    #[test]
    fn given_reported_error_in_events_when_child_send_nowait_hits_disconnected_outbox_then_reported_without_waiting() {
        let (events_tx, events_rx) = mpsc::sync_channel(INBOX_LEN);
        let (outbox_tx, outbox_rx) = mpsc::sync_channel(OUTBOX_LEN);
        drop(outbox_rx);

        let mut child = make_child(Peer::Decode, Timeouts::default(), events_rx, outbox_tx, Some(Instant::now()));
        child.session.receive(&Message::Hello { role: Role::Decode }).expect("receive Hello");

        events_tx.send(ReaderEvent::Message(Message::Error { code: ErrorCode::CorruptMedia }, Instant::now())).unwrap();
        // On garde `events_tx` vivant pour verifier que `send_nowait` n'attend pas EXIT_WAIT_MS.
        let started = Instant::now();
        let err =
            child.send_nowait(Message::Open { epoch: 1, file_handle: 1, start_us: 0 }).expect_err("outbox deconnecte");
        let elapsed = started.elapsed();
        drop(events_tx);

        assert!(
            matches!(err, SendError::Dead(Failure::Reported(ErrorCode::CorruptMedia))),
            "Reported(CorruptMedia) attendu, recu {err:?}"
        );
        assert!(elapsed < Duration::from_millis(200), "send_nowait ne doit pas attendre, mesure {elapsed:?}");
    }

    // Defaut 1 (Child::send) : trame invalide conservee quand outbox est deconnecte.
    #[test]
    fn given_broken_frame_in_events_when_child_send_hits_disconnected_outbox_then_ipc_failure_is_returned() {
        let (events_tx, events_rx) = mpsc::sync_channel(INBOX_LEN);
        let (outbox_tx, outbox_rx) = mpsc::sync_channel(OUTBOX_LEN);
        drop(outbox_rx);

        let mut child = make_child(Peer::Decode, Timeouts::default(), events_rx, outbox_tx, Some(Instant::now()));
        child.session.receive(&Message::Hello { role: Role::Decode }).expect("receive Hello");

        events_tx.send(ReaderEvent::Broken(IpcError::Truncated)).unwrap();

        let err = child.send(Message::Open { epoch: 1, file_handle: 1, start_us: 0 }).expect_err("outbox deconnecte");
        assert!(
            matches!(err, SendError::Dead(Failure::Ipc(IpcError::Truncated))),
            "Ipc(Truncated) attendu, recu {err:?}"
        );
    }

    // Defaut 1 (DemuxChild::send_raw) : cause annoncee conservee quand outbox est deconnecte.
    #[test]
    fn given_reported_error_in_events_when_demux_send_hits_disconnected_outbox_then_reported_is_returned() {
        let (events_tx, events_rx) = mpsc::sync_channel(INBOX_LEN);
        let (outbox_tx, outbox_rx) = mpsc::sync_channel(OUTBOX_LEN);
        drop(outbox_rx);

        let mut child = make_demux_child(DemuxState::Streaming, None, events_rx, outbox_tx);
        events_tx.send(ReaderEvent::Message(Message::Error { code: ErrorCode::CorruptMedia }, Instant::now())).unwrap();
        events_tx.send(ReaderEvent::Eof).unwrap();

        let err = child.seek(2, SeekMode::Precise, 0).expect_err("outbox deconnecte");
        assert!(
            matches!(err, SendError::Dead(Failure::Reported(ErrorCode::CorruptMedia))),
            "Reported(CorruptMedia) attendu sur DemuxChild, recu {err:?}"
        );
        assert_eq!(child.failure(), Some(&Failure::Reported(ErrorCode::CorruptMedia)));
    }

    // Defaut 2 (Child) : appelant en retard, reponse arrivee a l'heure -> fils vivant, message delivre.
    #[test]
    fn given_hello_received_before_deadline_when_child_next_event_called_late_then_delivers_hello() {
        let (events_tx, events_rx) = mpsc::sync_channel(INBOX_LEN);
        let (outbox_tx, _outbox_rx) = mpsc::sync_channel(OUTBOX_LEN);
        let timeouts = Timeouts { handshake: Duration::from_millis(100), ..Timeouts::default() };

        let t0 = Instant::now();
        let mut child = make_child(Peer::Decode, timeouts, events_rx, outbox_tx, Some(t0));
        // Recu a t0 + 30 ms (avant echeance t0 + 100 ms).
        events_tx
            .send(ReaderEvent::Message(Message::Hello { role: Role::Decode }, t0 + Duration::from_millis(30)))
            .unwrap();
        // L'appelant tarde au-dela de l'echeance (150 ms > 100 ms).
        std::thread::sleep(Duration::from_millis(150));

        assert_eq!(
            child.next_event(Duration::from_millis(50)),
            Some(Event::Message(Message::Hello { role: Role::Decode }))
        );
        assert!(child.is_running());
    }

    // Defaut 2 (Child) : reponse arrivee apres l'echeance -> HandshakeTimeout, fils tue.
    #[test]
    fn given_hello_received_after_deadline_when_child_next_event_called_then_handshake_timeout() {
        let (events_tx, events_rx) = mpsc::sync_channel(INBOX_LEN);
        let (outbox_tx, _outbox_rx) = mpsc::sync_channel(OUTBOX_LEN);
        let timeouts = Timeouts { handshake: Duration::from_millis(100), ..Timeouts::default() };

        let t0 = Instant::now();
        let mut child = make_child(Peer::Decode, timeouts, events_rx, outbox_tx, Some(t0));
        // Recu a t0 + 120 ms (apres echeance t0 + 100 ms).
        events_tx
            .send(ReaderEvent::Message(Message::Hello { role: Role::Decode }, t0 + Duration::from_millis(120)))
            .unwrap();

        assert_eq!(child.next_event(Duration::from_millis(50)), Some(Event::Failed(Failure::HandshakeTimeout)));
        assert!(!child.is_running());
    }

    // Defaut 2 (DemuxChild) : appelant en retard, reponse arrivee a l'heure -> fils vivant, message delivre.
    #[test]
    fn given_hello_received_before_deadline_when_demux_next_event_called_late_then_delivers_hello() {
        let (events_tx, events_rx) = mpsc::sync_channel(INBOX_LEN);
        let (outbox_tx, _outbox_rx) = mpsc::sync_channel(OUTBOX_LEN);

        let t0 = Instant::now();
        let deadline = Some((t0 + Duration::from_millis(100), Failure::HandshakeTimeout));
        let mut child = make_demux_child(DemuxState::AwaitHello, deadline, events_rx, outbox_tx);
        // Recu a t0 + 30 ms (avant echeance t0 + 100 ms).
        events_tx
            .send(ReaderEvent::Message(Message::Hello { role: Role::Analyze }, t0 + Duration::from_millis(30)))
            .unwrap();
        // L'appelant tarde au-dela de l'echeance.
        std::thread::sleep(Duration::from_millis(150));

        assert_eq!(
            child.next_event(Duration::from_millis(50)),
            Some(Event::Message(Message::Hello { role: Role::Analyze }))
        );
        assert!(child.is_running());
    }

    // Defaut 2 (DemuxChild) : reponse arrivee apres l'echeance -> HandshakeTimeout, fils tue.
    #[test]
    fn given_hello_received_after_deadline_when_demux_next_event_called_then_handshake_timeout() {
        let (events_tx, events_rx) = mpsc::sync_channel(INBOX_LEN);
        let (outbox_tx, _outbox_rx) = mpsc::sync_channel(OUTBOX_LEN);

        let t0 = Instant::now();
        let deadline = Some((t0 + Duration::from_millis(100), Failure::HandshakeTimeout));
        let mut child = make_demux_child(DemuxState::AwaitHello, deadline, events_rx, outbox_tx);
        // Recu a t0 + 120 ms (apres echeance t0 + 100 ms).
        events_tx
            .send(ReaderEvent::Message(Message::Hello { role: Role::Analyze }, t0 + Duration::from_millis(120)))
            .unwrap();

        assert_eq!(child.next_event(Duration::from_millis(50)), Some(Event::Failed(Failure::HandshakeTimeout)));
        assert!(!child.is_running());
    }

    // Defaut 1 (DemuxChild::send_raw) : trame invalide conservee quand outbox est deconnecte.
    #[test]
    fn given_broken_frame_in_events_when_demux_send_hits_disconnected_outbox_then_ipc_failure_is_returned() {
        let (events_tx, events_rx) = mpsc::sync_channel(INBOX_LEN);
        let (outbox_tx, outbox_rx) = mpsc::sync_channel(OUTBOX_LEN);
        drop(outbox_rx);

        let mut child = make_demux_child(DemuxState::Streaming, None, events_rx, outbox_tx);
        events_tx.send(ReaderEvent::Broken(IpcError::Truncated)).unwrap();

        let err = child.seek(2, SeekMode::Precise, 0).expect_err("outbox deconnecte");
        assert!(
            matches!(err, SendError::Dead(Failure::Ipc(IpcError::Truncated))),
            "Ipc(Truncated) attendu sur DemuxChild, recu {err:?}"
        );
    }

    fn spawn_idle_os_process() -> (OwnedHandle, File, File) {
        let mut child = Command::new("cmd.exe")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("lancement cmd.exe");
        let to_child = File::from(OwnedHandle::from(child.stdin.take().expect("stdin")));
        let from_child = File::from(OwnedHandle::from(child.stdout.take().expect("stdout")));
        let process = OwnedHandle::from(child);
        (process, from_child, to_child)
    }

    // Defaut 3 : refus du systeme au demarrage du fil lecteur -> erreur typee, processus fils tue, sans panique.
    #[test]
    fn given_reader_thread_spawn_failure_when_starting_io_threads_then_returns_typed_error_and_kills_child() {
        let (process, from_child, to_child) = spawn_idle_os_process();
        assert!(!launch::wait_exited(&process, 0), "le processus temoin doit etre vivant avant le test");

        let err =
            start_io_threads_with(&process, from_child, to_child, |_name, _f| Err(io::Error::from_raw_os_error(8)))
                .expect_err("echec de creation du fil lecteur attendu");

        assert_eq!(err, SpawnError::LaunchFailed { stage: LaunchStage::Threads, code: Some(8) });
        assert!(launch::wait_exited(&process, 0), "le processus fils doit etre tue en cas d'echec de fil");
    }

    // Defaut 3 : refus du systeme au demarrage du fil ecrivain -> erreur typee, fils tue, fil lecteur termine.
    #[test]
    fn given_writer_thread_spawn_failure_when_starting_io_threads_then_returns_typed_error_kills_child_and_stops_reader()
     {
        let (process, from_child, to_child) = spawn_idle_os_process();
        assert!(!launch::wait_exited(&process, 0), "le processus temoin doit etre vivant avant le test");

        let mut reader_handle: Option<thread::JoinHandle<()>> = None;
        let mut calls = 0usize;
        let err = start_io_threads_with(&process, from_child, to_child, |name, f| {
            calls += 1;
            if calls == 1 {
                let h = thread::Builder::new().name(name.into()).spawn(f)?;
                // On garde le handle du vrai fil lecteur pour verifier sa fin propre sans blocage.
                let dummy = thread::Builder::new().spawn(|| {})?;
                reader_handle = Some(h);
                Ok(dummy)
            } else {
                Err(io::Error::from_raw_os_error(8))
            }
        })
        .expect_err("echec de creation du fil ecrivain attendu");

        assert_eq!(err, SpawnError::LaunchFailed { stage: LaunchStage::Threads, code: Some(8) });
        assert!(launch::wait_exited(&process, 0), "le processus fils doit etre tue en cas d'echec du 2e fil");
        reader_handle.expect("fil lecteur demarre").join().expect("le fil lecteur doit se terminer proprement");
    }

    // Constat T2 : drainage borne a INBOX_LEN et echeance verifiee a chaque tour sur flux continu.
    #[test]
    fn given_continuous_event_stream_when_draining_pending_failure_then_stops_at_inbox_cap_and_deadline() {
        let overflow = AtomicBool::new(false);

        // 1. Mode nowait : s'arrete au plafond INBOX_LEN sans consommer au-dela.
        let (events_tx, events_rx) = mpsc::sync_channel(INBOX_LEN + 2);
        for _ in 0..INBOX_LEN {
            events_tx.send(ReaderEvent::Message(Message::Hello { role: Role::Decode }, Instant::now())).unwrap();
        }
        events_tx.send(ReaderEvent::Message(Message::Error { code: ErrorCode::CorruptMedia }, Instant::now())).unwrap();
        assert_eq!(
            drain_pending_failure(&events_rx, &overflow, None),
            None,
            "nowait doit s'arreter au plafond INBOX_LEN"
        );
        assert!(events_rx.try_recv().is_ok(), "l'evenement au-dela de INBOX_LEN doit rester dans la file");
        drop(events_tx);

        // 2. Mode bloquant : s'arrete au plafond INBOX_LEN sans attendre l'echeance.
        let (events_tx, events_rx) = mpsc::sync_channel(INBOX_LEN + 2);
        for _ in 0..INBOX_LEN {
            events_tx.send(ReaderEvent::Message(Message::Hello { role: Role::Decode }, Instant::now())).unwrap();
        }
        events_tx.send(ReaderEvent::Message(Message::Error { code: ErrorCode::CorruptMedia }, Instant::now())).unwrap();
        let started = Instant::now();
        assert_eq!(
            drain_pending_failure(&events_rx, &overflow, Some(Duration::from_millis(500))),
            None,
            "le drainage bloquant doit s'arreter au plafond INBOX_LEN"
        );
        assert!(started.elapsed() < Duration::from_millis(200), "le drainage borne ne doit pas attendre l'echeance");
        assert!(events_rx.try_recv().is_ok(), "l'evenement au-dela de INBOX_LEN doit rester dans la file");
        drop(events_tx);

        // 3. Mode bloquant : echeance deja atteinte verifiee a chaque tour meme sur file non vide.
        let (events_tx, events_rx) = mpsc::sync_channel(INBOX_LEN);
        events_tx.send(ReaderEvent::Message(Message::Error { code: ErrorCode::CorruptMedia }, Instant::now())).unwrap();
        assert_eq!(
            drain_pending_failure(&events_rx, &overflow, Some(Duration::ZERO)),
            None,
            "l'echeance doit etre verifiee a chaque tour meme si la file n'est pas vide"
        );
        assert!(events_rx.try_recv().is_ok(), "aucun evenement ne doit etre consomme apres l'echeance");
        drop(events_tx);
    }

    // Constat T2 : file vide -> None sans bloquer en nowait, deconnexion et echeance bornee en bloquant.
    #[test]
    fn given_empty_event_queue_when_draining_pending_failure_then_returns_none_with_bounded_wait() {
        let overflow = AtomicBool::new(false);

        // 1. Mode nowait sur file vide connectee : retourne None immediatement.
        let (_events_tx, events_rx) = mpsc::sync_channel::<ReaderEvent>(INBOX_LEN);
        let started = Instant::now();
        assert_eq!(drain_pending_failure(&events_rx, &overflow, None), None);
        assert!(started.elapsed() < Duration::from_millis(100), "nowait sur file vide ne doit pas bloquer");

        // 2. Mode bloquant sur file vide deconnectee : retourne None sans attendre l'echeance.
        let (events_tx, events_rx) = mpsc::sync_channel::<ReaderEvent>(INBOX_LEN);
        drop(events_tx);
        let started = Instant::now();
        assert_eq!(drain_pending_failure(&events_rx, &overflow, Some(Duration::from_millis(500))), None);
        assert!(started.elapsed() < Duration::from_millis(100), "une file deconnectee ne doit pas attendre l'echeance");

        // 3. Mode bloquant sur file vide connectee : attend jusqu'a l'echeance bornee puis retourne None.
        let (_events_tx, events_rx) = mpsc::sync_channel::<ReaderEvent>(INBOX_LEN);
        let started = Instant::now();
        assert_eq!(drain_pending_failure(&events_rx, &overflow, Some(Duration::from_millis(40))), None);
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(30) && elapsed < Duration::from_millis(250),
            "attente bornee attendue autour de 40 ms, mesure {elapsed:?}"
        );
    }

    fn exited_process_handle_with_code(code: u32) -> OwnedHandle {
        let mut child = Command::new("cmd.exe")
            .args(["/C", "exit", &(code as i32).to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("lancement cmd exit <code>");
        let _ = child.wait();
        OwnedHandle::from(child)
    }

    fn make_child_with_process(process: OwnedHandle, after_hello: bool) -> Child {
        let (_events_tx, events_rx) = mpsc::sync_channel(INBOX_LEN);
        let (outbox_tx, _outbox_rx) = mpsc::sync_channel(OUTBOX_LEN);
        let mut child = make_child(Peer::Decode, Timeouts::default(), events_rx, outbox_tx, Some(Instant::now()));
        child.process = process;
        if after_hello {
            child.session.receive(&Message::Hello { role: Role::Decode }).expect("receive Hello");
        }
        child
    }

    fn make_demux_child_with_process(process: OwnedHandle, state: DemuxState) -> DemuxChild {
        let (_events_tx, events_rx) = mpsc::sync_channel(INBOX_LEN);
        let (outbox_tx, _outbox_rx) = mpsc::sync_channel(OUTBOX_LEN);
        let mut child = make_demux_child(state, None, events_rx, outbox_tx);
        child.process = process;
        child
    }

    // GIVEN un fils arrete avant Hello avec STATUS_DLL_NOT_FOUND (0xC0000135)
    // WHEN lost() / lost_nowait() / DemuxChild::lost() le classe
    // THEN IncompatibleHandshake(Some(0xC0000135)) ("composant incompatible").
    #[test]
    fn given_dll_not_found_before_hello_when_lost_then_incompatible_handshake() {
        const CODE: u32 = 0xC000_0135;
        let mut child = make_child_with_process(exited_process_handle_with_code(CODE), false);
        let failure = child.lost();
        assert_eq!(failure, Failure::IncompatibleHandshake(Some(CODE)));
        assert!(failure.is_incompatible());
        assert!(failure.user_message().contains("incompatible"));

        let mut child_nowait = make_child_with_process(exited_process_handle_with_code(CODE), false);
        assert_eq!(child_nowait.lost_nowait(), Failure::IncompatibleHandshake(Some(CODE)));

        let mut demux = make_demux_child_with_process(exited_process_handle_with_code(CODE), DemuxState::AwaitHello);
        assert_eq!(demux.lost(), Failure::IncompatibleHandshake(Some(CODE)));
    }

    // GIVEN un fils arrete avant Hello avec STATUS_ORDINAL_NOT_FOUND (0xC0000138)
    // WHEN lost() / lost_nowait() le classe
    // THEN IncompatibleHandshake(Some(0xC0000138)) ("composant incompatible").
    #[test]
    fn given_ordinal_not_found_before_hello_when_lost_then_incompatible_handshake() {
        const CODE: u32 = 0xC000_0138;
        let mut child = make_child_with_process(exited_process_handle_with_code(CODE), false);
        let failure = child.lost();
        assert_eq!(failure, Failure::IncompatibleHandshake(Some(CODE)));
        assert!(failure.is_incompatible());

        let mut child_nowait = make_child_with_process(exited_process_handle_with_code(CODE), false);
        assert_eq!(child_nowait.lost_nowait(), Failure::IncompatibleHandshake(Some(CODE)));
    }

    // GIVEN un fils arrete avant Hello avec STATUS_ENTRYPOINT_NOT_FOUND (0xC0000139)
    // WHEN lost() / lost_nowait() / DemuxChild::lost() le classe
    // THEN IncompatibleHandshake(Some(0xC0000139)) ("composant incompatible").
    #[test]
    fn given_entrypoint_not_found_before_hello_when_lost_then_incompatible_handshake() {
        const CODE: u32 = 0xC000_0139;
        let mut child = make_child_with_process(exited_process_handle_with_code(CODE), false);
        let failure = child.lost();
        assert_eq!(failure, Failure::IncompatibleHandshake(Some(CODE)));
        assert!(failure.is_incompatible());
        assert!(failure.user_message().contains("incompatible"));

        let mut child_nowait = make_child_with_process(exited_process_handle_with_code(CODE), false);
        assert_eq!(child_nowait.lost_nowait(), Failure::IncompatibleHandshake(Some(CODE)));

        let mut demux = make_demux_child_with_process(exited_process_handle_with_code(CODE), DemuxState::AwaitHello);
        assert_eq!(demux.lost(), Failure::IncompatibleHandshake(Some(CODE)));
    }

    // GIVEN un fils arrete avant Hello avec STATUS_ACCESS_VIOLATION (0xC0000005)
    // WHEN lost() / lost_nowait() / DemuxChild::lost() le classe
    // THEN Exited(0xC0000005) ("s'est arrete de facon inattendue"), jamais composant incompatible.
    #[test]
    fn given_access_violation_before_hello_when_lost_then_exited_crash() {
        const CODE: u32 = 0xC000_0005;
        let mut child = make_child_with_process(exited_process_handle_with_code(CODE), false);
        let failure = child.lost();
        assert_eq!(failure, Failure::Exited(CODE));
        assert!(!failure.is_incompatible());
        assert!(failure.user_message().contains("inattendue"));

        let mut child_nowait = make_child_with_process(exited_process_handle_with_code(CODE), false);
        assert_eq!(child_nowait.lost_nowait(), Failure::Exited(CODE));

        let mut demux = make_demux_child_with_process(exited_process_handle_with_code(CODE), DemuxState::AwaitHello);
        assert_eq!(demux.lost(), Failure::Exited(CODE));
    }

    // GIVEN un fils arrete avant Hello avec STATUS_STACK_OVERFLOW (0xC00000FD) et autres codes de plantage
    // WHEN lost() / lost_nowait() le classe
    // THEN Exited(code) ("s'est arrete de facon inattendue").
    #[test]
    fn given_stack_overflow_and_other_crashes_before_hello_when_lost_then_exited_crash() {
        for code in [0xC000_00FDu32, 0xC000_0409, 0x8000_0003, 0x4000_0015] {
            let mut child = make_child_with_process(exited_process_handle_with_code(code), false);
            let failure = child.lost();
            assert_eq!(failure, Failure::Exited(code), "code {code:#010x} attendu en Exited");
            assert!(!failure.is_incompatible());
            assert!(failure.user_message().contains("inattendue"));

            let mut child_nowait = make_child_with_process(exited_process_handle_with_code(code), false);
            assert_eq!(child_nowait.lost_nowait(), Failure::Exited(code), "nowait code {code:#010x}");
        }
    }

    // GIVEN un fils arrete avant Hello avec le code 2 (erreur d'usage)
    // WHEN lost() / lost_nowait() le classe
    // THEN Exited(2) est conserve.
    #[test]
    fn given_exit_code_2_before_hello_when_lost_then_exited_2_preserved() {
        let mut child = make_child_with_process(exited_process_handle_with_code(2), false);
        let failure = child.lost();
        assert_eq!(failure, Failure::Exited(2));
        assert!(!failure.is_incompatible());

        let mut child_nowait = make_child_with_process(exited_process_handle_with_code(2), false);
        assert_eq!(child_nowait.lost_nowait(), Failure::Exited(2));

        let mut demux = make_demux_child_with_process(exited_process_handle_with_code(2), DemuxState::AwaitHello);
        assert_eq!(demux.lost(), Failure::Exited(2));
    }

    // GIVEN un fils arrete avant Hello avec le code 3 (refus de confinement ou tube herite invalide)
    // WHEN lost() / lost_nowait() / DemuxChild::lost() le classe
    // THEN Exited(3) ("s'est arrete de facon inattendue"), jamais IncompatibleHandshake.
    #[test]
    fn given_exit_code_3_before_hello_when_lost_then_exited_3() {
        let mut child = make_child_with_process(exited_process_handle_with_code(3), false);
        let failure = child.lost();
        assert_eq!(failure, Failure::Exited(3));
        assert!(!failure.is_incompatible());
        assert!(failure.user_message().contains("inattendue"));

        let mut child_nowait = make_child_with_process(exited_process_handle_with_code(3), false);
        assert_eq!(child_nowait.lost_nowait(), Failure::Exited(3));

        let mut demux = make_demux_child_with_process(exited_process_handle_with_code(3), DemuxState::AwaitHello);
        assert_eq!(demux.lost(), Failure::Exited(3));
    }

    // GIVEN un fils encore vivant avant Hello (code de sortie indisponible)
    // WHEN lost_nowait() / lost() le classe
    // THEN Failure::Lost (jamais IncompatibleHandshake(None)) et le processus est tue.
    #[test]
    fn given_live_child_without_exit_code_before_hello_when_lost_then_returns_lost() {
        let (process, _from_child, _to_child) = spawn_idle_os_process();
        let mut child = make_child_with_process(process, false);
        let failure = child.lost_nowait();
        assert_eq!(failure, Failure::Lost);
        assert!(!failure.is_incompatible());
        assert!(failure.user_message().contains("inattendue"));
        child.stop();
    }

    // GIVEN un fils arrete APRES Hello avec STATUS_DLL_NOT_FOUND (0xC0000135)
    // WHEN lost() / lost_nowait() / DemuxChild::lost() le classe
    // THEN Exited(0xC0000135) (apres Hello, ce n'est plus une incompatibilite de poignee de main).
    #[test]
    fn given_dll_not_found_after_hello_when_lost_then_exited() {
        const CODE: u32 = 0xC000_0135;
        let mut child = make_child_with_process(exited_process_handle_with_code(CODE), true);
        let failure = child.lost();
        assert_eq!(failure, Failure::Exited(CODE));
        assert!(!failure.is_incompatible());

        let mut child_nowait = make_child_with_process(exited_process_handle_with_code(CODE), true);
        assert_eq!(child_nowait.lost_nowait(), Failure::Exited(CODE));

        let mut demux = make_demux_child_with_process(exited_process_handle_with_code(CODE), DemuxState::Idle);
        assert_eq!(demux.lost(), Failure::Exited(CODE));
    }

    // Constat 1 + 2 (API publique) : avant Hello, les codes ambigus (0, 4, 42) remontent Exited(code)
    // via Child::next_event et DemuxChild::next_event, jamais IncompatibleHandshake.
    #[test]
    fn given_ambiguous_exit_codes_before_hello_when_next_event_disconnected_then_exited() {
        for code in [0u32, 4, 42] {
            let (events_tx, events_rx) = mpsc::sync_channel(INBOX_LEN);
            let (outbox_tx, _outbox_rx) = mpsc::sync_channel(OUTBOX_LEN);
            drop(events_tx);
            let mut child = make_child(Peer::Audio, Timeouts::default(), events_rx, outbox_tx, Some(Instant::now()));
            child.process = exited_process_handle_with_code(code);

            let event = child.next_event(Duration::from_millis(50));
            assert_eq!(
                event,
                Some(Event::Failed(Failure::Exited(code))),
                "code {code} avant Hello doit rendre Exited({code}) via next_event"
            );
            assert!(!child.is_running());
            assert!(!child.failure().unwrap().is_incompatible());
            assert!(child.failure().unwrap().user_message().contains("inattendue"));

            let (events_tx, events_rx) = mpsc::sync_channel(INBOX_LEN);
            let (outbox_tx, _outbox_rx) = mpsc::sync_channel(OUTBOX_LEN);
            drop(events_tx);
            let mut demux = make_demux_child(DemuxState::AwaitHello, None, events_rx, outbox_tx);
            demux.process = exited_process_handle_with_code(code);

            let event = demux.next_event(Duration::from_millis(50));
            assert_eq!(
                event,
                Some(Event::Failed(Failure::Exited(code))),
                "code {code} avant Hello sur DemuxChild doit rendre Exited({code})"
            );
            assert!(!demux.is_running());
        }
    }

    // Constat 2 (API publique + arret effectif) : fils vivant avant Hello dont le canal se deconnecte ->
    // Child::next_event retourne Failure::Lost et tue effectivement le processus OS.
    #[test]
    fn given_live_child_before_hello_when_next_event_disconnected_then_returns_lost_and_kills_process() {
        let (process, _from_child, _to_child) = spawn_idle_os_process();
        assert!(!launch::wait_exited(&process, 0), "le processus temoin doit etre vivant avant le test");
        let (events_tx, events_rx) = mpsc::sync_channel(INBOX_LEN);
        let (outbox_tx, _outbox_rx) = mpsc::sync_channel(OUTBOX_LEN);
        drop(events_tx);
        let mut child = make_child(Peer::Decode, Timeouts::default(), events_rx, outbox_tx, Some(Instant::now()));
        child.process = process;

        let event = child.next_event(Duration::from_secs(2));
        assert_eq!(event, Some(Event::Failed(Failure::Lost)));
        assert!(!child.is_running());
        assert!(!child.failure().unwrap().is_incompatible());
        assert!(
            child.wait_exited(Duration::ZERO),
            "le processus fils vivant doit etre effectivement arrete apres lost()"
        );
    }

    // Constat 2 (API publique send / send_nowait + arret effectif) : outbox deconnectee sur fils vivant
    // ou arrete avec code 4.
    #[test]
    fn given_disconnected_outbox_when_send_and_send_nowait_called_then_classifies_and_stops_process() {
        // 1. Fils vivant via Child::send : retourne Dead(Failure::Lost) et arrete le processus.
        let (process, _from_child, _to_child) = spawn_idle_os_process();
        let (events_tx, events_rx) = mpsc::sync_channel(INBOX_LEN);
        let (outbox_tx, outbox_rx) = mpsc::sync_channel(OUTBOX_LEN);
        drop(events_tx);
        drop(outbox_rx);
        let mut child = make_child(Peer::Decode, Timeouts::default(), events_rx, outbox_tx, Some(Instant::now()));
        child.process = process;
        child.session.receive(&Message::Hello { role: Role::Decode }).expect("receive Hello");

        let err = child.send(Message::Open { epoch: 1, file_handle: 1, start_us: 0 }).expect_err("outbox deconnectee");
        assert!(matches!(err, SendError::Dead(Failure::Lost)), "Lost attendu, recu {err:?}");
        assert!(!child.is_running());
        assert!(child.wait_exited(Duration::ZERO), "Child::send doit avoir effectivement arrete le processus");

        // 2. Fils vivant via Child::send_nowait : retourne Dead(Failure::Lost) sans bloquer et tue le processus avant stop().
        let (process, _from_child, _to_child) = spawn_idle_os_process();
        let (_events_tx, events_rx) = mpsc::sync_channel(INBOX_LEN);
        let (outbox_tx, outbox_rx) = mpsc::sync_channel(OUTBOX_LEN);
        drop(outbox_rx);
        let mut child = make_child(Peer::Decode, Timeouts::default(), events_rx, outbox_tx, Some(Instant::now()));
        child.process = process;
        child.session.receive(&Message::Hello { role: Role::Decode }).expect("receive Hello");

        let started = Instant::now();
        let err =
            child.send_nowait(Message::Open { epoch: 1, file_handle: 1, start_us: 0 }).expect_err("outbox deconnectee");
        let elapsed = started.elapsed();
        assert!(matches!(err, SendError::Dead(Failure::Lost)), "Lost attendu sur send_nowait, recu {err:?}");
        assert!(
            elapsed < Duration::from_millis(u64::from(EXIT_WAIT_MS)),
            "send_nowait doit retourner immediatement (< {EXIT_WAIT_MS} ms), mesure {elapsed:?}"
        );
        assert!(!child.is_running());
        assert!(
            child.wait_exited(Duration::from_secs(2)),
            "send_nowait (lost_nowait) doit avoir tue le processus AVANT stop()"
        );
        child.stop();

        // 3. Fils sorti avec code 4 via Child::send et Child::send_nowait : retourne Dead(Failure::Exited(4)).
        for nowait in [false, true] {
            let (events_tx, events_rx) = mpsc::sync_channel(INBOX_LEN);
            let (outbox_tx, outbox_rx) = mpsc::sync_channel(OUTBOX_LEN);
            drop(events_tx);
            drop(outbox_rx);
            let mut child = make_child(Peer::Audio, Timeouts::default(), events_rx, outbox_tx, Some(Instant::now()));
            child.process = exited_process_handle_with_code(4);
            child.session.receive(&Message::Hello { role: Role::Audio }).expect("receive Hello");

            let msg = Message::Open { epoch: 1, file_handle: 1, start_us: 0 };
            let err = if nowait { child.send_nowait(msg) } else { child.send(msg) }.expect_err("outbox deconnectee");
            assert!(
                matches!(err, SendError::Dead(Failure::Exited(4))),
                "Exited(4) attendu (nowait={nowait}), recu {err:?}"
            );
        }
    }

    // Constat 2 (envoi initial de Hello, handshake_done = false) : outbox deconnectee avant Hello
    // sur Child::send et Child::send_nowait pour un fils vivant (-> Lost + processus tue avant stop())
    // et pour un fils sorti avec le code 4 ou 3 (-> Exited(code), jamais IncompatibleHandshake).
    #[test]
    fn given_disconnected_outbox_before_hello_when_send_and_send_nowait_called_then_classifies_and_stops_process() {
        // 1. Fils vivant avant Hello via Child::send : Dead(Failure::Lost) et arret effectif avant stop().
        let (process, _from_child, _to_child) = spawn_idle_os_process();
        let (events_tx, events_rx) = mpsc::sync_channel(INBOX_LEN);
        let (outbox_tx, outbox_rx) = mpsc::sync_channel(OUTBOX_LEN);
        drop(events_tx);
        drop(outbox_rx);
        let mut child = make_child(Peer::Decode, Timeouts::default(), events_rx, outbox_tx, None);
        child.process = process;

        let err = child.send(Message::Hello { role: Role::Main }).expect_err("outbox deconnectee avant Hello");
        assert!(matches!(err, SendError::Dead(Failure::Lost)), "Lost attendu avant Hello sur send, recu {err:?}");
        assert!(!child.is_running());
        assert!(
            child.wait_exited(Duration::from_secs(2)),
            "Child::send avant Hello doit avoir tue le processus AVANT stop()"
        );
        child.stop();

        // 2. Fils vivant avant Hello via Child::send_nowait : retourne immediatement (< EXIT_WAIT_MS),
        // Dead(Failure::Lost) et processus effectivement tue AVANT stop().
        let (process, _from_child, _to_child) = spawn_idle_os_process();
        let (_events_tx, events_rx) = mpsc::sync_channel(INBOX_LEN);
        let (outbox_tx, outbox_rx) = mpsc::sync_channel(OUTBOX_LEN);
        drop(outbox_rx);
        let mut child = make_child(Peer::Decode, Timeouts::default(), events_rx, outbox_tx, None);
        child.process = process;

        let started = Instant::now();
        let err = child.send_nowait(Message::Hello { role: Role::Main }).expect_err("outbox deconnectee avant Hello");
        let elapsed = started.elapsed();
        assert!(
            matches!(err, SendError::Dead(Failure::Lost)),
            "Lost attendu avant Hello sur send_nowait, recu {err:?}"
        );
        assert!(
            elapsed < Duration::from_millis(u64::from(EXIT_WAIT_MS)),
            "send_nowait avant Hello doit retourner immediatement (< {EXIT_WAIT_MS} ms), mesure {elapsed:?}"
        );
        assert!(!child.is_running());
        assert!(
            child.wait_exited(Duration::from_secs(2)),
            "Child::send_nowait avant Hello (lost_nowait) doit avoir tue le processus AVANT stop()"
        );
        child.stop();

        // 3. Fils sorti avec code 4 ou 3 avant Hello via Child::send et Child::send_nowait :
        // doit retourner Dead(Failure::Exited(code)) et jamais IncompatibleHandshake.
        for code in [4u32, 3] {
            for nowait in [false, true] {
                let (events_tx, events_rx) = mpsc::sync_channel(INBOX_LEN);
                let (outbox_tx, outbox_rx) = mpsc::sync_channel(OUTBOX_LEN);
                drop(events_tx);
                drop(outbox_rx);
                let mut child = make_child(Peer::Audio, Timeouts::default(), events_rx, outbox_tx, None);
                child.process = exited_process_handle_with_code(code);

                let started = Instant::now();
                let msg = Message::Hello { role: Role::Main };
                let err = if nowait { child.send_nowait(msg) } else { child.send(msg) }
                    .expect_err("outbox deconnectee avant Hello");
                let elapsed = started.elapsed();
                assert!(
                    matches!(err, SendError::Dead(Failure::Exited(c)) if c == code),
                    "Exited({code}) attendu avant Hello (nowait={nowait}), recu {err:?}"
                );
                if nowait {
                    assert!(
                        elapsed < Duration::from_millis(u64::from(EXIT_WAIT_MS)),
                        "send_nowait code {code} avant Hello doit retourner immediatement (< {EXIT_WAIT_MS} ms), mesure {elapsed:?}"
                    );
                }
                assert!(!child.is_running());
                assert!(
                    child.wait_exited(Duration::from_secs(2)),
                    "le processus code {code} avant Hello doit etre arrete AVANT stop()"
                );
                child.stop();
            }
        }
    }
}
