//! Moteur de lecture sur macOS : un fil d'exécution qui possède les processus fils, le rendu et le déroulé d'une lecture.
//! Il ne connaît ni la fenêtre ni le clavier : l'interface lui envoie des [`Command`] et reçoit des [`Event`].
//!
//! `Open` : le principal ouvre le fichier et le remet, en lecture seule, au fils d'analyse, qui le sonde (sonde
//! revalidée, C19) puis envoie ses paquets directement au fils de décodage. Celui-ci annonce son pool, puis ses images,
//! présentées selon leur heure. Toute faute devient **une** erreur lisible, et le moteur reste prêt pour un autre fichier
//! (C8). Le son a son propre fils et son propre fil d'exécution ; tant qu'il joue, l'image suit son horloge.

use std::collections::VecDeque;
use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use utsushi_ipc::limits::MAX_POSITION_US;
use utsushi_ipc::{ChapterInfo, Message, PoolInit, ProbeInfo, SeekMode};
use utsushi_process::{
    Child, ChildRole, ChildSpec, DemuxChild, Event as ChildEvent, Failure, Launcher, PacketEnd, Timeouts, packet_link,
};
use utsushi_render::{
    ColorSetting, Decision, Matrix, Pacer, RenderError, Renderer, RendererConfig, WindowTarget, display_aspect,
};
use utsushi_ui::osd::HiddenText;
use utsushi_ui::seek::SeekGate;
use utsushi_ui::{ErrorKind, UserError};

use super::errors::{kind_of_io, kind_of_spawn};
use super::sound::{Sound, SoundEvent};
use crate::audio::AudioThread;
use crate::map;
use crate::piste_audio::AudioStart;

/// Attente d'un événement d'un fils quand rien n'est à présenter : borne la latence des commandes.
const POLL: Duration = Duration::from_millis(5);
/// Une nouvelle position est annoncée au plus tous les quarts de seconde de vidéo.
const POSITION_STEP_US: i64 = 250_000;
/// Le décodeur voit parfois partir le fils d'analyse avant que la cause ne soit lue ici.
const CAUSE_WAIT: Duration = Duration::from_millis(100);

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub reaper_exe: PathBuf,
    pub analyze_exe: PathBuf,
    pub decode_exe: PathBuf,
    pub audio_exe: PathBuf,
    pub timeouts: Timeouts,
    /// Matrice de couleur de départ (préférences, C31) ; [`Command::SetColor`] la change ensuite.
    pub color: ColorSetting,
    /// Volume de départ (0 à 100) ; [`Command::Volume`] le change ensuite.
    pub volume: i32,
}

pub enum Command {
    /// Ouvrir et lire ce fichier. `serial` est celui du modèle de l'interface (positions périmées ignorées).
    Open {
        path: PathBuf,
        serial: u32,
    },
    Pause,
    Resume,
    /// Avancer d'une image puis rester en pause (C66 à C68).
    StepFrame,
    Seek {
        target_us: i64,
        serial: u32,
    },
    /// Nouvelle taille de la zone vidéo, en pixels physiques.
    Resize {
        width: u32,
        height: u32,
    },
    SetColor(ColorSetting),
    /// Vitesse en pour cent, ramenée à 25 - 400, puis à ce que le décodeur tient ([`Event::Limited`]).
    Rate(i32),
    /// Volume, de 0 à 100. Vaut aussi pour les fichiers suivants.
    Volume(i32),
    NextAudioTrack,
    /// Demande le débit vidéo courant (C74) : répond par [`Event::Bitrate`], sauf hors lecture ou pendant un saut.
    Stats,
    /// Fermer le fichier, sans erreur.
    Close,
    /// Relit l'image affichee a la taille d'origine corrigee du SAR (issue #75).
    Capture(mpsc::Sender<Result<utsushi_render::Capture, RenderError>>),
    Shutdown,
}

/// Sans le chemin du fichier (C29).
impl fmt::Debug for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Command::Open { .. } => "Open",
            Command::Pause => "Pause",
            Command::Resume => "Resume",
            Command::StepFrame => "StepFrame",
            Command::Seek { .. } => "Seek",
            Command::Resize { .. } => "Resize",
            Command::SetColor(_) => "SetColor",
            Command::Rate(_) => "Rate",
            Command::Volume(_) => "Volume",
            Command::NextAudioTrack => "NextAudioTrack",
            Command::Stats => "Stats",
            Command::Close => "Close",
            Command::Capture(_) => "Capture",
            Command::Shutdown => "Shutdown",
        })
    }
}

/// Ce que le moteur annonce à l'interface.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Le fichier est reconnu : ses propriétés, avant la première image.
    Probed { info: Box<ProbeInfo>, file_size: Option<u64>, serial: u32 },
    /// Débit vidéo en bits par seconde ; `None` : inconnu (C75).
    Bitrate(Option<u32>),
    /// La première image est prête.
    Started(Started),
    /// Le décodeur ne tient pas la vitesse `requested` (C72) : la lecture continue à `percent`.
    Limited { percent: i32, requested: i32 },
    /// Heure de l'image montrée.
    Position { us: i64, serial: u32 },
    /// La dernière image a été montrée.
    Ended { serial: u32 },
    /// Le son manque, s'arrête ou change de piste ; la vidéo continue.
    AudioNotice { kind: ErrorKind, serial: u32 },
    /// La piste audio demandée joue.
    AudioTrack { index: u8, total: u8, label: HiddenText, serial: u32 },
    /// Le fichier n'a pas d'autre piste audio lisible.
    AudioTrackSingle { serial: u32 },
    /// Le son vient d'être coupé : la vitesse appliquée, `percent`, n'est pas 1x.
    SoundMuted { percent: i32, serial: u32 },
    /// La lecture s'arrête sur une erreur lisible ; le moteur est prêt pour un autre fichier.
    Failed { error: UserError, serial: u32 },
}

#[derive(Clone, PartialEq)]
pub struct Started {
    pub serial: u32,
    pub duration_us: i64,
    pub width: u32,
    pub height: u32,
    /// Proportions d'affichage, forme des pixels comprise.
    pub aspect: (u32, u32),
    pub matrix: Matrix,
    /// Matrice supposée, faute d'indication dans le flux : l'interface le signale (C5).
    pub matrix_guessed: bool,
    pub chapters: Vec<ChapterInfo>,
}

/// Sans les titres des chapitres (C29).
impl fmt::Debug for Started {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Started")
            .field("serial", &self.serial)
            .field("duration_us", &self.duration_us)
            .field("size", &(self.width, self.height))
            .field("aspect", &self.aspect)
            .field("chapters", &self.chapters.len())
            .finish_non_exhaustive()
    }
}

type Sink = Box<dyn Fn(Event) + Send>;

pub struct Engine {
    commands: Sender<Command>,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    /// Lance le moteur. `sink` est appelé **depuis son fil d'exécution**. Sans `window`, rien n'est montré (tests).
    pub fn start(
        config: EngineConfig,
        window: Option<WindowTarget>,
        sink: impl Fn(Event) + Send + 'static,
    ) -> io::Result<Engine> {
        let launcher = Launcher::start(&config.reaper_exe).map_err(io::Error::other)?;
        let (commands, inbox) = mpsc::channel();
        let run = move || {
            let worker = Worker {
                config,
                window,
                sink: Box::new(sink),
                launcher: Arc::new(launcher),
                renderer: None,
                play: None,
                serial: 0,
                origin: Instant::now(),
            };
            worker.run(&inbox);
        };
        let thread = thread::Builder::new().name("utsushi-engine".into()).spawn(run)?;
        Ok(Engine { commands, thread: Some(thread) })
    }

    /// Sans effet si le moteur est arrêté.
    pub fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }
}

/// Attend la fin du fil d'exécution : les fils sont tués et le rendu libéré.
impl Drop for Engine {
    fn drop(&mut self) {
        self.send(Command::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

// --- Le fil d'exécution ------------------------------------------------------------------------------------------

/// Pourquoi une lecture s'arrête.
#[derive(Debug)]
enum Stop {
    Kind(ErrorKind),
    Render(RenderError),
}

impl From<ErrorKind> for Stop {
    fn from(kind: ErrorKind) -> Stop {
        Stop::Kind(kind)
    }
}

impl From<RenderError> for Stop {
    fn from(error: RenderError) -> Stop {
        Stop::Render(error)
    }
}

impl From<utsushi_process::SendError> for Stop {
    fn from(error: utsushi_process::SendError) -> Stop {
        Stop::Kind(map::kind_of_send(&error))
    }
}

struct Worker {
    config: EngineConfig,
    window: Option<WindowTarget>,
    sink: Sink,
    launcher: Arc<Launcher>,
    renderer: Option<Renderer>,
    play: Option<Play>,
    serial: u32,
    origin: Instant,
}

impl Worker {
    fn run(mut self, inbox: &Receiver<Command>) {
        let mut next = None;
        loop {
            let command = match next.take() {
                Some(command) => Ok(command),
                None if self.play.is_none() => inbox.recv().map_err(|_| TryRecvError::Disconnected),
                None => inbox.try_recv(),
            };
            let outcome = match command {
                Err(TryRecvError::Disconnected) | Ok(Command::Shutdown) => return self.close(),
                Err(TryRecvError::Empty) => self.step(),
                Ok(command) => {
                    let (command, following) = coalesce_resizes(command, inbox);
                    next = following;
                    self.obey(command)
                }
            };
            if let Err(stop) = outcome {
                self.fail(stop);
            }
        }
    }

    fn obey(&mut self, command: Command) -> Result<(), Stop> {
        match command {
            Command::Open { path, serial } => {
                self.close();
                self.serial = serial;
                self.play = Some(Play::open(&self.launcher, &self.config, &path)?);
                return Ok(());
            }
            Command::Close => self.close(),
            Command::Resize { width, height } => {
                if let Some(window) = &mut self.window {
                    window.set_size(width, height);
                }
                if let Some(renderer) = &mut self.renderer {
                    renderer.resize(width, height)?;
                }
            }
            Command::SetColor(setting) => {
                self.config.color = setting;
                if let Some(renderer) = &mut self.renderer {
                    renderer.set_color_setting(setting)?;
                }
            }
            Command::Seek { serial, .. } => self.serial = serial,
            Command::Volume(percent) => self.config.volume = percent.clamp(0, 100),
            Command::Capture(reply) => {
                let result =
                    self.renderer.as_mut().ok_or(RenderError::NothingToShow).and_then(Renderer::capture_display);
                let _ = reply.send(result);
                return Ok(());
            }
            _ => {}
        }
        let Some(play) = &mut self.play else { return Ok(()) };
        match command {
            Command::Pause => play.set_paused(true),
            Command::Resume => play.resume(self.renderer.as_mut())?,
            Command::StepFrame => play.step_frame()?,
            Command::Stats => play.ask_bitrate()?,
            Command::Seek { target_us, .. } => play.request_seek(target_us, self.renderer.as_mut())?,
            Command::Rate(percent) => {
                play.requested_rate = percent.clamp(25, 400);
                play.pacer.set_rate_percent(play.requested_rate as u32);
                play.follow_rate();
            }
            Command::Volume(_) => {
                if let Some(sound) = &mut play.sound {
                    sound.set_volume(self.config.volume);
                }
            }
            Command::NextAudioTrack => {
                if let Some(sound) = &mut play.sound {
                    sound.next_track();
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn step(&mut self) -> Result<(), Stop> {
        let Some(play) = &mut self.play else { return Ok(()) };
        let was_probed = play.info.is_some();
        play.poll_analysis(&self.launcher, &self.config)?;
        if !was_probed && let Some(info) = &play.info {
            let file_size = play.file.metadata().ok().map(|metadata| metadata.len());
            (self.sink)(Event::Probed { info: Box::new(info.clone()), file_size, serial: self.serial });
        }
        play.poll_sound(&self.sink, self.serial);
        let Some(message) = play.poll_decoder()? else {
            return match &mut self.renderer {
                Some(renderer) => {
                    play.present(renderer, &self.sink, self.serial, self.origin)?;
                    renderer.refresh()?;
                    play.release_shown(renderer)
                }
                None => Ok(()),
            };
        };
        if self.renderer.is_none() {
            let config = RendererConfig { color: self.config.color };
            self.renderer = Some(Renderer::new(config, self.window.clone())?);
        }
        let Some(renderer) = &mut self.renderer else { return Ok(()) };
        if let Message::StatsReply { video_bitrate_bps, .. } = message {
            (self.sink)(Event::Bitrate((video_bitrate_bps != 0).then_some(video_bitrate_bps)));
            return Ok(());
        }
        play.receive(message, renderer)
    }

    fn close(&mut self) {
        self.play = None;
        if let Some(Err(_)) = self.renderer.as_mut().map(Renderer::release_pool) {
            // Rendu inutilisable : le prochain fichier en crée un autre.
            self.renderer = None;
        }
    }

    fn fail(&mut self, stop: Stop) {
        let kind = match stop {
            Stop::Kind(kind) => kind,
            Stop::Render(error) => {
                if !error.blames_child() {
                    self.renderer = None;
                }
                map::kind_of_render(&error)
            }
        };
        self.close();
        (self.sink)(Event::Failed { error: UserError::new(kind), serial: self.serial });
    }
}

/// Seule la dernière taille d'un glissement compte : chacune redessine, au rythme de l'écran. Rend aussi la commande qui
/// suivait, à traiter ensuite.
fn coalesce_resizes(first: Command, inbox: &Receiver<Command>) -> (Command, Option<Command>) {
    let mut current = first;
    while matches!(current, Command::Resize { .. }) {
        match inbox.try_recv() {
            Ok(next @ Command::Resize { .. }) => current = next,
            Ok(next) => return (current, Some(next)),
            Err(_) => break,
        }
    }
    (current, None)
}

/// Le sort d'une image calée sur l'heure du son. En retard, elle dit peut-être que le décodeur ne tient pas la vitesse :
/// celle-ci est alors ramenée à ce qu'il tient (C72).
fn follow_sound(
    pacer: &mut Pacer,
    pts_us: i64,
    heard_us: i64,
    now_us: u64,
    requested: i32,
    sink: &dyn Fn(Event),
) -> Decision {
    let decision = pacer.decide_master(pts_us, heard_us);
    if decision == Decision::Drop
        && let Some(percent) = pacer.late_rate(pts_us, now_us)
    {
        pacer.set_rate_percent(percent);
        sink(Event::Limited { percent: pacer.rate_percent() as i32, requested });
    }
    decision
}

/// Ouvre le fichier en lecture (C11). Le chemin ne sort jamais de cette fonction.
fn open_file(path: &Path) -> Result<File, ErrorKind> {
    // Regardé avant d'ouvrir : ouvrir un tube sans écrivain attendrait sans fin.
    if !path.metadata().map_err(|error| kind_of_io(&error))?.is_file() {
        return Err(ErrorKind::OpenFailed);
    }
    let file = File::open(path).map_err(|error| kind_of_io(&error))?;
    match file.metadata() {
        Ok(metadata) if metadata.is_file() => Ok(file),
        _ => Err(ErrorKind::OpenFailed),
    }
}

#[derive(Debug, Clone, Copy)]
struct Frame {
    slot: u32,
    fence_val: u64,
    pts_us: i64,
}

/// Une lecture : ses deux fils et sa position.
struct Play {
    file: Arc<File>,
    analysis: DemuxChild,
    /// Bout de la liaison des paquets, en attente du fils de décodage.
    link: Option<PacketEnd>,
    /// `None` jusqu'à une sonde acceptée.
    decoder: Option<Child>,
    /// `None` jusqu'à une sonde acceptée.
    sound: Option<Sound>,
    info: Option<ProbeInfo>,
    epoch: u32,
    queue: VecDeque<Frame>,
    pacer: Pacer,
    requested_rate: i32,
    paused: bool,
    is_ready: bool,
    /// Ce que [`Event::Started`] dira ; `None` avant le pool et après l'annonce.
    announcement: Option<Started>,
    seeks: SeekGate,
    /// Position demandée avant le pool.
    early_seek: Option<i64>,
    /// Le dernier saut n'a encore rien donné.
    seeking: bool,
    /// Montrer la première image d'un saut, même en pause.
    show_one: bool,
    pending_steps: u32,
    /// Le décodeur ne livre plus que sur `Step`.
    is_stepping: bool,
    end: End,
    last_shown_us: Option<i64>,
    last_announced_us: Option<i64>,
    /// Cible du dernier saut.
    sought_us: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    NotYet,
    Received,
    Announced,
}

impl Play {
    fn open(launcher: &Launcher, config: &EngineConfig, path: &Path) -> Result<Play, Stop> {
        let file = open_file(path)?;
        let (for_analysis, for_decoder) = packet_link().map_err(|_| ErrorKind::DecoderStopped)?;
        let spec = ChildSpec {
            exe: config.analyze_exe.clone(),
            args: vec!["--demux-stream".into()],
            role: ChildRole::Analyze,
        };
        let analysis =
            launcher.supervise_demux(&spec, for_analysis, config.timeouts).map_err(|error| kind_of_spawn(&error))?;
        Ok(Play {
            file: Arc::new(file),
            analysis,
            link: Some(for_decoder),
            decoder: None,
            sound: None,
            info: None,
            epoch: 1,
            queue: VecDeque::new(),
            pacer: Pacer::default(),
            requested_rate: 100,
            paused: false,
            is_ready: false,
            announcement: None,
            seeks: SeekGate::new(),
            early_seek: None,
            seeking: false,
            show_one: false,
            pending_steps: 0,
            is_stepping: false,
            end: End::NotYet,
            last_shown_us: None,
            last_announced_us: None,
            sought_us: 0,
        })
    }

    /// Fait avancer le fils d'analyse. Sa fin normale (code 0) n'est pas une faute.
    fn poll_analysis(&mut self, launcher: &Arc<Launcher>, config: &EngineConfig) -> Result<(), Stop> {
        let wait = if self.decoder.is_none() { POLL } else { Duration::ZERO };
        match self.analysis.next_event(wait) {
            None => Ok(()),
            Some(ChildEvent::Message(Message::Hello { .. })) => Ok(self.analysis.open(&self.file, 1, 0)?),
            Some(ChildEvent::Message(Message::Probe(info))) => {
                map::check_probe(&info)?;
                let spec = ChildSpec { exe: config.decode_exe.clone(), args: Vec::new(), role: ChildRole::Decode };
                let decoder = launcher.supervise(&spec, config.timeouts).map_err(|error| kind_of_spawn(&error))?;
                self.decoder = Some(decoder);
                self.sound = Some(self.start_sound(&info, launcher, config));
                self.info = Some(info);
                Ok(())
            }
            Some(ChildEvent::Failed(Failure::Exited(0))) if self.decoder.is_some() => Ok(()),
            Some(ChildEvent::Failed(failure)) => Err(map::kind_of_failure(&failure).into()),
            Some(ChildEvent::Message(_)) => Err(ErrorKind::DecoderFault.into()),
        }
    }

    fn start_sound(&self, info: &ProbeInfo, launcher: &Arc<Launcher>, config: &EngineConfig) -> Sound {
        let (file, launcher, exe) = (self.file.clone(), launcher.clone(), config.audio_exe.clone());
        let timeouts = config.timeouts;
        let spawn = move |start: AudioStart| {
            AudioThread::spawn_with_track(
                launcher.clone(),
                exe.clone(),
                timeouts,
                &file,
                start.start_us,
                start.paused,
                start.volume,
                start.track_id,
            )
        };
        let mut sound = Sound::start(self.file.clone(), info, config.volume, self.paused, spawn);
        sound.set_rate(self.pacer.rate_percent() as i32, 0);
        sound
    }

    fn poll_sound(&mut self, sink: &Sink, serial: u32) {
        let position_us = self.position_us();
        let Some(sound) = &mut self.sound else { return };
        while let Some(event) = sound.poll(position_us) {
            sink(match event {
                SoundEvent::Notice(kind) => Event::AudioNotice { kind, serial },
                SoundEvent::Switched { index, total, label } => {
                    Event::AudioTrack { index, total, label: HiddenText(label), serial }
                }
                SoundEvent::SingleTrack => Event::AudioTrackSingle { serial },
                SoundEvent::Muted { percent } => Event::SoundMuted { percent, serial },
            });
        }
    }

    /// L'image montrée, ou celle que le dernier saut demande.
    fn position_us(&self) -> i64 {
        self.last_shown_us.unwrap_or(self.sought_us)
    }

    fn set_paused(&mut self, is_paused: bool) {
        self.paused = is_paused;
        let position_us = self.position_us();
        if let Some(sound) = &mut self.sound {
            if is_paused {
                sound.hold(position_us);
            }
            sound.set_paused(is_paused);
        }
    }

    /// Le son suit la vitesse appliquée, que le décodeur peut avoir ramenée (C72), pas celle demandée.
    fn follow_rate(&mut self) {
        let position_us = self.position_us();
        if let Some(sound) = &mut self.sound {
            sound.set_rate(self.pacer.rate_percent() as i32, position_us);
        }
    }

    /// Relance le son préparé à un changement de vitesse, dès que l'image l'a rejoint ou que le film est fini.
    fn rejoin_sound(&mut self, now_us: u64) {
        let media_us = if self.end != End::NotYet && self.queue.is_empty() {
            Some(i64::MAX)
        } else if self.paused {
            None
        } else {
            self.pacer.media_time_us(now_us)
        };
        if let (Some(media_us), Some(sound)) = (media_us, &mut self.sound) {
            sound.rejoin(media_us);
        }
    }

    /// Prochain message du décodeur qui concerne la lecture.
    fn poll_decoder(&mut self) -> Result<Option<Message>, Stop> {
        let is_due = !self.paused && !self.queue.is_empty();
        let Some(decoder) = &mut self.decoder else { return Ok(None) };
        match decoder.next_event(if is_due { Duration::from_millis(1) } else { POLL }) {
            None => Ok(None),
            Some(ChildEvent::Message(Message::Hello { .. })) => {
                decoder.open_packets(&mut self.link, 1, 0)?;
                Ok(None)
            }
            Some(ChildEvent::Message(message)) => Ok(Some(message)),
            Some(ChildEvent::Failed(failure)) => Err(self.cause_of(&failure).into()),
        }
    }

    /// Le décodeur s'arrête aussi quand le fils d'analyse tombe : la cause est alors chez ce dernier.
    fn cause_of(&mut self, failure: &Failure) -> ErrorKind {
        let is_silent = matches!(failure, Failure::Exited(_) | Failure::Lost);
        while let Some(event) = self.analysis.next_event(if is_silent { CAUSE_WAIT } else { Duration::ZERO }) {
            if let ChildEvent::Failed(cause) = event
                && cause != Failure::Exited(0)
            {
                return map::kind_of_failure(&cause);
            }
        }
        map::kind_of_failure(failure)
    }

    fn receive(&mut self, message: Message, renderer: &mut Renderer) -> Result<(), Stop> {
        // La session du fils a déjà écarté les images d'avant un saut.
        match message {
            Message::PoolInit(pool) => self.prepare(&pool, renderer),
            Message::FrameReady { slot, fence_val, pts_us, .. } => {
                let frame = Frame { slot, fence_val, pts_us };
                if let Some(decoder) = &mut self.decoder {
                    // Sur macOS une image annoncée est finie : elle peut attendre en pause aussi longtemps qu'il faut.
                    decoder.fence_signaled(fence_val);
                }
                if self.seeking {
                    self.seeking = false;
                    if let Some(target) = self.seeks.completed() {
                        // Une demande plus récente attend : cette image ne sert plus.
                        return self.begin_seek(target, renderer);
                    }
                    self.show_one = self.paused;
                }
                self.queue.push_back(frame);
                Ok(())
            }
            Message::Eos { .. } => {
                self.end = End::Received;
                if self.seeking {
                    self.seeking = false;
                    if let Some(target) = self.seeks.completed() {
                        return self.begin_seek(target, renderer);
                    }
                }
                Ok(())
            }
            _ => Err(ErrorKind::DecoderFault.into()),
        }
    }

    fn prepare(&mut self, pool: &PoolInit, renderer: &mut Renderer) -> Result<(), Stop> {
        let info = self.info.take().ok_or(ErrorKind::DecoderFault)?;
        map::check_pool(pool, info.container, info.video.as_ref().ok_or(ErrorKind::DecoderFault)?)?;
        let report = renderer.import_pool(pool)?;
        let sar = info.video.and_then(|video| video.sar).map(|sar| (u32::from(sar.num), u32::from(sar.den)));
        let aspect = display_aspect(report.width, report.height, sar);
        renderer.set_display_aspect(aspect);
        self.announcement = Some(Started {
            serial: 0,
            duration_us: i64::try_from(info.duration_ms).unwrap_or(0).saturating_mul(1_000),
            width: report.width,
            height: report.height,
            aspect,
            matrix: report.matrix.matrix,
            matrix_guessed: report.matrix.must_be_reported(),
            chapters: info.chapters,
        });
        self.is_ready = true;
        match self.early_seek.take() {
            Some(target) => self.request_seek(target, Some(renderer)),
            None => Ok(()),
        }
    }

    /// Un seul saut à la fois : le dernier demandé part quand le précédent a donné une image (C40).
    fn request_seek(&mut self, target_us: i64, renderer: Option<&mut Renderer>) -> Result<(), Stop> {
        let Some(renderer) = renderer.filter(|_| self.is_ready) else {
            self.early_seek = Some(target_us);
            return Ok(());
        };
        match self.seeks.request(target_us) {
            Some(target) => self.begin_seek(target, renderer),
            None => Ok(()),
        }
    }

    fn begin_seek(&mut self, target_us: i64, renderer: &mut Renderer) -> Result<(), Stop> {
        // Une image peut porter une heure négative : reprendre juste après elle ne doit pas être refusé.
        let target_us = target_us.clamp(0, MAX_POSITION_US);
        let decoder = self.decoder.as_mut().ok_or(ErrorKind::Internal)?;
        // Le fils peut réécrire toutes ses images dès qu'il lit la demande : le rendu les oublie d'abord.
        renderer.quiesce_for_seek()?;
        self.epoch = self.epoch.wrapping_add(1);
        decoder.seek(self.epoch, SeekMode::Precise, target_us)?;
        self.analysis.seek(self.epoch, SeekMode::Precise, target_us)?;
        if let Some(sound) = &mut self.sound {
            sound.seek(target_us);
        }
        self.sought_us = target_us;
        self.queue.clear();
        self.pacer.reset();
        self.seeking = true;
        self.show_one = false;
        self.pending_steps = 0;
        self.is_stepping = false;
        self.end = End::NotYet;
        self.last_shown_us = None;
        self.last_announced_us = None;
        Ok(())
    }

    /// Reprend la lecture. Après des `Step`, le décodeur attend : un saut juste après l'image affichée le relance.
    fn resume(&mut self, renderer: Option<&mut Renderer>) -> Result<(), Stop> {
        self.set_paused(false);
        self.pending_steps = 0;
        self.show_one = false;
        self.pacer.reset();
        if self.is_stepping && self.end == End::NotYet {
            return self.request_seek(self.last_shown_us.map_or(0, |pts_us| pts_us.saturating_add(1)), renderer);
        }
        Ok(())
    }

    /// Met en pause et montre une image de plus (C66) ; sans effet pendant un saut (C69) ni à la fin du film (C67).
    fn step_frame(&mut self) -> Result<(), Stop> {
        self.set_paused(true);
        let is_over = self.end != End::NotYet && self.queue.is_empty();
        let (true, false, false, Some(decoder)) = (self.is_ready, self.seeking, is_over, &mut self.decoder) else {
            return Ok(());
        };
        let is_covered = self.queue.len() as u32 > self.pending_steps + u32::from(self.show_one);
        self.pending_steps += 1;
        // Le premier `Step` fige aussi le décodeur, qui remplirait sinon ses emplacements.
        if self.end == End::NotYet && (!is_covered || !self.is_stepping) {
            decoder.send(Message::Step { epoch: self.epoch })?;
            self.is_stepping = true;
        }
        Ok(())
    }

    fn ask_bitrate(&mut self) -> Result<(), Stop> {
        match &mut self.decoder {
            Some(decoder) if self.is_ready && !self.seeking => Ok(decoder.send(Message::Stats { epoch: self.epoch })?),
            _ => Ok(()),
        }
    }

    fn present(&mut self, renderer: &mut Renderer, sink: &Sink, serial: u32, origin: Instant) -> Result<(), Stop> {
        let now_us = origin.elapsed().as_micros() as u64;
        let heard_us = self.sound.as_mut().and_then(|sound| sound.clock_us(now_us));
        while let (Some(&frame), Some(decoder)) = (self.queue.front(), &mut self.decoder) {
            let decision = if let Some(heard_us) = heard_us {
                // Après une ouverture ou un saut, le son a pu partir devant : la première image se montre quand même.
                let is_first = self.last_shown_us.is_none();
                if is_first {
                    Decision::Show
                } else {
                    follow_sound(&mut self.pacer, frame.pts_us, heard_us, now_us, self.requested_rate, sink)
                }
            } else if !self.paused {
                if let Some(percent) = self.pacer.sustainable_rate(frame.pts_us, now_us) {
                    self.pacer.set_rate_percent(percent);
                    let percent = self.pacer.rate_percent() as i32;
                    sink(Event::Limited { percent, requested: self.requested_rate });
                }
                self.pacer.decide(frame.pts_us, now_us)
            } else if self.show_one || self.pending_steps > 0 || self.announcement.is_some() {
                Decision::Show
            } else {
                break;
            };
            match decision {
                Decision::Wait(_) => break,
                Decision::Drop => {
                    let Frame { slot, fence_val, .. } = frame;
                    decoder.send(Message::FrameRelease { epoch: self.epoch, slot, fence_val })?;
                    self.queue.pop_front();
                }
                Decision::Show => {
                    let image = decoder.image(frame.slot).ok_or(ErrorKind::DecoderFault)?;
                    // Fenêtre masquée : le film avance quand même, et sa dernière image attend le retour de la fenêtre.
                    renderer.show(frame.slot, frame.fence_val, image)?;
                    if let Some(started) = self.announcement.take() {
                        sink(Event::Started(Started { serial, ..started }));
                    }
                    self.queue.pop_front();
                    let is_step = !self.show_one && self.pending_steps > 0;
                    self.pending_steps -= u32::from(is_step);
                    self.show_one = false;
                    self.last_shown_us = Some(frame.pts_us);
                    let has_moved = self
                        .last_announced_us
                        .is_none_or(|last| frame.pts_us.abs_diff(last) >= POSITION_STEP_US as u64);
                    if has_moved || is_step {
                        self.last_announced_us = Some(frame.pts_us);
                        sink(Event::Position { us: frame.pts_us, serial });
                    }
                }
            }
        }
        self.follow_rate();
        self.rejoin_sound(now_us);
        if self.end == End::Received && self.queue.is_empty() && !self.seeking {
            self.end = End::Announced;
            self.pending_steps = 0;
            // Un saut après la dernière image finit le film avant qu'une image ne soit montrée.
            if let Some(started) = self.announcement.take() {
                sink(Event::Started(Started { serial, ..started }));
            }
            if let Some(sound) = &mut self.sound {
                sound.finish();
            }
            sink(Event::Ended { serial });
        }
        Ok(())
    }

    /// Rend au décodeur les emplacements que le GPU a fini de lire.
    fn release_shown(&mut self, renderer: &mut Renderer) -> Result<(), Stop> {
        let Some(decoder) = &mut self.decoder else { return Ok(()) };
        for release in renderer.take_releasable()? {
            let (slot, fence_val) = (release.slot, release.fence_val);
            decoder.send(Message::FrameRelease { epoch: self.epoch, slot, fence_val })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// Présente une image par seconde, qui avance de `step_us` pendant que le son avance de 2 s : (vitesse appliquée,
    /// annonces, sorts).
    fn at_double_speed(step_us: i64) -> (u32, Vec<Event>, Vec<Decision>) {
        let mut pacer = Pacer::default();
        pacer.set_rate_percent(200);
        let events = RefCell::new(Vec::new());
        let decisions = (0..3_i64)
            .map(|second| {
                let (pts_us, heard_us) = (step_us * second, 2_000_000 * second + 500_000);
                let sink = |event| events.borrow_mut().push(event);
                follow_sound(&mut pacer, pts_us, heard_us, second as u64 * 1_000_000, 200, &sink)
            })
            .collect();
        (pacer.rate_percent(), events.into_inner(), decisions)
    }

    /// C72 sur l'heure du son : des images toujours en retard, qui n'avancent que de 1,2 s par seconde.
    #[test]
    fn un_decodeur_trop_lent_pour_le_son_ramene_la_vitesse_et_le_dit_une_fois() {
        let (rate, events, decisions) = at_double_speed(1_200_000);
        assert_eq!((rate, events), (120, vec![Event::Limited { percent: 120, requested: 200 }]));
        assert_eq!(decisions, [Decision::Drop; 3]);
    }

    #[test]
    fn un_retard_constant_sur_le_son_ne_change_pas_la_vitesse() {
        assert_eq!(at_double_speed(2_000_000), (200, vec![], vec![Decision::Drop; 3]));
    }
}
