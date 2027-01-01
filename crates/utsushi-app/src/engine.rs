//! Moteur de lecture : un fil qui possède les processus fils, le rendu et toute la séquence d'une lecture (analyse,
//! décodage, présentation cadencée, pause, seek). Il ne connaît ni Slint ni le clavier : l'interface lui envoie des
//! [`Command`] et reçoit des [`Event`].
//!
//! Déroulé : `Open` (le fichier est ouvert ici, par le principal) → fils d'analyse (sonde revalidée, C19) → fils de
//! décodage (poignée en lecture seule, jamais un chemin, C14) → `PoolInit` importé par le rendu → images présentées
//! selon leur horodatage. Toute faute (fils tué, trame invalide, fence, GPU) remonte comme **une** erreur lisible
//! et le moteur reste prêt pour un nouveau fichier (C8). Un seek repositionne le décodeur côté décodage : les demandes
//! rapprochées sont fusionnées (C40) et les textures tenues sont abandonnées avant l'`Open` (`docs/RENDU.md`).

use std::collections::VecDeque;
use std::fs::File;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use utsushi_ipc::{Codec, Container, Message, Peer, PoolInit, ProbeInfo, SeekMode, VideoInfo};
use utsushi_process::{
    AppContainerProfile, Child, ChildSpec, Confinement, DemuxChild, DuplexPipeEnd, Event as ChildEvent, Failure,
    Policies, Supervisor, Timeouts, create_duplex_pipe, query_verified_hevc_appx_package,
};
use utsushi_render::{
    ColorSetting, Decision, Matrix, Pacer, PoolReport, Presented, Release, RenderError, Renderer, RendererConfig,
    SourceProcess, WindowTarget, display_aspect,
};
use utsushi_ui::seek::SeekGate;
use utsushi_ui::{ErrorKind, UserError};

use crate::audio::{AudioControl, AudioProcessing, AudioThread};
#[cfg(test)]
use crate::audio_sync::REJOIN_LEAD_US;
use crate::audio_sync::{
    AUDIBLE_RATES, AUDIO_DELAY_MAX_MS, AUDIO_DELAY_MIN_MS, AUDIO_DELAY_SMOOTH_MAX_US, AudioSyncState, SpeedMute,
};
use crate::data::{intro_target_us, resume_target_us};
use crate::map;
use crate::normalization::{
    ConfinedMeasureRunner, NormalizationController, NormalizationSettings, NormalizationStatus,
};
use crate::piste_audio::{
    AudioRetry, AudioStart, AudioTracks, NextTrack, Pending, Relaunches, SKIP_PAST_STUCK_US, SKIPPED_NOTICE,
    plan_audio_with_preferences,
};
use utsushi_store::prefs::SubtitleLanguage;

/// La bascule vers la piste `index` a abouti : elle est annoncée et cochée au menu.
fn announce_track(tracks: &mut AudioTracks, index: usize, sink: &Sink, serial: u32) {
    tracks.set_active(index);
    if let Some(entry) = tracks.entries().get(index) {
        let position = u8::try_from(index + 1).unwrap_or(u8::MAX);
        let total = u8::try_from(tracks.len()).unwrap_or(u8::MAX);
        let label = utsushi_ui::osd::HiddenText(entry.label.clone());
        sink(Event::AudioTrack {
            index: position,
            total,
            label,
            language: entry.language,
            track_id: entry.track_id,
            serial,
        });
    }
    sink(Event::AudioTracks { entries: tracks.menu_entries(), multichannel: tracks.active_is_multichannel(), serial });
}

/// Attente d'un événement d'un fils quand rien n'est à présenter : borne la latence des commandes.
const POLL: Duration = Duration::from_millis(5);
/// Une nouvelle position est annoncée à l'interface au plus tous les quarts de seconde de vidéo.
const POSITION_STEP_US: i64 = 250_000;
/// Seuil de poignées NT du fils `utsushi-decode` au-delà duquel une pause déclenche son recyclage (issue #124).
/// Source unique dans `utsushi-process` pour être partagée sans copie avec les tests `utsushi-media`.
pub use utsushi_process::DECODE_HANDLE_RECYCLE_THRESHOLD;

/// Reprises permises après une perte du GPU, par fenêtre de [`GPU_RECOVERY_WINDOW`] (#26). Windows arrête la machine
/// au-delà de 5 réinitialisations du pilote en 60 s (`TdrLimitCount`, `TdrLimitTime`) : une vidéo qui fait tomber le
/// pilote à chaque lecture ne doit pas y mener.
const GPU_RECOVERIES: usize = 2;
const GPU_RECOVERY_WINDOW: Duration = Duration::from_secs(60);
/// Attente après un essai manqué : la carte peut ne pas être revenue tout de suite.
const GPU_RETRY_DELAY: Duration = Duration::from_millis(250);

/// Borne les reprises après une perte du GPU, essais manqués compris.
#[derive(Default)]
struct GpuRecovery(Vec<Instant>);

impl GpuRecovery {
    fn allow(&mut self, now: Instant) -> bool {
        self.0.retain(|tried| now.saturating_duration_since(*tried) < GPU_RECOVERY_WINDOW);
        let allowed = self.0.len() < GPU_RECOVERIES;
        if allowed {
            self.0.push(now);
        }
        allowed
    }

    /// Répète `attempt` jusqu'à ce qu'il réussisse, dans la limite permise. `false` : limite atteinte.
    fn run(&mut self, mut attempt: impl FnMut() -> bool) -> bool {
        while self.allow(Instant::now()) {
            if attempt() {
                return true;
            }
            if self.0.len() < GPU_RECOVERIES {
                std::thread::sleep(GPU_RETRY_DELAY);
            }
        }
        false
    }
}

#[cfg(windows)]
enum ProbeHandle<'a> {
    RandomAccess(File),
    Normal(&'a File),
}

/// Envoie l'`Open` initial à la sonde avec une poignée `FILE_FLAG_RANDOM_ACCESS` indépendante,
/// ou se replie sur la poignée normale si l'ouverture en accès aléatoire échoue.
#[cfg(windows)]
fn send_probe_open<E>(
    file: &File,
    open_random: impl FnOnce(&File) -> std::io::Result<File>,
    send: impl FnOnce(ProbeHandle<'_>) -> Result<(), E>,
) -> Result<(), E> {
    match open_random(file) {
        Ok(probe_file) => send(ProbeHandle::RandomAccess(probe_file)),
        Err(_) => send(ProbeHandle::Normal(file)),
    }
}

/// Moment du cycle de lecture où l'on évalue le recyclage du fils de décodage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecyclePoint {
    Pause,
    Playback,
}

/// Décision pure de recycler le fils `utsushi-decode` : seulement au-delà du seuil, seulement à une pause, et
/// jamais tant qu'un seek est en cours (reporté à la prochaine pause stable pour ne pas perdre la cible).
pub fn should_recycle_decode_child(handles: u32, point: RecyclePoint, seek_in_progress: bool) -> bool {
    matches!(point, RecyclePoint::Pause) && !seek_in_progress && handles > DECODE_HANDLE_RECYCLE_THRESHOLD
}

/// Fenêtre sur laquelle présenter (pixels physiques). `None` dans les tests : rendu hors écran.
#[derive(Debug, Clone, Copy)]
pub struct VideoTarget {
    pub hwnd: isize,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub decode_exe: PathBuf,
    pub analyze_exe: PathBuf,
    pub audio_exe: PathBuf,
    pub timeouts: Timeouts,
    /// Réglage de matrice de couleur de départ (préférences, C31) ; `Command::SetColor` le change ensuite.
    pub color: ColorSetting,
    pub window: Option<VideoTarget>,
}

pub enum Command {
    /// Ouvrir et lire ce fichier. `serial` est celui du modèle de l'interface (positions périmées ignorées).
    Open {
        path: PathBuf,
        serial: u32,
        /// Position de reprise gardée pour ce fichier, en secondes (C25).
        resume_secs: Option<u32>,
        /// Début retenu pour le dossier de ce fichier, en secondes (lot D-b) ; la reprise l'emporte.
        intro_secs: Option<u32>,
    },
    Pause,
    Resume,
    /// Avancer d'une image puis rester en pause (sous-lot 2.9, C66 à C68).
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
    /// Matrice de couleur choisie dans les préférences (C31) : appliquée à l'image affichée et aux lectures suivantes.
    SetColor(ColorSetting),
    /// Vitesse de lecture demandée, en pour cent (2.11). Le moteur la ramène à 25 - 400 puis, si le décodeur ne la
    /// tient pas, à la vitesse mesurée ([`Event::Limited`]).
    Rate(i32),
    /// Volume de la sortie audio, en pour cent de 0 à 100 (2.13). Sans piste audio, la valeur est retenue sans rien lancer.
    Volume(i32),
    /// Fermer le fichier (sans erreur).
    Close,
    /// Demande le débit vidéo courant (2.16, C74) : répond par [`Event::Bitrate`]. Sans effet hors lecture.
    Stats,
    /// Passe à la piste audio lisible suivante, en cycle (lot M.1). Sans effet sans piste audio.
    NextAudioTrack,
    /// Passe à la piste audio d'identifiant de conteneur `track_id` (menu, lot M.2). Sans effet si elle n'existe pas, joue
    /// déjà ou n'est pas lisible.
    SelectAudioTrack {
        track_id: u32,
    },
    /// Langue audio retenue à appliquer à l'ouverture des prochains fichiers (`None` : règle du fichier).
    SetAudioLanguage(Option<SubtitleLanguage>),
    /// Piste audio sans langue retenue pour le prochain fichier ouvert (`None` : aucune).
    SetAudioTrackId(Option<u32>),
    /// Ajuste le décalage audio/vidéo de `delta_ms` (`+` = retarder le son, `-` = avancer le son).
    AdjustAudioDelay {
        delta_ms: i32,
    },
    /// Remet le décalage audio/vidéo à `0 ms`.
    ResetAudioDelay,
    /// Met à jour les réglages de traitement audio temps réel (Voix claires, Mode nuit).
    SetAudioProcessing(AudioProcessing),
    /// Met à jour les réglages de normalisation entre fichiers (#7).
    SetAudioNormalization(NormalizationSettings),
    /// Ouvre un fichier audio externe en lecture seule (poignée déjà vérifiée, nom assaini sans chemin, lot Son 0.5).
    /// `session_serial` identifie la vidéo pour laquelle le fichier a été choisi : si une autre vidéo est ouverte entre-temps,
    /// la commande est ignorée et la poignée est immédiatement fermée.
    OpenExternalAudio {
        file: File,
        label: utsushi_ui::osd::HiddenText,
        session_serial: u32,
    },
    /// Réactive la piste audio externe déjà chargée pour la vidéo en cours (lot Son 0.5).
    SelectExternalAudio,
    /// Simule la perte du GPU dans ce processus (#26).
    #[cfg(feature = "test-hooks")]
    LoseGpu,
    /// Relit l'image affichee a la taille d'origine corrigee du SAR (issue #75) : hors fil d'interface.
    Capture(Sender<Result<utsushi_render::Capture, RenderError>>),
    Shutdown,
}

/// Debug sans le chemin du fichier (C29) : un `{:?}` ou un `unwrap` qui échoue ne divulgue pas le fichier ouvert.
impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Open { serial, .. } => f.debug_struct("Open").field("serial", serial).finish_non_exhaustive(),
            Self::Pause => f.write_str("Pause"),
            Self::Resume => f.write_str("Resume"),
            Self::StepFrame => f.write_str("StepFrame"),
            Self::Seek { target_us, serial } => {
                f.debug_struct("Seek").field("target_us", target_us).field("serial", serial).finish()
            }
            Self::Resize { width, height } => {
                f.debug_struct("Resize").field("width", width).field("height", height).finish()
            }
            Self::SetColor(color) => f.debug_tuple("SetColor").field(color).finish(),
            Self::Rate(rate) => f.debug_tuple("Rate").field(rate).finish(),
            Self::Volume(percent) => f.debug_tuple("Volume").field(percent).finish(),
            Self::Close => f.write_str("Close"),
            Self::Stats => f.write_str("Stats"),
            Self::NextAudioTrack => f.write_str("NextAudioTrack"),
            Self::SelectAudioTrack { track_id } => {
                f.debug_struct("SelectAudioTrack").field("track_id", track_id).finish()
            }
            Self::SetAudioLanguage(lang) => f.debug_tuple("SetAudioLanguage").field(&lang.is_some()).finish(),
            Self::SetAudioTrackId(id) => f.debug_tuple("SetAudioTrackId").field(id).finish(),
            Self::AdjustAudioDelay { delta_ms } => {
                f.debug_struct("AdjustAudioDelay").field("delta_ms", delta_ms).finish()
            }
            Self::ResetAudioDelay => f.write_str("ResetAudioDelay"),
            Self::SetAudioProcessing(p) => f.debug_tuple("SetAudioProcessing").field(p).finish(),
            Self::SetAudioNormalization(n) => f.debug_tuple("SetAudioNormalization").field(n).finish(),
            Self::OpenExternalAudio { label, session_serial, .. } => f
                .debug_struct("OpenExternalAudio")
                .field("label", label)
                .field("session_serial", session_serial)
                .finish_non_exhaustive(),
            Self::SelectExternalAudio => f.write_str("SelectExternalAudio"),
            #[cfg(feature = "test-hooks")]
            Self::LoseGpu => f.write_str("LoseGpu"),
            Self::Capture(_) => f.write_str("Capture"),
            Self::Shutdown => f.write_str("Shutdown"),
        }
    }
}

/// Ce que le moteur annonce à l'interface.
#[derive(Clone, PartialEq)]
pub enum Event {
    /// Résultat de la sonde déjà effectuée pour le fichier ouvert (lot T2, sans re-sonder).
    Probed { serial: u32, info: Box<ProbeInfo>, file_size: Option<u64> },
    /// La première image est prête (la lecture démarre).
    Started(Started),
    /// Le décodeur ne tient pas la vitesse demandée (C72) : le moteur lit désormais à `percent`. `requested` est la
    /// demande qu'il a ramenée, pour que l'interface ignore un avis que l'utilisateur a dépassé en la changeant.
    Limited { percent: i32, requested: i32 },
    /// Position de lecture (horodatage de l'image montrée).
    Position { us: i64, serial: u32 },
    /// Fin du flux : la dernière image a été montrée.
    Ended,
    /// La lecture s'arrête sur une erreur lisible ; le moteur est prêt pour un autre fichier.
    Failed { error: UserError, serial: u32 },
    /// Avis audio non bloquant (Opus, DTS, panne du fils audio) : la vidéo continue sans son (lot son S.3).
    AudioNotice { error: UserError, serial: u32 },
    /// Réponse à [`Command::Stats`] (2.16) : débit vidéo en bits par seconde, `None` si le flux ne le déclare pas
    /// (C75).
    Bitrate(Option<u32>),
    /// Émis seulement pour une piste demandée par l'utilisateur : la piste audio `index` sur `total` (rangs à partir
    /// de 1) joue désormais ; `label` est son intitulé brut, assaini et tronqué (lot M.1), `language` sa langue
    /// normalisée si connue, `track_id` son identifiant de conteneur.
    AudioTrack {
        index: u8,
        total: u8,
        label: utsushi_ui::osd::HiddenText,
        language: Option<SubtitleLanguage>,
        track_id: Option<u32>,
        serial: u32,
    },
    /// Il n'y a pas d'autre piste audio lisible : rien n'a changé (lot M.1).
    AudioTrackSingle { serial: u32 },
    /// Le son vient d'être coupé parce que la vitesse appliquée, `percent`, n'est pas 1x.
    SoundMuted { percent: i32, serial: u32 },
    /// Les pistes audio du fichier pour le menu (M.2) : envoyé à l'ouverture puis à chaque changement (piste jouée,
    /// piste refusée à l'exécution). `multichannel` indique si la piste active a plus de 2 canaux (Voix claires).
    AudioTracks { entries: Vec<utsushi_ui::menu::AudioMenuEntry>, multichannel: bool, serial: u32 },
    /// Décalage audio/vidéo courant après un réglage (`+` = son retardé, `-` = son avancé, `bounded` si bloqué à la
    /// borne +/- 5000 ms).
    AudioDelay { ms: i32, bounded: bool, serial: u32 },
    /// Piste audio externe activée par l'utilisateur (lot Son 0.5) : distinct de [`Event::AudioTrack`] afin de ne
    /// jamais modifier `audio_language` ni `resume.dat` (CB7). `label` est le nom assaini sans chemin.
    ExternalAudioTrack { label: utsushi_ui::osd::HiddenText, serial: u32 },
    /// État courant de la normalisation entre fichiers (#7) pour le menu Audio et l'OSD.
    AudioNormalization { status: NormalizationStatus, serial: u32 },
}

/// Debug sans langue ni titre de piste/chapitre (C29).
impl std::fmt::Debug for Event {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Probed { serial, info, file_size } => f
                .debug_struct("Probed")
                .field("serial", serial)
                .field("container", &info.container)
                .field("duration_ms", &info.duration_ms)
                .field("tracks_count", &info.tracks.len())
                .field("chapters_count", &info.chapters.len())
                .field("file_size", file_size)
                .finish(),
            Self::Started(started) => f.debug_tuple("Started").field(started).finish(),
            Self::Limited { percent, requested } => {
                f.debug_struct("Limited").field("percent", percent).field("requested", requested).finish()
            }
            Self::Position { us, serial } => {
                f.debug_struct("Position").field("us", us).field("serial", serial).finish()
            }
            Self::Ended => f.write_str("Ended"),
            Self::Failed { error, serial } => {
                f.debug_struct("Failed").field("error", error).field("serial", serial).finish()
            }
            Self::AudioNotice { error, serial } => {
                f.debug_struct("AudioNotice").field("error", error).field("serial", serial).finish()
            }
            Self::Bitrate(bitrate) => f.debug_tuple("Bitrate").field(bitrate).finish(),
            // Sans l'intitulé ni la langue de la piste (texte venu du fichier, C29).
            Self::AudioTrack { index, total, label, serial, .. } => f
                .debug_struct("AudioTrack")
                .field("index", index)
                .field("total", total)
                .field("label", label)
                .field("serial", serial)
                .finish(),
            Self::AudioTrackSingle { serial } => f.debug_struct("AudioTrackSingle").field("serial", serial).finish(),
            Self::SoundMuted { percent, serial } => {
                f.debug_struct("SoundMuted").field("percent", percent).field("serial", serial).finish()
            }
            Self::AudioTracks { entries, multichannel, serial } => f
                .debug_struct("AudioTracks")
                .field("entries", entries)
                .field("multichannel", multichannel)
                .field("serial", serial)
                .finish(),
            Self::AudioDelay { ms, bounded, serial } => {
                f.debug_struct("AudioDelay").field("ms", ms).field("bounded", bounded).field("serial", serial).finish()
            }
            Self::ExternalAudioTrack { label, serial } => {
                f.debug_struct("ExternalAudioTrack").field("label", label).field("serial", serial).finish()
            }
            Self::AudioNormalization { status, serial } => {
                f.debug_struct("AudioNormalization").field("status", status).field("serial", serial).finish()
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Started {
    pub serial: u32,
    /// Position à laquelle le fichier a été ouvert (D1) ; 0 : depuis le début.
    pub start_us: i64,
    /// `start_us` vient du début retenu pour le dossier, non de la reprise (lot D-b).
    pub from_intro: bool,
    pub duration_us: i64,
    pub width: u32,
    pub height: u32,
    /// Ratio d'affichage (SAR compris), le même pour le rendu et pour la fenêtre.
    pub aspect: (u32, u32),
    pub matrix: Matrix,
    /// La matrice est une supposition (aucune dans le flux) : l'interface le signale (C5).
    pub matrix_guessed: bool,
    /// Chapitres validés par la sonde (MP4 ou MKV, #76).
    pub chapters: Vec<utsushi_ipc::ChapterInfo>,
}

pub struct Engine {
    commands: Sender<Command>,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    /// Lance le fil du moteur. `sink` est appelé **depuis ce fil** pour chaque événement.
    pub fn start(config: EngineConfig, sink: impl Fn(Event) + Send + 'static) -> std::io::Result<Engine> {
        let supervisor = std::sync::Arc::new(Supervisor::new()?);
        let (commands, inbox) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("utsushi-engine".into())
            .spawn(move || Worker::new(config, Box::new(sink), supervisor).run(&inbox))?;
        Ok(Engine { commands, thread: Some(thread) })
    }

    /// Envoie une commande ; sans effet si le moteur est arrêté.
    pub fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    /// Arrête le moteur et attend la fin de son fil (fils tués, rendu libéré).
    pub fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        let _ = self.commands.send(Command::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}

// --- Le fil -----------------------------------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Frame {
    slot: u32,
    fence_val: u64,
    pts_us: i64,
}

struct Analysis {
    child: Child,
    file: File,
    probe: Option<ProbeInfo>,
    resume_secs: Option<u32>,
    intro_secs: Option<u32>,
}

/// État des seeks vis-à-vis de la disponibilité du pool : mémorise un seek reçu pendant un recyclage
/// (ou avant le premier `PoolInit`) et l'applique dès que le pool du fils est prêt (la dernière cible gagne).
struct SeekState {
    pool_ready: bool,
    gate: SeekGate,
    pending_seek: Option<i64>,
    /// `pending_seek` ne fait que rendre la dernière image d'une vidéo finie, après une perte du GPU (#26).
    stays_ended: bool,
}

impl SeekState {
    fn new() -> Self {
        Self { pool_ready: false, gate: SeekGate::new(), pending_seek: None, stays_ended: false }
    }

    fn is_pool_ready(&self) -> bool {
        self.pool_ready
    }

    fn is_in_flight(&self) -> bool {
        self.gate.is_in_flight()
    }

    fn on_recycle(&mut self) {
        self.pool_ready = false;
        self.pending_seek = None;
    }

    fn request_seek(&mut self, target_us: i64) -> Option<i64> {
        self.stays_ended = false;
        if !self.pool_ready {
            self.pending_seek = Some(target_us);
            return None;
        }
        self.gate.request(target_us)
    }

    /// Saut demandé et pas encore envoyé au fils : le dernier l'emporte.
    fn waiting(&self) -> Option<i64> {
        self.pending_seek.or(self.gate.pending())
    }

    fn on_pool_ready(&mut self) -> Option<i64> {
        self.pool_ready = true;
        self.pending_seek.take().and_then(|target_us| self.gate.request(target_us))
    }

    fn on_seek_landed(&mut self) -> Option<i64> {
        self.gate.completed()
    }
}

trait DecodeChild {
    fn source_process(&self) -> SourceProcess<'_>;
    fn next_event(&mut self, wait: Duration) -> Option<ChildEvent>;
    fn open(&mut self, file: &File, epoch: u32, start_us: i64) -> Result<(), utsushi_process::SendError>;
    fn open_pipe_duplex(
        &mut self,
        pipe: &DuplexPipeEnd,
        epoch: u32,
        start_us: i64,
    ) -> Result<(), utsushi_process::SendError>;
    fn seek(&mut self, epoch: u32, mode: SeekMode, target_us: i64) -> Result<(), utsushi_process::SendError>;
    fn send(&mut self, message: Message) -> Result<(), utsushi_process::SendError>;
    fn fence_signaled(&mut self, value: u64);
}

impl DecodeChild for Child {
    fn source_process(&self) -> SourceProcess<'_> {
        SourceProcess::Child(self)
    }

    fn next_event(&mut self, wait: Duration) -> Option<ChildEvent> {
        Child::next_event(self, wait)
    }

    fn open(&mut self, file: &File, epoch: u32, start_us: i64) -> Result<(), utsushi_process::SendError> {
        Child::open(self, file, epoch, start_us)
    }

    fn open_pipe_duplex(
        &mut self,
        pipe: &DuplexPipeEnd,
        epoch: u32,
        start_us: i64,
    ) -> Result<(), utsushi_process::SendError> {
        Child::open_pipe_duplex(self, pipe, epoch, start_us)
    }

    fn seek(&mut self, epoch: u32, mode: SeekMode, target_us: i64) -> Result<(), utsushi_process::SendError> {
        Child::seek(self, epoch, mode, target_us)
    }

    fn send(&mut self, message: Message) -> Result<(), utsushi_process::SendError> {
        Child::send(self, message)
    }

    fn fence_signaled(&mut self, value: u64) {
        Child::fence_signaled(self, value);
    }
}

trait DemuxPeer {
    fn next_event(&mut self, wait: Duration) -> Option<ChildEvent>;
    fn open(&mut self, file: &File, epoch: u32, start_us: i64) -> Result<(), utsushi_process::SendError>;
    fn seek(&mut self, epoch: u32, mode: SeekMode, target_us: i64) -> Result<(), utsushi_process::SendError>;
    fn has_exited(&self) -> bool;
    /// Code de sortie du processus s'il est terminé, même si son événement `Failed` n'est pas encore lisible.
    fn exit_code(&self) -> Option<u32>;
}

impl DemuxPeer for DemuxChild {
    fn next_event(&mut self, wait: Duration) -> Option<ChildEvent> {
        DemuxChild::next_event(self, wait)
    }

    fn open(&mut self, file: &File, epoch: u32, start_us: i64) -> Result<(), utsushi_process::SendError> {
        DemuxChild::open(self, file, epoch, start_us)
    }

    fn seek(&mut self, epoch: u32, mode: SeekMode, target_us: i64) -> Result<(), utsushi_process::SendError> {
        DemuxChild::seek(self, epoch, mode, target_us)
    }

    fn has_exited(&self) -> bool {
        DemuxChild::has_exited(self)
    }

    fn exit_code(&self) -> Option<u32> {
        DemuxChild::exit_code(self)
    }
}

trait VideoRenderer {
    fn import_pool(&mut self, pool: &PoolInit, source: SourceProcess<'_>) -> Result<PoolReport, RenderError>;
    fn set_display_aspect(&mut self, aspect: (u32, u32));
    fn quiesce_for_seek(&mut self) -> Result<(), RenderError>;
    fn fence_completed(&self) -> Option<u64>;
    fn take_releasable(&mut self) -> Result<Vec<Release>, RenderError>;
    fn show(&mut self, slot: u32, fence_val: u64) -> Result<Presented, RenderError>;
}

impl VideoRenderer for Renderer {
    fn import_pool(&mut self, pool: &PoolInit, source: SourceProcess<'_>) -> Result<PoolReport, RenderError> {
        Renderer::import_pool(self, pool, source)
    }

    fn set_display_aspect(&mut self, aspect: (u32, u32)) {
        Renderer::set_display_aspect(self, aspect);
    }

    fn quiesce_for_seek(&mut self) -> Result<(), RenderError> {
        Renderer::quiesce_for_seek(self)
    }

    fn fence_completed(&self) -> Option<u64> {
        Renderer::fence_completed(self)
    }

    fn take_releasable(&mut self) -> Result<Vec<Release>, RenderError> {
        Renderer::take_releasable(self)
    }

    fn show(&mut self, slot: u32, fence_val: u64) -> Result<Presented, RenderError> {
        Renderer::show(self, slot, fence_val)
    }
}

/// Paire confinée (`utsushi-analyze-child --demux-stream` + tube OS duplex direct vers
/// `utsushi-decode --packet-ipc`) utilisée pour les conteneurs MOV et MKV (F.2d.3, #16).
struct PacketPair<D = DemuxChild> {
    demux: D,
    /// Extrémité duplex remise à `utsushi-decode` lors de son `Hello`, puis fermée côté principal.
    decode_pipe: Option<DuplexPipeEnd>,
    /// Dossier d'installation AppX HEVC pré-vérifié hors AppContainer (conservé pour le recyclage).
    hevc_store_dir: Option<PathBuf>,
}

/// Délai maximal d'ouverture d'un fils audio externe (ou retour interne) avant abandon sans couper l'ancien son.
const EXTERNAL_AUDIO_OPEN_TIMEOUT: Duration = Duration::from_secs(5);

type ExternalAudioSpawner<S> = Box<dyn FnMut(&File, AudioStart) -> Result<S, ErrorKind>>;

struct ExternalAudioSource {
    file: File,
    label: String,
}

enum SwapTarget {
    /// Bascule vers un fichier audio externe (poignée RO + nom assaini).
    External(ExternalAudioSource),
    /// Retour d'une piste externe vers une piste interne du fichier vidéo (`index` dans `audio_tracks`).
    Internal { index: usize },
    /// Ouverture initiale différée d'une nouvelle vidéo lorsque 2 anciens pilotes terminent encore.
    Initial { rank: usize, track_id: Option<u32> },
    /// Repli `audio_retry` d'une ouverture initiale différée, mis en file tant que 2 pilotes terminent encore.
    InitialRetry { fallback_error: ErrorKind },
}

struct PendingAudioSwap<S> {
    audio: S,
    target: SwapTarget,
    started_at: Instant,
    /// Position audio demandée au lancement du candidat, pour détecter un écart au moment de la validation.
    open_target_us: i64,
}

/// Demande de bascule mise en file non bloquante tant que 2 processus audio sont encore vivants.
/// Bornee par le meme delai d'ouverture que `PendingAudioSwap`.
struct QueuedAudioSwap {
    target: SwapTarget,
    queued_at: Instant,
}

/// Suivi partage des anciens pilotes audio deja droppes dont le processus enfant termine de facon asynchrone.
/// Conserve au niveau `Worker` entre sessions `Play` afin de garantir au plus 2 processus audio vivants a tout
/// instant, y compris lors d'une fermeture suivie immediatement de l'ouverture d'une autre video.
#[derive(Clone, Default)]
struct StoppingAudio(Arc<std::sync::Mutex<Vec<Arc<AtomicBool>>>>);

impl StoppingAudio {
    /// Point unique d'abandon d'un pilote audio : inscrit son `exit_flag` avant son `Drop` asynchrone.
    fn retire<S: AudioControl>(&self, audio: S) {
        let flag = audio.exit_flag();
        drop(audio);
        if let Some(flag) = flag
            && !flag.load(AtomicOrdering::Acquire)
        {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).push(flag);
        }
    }

    /// Purge les anciens pilotes dont le processus enfant est reellement termine et retourne le reste.
    fn reap(&self) -> usize {
        let mut flags = self.0.lock().unwrap_or_else(|e| e.into_inner());
        flags.retain(|flag| !flag.load(AtomicOrdering::Acquire));
        flags.len()
    }

    /// Nombre d'anciens pilotes encore en cours d'arret (appeler `reap()` avant pour un compte frais).
    fn count(&self) -> usize {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

/// Transmet `OpenExternalAudio` à la session en cours uniquement si `cmd_session` correspond à la vidéo active.
/// Sinon la poignée `file` est immédiatement fermée (`Drop`) et la piste ne s'attache pas à la nouvelle vidéo.
fn dispatch_open_external_audio<C: DecodeChild, D: DemuxPeer, S: AudioControl>(
    current_session: u32,
    cmd_session: u32,
    play: &mut Play<C, D, S>,
    file: File,
    label: String,
    sink: &Sink,
    serial: u32,
) {
    if cmd_session == current_session {
        play.request_open_external_audio(file, label, sink, serial);
    }
}

/// Traduit une erreur de démarrage/décodage d'un fichier audio externe en avis clair sans chemin (la piste d'origine
/// continue).
fn external_audio_error_kind(kind: ErrorKind) -> ErrorKind {
    match kind {
        ErrorKind::UnsupportedAudio | ErrorKind::UnsupportedAudioAc3 => ErrorKind::ExternalAudioUnsupported,
        ErrorKind::ExternalAudioNetwork
        | ErrorKind::ExternalAudioUnreadable
        | ErrorKind::ExternalAudioUnsupported
        | ErrorKind::ExternalAudioFailed => kind,
        _ => ErrorKind::ExternalAudioFailed,
    }
}

fn pending_measure_for_external(cloned: std::io::Result<File>) -> Option<PendingMeasure> {
    Some(match cloned {
        Ok(file) => PendingMeasure::External { file },
        Err(_) => PendingMeasure::Cancel,
    })
}

enum PendingMeasure {
    Internal { track_id: Option<u32> },
    External { file: File },
    Cancel,
}

fn sync_normalization<C: DecodeChild, D: DemuxPeer, S: AudioControl>(
    play: &mut Play<C, D, S>,
    normalization: &mut NormalizationController,
    sink: &Sink,
    serial: u32,
) {
    if let Some(req) = play.pending_measure.take() {
        let update = match req {
            PendingMeasure::Internal { track_id } => normalization.start_source(&play._file, track_id),
            PendingMeasure::External { file } => normalization.start_source(&file, None),
            PendingMeasure::Cancel => normalization.clear_source(),
        };
        play.set_normalization_gain_db(update.gain_db);
        sink(Event::AudioNormalization { status: update.status, serial });
    }
    if play.pending_switch.is_none()
        && let Some(update) = normalization.poll()
    {
        play.set_normalization_gain_db(update.gain_db);
        sink(Event::AudioNormalization { status: update.status, serial });
    }
}

struct Play<C = Child, D = DemuxChild, S: AudioControl = AudioThread> {
    child: C,
    /// Ce que la sonde a dit du fichier et de l'image : référence des contrôles du pool annoncé par le décodeur.
    container: Container,
    video: VideoInfo,
    packet_channel: Option<PacketPair<D>>,
    audio: Option<S>,
    /// Bascule automatique vers la piste audio suivante tant que rien n'a joué (R4).
    audio_retry: Option<AudioRetry<S>>,
    /// Lanceur d'un fils audio confiné sur une poignée RO quelconque (fichier vidéo ou fichier audio externe).
    audio_spawner: Option<ExternalAudioSpawner<S>>,
    /// Piste audio externe chargée pour la vidéo en cours (oubliée au changement de vidéo).
    external_audio: Option<ExternalAudioSource>,
    /// Vrai lorsque `self.audio` lit `self.external_audio` plutôt qu'une piste interne de `self._file`.
    external_audio_active: bool,
    /// Candidat en cours d'ouverture (piste externe ou retour à l'interne) : au plus deux fils audio vivants.
    pending_audio_swap: Option<PendingAudioSwap<S>>,
    /// Demande de bascule en attente non bloquante tant qu'un ancien pilote audio n'a pas fini son arrêt asynchrone.
    queued_audio_swap: Option<QueuedAudioSwap>,
    /// Drapeaux de fin réelle des anciens pilotes audio déjà droppés (partagés avec `Worker` entre sessions).
    stopping_audio: StoppingAudio,
    /// Délai maximal d'ouverture d'un candidat avant abandon.
    audio_swap_timeout: Duration,
    /// Pistes audio du fichier et celle qui joue (M.1).
    audio_tracks: AudioTracks,
    /// Piste (index dans `audio_tracks`) dont la bascule est demandée et pas encore répondue.
    pending_switch: Option<usize>,
    /// Relances d'un fils audio au décodeur coincé.
    relaunches: Relaunches,
    /// Piste choisie après la fin de l'image : le son reste en pause jusqu'au prochain saut.
    held_after_end: bool,
    /// Dernier volume demandé, pour relancer le son sur une autre piste.
    audio_volume: i32,
    /// Derniers réglages de traitement audio demandés (Voix claires, Mode nuit), conservés lors des relances.
    audio_processing: AudioProcessing,
    /// Dernier gain de normalisation (#7) connu pour la piste active, réappliqué avant le premier son lors d'une relance.
    normalization_gain_db: f32,
    /// Piste interne (index dans `audio_tracks`) à laquelle appartiennent `normalization_gain_db` et l'analyse courante ;
    /// `None` renvoie à `audio_tracks.active()` (ou à la piste externe lorsqu'elle joue).
    normalized_track: Option<usize>,
    /// Événement de mesure de sonie (#7) à traiter par `Worker` (nouvelle piste interne ou externe).
    pending_measure: Option<PendingMeasure>,
    pending_audio_notice: Option<ErrorKind>,
    /// Le démultiplexeur est sorti avec le code 0 : fin normale, pas une panne (il ne masque plus le décodeur).
    demux_finished: bool,
    _file: File,
    /// Position d'ouverture transmise à `utsushi-decode` lors du `Hello` (0 à l'ouverture, position courante au recyclage).
    open_start_us: i64,
    /// La position d'ouverture est le début retenu pour le dossier (lot D-b).
    from_intro: bool,
    epoch: u32,
    duration_us: i64,
    queue: VecDeque<Frame>,
    pacer: Pacer,
    /// Dernière vitesse demandée par l'utilisateur, en pour cent (le cadencement peut lire moins vite, C72).
    requested_rate: i32,
    paused: bool,
    eos: bool,
    ended_sent: bool,
    started: bool,
    seek: SeekState,
    /// Un seek est parti : on attend la première image (ou la fin) de la nouvelle époque.
    seeking: bool,
    /// Un seek (ou recyclage) attend encore la première présentation réussie d'une image postérieure.
    seek_pending_present: bool,
    /// Après un seek en pause : la première image est montrée quand même (on voit où l'on est).
    show_one: bool,
    /// Nombre d'images demandées en mode image par image (`StepFrame`, 2.9) encore à montrer.
    pending_steps: u32,
    /// Le fils de décodage a reçu au moins un `Step` sous l'époque courante : il est arrêté après sa dernière image.
    child_stepping: bool,
    /// Horodatage de la dernière image montrée sous l'époque courante (sert à relancer la lecture après le pas à pas).
    last_shown_pts: Option<i64>,
    last_position_sent: Option<i64>,
    /// Position de reprise d'un recyclage : la plus récente entre la dernière image présentée et la cible du dernier seek.
    resume_target_us: i64,
    announce_position: bool,
    /// Plus haute fence que le GPU a atteinte et que le superviseur connaît (C13).
    confirmed_fence: u64,
    /// Largeur, hauteur, matrice appliquée et « devinée » : lus à l'import du pool, annoncés avec la première image.
    matrix: Option<(u32, u32, Matrix, bool)>,
    /// SAR de la sonde, appliqué à l'import du pool pour obtenir le ratio d'affichage.
    sar: Option<(u32, u32)>,
    /// Ratio d'affichage calculé une seule fois à l'import du pool.
    aspect: (u32, u32),
    /// État de l'horloge audio maître et de son repli sans saut.
    chapters: Vec<utsushi_ipc::ChapterInfo>,
    audio_sync: AudioSyncState,
    /// Le son est coupé parce que la vitesse appliquée n'est pas 1x.
    speed_mute: SpeedMute,
    /// Décalage audio/vidéo en temps du film (`+` = son retardé, `-` = son avancé), remis à zéro à chaque fichier.
    audio_delay_us: i64,
    /// Suivi de la file d'attente audio après la dernière image (borné à `+audio_delay_us`, hors pause).
    audio_tail: AudioTail,
}

/// Suivi de l'attente de fin audio après la dernière image vidéo (décalage positif `+D`).
/// Accumule le temps média écoulé en lecture active (hors pause) à la vitesse courante.
#[derive(Default)]
struct AudioTail {
    elapsed_media_us: i64,
    last_wall_us: Option<u64>,
}

impl AudioTail {
    fn reset(&mut self) {
        self.elapsed_media_us = 0;
        self.last_wall_us = None;
    }

    fn pause(&mut self) {
        self.last_wall_us = None;
    }

    fn advance(&mut self, now_us: u64, paused: bool, rate_percent: u32) -> i64 {
        if paused {
            self.last_wall_us = None;
            return self.elapsed_media_us;
        }
        if let Some(prev) = self.last_wall_us {
            let wall_delta = now_us.saturating_sub(prev);
            let media_delta =
                i64::try_from(u128::from(wall_delta) * u128::from(rate_percent) / 100).unwrap_or(i64::MAX);
            self.elapsed_media_us = self.elapsed_media_us.saturating_add(media_delta);
        }
        self.last_wall_us = Some(now_us);
        self.elapsed_media_us
    }
}

enum Phase {
    Idle,
    Analyzing(Box<Analysis>),
    Playing(Box<Play>),
}

type Sink = Box<dyn Fn(Event) + Send>;

struct Worker {
    config: EngineConfig,
    sink: Sink,
    supervisor: std::sync::Arc<Supervisor>,
    renderer: Option<Renderer>,
    gpu_recovery: GpuRecovery,
    size: (u32, u32),
    phase: Phase,
    serial: u32,
    /// Identifiant de la session vidéo ouverte (mis à jour uniquement sur `Command::Open`, jamais sur `Seek`).
    session_serial: u32,
    origin: Instant,
    /// Volume de la session, en pour cent ; transmis au pipeline audio de chaque fichier (2.13).
    volume: i32,
    /// Réglages de traitement audio de la session (Voix claires, Mode nuit) ; transmis à chaque ouverture.
    audio_processing: AudioProcessing,
    /// Mesure de sonie confinée en parallèle (#7), annulée au changement de fichier/piste et à la fermeture.
    normalization: NormalizationController,
    /// Langue audio retenue pour l'ouverture des fichiers.
    audio_language: Option<SubtitleLanguage>,
    /// Piste audio sans langue retenue pour le fichier en cours d'ouverture (consommée une fois).
    audio_track_id: Option<u32>,
    /// Anciens pilotes audio en cours d'arrêt asynchrone, conservés entre sessions `Play` (<= 2 processus).
    stopping_audio: StoppingAudio,
}

impl Worker {
    fn new(config: EngineConfig, sink: Sink, supervisor: std::sync::Arc<Supervisor>) -> Worker {
        let size = config.window.map_or((1280, 720), |w| (w.width, w.height));
        let measure_runner = Arc::new(ConfinedMeasureRunner::new(Arc::clone(&supervisor), config.audio_exe.clone()));
        Worker {
            config,
            sink,
            supervisor,
            renderer: None,
            gpu_recovery: GpuRecovery::default(),
            size,
            phase: Phase::Idle,
            serial: 0,
            session_serial: 0,
            origin: Instant::now(),
            volume: 100,
            audio_processing: AudioProcessing::default(),
            normalization: NormalizationController::new(NormalizationSettings::default(), measure_runner),
            audio_language: None,
            audio_track_id: None,
            stopping_audio: StoppingAudio::default(),
        }
    }

    fn run(mut self, inbox: &Receiver<Command>) {
        // Commande lue d'avance par la fusion des redimensionnements, à traiter avant toute autre.
        let mut pending: Option<Command> = None;
        loop {
            let command = if let Some(command) = pending.take() {
                Some(command)
            } else if matches!(self.phase, Phase::Idle) {
                match inbox.recv() {
                    Ok(command) => Some(command),
                    Err(_) => break,
                }
            } else {
                match inbox.try_recv() {
                    Ok(command) => Some(command),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => break,
                }
            };
            if let Some(command) = command {
                let (command, next) = coalesce_resizes(command, inbox);
                pending = next;
                if !self.handle(command) {
                    break;
                }
                continue;
            }
            self.step();
        }
        self.close_session();
    }

    /// `false` : arrêt demandé.
    fn handle(&mut self, command: Command) -> bool {
        match command {
            Command::Open { path, serial, resume_secs, intro_secs } => {
                self.close_session();
                self.serial = serial;
                self.session_serial = serial;
                if let Err(kind) = self.begin_analysis(&path, resume_secs, intro_secs) {
                    self.fail(kind);
                }
            }
            Command::Pause => {
                if let Err(kind) = self.request_pause() {
                    self.fail(kind);
                }
            }
            Command::Resume => {
                if let Err(kind) = self.request_resume() {
                    self.fail(kind);
                }
            }
            Command::StepFrame => {
                if let Err(kind) = self.request_step() {
                    self.fail(kind);
                }
            }
            Command::Rate(percent) => {
                if let Phase::Playing(play) = &mut self.phase {
                    play.set_rate(percent, &self.sink, self.serial);
                }
            }
            Command::Volume(percent) => {
                let volume = percent.clamp(0, 100);
                self.volume = volume;
                if let Phase::Playing(play) = &mut self.phase {
                    play.set_volume(volume);
                }
            }
            Command::NextAudioTrack => {
                if let Phase::Playing(play) = &mut self.phase {
                    play.request_next_audio_track(&self.sink, self.serial);
                }
            }
            Command::SelectAudioTrack { track_id } => {
                if let Phase::Playing(play) = &mut self.phase {
                    play.request_audio_track(track_id, &self.sink, self.serial);
                }
            }
            Command::SetAudioLanguage(language) => {
                self.audio_language = language;
            }
            Command::SetAudioTrackId(track_id) => {
                self.audio_track_id = track_id;
            }
            Command::AdjustAudioDelay { delta_ms } => {
                if let Phase::Playing(play) = &mut self.phase {
                    play.adjust_audio_delay(delta_ms, &self.sink, self.serial);
                }
            }
            Command::ResetAudioDelay => {
                if let Phase::Playing(play) = &mut self.phase {
                    play.reset_audio_delay(&self.sink, self.serial);
                }
            }
            Command::SetAudioProcessing(processing) => {
                self.audio_processing = processing;
                if let Phase::Playing(play) = &mut self.phase {
                    play.set_audio_processing(processing);
                }
            }
            Command::SetAudioNormalization(settings) => {
                if let Some(update) = self.normalization.update_settings(settings)
                    && let Phase::Playing(play) = &mut self.phase
                {
                    play.set_normalization_gain_db(update.gain_db);
                    (self.sink)(Event::AudioNormalization { status: update.status, serial: self.serial });
                }
            }
            Command::OpenExternalAudio { file, label, session_serial } => {
                if let Phase::Playing(play) = &mut self.phase {
                    dispatch_open_external_audio(
                        self.session_serial,
                        session_serial,
                        play,
                        file,
                        label.0,
                        &self.sink,
                        self.serial,
                    );
                }
            }
            Command::SelectExternalAudio => {
                if let Phase::Playing(play) = &mut self.phase {
                    play.request_select_external_audio(&self.sink, self.serial);
                }
            }
            Command::Seek { target_us, serial } => {
                self.serial = serial;
                if let Err(kind) = self.request_seek(target_us) {
                    self.fail(kind);
                }
            }
            Command::Resize { width, height } => {
                self.size = (width, height);
                if let Some(renderer) = &mut self.renderer
                    && let Err(error) = renderer.resize(width, height)
                {
                    self.fail_render(&error);
                }
            }
            Command::SetColor(setting) => {
                self.config.color = setting;
                if let Some(renderer) = &mut self.renderer
                    && let Err(error) = renderer.set_color_setting(setting)
                {
                    self.fail_render(&error);
                }
            }
            Command::Close => self.close_session(),
            Command::Stats => {
                if let Err(kind) = self.request_stats() {
                    self.fail(kind);
                }
            }
            #[cfg(feature = "test-hooks")]
            Command::LoseGpu => {
                if let Some(renderer) = &self.renderer {
                    renderer.remove_device_for_test();
                }
            }
            Command::Capture(reply) => {
                let result =
                    self.renderer.as_mut().ok_or(RenderError::NothingToShow).and_then(Renderer::capture_display);
                let _ = reply.send(result);
            }
            Command::Shutdown => return false,
        }
        true
    }

    // --- Ouverture ---------------------------------------------------------------------------------------------

    fn begin_analysis(
        &mut self,
        path: &std::path::Path,
        resume_secs: Option<u32>,
        intro_secs: Option<u32>,
    ) -> Result<(), ErrorKind> {
        let file = open_file(path)?;
        let spec = ChildSpec {
            exe: self.config.analyze_exe.clone(),
            args: Vec::new(),
            work_dir: None,
            policies: Policies::STRICT,
            confinement: Confinement::AppContainer(AppContainerProfile::ANALYZE),
        };
        let child = self
            .supervisor
            .spawn(&spec, Peer::Analyze, self.config.timeouts)
            .map_err(|error| map::kind_of_spawn(&error))?;
        self.phase = Phase::Analyzing(Box::new(Analysis { child, file, probe: None, resume_secs, intro_secs }));
        Ok(())
    }

    fn step_analysis(&mut self) {
        let Phase::Analyzing(analysis) = &mut self.phase else { return };
        let outcome = match analysis.child.next_event(POLL) {
            None => return,
            // Poignée de main du fils : seulement alors le principal peut lui envoyer l'`Open` (sinon hors séquence).
            // La sonde reçoit une poignée `FILE_FLAG_RANDOM_ACCESS` indépendante (repli vers la poignée normale
            // si `ReOpenFile` échoue) ; la lecture continue avec `analysis.file` inchangé.
            Some(ChildEvent::Message(Message::Hello { .. })) => {
                #[cfg(windows)]
                let sent = send_probe_open(&analysis.file, utsushi_process::reopen_read_only_random_access, |handle| {
                    match handle {
                        ProbeHandle::RandomAccess(probe_file) => analysis.child.open_nowait(&probe_file, 1, 0),
                        ProbeHandle::Normal(normal_file) => analysis.child.open(normal_file, 1, 0),
                    }
                });
                #[cfg(not(windows))]
                let sent = analysis.child.open(&analysis.file, 1, 0);
                if let Err(error) = sent {
                    Err(map::kind_of_send(&error))
                } else {
                    return;
                }
            }
            Some(ChildEvent::Message(Message::Probe(info))) => {
                analysis.probe = Some(info);
                return;
            }
            // Le fils sort seul après sa réponse : `Probe` puis `Exited(0)` est la fin normale (docs/PROCESSUS.md).
            Some(ChildEvent::Failed(Failure::Exited(0))) => match analysis.probe.take() {
                Some(info) => map::check_probe(&info).map(|()| info),
                None => Err(ErrorKind::DecoderStopped),
            },
            Some(ChildEvent::Failed(failure)) => Err(map::kind_of_failure(&failure)),
            Some(ChildEvent::Message(_)) => Err(ErrorKind::DecoderFault),
        };
        let Phase::Analyzing(analysis) = std::mem::replace(&mut self.phase, Phase::Idle) else { return };
        let started = outcome.and_then(|info| self.begin_decode(*analysis, &info));
        if let Err(kind) = started {
            self.fail(kind);
        }
    }

    fn plan_audio_for_open(&mut self, tracks: &[utsushi_ipc::TrackInfo]) -> crate::piste_audio::AudioPlan {
        plan_audio_with_preferences(tracks, self.audio_track_id.take(), self.audio_language)
    }

    fn begin_decode(&mut self, analysis: Analysis, info: &ProbeInfo) -> Result<(), ErrorKind> {
        drop(analysis.child);
        let video = info.video.clone().ok_or(ErrorKind::Unsupported)?;
        let luid = self.ensure_renderer()?.luid();
        let (child, packet_channel) = if uses_packet_channel(info) {
            let hevc_store_dir = if info.video.as_ref().is_some_and(|v| v.codec == Codec::Hevc) {
                let pkg = query_verified_hevc_appx_package().ok_or(ErrorKind::SystemExtensionMissing)?;
                Some(pkg.install_dir)
            } else {
                None
            };
            let (child, pair) = self.spawn_packet_pair(luid, hevc_store_dir)?;
            (child, Some(pair))
        } else {
            let spec = decode_child_spec(self.config.decode_exe.clone(), luid);
            let child = self
                .supervisor
                .spawn(&spec, Peer::Decode, self.config.timeouts)
                .map_err(|error| map::kind_of_spawn(&error))?;
            (child, None)
        };
        let duration_us = i64::try_from(info.duration_ms).unwrap_or(0).saturating_mul(1000);
        let file_size = analysis.file.metadata().ok().map(|meta| meta.len());
        let (start_us, from_intro) = start_position(analysis.resume_secs, analysis.intro_secs, duration_us);
        (self.sink)(Event::Probed { serial: self.serial, info: Box::new(info.clone()), file_size });
        // R4 + langue audio retenue + piste sans langue par fichier : priorité choix propre au fichier, puis langue
        // générale retenue, puis règle habituelle ; ouverte directement au démarrage.
        let mut plan = self.plan_audio_for_open(&info.tracks);
        let mut audio_tracks = AudioTracks::from_probe(&info.tracks);
        let mut audio_retry = None;
        let mut audio = None;
        let mut queued_audio_swap = None;
        if plan.none_readable {
            (self.sink)(Event::AudioNotice { error: UserError::new(ErrorKind::UnsupportedAudio), serial: self.serial });
        } else if let Some(first) = plan.candidates.pop_front() {
            let supervisor = std::sync::Arc::clone(&self.supervisor);
            let (audio_exe, timeouts) = (self.config.audio_exe.clone(), self.config.timeouts);
            let file = analysis.file.try_clone().map_err(|_| ErrorKind::AudioStopped);
            let spawn = move |start: AudioStart| -> Result<AudioThread, ErrorKind> {
                let file = file.as_ref().map_err(|kind| *kind)?;
                AudioThread::spawn_with_track(
                    std::sync::Arc::clone(&supervisor),
                    audio_exe.clone(),
                    timeouts,
                    file,
                    start.start_us,
                    start.paused,
                    start.volume,
                    start.track_id,
                )
            };
            if self.stopping_audio.reap() < 2 {
                match spawn(AudioStart { track_id: first.track_id, start_us, paused: false, volume: self.volume }) {
                    Ok(driver) => {
                        audio_tracks.set_active_rank(first.rank);
                        audio = Some(driver);
                    }
                    Err(kind) => (self.sink)(Event::AudioNotice { error: UserError::new(kind), serial: self.serial }),
                }
                if audio.is_some() {
                    audio_retry = Some(AudioRetry::new(plan.candidates, plan.default_skipped, Box::new(spawn)));
                }
            } else {
                // Deux anciens pilotes de la session precedente terminent encore : ouverture differee non bloquante.
                audio_retry = Some(AudioRetry::new(plan.candidates, plan.default_skipped, Box::new(spawn)));
                queued_audio_swap = Some(QueuedAudioSwap {
                    target: SwapTarget::Initial { rank: first.rank, track_id: first.track_id },
                    queued_at: Instant::now(),
                });
            }
        }
        if let Some(driver) = audio.as_mut() {
            driver.set_volume(self.volume);
            driver.set_processing(self.audio_processing);
        }
        let audio_spawner: ExternalAudioSpawner<AudioThread> = {
            let supervisor = std::sync::Arc::clone(&self.supervisor);
            let (audio_exe, timeouts) = (self.config.audio_exe.clone(), self.config.timeouts);
            Box::new(move |file: &File, start: AudioStart| {
                AudioThread::spawn_with_track(
                    std::sync::Arc::clone(&supervisor),
                    audio_exe.clone(),
                    timeouts,
                    file,
                    start.start_us,
                    start.paused,
                    start.volume,
                    start.track_id,
                )
            })
        };
        let initial_tracks = audio_tracks.menu_entries();
        let initial_multichannel = audio_tracks.active_is_multichannel();
        let initial_normalized_track = audio_tracks.active();
        self.phase = Phase::Playing(Box::new(Play {
            child,
            container: info.container,
            video,
            packet_channel,
            audio,
            audio_retry,
            audio_spawner: Some(audio_spawner),
            external_audio: None,
            external_audio_active: false,
            pending_audio_swap: None,
            queued_audio_swap,
            stopping_audio: self.stopping_audio.clone(),
            audio_swap_timeout: EXTERNAL_AUDIO_OPEN_TIMEOUT,
            audio_tracks,
            pending_switch: None,
            relaunches: Relaunches::default(),
            held_after_end: false,
            audio_volume: self.volume,
            audio_processing: self.audio_processing,
            normalization_gain_db: 0.0,
            normalized_track: initial_normalized_track,
            pending_measure: None,
            pending_audio_notice: None,
            demux_finished: false,
            _file: analysis.file,
            open_start_us: start_us,
            from_intro,
            epoch: 1,
            duration_us,
            queue: VecDeque::new(),
            pacer: Pacer::default(),
            requested_rate: 100,
            paused: false,
            eos: false,
            ended_sent: false,
            started: false,
            seek: SeekState::new(),
            seeking: false,
            seek_pending_present: false,
            show_one: false,
            pending_steps: 0,
            child_stepping: false,
            last_shown_pts: None,
            last_position_sent: None,
            resume_target_us: start_us,
            announce_position: false,
            confirmed_fence: 0,
            matrix: None,
            sar: info.video.as_ref().and_then(|video| video.sar).map(|sar| (u32::from(sar.num), u32::from(sar.den))),
            aspect: (0, 0),
            chapters: info.chapters.clone(),
            audio_sync: AudioSyncState::default(),
            speed_mute: SpeedMute::default(),
            audio_delay_us: 0,
            audio_tail: AudioTail::default(),
        }));
        if !initial_tracks.is_empty() {
            (self.sink)(Event::AudioTracks {
                entries: initial_tracks,
                multichannel: initial_multichannel,
                serial: self.serial,
            });
        }
        if let Phase::Playing(play) = &mut self.phase {
            if play.audio.is_some() {
                let track_id = play.audio_tracks.active_track_id();
                let update = self.normalization.start_source(&play._file, track_id);
                play.set_normalization_gain_db(update.gain_db);
                (self.sink)(Event::AudioNormalization { status: update.status, serial: self.serial });
            } else if play.queued_audio_swap.is_none() {
                self.normalization.cancel_and_wait();
                (self.sink)(Event::AudioNormalization { status: self.normalization.status(), serial: self.serial });
            }
        }
        Ok(())
    }

    /// Crée le tube OS duplex direct (#16) et lance la paire confinée `utsushi-analyze-child --demux-stream`
    /// + `utsushi-decode --packet-ipc` sans aucun repli non confiné (CF2d.3-3).
    fn spawn_packet_pair(&self, luid: u64, hevc_store_dir: Option<PathBuf>) -> Result<(Child, PacketPair), ErrorKind> {
        let (analyze_pipe, decode_pipe) = create_duplex_pipe().map_err(|_| ErrorKind::DecoderStopped)?;
        let demux = self
            .supervisor
            .spawn_demux_stream(self.config.analyze_exe.clone(), &analyze_pipe, self.config.timeouts)
            .map_err(|error| map::kind_of_spawn(&error))?;
        // Ferme immédiatement l'extrémité côté analyze dans le principal : seul le fils la détient.
        drop(analyze_pipe);
        let decode_spec = decode_packet_child_spec(self.config.decode_exe.clone(), luid, hevc_store_dir.as_deref())?;
        let child = match self.supervisor.spawn(&decode_spec, Peer::Decode, self.config.timeouts) {
            Ok(child) => child,
            Err(error) => {
                // `demux` est arrêté par son Drop avant retour d'erreur (0 processus orphelin, 0 fuite).
                drop(demux);
                return Err(map::kind_of_spawn(&error));
            }
        };
        Ok((child, PacketPair { demux, decode_pipe: Some(decode_pipe), hevc_store_dir }))
    }

    #[allow(unsafe_code)]
    fn ensure_renderer(&mut self) -> Result<&mut Renderer, ErrorKind> {
        if self.gpu_lost() {
            // À détruire avant d'en créer un autre : tant qu'une référence reste, D3D12 rend le même périphérique perdu.
            self.renderer = None;
        }
        if self.renderer.is_none() {
            // SAFETY : la fenêtre fille de la vidéo vit sur le fil de l'interface et survit au moteur : l'interface
            // arrête le moteur (jointure) avant de la détruire.
            let window = self
                .config
                .window
                .map(|target| unsafe { WindowTarget::from_hwnd(target.hwnd, self.size.0.max(1), self.size.1.max(1)) });
            let config = RendererConfig { color: self.config.color, ..RendererConfig::default() };
            self.renderer = Some(Renderer::new(config, window).map_err(|e| map::kind_of_render(&e))?);
        }
        self.renderer.as_mut().ok_or(ErrorKind::Internal)
    }

    // --- Lecture -----------------------------------------------------------------------------------------------

    fn step(&mut self) {
        match &self.phase {
            Phase::Idle => {}
            Phase::Analyzing(_) => self.step_analysis(),
            Phase::Playing(_) => self.step_play(),
        }
    }

    fn step_play(&mut self) {
        let Worker { phase, renderer, sink, serial, origin, normalization, .. } = self;
        let (Phase::Playing(play), Some(renderer)) = (phase, renderer.as_mut()) else { return };
        let ready = !play.paused && !play.queue.is_empty();
        let wait = if ready { Duration::from_millis(1) } else { POLL };
        if let Err(stop) = play.step_once(renderer, sink, *serial, *origin, wait) {
            self.fail_play(stop);
            return;
        }
        sync_normalization(play, normalization, sink, *serial);
    }

    fn request_pause(&mut self) -> Result<(), ErrorKind> {
        let should_recycle = {
            let Phase::Playing(play) = &mut self.phase else { return Ok(()) };
            play.request_pause();
            let seek_in_progress = play.seek_in_progress();
            play.child
                .handle_count()
                .is_ok_and(|handles| should_recycle_decode_child(handles, RecyclePoint::Pause, seek_in_progress))
        };
        if should_recycle {
            self.recycle_decode_child()?;
        }
        Ok(())
    }

    /// Relance `utsushi-decode` (et la paire `analyze` + tube duplex en mode MKV/MOV, CF2d.3-2) à la
    /// pause quand son nombre de poignées dépasse le seuil (issue #124, #131), en conservant le fichier,
    /// la position courante, l'état pause et l'image affichée jusqu'à la première image du nouveau fils.
    fn recycle_decode_child(&mut self) -> Result<(), ErrorKind> {
        let luid = self.ensure_renderer()?.luid();
        let packet_hevc_dir = if let Phase::Playing(play) = &mut self.phase {
            play.child.stop();
            // La paire reste en place jusqu'à son remplacement : un nouvel essai après un échec en a besoin.
            play.packet_channel.as_mut().map(|pair| {
                pair.demux.stop();
                pair.hevc_store_dir.clone()
            })
        } else {
            None
        };
        if let Some(renderer) = &mut self.renderer {
            renderer.prepare_recycle().map_err(|e| map::kind_of_render(&e))?;
        }
        let (child, new_pair) = if let Some(hevc_store_dir) = packet_hevc_dir {
            let (child, pair) = self.spawn_packet_pair(luid, hevc_store_dir)?;
            (child, Some(pair))
        } else {
            let spec = decode_child_spec(self.config.decode_exe.clone(), luid);
            let child = self
                .supervisor
                .spawn(&spec, Peer::Decode, self.config.timeouts)
                .map_err(|error| map::kind_of_spawn(&error))?;
            (child, None)
        };
        let Phase::Playing(play) = &mut self.phase else { return Ok(()) };
        play.recycle_with(child);
        play.packet_channel = new_pair;
        Ok(())
    }

    fn request_seek(&mut self, target_us: i64) -> Result<(), ErrorKind> {
        let (Phase::Playing(play), Some(renderer)) = (&mut self.phase, self.renderer.as_mut()) else { return Ok(()) };
        let res = play.request_seek(target_us, renderer).map_err(Stop::kind);
        if let Some(kind) = play.pending_audio_notice.take() {
            (self.sink)(Event::AudioNotice { error: UserError::new(kind), serial: self.serial });
        }
        res
    }

    fn request_step(&mut self) -> Result<(), ErrorKind> {
        let Phase::Playing(play) = &mut self.phase else { return Ok(()) };
        play.request_step().map_err(Stop::kind)
    }

    fn request_resume(&mut self) -> Result<(), ErrorKind> {
        let (Phase::Playing(play), Some(renderer)) = (&mut self.phase, self.renderer.as_mut()) else { return Ok(()) };
        let res = play.request_resume(renderer).map_err(Stop::kind);
        if let Some(kind) = play.pending_audio_notice.take() {
            (self.sink)(Event::AudioNotice { error: UserError::new(kind), serial: self.serial });
        }
        res
    }

    /// Demande le débit vidéo courant (2.16) ; sans effet tant que le pool n'est pas annoncé.
    fn request_stats(&mut self) -> Result<(), ErrorKind> {
        let Phase::Playing(play) = &mut self.phase else { return Ok(()) };
        if !play.seek.is_pool_ready() {
            return Ok(());
        }
        play.child.send(Message::Stats { epoch: play.epoch }).map_err(|e| map::kind_of_send(&e))
    }

    // --- Fin de session et erreurs -----------------------------------------------------------------------------

    /// Retire tous les pilotes audio de la session courante vers `self.stopping_audio` avant de la fermer.
    fn retire_session_audio(&mut self) {
        if let Phase::Playing(mut play) = std::mem::replace(&mut self.phase, Phase::Idle) {
            play.retire_all_audio();
        }
    }

    /// Libère le fils courant et le pool du rendu (sans événement).
    fn close_session(&mut self) {
        self.normalization.cancel_and_wait();
        self.retire_session_audio();
        if let Some(renderer) = &mut self.renderer {
            let _ = renderer.release_pool();
        }
    }

    fn gpu_lost(&self) -> bool {
        self.renderer.as_ref().is_some_and(Renderer::is_device_lost)
    }

    /// Recrée le rendu et relance le décodage au même endroit (#26). Le fils de décodage repart aussi : ses textures
    /// partagées et son décodeur matériel dépendaient du GPU perdu. `false` : limite d'essais atteinte.
    fn recover_gpu(&mut self) -> bool {
        let mut recovery = std::mem::take(&mut self.gpu_recovery);
        let recovered = recovery.run(|| {
            let Phase::Playing(play) = &self.phase else { return false };
            let (target_us, paused) = (play.restart_target_us(), play.paused);
            if self.recycle_decode_child().is_err() {
                return false;
            }
            if let Phase::Playing(play) = &mut self.phase {
                play.restart_at(target_us, paused);
            }
            true
        });
        self.gpu_recovery = recovery;
        recovered
    }

    /// La perte du GPU se manifeste par n'importe quelle erreur (rendu, décodeur, délai) : c'est l'état du
    /// périphérique qui la fait reconnaître, pas `kind`.
    fn fail(&mut self, mut kind: ErrorKind) {
        let gave_up = matches!(self.phase, Phase::Playing(_)) && self.gpu_lost();
        if gave_up {
            if self.recover_gpu() {
                return;
            }
            kind = ErrorKind::DisplayFault;
        }
        self.close_session();
        if gave_up {
            // Un rendu perdu ne sert plus : le prochain fichier le recrée.
            self.renderer = None;
        }
        (self.sink)(Event::Failed { error: UserError::new(kind), serial: self.serial });
    }

    fn fail_render(&mut self, error: &RenderError) {
        if self.gpu_lost() {
            if !matches!(self.phase, Phase::Playing(_)) {
                // Rien ne joue : le prochain fichier recrée le rendu.
                self.renderer = None;
                return;
            }
        } else if matches!(error, RenderError::Gpu(_)) {
            // Rendu inutilisable : le prochain fichier le recrée.
            self.retire_session_audio();
            self.renderer = None;
        }
        self.fail(map::kind_of_render(error));
    }

    fn fail_play(&mut self, stop: Stop) {
        match stop {
            Stop::Kind(kind) => self.fail(kind),
            Stop::Render(error) => self.fail_render(&error),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.retire_session_audio();
    }
}

/// Descripteur commun de lancement de `utsushi-decode` (ouverture initiale et recyclage #131),
/// confine sous le profil AppContainer dedie `utsushi.decode` (lot D10.2).
fn decode_child_spec(exe: PathBuf, luid: u64) -> ChildSpec {
    ChildSpec {
        exe,
        args: vec!["--luid".into(), format!("{luid:x}")],
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::DECODE),
    }
}

/// Indique si le flux doit emprunter le canal de paquets v2 (`utsushi-analyze-child --demux-stream`
/// -> `utsushi-decode --packet-ipc`) : MOV, MKV et AVI MPEG-4 Part 2 (Xvid/DivX, F.6b.4).
/// AVI H.264 et MP4 restent sur `IMFSourceReader` confine (F.6a / lot 1).
fn uses_packet_channel(info: &ProbeInfo) -> bool {
    matches!(info.container, Container::Mov | Container::Mkv)
        || (info.container == Container::Avi && info.video.as_ref().is_some_and(|v| v.codec == Codec::Mpeg4Part2))
}

/// Descripteur de lancement de `utsushi-decode --packet-ipc` pour MOV/MKV/AVI MPEG-4 Part 2,
/// toujours confiné sous `utsushi.decode` et `Policies::STRICT`.
fn decode_packet_child_spec(
    exe: PathBuf,
    luid: u64,
    hevc_store_dir: Option<&std::path::Path>,
) -> Result<ChildSpec, ErrorKind> {
    let mut args = vec!["--luid".into(), format!("{luid:x}"), "--packet-ipc".into()];
    if let Some(dir) = hevc_store_dir {
        if !dir.is_absolute() {
            return Err(ErrorKind::Internal);
        }
        let Some(dir_str) = dir.to_str() else {
            return Err(ErrorKind::Internal);
        };
        args.push("--hevc-store-dir".into());
        args.push(dir_str.to_owned());
    }
    Ok(ChildSpec {
        exe,
        args,
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::DECODE),
    })
}

/// Pourquoi la lecture s'arrête.
#[derive(Debug)]
enum Stop {
    Kind(ErrorKind),
    Render(RenderError),
}

impl Stop {
    fn kind(self) -> ErrorKind {
        match self {
            Stop::Kind(kind) => kind,
            Stop::Render(error) => map::kind_of_render(&error),
        }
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

impl<C: DecodeChild, D: DemuxPeer, S: AudioControl> Play<C, D, S> {
    fn step_once(
        &mut self,
        renderer: &mut impl VideoRenderer,
        sink: &Sink,
        serial: u32,
        origin: Instant,
        wait: Duration,
    ) -> Result<(), Stop> {
        self.poll_demux()?;
        self.poll_audio(sink, serial);
        self.check_something_plays()?;
        match self.child.next_event(wait) {
            None => {}
            Some(ChildEvent::Failed(failure)) => return Err(self.attribute_decode_failure(&failure)),
            Some(ChildEvent::Message(message)) => {
                self.on_message(message, renderer, sink, serial).map_err(|stop| self.prefer_decoder_report(stop))?;
            }
        }
        self.confirm_fences(renderer);
        self.present(renderer, sink, serial, origin)?;
        self.release_done(renderer)
    }

    /// Fait avancer le fils audio confiné et isole toute panne ou format non pris en charge (Opus, DTS, crash) :
    /// le fils audio est arrêté, la vidéo continue sans son et l'incident est attribué au son.
    fn poll_audio(&mut self, sink: &Sink, serial: u32) {
        if let Some(kind) = self.pending_audio_notice.take() {
            sink(Event::AudioNotice { error: UserError::new(kind), serial });
        }
        self.poll_pending_audio_swap(sink, serial);
        let Some(audio) = self.audio.as_mut() else { return };
        let active_file = if self.external_audio_active {
            self.external_audio.as_ref().map_or(&self._file, |src| &src.file)
        } else {
            &self._file
        };
        match audio.poll(active_file) {
            Ok(()) => {
                let sounding = audio.blocks_received() > 0;
                self.relaunches.heard |= sounding;
                let steady = sounding && !self.paused && !self.speed_mute.is_silent();
                self.relaunches.tick(steady, self.resume_target_us);
                let announce = if sounding { self.relaunches.pending.take().and_then(|p| p.announce) } else { None };
                // Issue d'une bascule demandée par l'utilisateur (M.1).
                if let Some(result) = audio.take_track_result()
                    && let Some(index) = self.pending_switch.take()
                {
                    match result {
                        Ok(track_id) => {
                            announce_track(&mut self.audio_tracks, index, sink, serial);
                            self.normalization_gain_db = 0.0;
                            self.normalized_track = Some(index);
                            self.pending_measure = Some(PendingMeasure::Internal { track_id: Some(track_id) });
                        }
                        Err(kind) => {
                            if std::mem::take(&mut self.held_after_end) {
                                audio.set_paused(self.speed_mute.paused(self.paused));
                            }
                            // Refus typé du décodeur : la piste précédente continue, celle-ci n'est plus proposée (4.4).
                            // Un échec de transport (`AudioStopped`) ne dit rien de la piste : elle reste proposée.
                            if kind == ErrorKind::UnsupportedAudio {
                                self.audio_tracks.mark_unreadable(index);
                            }
                            sink(Event::AudioNotice { error: UserError::new(kind), serial });
                            sink(Event::AudioTracks {
                                entries: self.audio_tracks.menu_entries(),
                                multichannel: self.audio_tracks.active_is_multichannel(),
                                serial,
                            });
                        }
                    }
                }
                if let Some(index) = announce {
                    announce_track(&mut self.audio_tracks, index, sink, serial);
                }
                // Le son joue sur une autre piste que celle par défaut : un seul avis, dès le premier bloc.
                if audio.blocks_received() > 0
                    && let Some(retry) = self.audio_retry.as_mut()
                    && retry.notice_due()
                {
                    retry.notice_given();
                    sink(Event::AudioNotice { error: UserError::new(SKIPPED_NOTICE), serial });
                }
            }
            Err(kind) => {
                let played = audio.blocks_received() > 0;
                let (stuck, received_end) = (audio.decoder_stuck(), audio.received_end_us());
                self.clear_active_audio();
                self.relaunches.heard |= played;
                // Décodeur coincé après du son, ou fils relancé mort sans un bloc : même piste, jamais une autre.
                let unproven = self.relaunches.pending.is_some() && !played;
                if unproven
                    && matches!(kind, ErrorKind::UnsupportedAudio | ErrorKind::UnsupportedAudioAc3)
                    && let Some(pending) = self.relaunches.pending
                    && let Some(index) = pending.announce
                {
                    // Piste demandée pendant la relance et illisible : refusée, et la piste active repart.
                    self.relaunches.pending = Some(Pending { announce: None, ..pending });
                    self.audio_tracks.mark_unreadable(index);
                    sink(Event::AudioNotice { error: UserError::new(kind), serial });
                    sink(Event::AudioTracks {
                        entries: self.audio_tracks.menu_entries(),
                        multichannel: self.audio_tracks.active_is_multichannel(),
                        serial,
                    });
                    // L'ancien gain éventuel appartenait à la piste refusée : si c'est une autre piste qui est refusée,
                    // on repart à 0 dB et `start_same_audio` reprogramme la mesure de la piste active ; si c'est la
                    // piste active elle-même qui est relancée, elle conserve son gain connu (cohérent avec le menu).
                    if self.audio_tracks.active() != Some(index) {
                        self.normalization_gain_db = 0.0;
                    }
                    if !self.start_same_audio(None, pending.start_us) {
                        self.relaunches.pending = None;
                        self.normalization_gain_db = 0.0;
                        self.pending_measure = Some(PendingMeasure::Cancel);
                        sink(Event::AudioNotice { error: UserError::new(ErrorKind::AudioStopped), serial });
                    }
                    return;
                }
                if unproven || (stuck && self.relaunches.heard) {
                    self.relaunch_stuck_audio(received_end, sink, serial);
                    return;
                }
                self.pending_switch = None;
                self.relaunches.pending = None;
                // Piste externe active : jamais de bascule silencieuse sur une piste interne.
                if self.external_audio_active {
                    sink(Event::AudioNotice { error: UserError::new(kind), serial });
                    return;
                }
                // Refus à l'ouverture (rien n'a joué) : piste suivante à la position courante, sans boucle.
                self.reap_stopping_audio();
                if !played
                    && self.live_audio_count() < 2
                    && let Some(retry) = self.audio_retry.as_mut()
                    && let Some(next) = retry.next(
                        SpeedMute::audio_target_us(self.resume_target_us, self.audio_delay_us),
                        self.speed_mute.paused(self.paused || self.held_after_end),
                        self.audio_volume,
                    )
                {
                    let rank = retry.last_rank();
                    self.normalization_gain_db = 0.0;
                    self.set_active_audio(next);
                    if let Some(rank) = rank {
                        self.audio_tracks.set_active_rank(rank);
                        sink(Event::AudioTracks {
                            entries: self.audio_tracks.menu_entries(),
                            multichannel: self.audio_tracks.active_is_multichannel(),
                            serial,
                        });
                    }
                    self.normalized_track = self.audio_tracks.active();
                    self.pending_measure =
                        Some(PendingMeasure::Internal { track_id: self.audio_tracks.active_track_id() });
                    return;
                }
                sink(Event::AudioNotice { error: UserError::new(kind), serial });
            }
        }
    }

    /// Point unique d'abandon d'un pilote audio : inscrit son `exit_flag` dans `stopping_audio`.
    fn retire_audio(&mut self, audio: S) {
        self.stopping_audio.retire(audio);
    }

    fn clear_active_audio(&mut self) {
        if let Some(old) = self.audio.take() {
            self.retire_audio(old);
        }
    }

    fn clear_pending_audio_swap(&mut self) {
        if let Some(old) = self.pending_audio_swap.take() {
            self.retire_audio(old.audio);
        }
    }

    /// Abandonne tous les pilotes audio de la session par le point unique (appele a la fermeture de session).
    fn retire_all_audio(&mut self) {
        self.clear_pending_audio_swap();
        self.clear_active_audio();
        self.queued_audio_swap = None;
    }

    fn set_active_audio(&mut self, mut audio: S) {
        self.clear_active_audio();
        audio.set_processing(self.audio_processing);
        if self.normalization_gain_db != 0.0 {
            audio.set_normalization_gain_db(self.normalization_gain_db);
        }
        self.audio = Some(audio);
    }

    fn set_pending_audio_swap(&mut self, mut pending: PendingAudioSwap<S>) {
        self.clear_pending_audio_swap();
        pending.audio.set_processing(self.audio_processing);
        self.pending_audio_swap = Some(pending);
    }

    /// Vrai si la piste audio réellement jouée (interne ou externe) est multicanal (> 2 canaux).
    fn active_audio_multichannel(&self) -> bool {
        if self.external_audio_active {
            self.audio.as_ref().is_some_and(|audio| audio.input_channels() > 2)
        } else {
            self.audio_tracks.active_is_multichannel()
        }
    }

    /// Purge les anciens pilotes audio dont le processus enfant est réellement terminé.
    fn reap_stopping_audio(&mut self) {
        self.stopping_audio.reap();
    }

    /// Nombre maximal de processus audio encore vivants (actif + candidat + en cours d'arrêt asynchrone).
    fn live_audio_count(&self) -> usize {
        usize::from(self.audio.is_some()) + usize::from(self.pending_audio_swap.is_some()) + self.stopping_audio.count()
    }

    /// Fait avancer un candidat en cours d'ouverture (piste externe, retour à l'interne ou ouverture initiale
    /// différée) et dépile une demande en attente dès que l'arrêt asynchrone d'un ancien pilote libère une place
    /// (<= 2 processus audio). Si l'ancien processus ne se termine pas avant `audio_swap_timeout`, la demande en file
    /// est abandonnée avec avis visible, sa poignée est fermée et le son actif continue.
    fn poll_pending_audio_swap(&mut self, sink: &Sink, serial: u32) {
        self.reap_stopping_audio();
        if self.pending_audio_swap.is_none()
            && let Some(queued) = self.queued_audio_swap.as_ref()
        {
            if self.live_audio_count() < 2 {
                let queued = self.queued_audio_swap.take().expect("queued_audio_swap present");
                self.start_audio_swap(queued.target, sink, serial);
            } else if queued.queued_at.elapsed() >= self.audio_swap_timeout {
                let queued = self.queued_audio_swap.take().expect("queued_audio_swap present");
                let is_external = matches!(queued.target, SwapTarget::External(_));
                drop(queued);
                let notice = if is_external { ErrorKind::ExternalAudioFailed } else { ErrorKind::AudioStopped };
                sink(Event::AudioNotice { error: UserError::new(notice), serial });
            }
        }
        let Some(pending) = self.pending_audio_swap.as_mut() else { return };
        let is_external = matches!(pending.target, SwapTarget::External(_));
        if pending.started_at.elapsed() >= self.audio_swap_timeout {
            self.clear_pending_audio_swap();
            let notice = if is_external { ErrorKind::ExternalAudioFailed } else { ErrorKind::AudioStopped };
            sink(Event::AudioNotice { error: UserError::new(notice), serial });
            return;
        }
        let poll_file = match &pending.target {
            SwapTarget::External(src) => &src.file,
            SwapTarget::Internal { .. } | SwapTarget::Initial { .. } | SwapTarget::InitialRetry { .. } => &self._file,
        };
        match pending.audio.poll(poll_file) {
            Err(kind) => {
                let target_internal = match pending.target {
                    SwapTarget::Internal { index } => Some(index),
                    SwapTarget::External(_) | SwapTarget::Initial { .. } | SwapTarget::InitialRetry { .. } => None,
                };
                let is_initial = matches!(pending.target, SwapTarget::Initial { .. });
                self.clear_pending_audio_swap();
                if is_initial {
                    self.retry_initial_audio(kind, sink, serial);
                    return;
                }
                if let Some(index) = target_internal
                    && kind == ErrorKind::UnsupportedAudio
                {
                    self.audio_tracks.mark_unreadable(index);
                    sink(Event::AudioTracks {
                        entries: self.audio_tracks.menu_entries(),
                        multichannel: self.active_audio_multichannel(),
                        serial,
                    });
                }
                let notice = if is_external { external_audio_error_kind(kind) } else { kind };
                sink(Event::AudioNotice { error: UserError::new(notice), serial });
            }
            Ok(()) => {
                if pending.audio.blocks_received() > 0 || pending.audio.has_ended() {
                    let pending = self.pending_audio_swap.take().expect("pending_audio_swap present");
                    self.commit_audio_swap(pending, sink, serial);
                }
            }
        }
    }

    /// Valide le candidat prêt : arrête l'ancien fils, synchronise le nouveau (position, vitesse, décalage `#357`,
    /// pause) et annonce le changement sans modifier `audio_language` ni `resume.dat` pour une piste externe (CB7).
    fn commit_audio_swap(&mut self, pending: PendingAudioSwap<S>, sink: &Sink, serial: u32) {
        let mut audio = pending.audio;
        let open_target_us = pending.open_target_us;
        // L'ancien fils ne s'arrête qu'après le premier bloc valide (ou fin de flux) du nouveau.
        self.clear_active_audio();
        self.pending_switch = None;
        self.relaunches = Relaunches::default();
        self.relaunches.heard = audio.blocks_received() > 0;
        self.audio_sync.reset();
        self.pacer.reset();
        self.audio_tail.reset();

        let percent = self.pacer.rate_percent();
        audio.set_volume(self.audio_volume);
        if audio.rate_percent() != percent as i32 {
            audio.set_rate(percent as i32);
        }
        self.held_after_end |= self.ended_sent;
        let paused = self.speed_mute.paused(self.paused || self.held_after_end);
        let now_target_us = SpeedMute::audio_target_us(self.resume_target_us, self.audio_delay_us);
        // Recale aussi en pause et hors vitesse audible (ex. 250 %) pour qu'un saut fait pendant l'ouverture soit
        // déjà appliqué au moment de la reprise.
        if now_target_us.abs_diff(open_target_us) > 50_000 {
            let _ = audio.seek(now_target_us);
        }
        audio.set_paused(paused);
        self.normalization_gain_db = 0.0;
        self.set_active_audio(audio);

        match pending.target {
            SwapTarget::External(src) => {
                let label = src.label.clone();
                self.normalized_track = None;
                self.pending_measure = pending_measure_for_external(src.file.try_clone());
                self.external_audio = Some(src);
                self.external_audio_active = true;
                self.audio_tracks.clear_active();
                sink(Event::AudioTracks {
                    entries: self.audio_tracks.menu_entries(),
                    multichannel: self.active_audio_multichannel(),
                    serial,
                });
                sink(Event::ExternalAudioTrack { label: utsushi_ui::osd::HiddenText(label), serial });
            }
            SwapTarget::Internal { index } => {
                self.external_audio_active = false;
                announce_track(&mut self.audio_tracks, index, sink, serial);
                let track_id = self.audio_tracks.entries()[index].track_id;
                self.normalized_track = Some(index);
                self.pending_measure = Some(PendingMeasure::Internal { track_id });
            }
            SwapTarget::Initial { rank, track_id } => {
                self.external_audio_active = false;
                self.audio_tracks.set_active_rank(rank);
                let track_id = self.audio_tracks.active_track_id().or(track_id);
                self.normalized_track = self.audio_tracks.active();
                self.pending_measure = Some(PendingMeasure::Internal { track_id });
                sink(Event::AudioTracks {
                    entries: self.audio_tracks.menu_entries(),
                    multichannel: self.active_audio_multichannel(),
                    serial,
                });
                if let Some(retry) = self.audio_retry.as_mut()
                    && retry.notice_due()
                {
                    retry.notice_given();
                    sink(Event::AudioNotice { error: UserError::new(SKIPPED_NOTICE), serial });
                }
            }
            SwapTarget::InitialRetry { .. } => {
                self.normalized_track = self.audio_tracks.active();
                self.pending_measure = Some(PendingMeasure::Internal { track_id: self.audio_tracks.active_track_id() });
            }
        }
    }

    /// Arrête tout candidat précédent et lance `target` immédiatement si au plus un processus audio est en vie ;
    /// sinon met `target` en attente non bloquante (dernier choix gagnant, poignée remplacée fermée aussitôt)
    /// jusqu'à la fin réelle du pilote en cours d'arrêt, sans couper le son actif.
    fn enqueue_audio_swap(&mut self, target: SwapTarget, sink: &Sink, serial: u32) {
        self.clear_pending_audio_swap();
        self.pending_switch = None;
        self.reap_stopping_audio();
        if self.live_audio_count() < 2 {
            self.queued_audio_swap = None;
            self.start_audio_swap(target, sink, serial);
        } else {
            self.queued_audio_swap = Some(QueuedAudioSwap { target, queued_at: Instant::now() });
        }
    }

    /// Lance effectivement le fils candidat pour `target` (précondition : `live_audio_count() < 2`).
    fn start_audio_swap(&mut self, target: SwapTarget, sink: &Sink, serial: u32) {
        let target_us = SpeedMute::audio_target_us(self.resume_target_us, self.audio_delay_us);
        let spawned = match &target {
            SwapTarget::External(src) => {
                let start = AudioStart { track_id: None, start_us: target_us, paused: true, volume: self.audio_volume };
                let Some(spawner) = self.audio_spawner.as_mut() else {
                    sink(Event::AudioNotice { error: UserError::new(ErrorKind::ExternalAudioFailed), serial });
                    return;
                };
                spawner(&src.file, start).map_err(external_audio_error_kind)
            }
            SwapTarget::Internal { index } => {
                let track_id = self.audio_tracks.entries()[*index].track_id;
                let start = AudioStart { track_id, start_us: target_us, paused: true, volume: self.audio_volume };
                if let Some(spawner) = self.audio_spawner.as_mut() {
                    spawner(&self._file, start)
                } else if let Some(retry) = self.audio_retry.as_mut() {
                    retry.relaunch(start)
                } else {
                    Err(ErrorKind::AudioStopped)
                }
            }
            SwapTarget::Initial { track_id, .. } => {
                let start =
                    AudioStart { track_id: *track_id, start_us: target_us, paused: true, volume: self.audio_volume };
                if let Some(spawner) = self.audio_spawner.as_mut() {
                    spawner(&self._file, start)
                } else if let Some(retry) = self.audio_retry.as_mut() {
                    retry.relaunch(start)
                } else {
                    Err(ErrorKind::AudioStopped)
                }
            }
            SwapTarget::InitialRetry { fallback_error } => {
                self.retry_initial_audio(*fallback_error, sink, serial);
                return;
            }
        };
        let mut audio = match spawned {
            Ok(audio) => audio,
            Err(kind) => {
                if matches!(target, SwapTarget::Initial { .. }) {
                    self.retry_initial_audio(kind, sink, serial);
                } else {
                    sink(Event::AudioNotice { error: UserError::new(kind), serial });
                }
                return;
            }
        };
        let percent = self.pacer.rate_percent();
        if percent != 100 {
            audio.set_rate(percent as i32);
        }
        self.set_pending_audio_swap(PendingAudioSwap {
            audio,
            target,
            started_at: Instant::now(),
            open_target_us: target_us,
        });
    }

    /// Repli d'ouverture initiale différée via `audio_retry`, en préservant la borne `<= 2` processus audio vivants.
    fn retry_initial_audio(&mut self, kind: ErrorKind, sink: &Sink, serial: u32) {
        self.reap_stopping_audio();
        let has_remaining = self.audio_retry.as_ref().is_some_and(|retry| retry.remaining() > 0);
        if !has_remaining {
            sink(Event::AudioNotice { error: UserError::new(kind), serial });
            return;
        }
        if self.live_audio_count() >= 2 {
            self.queued_audio_swap = Some(QueuedAudioSwap {
                target: SwapTarget::InitialRetry { fallback_error: kind },
                queued_at: Instant::now(),
            });
            return;
        }
        let target_us = SpeedMute::audio_target_us(self.resume_target_us, self.audio_delay_us);
        let next = self.audio_retry.as_mut().and_then(|retry| {
            let audio = retry.next(target_us, true, self.audio_volume)?;
            Some((audio, retry.last_rank().unwrap_or(0)))
        });
        let Some((mut audio, rank)) = next else {
            sink(Event::AudioNotice { error: UserError::new(kind), serial });
            return;
        };
        let percent = self.pacer.rate_percent();
        if percent != 100 {
            audio.set_rate(percent as i32);
        }
        self.set_pending_audio_swap(PendingAudioSwap {
            audio,
            target: SwapTarget::Initial { rank, track_id: None },
            started_at: Instant::now(),
            open_target_us: target_us,
        });
    }

    /// Ouvre un fichier audio externe en secours de la piste courante : tout candidat précédent est arrêté avant d'en
    /// lancer un nouveau (au plus deux fils audio en vie simultanément, attente non bloquante si arrêt asynchrone).
    fn request_open_external_audio(&mut self, file: File, label: String, sink: &Sink, serial: u32) {
        self.enqueue_audio_swap(SwapTarget::External(ExternalAudioSource { file, label }), sink, serial);
    }

    /// Réactive la piste audio externe déjà chargée pour la vidéo en cours (ou la relance après une panne du son).
    fn request_select_external_audio(&mut self, sink: &Sink, serial: u32) {
        if self.external_audio_active {
            if self.audio.is_some() {
                if let Some(src) = self.external_audio.as_ref() {
                    sink(Event::ExternalAudioTrack { label: utsushi_ui::osd::HiddenText(src.label.clone()), serial });
                }
                return;
            }
            self.held_after_end |= self.ended_sent;
            if !self.start_same_audio(None, None) {
                sink(Event::AudioNotice { error: UserError::new(ErrorKind::AudioStopped), serial });
            }
            return;
        }
        let Some(src) = self.external_audio.as_ref() else { return };
        let Ok(cloned) = src.file.try_clone() else {
            sink(Event::AudioNotice { error: UserError::new(ErrorKind::ExternalAudioUnreadable), serial });
            return;
        };
        let label = src.label.clone();
        self.request_open_external_audio(cloned, label, sink, serial);
    }

    /// Lance un fils audio de retour vers une piste interne du fichier vidéo pendant qu'une piste externe joue.
    fn begin_return_to_internal(&mut self, index: usize, sink: &Sink, serial: u32) {
        self.enqueue_audio_swap(SwapTarget::Internal { index }, sink, serial);
    }

    /// Relance, dans la limite permise, un son perdu par un décodeur coincé ; sinon le dit.
    fn relaunch_stuck_audio(&mut self, received_end: Option<i64>, sink: &Sink, serial: u32) {
        let pending = self.relaunches.pending;
        let announce = self.pending_switch.take().or(pending.and_then(|p| p.announce));
        let floor = received_end.or(pending.and_then(|p| p.start_us)).map(|us| us.saturating_add(SKIP_PAST_STUCK_US));
        if !self.relaunches.allow() || !self.start_same_audio(announce, floor) {
            self.relaunches.pending = None;
            sink(Event::AudioNotice { error: UserError::new(ErrorKind::AudioStopped), serial });
        }
    }

    /// Lance un fils sur la piste en cours (ou `announce`, demandée entre-temps), en avance sur l'image et au plus tôt à
    /// `floor`, en pause : il repart quand l'image l'a rejoint. Faux s'il n'a pas pu être lancé.
    fn start_same_audio(&mut self, announce: Option<usize>, floor: Option<i64>) -> bool {
        self.reap_stopping_audio();
        if self.live_audio_count() >= 2 {
            return false;
        }
        let relaunch_external = self.external_audio_active && announce.is_none();
        let track_id = if relaunch_external {
            None
        } else {
            announce
                .or(self.audio_tracks.active())
                .and_then(|index| self.audio_tracks.entries().get(index))
                .and_then(|entry| entry.track_id)
        };
        let percent = self.pacer.rate_percent();
        let start_us = if AUDIBLE_RATES.contains(&percent) {
            let start_us = self.speed_mute.lead_with_delay(percent, self.resume_target_us, floor, self.audio_delay_us);
            // L'ancre de l'image date du son perdu : la garder ferait sauter des images.
            self.pacer.reset();
            self.audio_sync.reset();
            start_us
        } else {
            let target = SpeedMute::audio_target_us(self.resume_target_us, self.audio_delay_us);
            floor.map_or(target, |floor| floor.max(target))
        };
        let start = AudioStart { track_id, start_us, paused: true, volume: self.audio_volume };
        let spawned = if relaunch_external {
            let Some(src) = self.external_audio.as_ref() else { return false };
            self.audio_spawner.as_mut().map(|spawner| spawner(&src.file, start))
        } else {
            self.audio_retry
                .as_mut()
                .map(|retry| retry.relaunch(start))
                .or_else(|| self.audio_spawner.as_mut().map(|spawner| spawner(&self._file, start)))
        };
        let Some(Ok(mut audio)) = spawned else {
            return false;
        };
        if percent != 100 {
            audio.set_rate(percent as i32);
        }
        let target_index = if relaunch_external { None } else { announce.or(self.audio_tracks.active()) };
        let current_normalized = self.normalized_track.or(self.audio_tracks.active());
        let switching_track = !relaunch_external && target_index.is_some() && current_normalized != target_index;
        if switching_track {
            self.normalization_gain_db = 0.0;
        }
        self.set_active_audio(audio);
        if switching_track {
            self.normalized_track = target_index;
            self.pending_measure = Some(PendingMeasure::Internal { track_id });
        }
        self.relaunches.pending = Some(Pending { announce, start_us: Some(start_us) });
        true
    }

    /// Un ordre refusé par le son : il est abandonné et cela sera dit, sauf décodeur coincé, que `poll_audio` relance.
    fn drop_audio(&mut self, kind: ErrorKind) {
        if self.audio.as_ref().is_some_and(AudioControl::decoder_stuck) {
            return;
        }
        self.clear_active_audio();
        self.pending_switch = None;
        self.pending_audio_notice = Some(kind);
    }

    /// Le rendu a échoué (typiquement : poignées d'un décodeur déjà mort, rejetées) : si le décodeur a laissé une
    /// défaillance en attente (erreur rapportée ou crash), c'est elle la cause et elle l'emporte sur l'échec du rendu.
    fn prefer_decoder_report(&mut self, stop: Stop) -> Stop {
        if !matches!(stop, Stop::Render(_)) {
            return stop;
        }
        match self.child.next_event(Duration::ZERO) {
            Some(ChildEvent::Failed(failure)) => self.attribute_decode_failure(&failure),
            _ => stop,
        }
    }

    /// Attribue une défaillance remontée par le décodeur en mode paire confinée : si le démultiplexeur
    /// a déjà remonté une erreur ou s'est terminé en panne, on lui attribue l'arrêt (`DecoderStopped` en cas de
    /// crash) sans aucune fenêtre d'attente arbitraire. Une sortie du démultiplexeur avec le code 0 est sa fin
    /// normale : elle ne l'emporte pas sur l'erreur rapportée par le décodeur (`DecoderFailed`).
    /// La fermeture prématurée du tube v1 sans `Eos`
    /// ni `Cancel` fait sortir le pont `utsushi-decode` sans `CorruptMedia` (`Failure::Exited`/`Lost` ->
    /// `DecoderStopped`), même si l'EOF arrive avant que Windows ne signale la fin du processus (CF2d.3-3).
    fn attribute_decode_failure(&mut self, decode_failure: &utsushi_process::Failure) -> Stop {
        let Some(pair) = self.packet_channel.as_mut() else {
            return Stop::Kind(map::kind_of_failure_for_codec(decode_failure, Some(self.video.codec)));
        };
        while let Some(ev) = pair.demux.next_event(Duration::ZERO) {
            match ev {
                ChildEvent::Failed(utsushi_process::Failure::Exited(0)) => self.demux_finished = true,
                ChildEvent::Failed(demux_failure) => {
                    return Stop::Kind(map::kind_of_failure_for_codec(&demux_failure, Some(self.video.codec)));
                }
                ChildEvent::Message(Message::Probe(_)) => {}
                ChildEvent::Message(_) => return Stop::Kind(ErrorKind::DecoderFault),
            }
        }
        if pair.demux.has_exited() && !self.demux_finished && pair.demux.exit_code() != Some(0) {
            return Stop::Kind(ErrorKind::DecoderStopped);
        }
        Stop::Kind(map::kind_of_failure_for_codec(decode_failure, Some(self.video.codec)))
    }

    /// Supervise le fils `utsushi-analyze-child --demux-stream` en mode canal de paquets v1 :
    /// envoie `Open` après `Hello`, accepte `Probe`, et remonte immédiatement tout crash/erreur.
    /// Sa sortie avec le code 0 est une fin normale : elle est retenue, pas remontée comme une panne.
    fn poll_demux(&mut self) -> Result<(), Stop> {
        let Some(pair) = self.packet_channel.as_mut() else {
            return Ok(());
        };
        while let Some(ev) = pair.demux.next_event(Duration::ZERO) {
            match ev {
                ChildEvent::Message(Message::Hello { .. }) => {
                    // `open` reouvre le fichier via `ReOpenFile` (meme cout que l'ouverture initiale) :
                    // accepte ici cote moteur video, hors barriere courte.
                    pair.demux.open(&self._file, 1, self.open_start_us)?;
                }
                ChildEvent::Message(Message::Probe(_)) => {}
                ChildEvent::Failed(utsushi_process::Failure::Exited(0)) => self.demux_finished = true,
                ChildEvent::Failed(failure) => {
                    return Err(Stop::Kind(map::kind_of_failure_for_codec(&failure, Some(self.video.codec))));
                }
                ChildEvent::Message(_) => return Err(Stop::Kind(ErrorKind::DecoderFault)),
            }
        }
        Ok(())
    }

    fn seek_in_progress(&self) -> bool {
        self.seeking || self.seek_pending_present || self.seek.is_in_flight() || !self.seek.is_pool_ready()
    }

    fn recycle_with(&mut self, child: C) {
        let resume_at = self.resume_target_us.max(0);
        self.child = child;
        self.demux_finished = false;
        self.open_start_us = resume_at;
        self.epoch = 1;
        self.queue.clear();
        self.pacer.reset();
        self.audio_tail.reset();
        self.paused = true;
        self.seek.on_recycle();
        self.eos = false;
        self.seeking = true;
        self.seek_pending_present = true;
        self.show_one = false;
        self.pending_steps = 0;
        self.child_stepping = false;
        self.confirmed_fence = 0;
    }

    /// Où reprendre après une perte du GPU : le dernier saut demandé, sinon la dernière image montrée.
    fn restart_target_us(&self) -> i64 {
        self.seek.waiting().unwrap_or(self.resume_target_us)
    }

    /// Après [`Self::recycle_with`] : reprend à `target_us`, en pause ou non. Le saut part dès que le nouveau fils est
    /// prêt et ramène le son, qui a continué pendant la relance, au même endroit que l'image. Une vidéo finie le reste,
    /// sans son, sauf si un saut était demandé.
    fn restart_at(&mut self, target_us: i64, paused: bool) {
        self.paused = paused;
        self.open_start_us = target_us;
        self.resume_target_us = target_us;
        self.seek = SeekState::new();
        self.seek.pending_seek = Some(target_us);
        self.seek.stays_ended = self.ended_sent;
        if self.ended_sent {
            self.held_after_end = true;
            if let Some(audio) = self.audio.as_mut() {
                audio.set_paused(true);
            }
        }
    }

    fn on_message(
        &mut self,
        message: Message,
        renderer: &mut impl VideoRenderer,
        sink: &Sink,
        serial: u32,
    ) -> Result<(), Stop> {
        match message {
            Message::Hello { .. } => {
                if let Some(pair) = self.packet_channel.as_mut() {
                    let pipe = pair.decode_pipe.take().ok_or(Stop::Kind(ErrorKind::Internal))?;
                    self.child.open_pipe_duplex(&pipe, 1, self.open_start_us)?;
                    drop(pipe);
                } else {
                    // `open` reouvre le fichier via `ReOpenFile` (meme cout que l'ouverture initiale) :
                    // accepte ici cote moteur video, hors barriere courte.
                    self.child.open(&self._file, 1, self.open_start_us)?;
                }
                Ok(())
            }
            Message::PoolInit(pool) => {
                if pool.epoch != self.epoch {
                    return Ok(());
                }
                self.on_pool(&pool, renderer)
            }
            Message::FrameReady { epoch, slot, fence_val, pts_us, .. } => {
                if epoch != self.epoch {
                    return Ok(());
                }
                self.on_frame(Frame { slot, fence_val, pts_us }, renderer, sink, serial)
            }
            Message::Eos { epoch } => {
                if epoch != self.epoch {
                    return Ok(());
                }
                self.on_eos(renderer)
            }
            // 2.16 : réponse à `Command::Stats`. `0` est « inconnu » sur le fil (C75), `None` à l'interface.
            Message::StatsReply { video_bitrate_bps, .. } => {
                sink(Event::Bitrate((video_bitrate_bps != 0).then_some(video_bitrate_bps)));
                Ok(())
            }
            // Le contrat n'en laisse passer aucun autre : la session les a déjà refusés.
            _ => Err(Stop::Kind(ErrorKind::DecoderFault)),
        }
    }

    fn on_pool(&mut self, pool: &PoolInit, renderer: &mut impl VideoRenderer) -> Result<(), Stop> {
        map::check_pool(pool, self.container, &self.video).map_err(Stop::Kind)?;
        let report = renderer.import_pool(pool, self.child.source_process())?;
        self.matrix = Some((report.width, report.height, report.matrix.matrix, report.matrix.must_be_reported()));
        self.aspect = display_aspect(report.width, report.height, self.sar);
        renderer.set_display_aspect(self.aspect);
        if let Some(target) = self.seek.on_pool_ready() {
            return self.begin_seek(target, renderer);
        }
        Ok(())
    }

    fn on_frame(
        &mut self,
        frame: Frame,
        renderer: &mut impl VideoRenderer,
        sink: &Sink,
        serial: u32,
    ) -> Result<(), Stop> {
        if self.seeking {
            self.seeking = false;
            if let Some(next) = self.seek.on_seek_landed() {
                // Une demande plus récente attend : cette image est inutile, on la rend et on repart.
                self.release(frame)?;
                return self.begin_seek(next, renderer);
            }
            self.show_one = self.paused;
        }
        // Pause arrivée avant la première image : elle se montre quand même.
        if !self.started {
            self.show_one = self.paused;
        }
        self.emit_started(sink, serial);
        self.queue.push_back(frame);
        Ok(())
    }

    fn on_eos(&mut self, renderer: &mut impl VideoRenderer) -> Result<(), Stop> {
        // D2 : le contenu s'arrête avant la position d'ouverture (fichier tronqué) ; on repart du début.
        if !self.started && self.open_start_us > 0 && self.queue.is_empty() && !self.seeking {
            self.open_start_us = 0;
            self.from_intro = false;
            return self.request_seek(0, renderer);
        }
        self.eos = true;
        if self.seeking {
            self.seeking = false;
            if let Some(next) = self.seek.on_seek_landed() {
                return self.begin_seek(next, renderer);
            }
            self.seek_pending_present = false;
        }
        self.check_something_plays()
    }

    /// Lu depuis le début sans une seule image, et sans son : fichier illisible, pas une fin de lecture. Relu à
    /// chaque pas : le son peut être refusé ou perdu après la fin de l'image.
    fn check_something_plays(&self) -> Result<(), Stop> {
        let no_image = self.eos && !self.started && self.resume_target_us == 0;
        let no_sound = self.audio.is_none() && self.pending_audio_swap.is_none() && self.queued_audio_swap.is_none();
        if no_image && no_sound { Err(Stop::Kind(ErrorKind::Corrupt)) } else { Ok(()) }
    }

    fn request_seek(&mut self, target_us: i64, renderer: &mut impl VideoRenderer) -> Result<(), Stop> {
        // Même mémorisé jusqu'au pool : une perte du GPU d'ici là ne doit pas ramener à la fin.
        self.ended_sent = false;
        if let Some(target) = self.seek.request_seek(target_us) {
            return self.begin_seek(target, renderer);
        }
        Ok(())
    }

    /// « Piste audio suivante » (M.1) : la piste lisible suivante en cycle ; une seule lisible : rien ne change.
    /// Pendant une demande en cours ou en file, la dernière demande l'emporte (annule/remplace la file proprement
    /// en fermant sa poignée).
    fn request_next_audio_track(&mut self, sink: &Sink, serial: u32) {
        if self.pending_switch.is_some() {
            return;
        }
        if self.external_audio_active {
            match self.audio_tracks.first_selectable() {
                Some(index) => self.begin_return_to_internal(index, sink, serial),
                None => {
                    self.clear_pending_audio_swap();
                    self.queued_audio_swap = None;
                    sink(Event::AudioTrackSingle { serial });
                }
            }
            return;
        }
        self.clear_pending_audio_swap();
        self.queued_audio_swap = None;
        if self.audio_tracks.is_empty() {
            return;
        }
        match self.audio_tracks.next() {
            NextTrack::Single => sink(Event::AudioTrackSingle { serial }),
            NextTrack::To(index) => self.begin_switch(index),
        }
    }

    /// Choix d'une piste par son identifiant (menu, M.2) : sans effet si elle est inconnue, illisible ou si une
    /// bascule est en cours ; rechoisir la piste déjà jouée la ré-annonce (pour la retenir) sans relancer le son si
    /// celui-ci tourne, ou tente de relancer le son s'il est tombé après une panne.
    fn request_audio_track(&mut self, track_id: u32, sink: &Sink, serial: u32) {
        if self.pending_switch.is_some() {
            return;
        }
        let Some(index) = self.audio_tracks.entries().iter().position(|e| e.track_id == Some(track_id)) else {
            return;
        };
        if !self.audio_tracks.entries()[index].selectable() {
            return;
        }
        if self.external_audio_active {
            self.begin_return_to_internal(index, sink, serial);
            return;
        }
        self.clear_pending_audio_swap();
        self.queued_audio_swap = None;
        if self.audio_tracks.active() == Some(index) {
            if self.audio.is_some() {
                announce_track(&mut self.audio_tracks, index, sink, serial);
                return;
            }
            self.held_after_end |= self.ended_sent;
            if !self.start_same_audio(Some(index), None) {
                self.reap_stopping_audio();
                if self.live_audio_count() >= 2 {
                    self.enqueue_audio_swap(SwapTarget::Internal { index }, sink, serial);
                } else {
                    sink(Event::AudioNotice { error: UserError::new(ErrorKind::AudioStopped), serial });
                }
            }
            return;
        }
        self.begin_switch(index);
    }

    fn begin_switch(&mut self, index: usize) {
        // Un fils relancé n'a pas encore de tampon prêt : il est remplacé par un fils sur la piste demandée.
        if let Some(pending) = self.relaunches.pending
            && self.audio.as_ref().is_some_and(|audio| audio.blocks_received() == 0)
        {
            self.clear_active_audio();
            self.held_after_end |= self.ended_sent;
            if !self.start_same_audio(Some(index), pending.start_us) {
                self.drop_audio(ErrorKind::AudioStopped);
            }
            return;
        }
        let track_id = self.audio_tracks.entries()[index].track_id;
        // Avant le premier bloc, le tampon n'est pas prêt : la demande serait refusée et bannirait une bonne piste.
        // Une piste finie sans avoir rien donné (reprise au-delà de sa fin) se quitte aussi.
        let shown_us = SpeedMute::audio_target_us(self.resume_target_us, self.audio_delay_us);
        if let (Some(audio), Some(track_id)) = (self.audio.as_mut(), track_id)
            && (audio.blocks_received() > 0 || audio.has_ended())
        {
            // Image finie : la piste est retenue sans se faire entendre sur la dernière image.
            if self.ended_sent {
                audio.set_paused(true);
                self.held_after_end = true;
            }
            audio.select_track_at(track_id, shown_us);
            self.pending_switch = Some(index);
        }
    }

    /// Met la lecture en pause et suspend immédiatement la sortie audio.
    fn request_pause(&mut self) {
        self.paused = true;
        self.audio_tail.pause();
        self.hold_sound();
        if let Some(audio) = self.audio.as_mut() {
            audio.set_paused(true);
        }
    }

    /// Applique le volume au pipeline audio s'il existe : sans piste audio, rien n'est lancé ni créé (2.13).
    fn set_volume(&mut self, percent: i32) {
        self.audio_volume = percent;
        if let Some(audio) = self.audio.as_mut() {
            audio.set_volume(percent);
        }
    }

    /// Applique les réglages de traitement audio (Voix claires, Mode nuit) au pipeline actif et au candidat en cours.
    fn set_audio_processing(&mut self, processing: AudioProcessing) {
        self.audio_processing = processing;
        if let Some(audio) = self.audio.as_mut() {
            audio.set_processing(processing);
        }
        if let Some(pending) = self.pending_audio_swap.as_mut() {
            pending.audio.set_processing(processing);
        }
    }

    /// Applique le gain de normalisation (#7) au pipeline actif et le mémorise pour toute relance de la même piste.
    fn set_normalization_gain_db(&mut self, gain_db: f32) {
        self.normalization_gain_db = gain_db;
        if let Some(audio) = self.audio.as_mut() {
            audio.set_normalization_gain_db(gain_db);
        }
    }

    fn set_rate(&mut self, percent: i32, sink: &Sink, serial: u32) {
        self.requested_rate = percent.clamp(25, 400);
        self.pacer.set_rate_percent(self.requested_rate as u32);
        self.follow_speed(sink, serial);
    }

    /// Ajuste le décalage audio/vidéo de `delta_ms` (`+` = son retardé, `-` = son avancé), borné à [-5000, +5000] ms.
    /// Sans effet s'il n'y a aucune piste audio active (CA3).
    fn adjust_audio_delay(&mut self, delta_ms: i32, sink: &Sink, serial: u32) {
        if self.audio.is_none() {
            return;
        }
        let cur_ms = (self.audio_delay_us / 1_000) as i32;
        let requested_ms = i64::from(cur_ms) + i64::from(delta_ms);
        let next_ms = cur_ms.saturating_add(delta_ms).clamp(AUDIO_DELAY_MIN_MS, AUDIO_DELAY_MAX_MS);
        let bounded = requested_ms != i64::from(next_ms);
        self.apply_audio_delay(next_ms, bounded, sink, serial);
    }

    /// Remet le décalage audio/vidéo à `0 ms` (CA2). Sans effet s'il n'y a aucune piste audio active (CA3).
    fn reset_audio_delay(&mut self, sink: &Sink, serial: u32) {
        if self.audio.is_none() {
            return;
        }
        self.apply_audio_delay(0, false, sink, serial);
    }

    fn apply_audio_delay(&mut self, next_ms: i32, bounded: bool, sink: &Sink, serial: u32) {
        let old_us = self.audio_delay_us;
        let new_us = i64::from(next_ms) * 1_000;
        self.audio_delay_us = new_us;
        // Sous 200 ms : ajustement lisse sans saut du fils audio ; au-delà : seul le fils audio saute via SpeedMute.
        // Si le son attend déjà l'image (`Rejoining`), même un petit pas doit recalculer `due_us` (et la cible si besoin).
        if new_us.abs_diff(old_us) > AUDIO_DELAY_SMOOTH_MAX_US as u64 {
            let percent = self.pacer.rate_percent();
            self.pacer.reset();
            if let Err(kind) = self.speed_mute.resync_delay(
                percent,
                self.resume_target_us,
                self.paused || self.held_after_end,
                self.audio.as_mut(),
                &mut self.audio_sync,
                new_us,
            ) {
                self.drop_audio(kind);
            }
        } else if new_us != old_us && self.speed_mute.is_rejoining() {
            let percent = self.pacer.rate_percent();
            if let Err(kind) = self.speed_mute.update_rejoining_delay(
                percent,
                self.resume_target_us,
                self.paused || self.held_after_end,
                self.audio.as_mut(),
                &mut self.audio_sync,
                new_us,
            ) {
                self.drop_audio(kind);
            }
        }
        sink(Event::AudioDelay { ms: next_ms, bounded, serial });
    }

    /// Relance le son préparé après un retour à 1x, dès que l'image l'a rejoint ou que la vidéo est finie.
    /// Avec un décalage positif, seule une vidéo plus courte que le décalage (ou une échéance au-delà de la fin
    /// vidéo) reste muette : un son préparé dont l'échéance précède ou atteint la fin vidéo repart normalement.
    fn rejoin_sound(&mut self, now_us: u64) {
        let media_us = if self.eos && self.queue.is_empty() {
            if self.audio_delay_us > 0 {
                if self.paused {
                    None
                } else {
                    let video_end_us = self.last_shown_pts.unwrap_or(self.resume_target_us).max(0);
                    (video_end_us >= self.audio_delay_us).then_some(video_end_us)
                }
            } else {
                Some(i64::MAX)
            }
        } else if self.paused {
            None
        } else {
            self.pacer.media_time_us(now_us)
        };
        // Une piste retenue après la fin ne repart pas, même relancée.
        if let Some(media_us) = media_us
            && !self.held_after_end
        {
            self.speed_mute.rejoin(media_us, self.audio.as_mut(), &mut self.audio_sync);
        }
    }

    /// Position de fin vidéo connue sur l'époque courante (dernière image montrée, sinon position de reprise > 0).
    fn video_end_us(&self) -> Option<i64> {
        self.last_shown_pts
            .map(|pts| pts.max(0))
            .or_else(|| (self.resume_target_us > 0).then_some(self.resume_target_us))
    }

    /// Vrai quand un décalage positif laisse encore du son à jouer après la dernière image.
    /// Borné au décalage `+D` en temps du film (hors pause) ou dès que l'horloge audio rattrape la fin vidéo.
    fn audio_tail_pending(&mut self, now_us: u64) -> bool {
        if self.audio_delay_us <= 0 || self.held_after_end || self.speed_mute.is_silent() {
            self.audio_tail.reset();
            return false;
        }
        let Some(audio) = self.audio.as_ref() else {
            self.audio_tail.reset();
            return false;
        };
        if audio.clock_finished() || (audio.has_ended() && audio.blocks_received() == 0) {
            self.audio_tail.reset();
            return false;
        }
        if let Some(video_end_us) = self.video_end_us()
            && audio.clock_position_us().is_some_and(|pos| pos >= video_end_us)
        {
            self.audio_tail.reset();
            return false;
        }
        let elapsed_us = self.audio_tail.advance(now_us, self.paused, self.pacer.rate_percent());
        if elapsed_us >= self.audio_delay_us {
            self.audio_tail.reset();
            return false;
        }
        true
    }

    /// Pause ou pas à pas : un son préparé en avance revient sur l'image montrée.
    fn hold_sound(&mut self) {
        if let Err(kind) =
            self.speed_mute.hold_with_delay(self.resume_target_us, self.audio.as_mut(), self.audio_delay_us)
        {
            self.drop_audio(kind);
        }
    }

    /// Coupe ou rétablit le son d'après la vitesse appliquée, que le décodeur peut avoir ramenée (C72).
    fn follow_speed(&mut self, sink: &Sink, serial: u32) {
        let percent = self.pacer.rate_percent();
        match self.speed_mute.follow_with_delay(
            percent,
            self.resume_target_us,
            self.paused || self.held_after_end,
            self.audio.as_mut(),
            &mut self.audio_sync,
            self.audio_delay_us,
        ) {
            Ok(true) => sink(Event::SoundMuted { percent: percent as i32, serial }),
            Ok(false) => {}
            Err(kind) => self.drop_audio(kind),
        }
    }

    /// Image par image (sous-lot 2.9, C66 à C69) : met en pause puis affiche **une** image suivante. Si la file tient
    /// déjà l'image suivante, elle est consommée tout de suite (et un premier `Step` fige le décodeur pour qu'il ne
    /// remplisse plus le pool en pause) ; sinon un `Step` demande au décodeur de livrer l'image suivante. Jamais de
    /// `Step` avant l'annonce du pool ni pendant un seek (C69) ; à la fin du flux, sans effet ni erreur (C67).
    fn request_step(&mut self) -> Result<(), Stop> {
        self.paused = true;
        self.audio_tail.pause();
        self.hold_sound();
        if let Some(audio) = self.audio.as_mut() {
            audio.set_paused(true);
        }
        if !self.seek.is_pool_ready() || self.seeking {
            return Ok(());
        }
        if self.eos && self.queue.is_empty() {
            return Ok(());
        }
        let queued = u32::try_from(self.queue.len()).unwrap_or(u32::MAX);
        let covered = self.pending_steps.saturating_add(u32::from(self.show_one));
        let need_decode = queued <= covered;
        self.pending_steps = self.pending_steps.saturating_add(1);
        if !self.eos && (need_decode || !self.child_stepping) {
            self.child.send(Message::Step { epoch: self.epoch })?;
            self.child_stepping = true;
        }
        Ok(())
    }

    /// Reprend la lecture libre. Si le décodeur a été figé en mode image par image (`Step`), un `Seek` précis à
    /// `last_shown_pts + 1` microseconde rouvre la lecture libre juste après l'image affichée.
    fn request_resume(&mut self, renderer: &mut impl VideoRenderer) -> Result<(), Stop> {
        self.paused = false;
        self.pending_steps = 0;
        self.show_one = false;
        self.pacer.reset();
        if self.child_stepping && self.seek.is_pool_ready() && !self.eos {
            let resume_at = self.last_shown_pts.map_or(0, |pts| pts.saturating_add(1).max(0));
            return self.request_seek(resume_at, renderer);
        }
        if self.audio_delay_us > 0
            && !self.held_after_end
            && self.speed_mute.is_rejoining()
            && self.resume_target_us >= self.audio_delay_us
        {
            self.hold_sound();
        }
        if let Some(audio) = self.audio.as_mut() {
            audio.set_paused(self.speed_mute.paused(self.held_after_end));
        }
        Ok(())
    }

    /// Abandonne les textures tenues puis demande la nouvelle position au décodeur (C3 : il jette ses images
    /// antérieures à la cible, et le principal jette celles de l'époque précédente).
    fn begin_seek(&mut self, target_us: i64, renderer: &mut impl VideoRenderer) -> Result<(), Stop> {
        // Avant tout échec possible : une perte du GPU ici reprend à la cible demandée.
        self.resume_target_us = target_us.max(0);
        renderer.quiesce_for_seek()?;
        self.epoch = self.epoch.wrapping_add(1);
        // Un seek de l'utilisateur est précis (C3) ; le mode image clé servira aux grands sauts (lots suivants).
        self.child.seek(self.epoch, SeekMode::Precise, target_us)?;
        if let Some(pair) = self.packet_channel.as_mut() {
            pair.demux.seek(self.epoch, SeekMode::Precise, target_us)?;
        }
        let stays_ended = std::mem::take(&mut self.seek.stays_ended);
        let was_held = std::mem::replace(&mut self.held_after_end, stays_ended);
        let paused = self.paused || stays_ended;
        let percent = self.pacer.rate_percent();
        match self.speed_mute.seek_with_delay(percent, target_us, paused, self.audio.as_mut(), self.audio_delay_us) {
            Ok(was_rejoining) => {
                if !was_rejoining
                    && was_held
                    && let Some(audio) = self.audio.as_mut()
                {
                    audio.set_paused(self.speed_mute.paused(paused));
                }
            }
            Err(kind) => self.drop_audio(kind),
        }
        if let Some(pending) = self.relaunches.pending.as_mut() {
            pending.start_us = None;
        }
        self.queue.clear();
        self.eos = false;
        self.ended_sent = stays_ended;
        self.pacer.reset();
        self.audio_sync.reset();
        self.audio_tail.reset();
        self.seeking = true;
        self.seek_pending_present = true;
        self.show_one = false;
        self.pending_steps = 0;
        self.child_stepping = false;
        self.last_shown_pts = None;
        self.announce_position = true;
        Ok(())
    }

    fn release(&mut self, frame: Frame) -> Result<(), Stop> {
        self.child.send(Message::FrameRelease { epoch: self.epoch, slot: frame.slot, fence_val: frame.fence_val })?;
        Ok(())
    }

    /// Dit au superviseur jusqu'où le GPU est arrivé : le délai de 2 s de C13 court de l'arrivée d'un `FrameReady`
    /// à la fence atteinte, pas jusqu'à la présentation (une image peut attendre longtemps en pause).
    fn confirm_fences(&mut self, renderer: &impl VideoRenderer) {
        // Redit à chaque tour : une image reçue après que sa fence a été atteinte doit être désarmée aussi.
        if let Some(value) = renderer.fence_completed()
            && value >= self.confirmed_fence.max(1)
        {
            self.confirmed_fence = value;
            self.child.fence_signaled(value);
        }
    }

    /// Rend au décodeur les emplacements que le GPU a fini de lire.
    fn release_done(&mut self, renderer: &mut impl VideoRenderer) -> Result<(), Stop> {
        for release in renderer.take_releasable()? {
            self.child.send(Message::FrameRelease {
                epoch: self.epoch,
                slot: release.slot,
                fence_val: release.fence_val,
            })?;
        }
        Ok(())
    }

    fn present(
        &mut self,
        renderer: &mut impl VideoRenderer,
        sink: &Sink,
        serial: u32,
        origin: Instant,
    ) -> Result<(), Stop> {
        let now_us = u64::try_from(origin.elapsed().as_micros()).unwrap_or(u64::MAX);
        self.present_at(renderer, sink, serial, now_us)
    }

    fn present_at(
        &mut self,
        renderer: &mut impl VideoRenderer,
        sink: &Sink,
        serial: u32,
        now_us: u64,
    ) -> Result<(), Stop> {
        if self.paused {
            self.audio_sync.observe_paused(now_us);
        } else {
            self.audio_sync.observe_unpaused(now_us);
        }
        while let Some(frame) = self.queue.front().copied() {
            let stepping = self.paused && (self.show_one || self.pending_steps > 0);
            if self.paused && !stepping {
                break;
            }
            let decision = if self.paused {
                Decision::Show
            } else {
                if let Some(audio_us) = self.audio_master_clock_us(now_us) {
                    let decision = self.pacer.decide_master(frame.pts_us, audio_us);
                    // Une image en retard sur le son : le décodeur ne tient peut-être pas la vitesse (C72).
                    if decision == Decision::Drop
                        && let Some(percent) = self.pacer.late_rate(frame.pts_us, now_us)
                    {
                        self.pacer.set_rate_percent(percent);
                        let percent = self.pacer.rate_percent() as i32;
                        sink(Event::Limited { percent, requested: self.requested_rate });
                    }
                    decision
                } else {
                    pace(&mut self.pacer, self.requested_rate, frame.pts_us, now_us, sink)
                }
            };
            match decision {
                Decision::Wait(_) => break,
                Decision::Drop => {
                    self.queue.pop_front();
                    self.release(frame)?;
                }
                Decision::Show => {
                    if renderer.show(frame.slot, frame.fence_val)? == Presented::Skipped {
                        break;
                    }
                    self.queue.pop_front();
                    self.seek_pending_present = false;
                    let announce_step = if self.show_one {
                        self.show_one = false;
                        false
                    } else if self.pending_steps > 0 {
                        self.pending_steps -= 1;
                        true
                    } else {
                        false
                    };
                    self.last_shown_pts = Some(frame.pts_us);
                    self.resume_target_us = frame.pts_us.max(0);
                    self.after_show(frame, sink, serial, announce_step);
                }
            }
        }
        // Le cadencement peut avoir ramené la vitesse (C72).
        self.follow_speed(sink, serial);
        self.rejoin_sound(now_us);
        if self.eos && self.queue.is_empty() && !self.seeking {
            self.seek_pending_present = false;
            if !self.ended_sent && !self.audio_tail_pending(now_us) {
                self.pending_steps = 0;
                self.ended_sent = true;
                if self.external_audio_active {
                    self.held_after_end = true;
                    if let Some(audio) = self.audio.as_mut() {
                        audio.set_paused(true);
                    }
                }
                sink(Event::Ended);
            }
        } else {
            self.audio_tail.reset();
        }
        Ok(())
    }

    /// Horloge de référence : l'horloge audio maître décalée de `audio_delay_us` quand elle est disponible, sinon
    /// son repli ancré sur la dernière position audio connue, sinon `None` (le Pacer garde son horloge murale ancrée).
    fn audio_master_clock_us(&mut self, now_wall_us: u64) -> Option<i64> {
        if self.speed_mute.is_silent() {
            return None;
        }
        self.audio_sync.video_clock_us(
            self.audio.as_ref(),
            self.pacer.rate_percent() as i32,
            now_wall_us,
            self.audio_delay_us,
        )
    }

    fn emit_started(&mut self, sink: &Sink, serial: u32) {
        if !self.started {
            self.started = true;
            let (width, height, matrix, matrix_guessed) = self.matrix.unwrap_or((0, 0, Matrix::Bt709, false));
            sink(Event::Started(Started {
                serial,
                start_us: self.open_start_us,
                from_intro: self.from_intro,
                duration_us: self.duration_us,
                width,
                height,
                aspect: self.aspect,
                matrix,
                matrix_guessed,
                chapters: self.chapters.clone(),
            }));
        }
    }

    fn after_show(&mut self, frame: Frame, sink: &Sink, serial: u32, force_position: bool) {
        self.emit_started(sink, serial);
        let moved = self.last_position_sent.is_none_or(|last| (frame.pts_us - last).abs() >= POSITION_STEP_US);
        if moved || self.announce_position || force_position {
            self.announce_position = false;
            self.last_position_sent = Some(frame.pts_us);
            sink(Event::Position { us: frame.pts_us, serial });
        }
    }
}

/// Décision pour une image, avec le repli de vitesse de C72 : si le décodeur ne suit pas la vitesse demandée, le
/// cadencement passe à la vitesse mesurée et `Event::Limited` le dit, une fois par changement de vitesse.
fn pace(pacer: &mut Pacer, requested: i32, pts_us: i64, now_us: u64, sink: &Sink) -> Decision {
    if let Some(percent) = pacer.sustainable_rate(pts_us, now_us) {
        pacer.set_rate_percent(percent);
        sink(Event::Limited { percent: pacer.rate_percent() as i32, requested });
    }
    pacer.decide(pts_us, now_us)
}

/// Position à laquelle ouvrir (D1) : la reprise gardée si elle tient dans la durée lue par la sonde, sinon le début
/// retenu pour le dossier (lot D-b), sinon 0 (D2). Le booléen : la position est le début retenu pour le dossier.
fn start_position(resume_secs: Option<u32>, intro_secs: Option<u32>, duration_us: i64) -> (i64, bool) {
    if let Some(resume_us) = resume_secs.and_then(|secs| resume_target_us(secs, duration_us)) {
        return (resume_us, false);
    }
    intro_secs.and_then(|secs| intro_target_us(secs, duration_us)).map_or((0, false), |intro_us| (intro_us, true))
}

/// Ouvre le fichier en lecture (C11). Le chemin ne sort jamais de cette fonction : ni message, ni journal.
fn open_file(path: &std::path::Path) -> Result<File, ErrorKind> {
    match File::open(path) {
        Ok(file) => match file.metadata() {
            Ok(meta) if meta.is_file() => Ok(file),
            _ => Err(ErrorKind::OpenFailed),
        },
        // Ouvrir un dossier échoue en « accès refusé » : ce n'est pas un droit manquant.
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied && path.is_dir() => {
            Err(ErrorKind::OpenFailed)
        }
        Err(error) => Err(map::kind_of_io(&error)),
    }
}

/// Fusionne les `Resize` qui se suivent dans la file : chacun redessine en présentation cadencée (un intervalle
/// d'écran), donc N tailles intermédiaires d'un glissement retardent la taille finale de N intervalles. Seule la
/// dernière compte. La première autre commande rencontrée est rendue pour être traitée ensuite, dans l'ordre.
fn coalesce_resizes(first: Command, inbox: &Receiver<Command>) -> (Command, Option<Command>) {
    let mut current = first;
    if !matches!(current, Command::Resize { .. }) {
        return (current, None);
    }
    while let Ok(next) = inbox.try_recv() {
        if matches!(next, Command::Resize { .. }) {
            current = next;
        } else {
            return (current, Some(next));
        }
    }
    (current, None)
}

#[cfg(all(test, windows))]
mod probe_open_tests {
    use super::*;

    #[test]
    fn sonde_repli_sur_poignee_normale_si_acces_aleatoire_refuse() {
        struct RemoveOnDrop(PathBuf);
        impl Drop for RemoveOnDrop {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }

        let path = std::env::temp_dir().join(format!("ZZ-TEST-probe-open-fallback-{}.bin", std::process::id()));
        let _cleanup = RemoveOnDrop(path.clone());
        std::fs::write(&path, b"donnees de test").expect("ecriture fichier test");
        let normal = File::open(&path).expect("ouverture fichier test");

        // Cas nominal : acces aleatoire reussi -> open_nowait appele avec la poignee reouverte.
        let mut used_nowait = false;
        let mut used_normal = false;
        let res: Result<(), ()> =
            send_probe_open(&normal, utsushi_process::reopen_read_only_random_access, |handle| match handle {
                ProbeHandle::RandomAccess(_) => {
                    used_nowait = true;
                    Ok(())
                }
                ProbeHandle::Normal(_) => {
                    used_normal = true;
                    Ok(())
                }
            });
        assert!(res.is_ok());
        assert!(used_nowait, "open_nowait doit etre appele quand acces aleatoire reussit");
        assert!(!used_normal, "open normal ne doit pas etre appele quand acces aleatoire reussit");

        // Cas repli : acces aleatoire refuse -> open normal appele avec la poignee d'origine.
        let mut used_nowait = false;
        let mut used_normal = false;
        let res: Result<(), ()> = send_probe_open(
            &normal,
            |_| Err(std::io::Error::from(std::io::ErrorKind::Unsupported)),
            |handle| match handle {
                ProbeHandle::RandomAccess(_) => {
                    used_nowait = true;
                    Ok(())
                }
                ProbeHandle::Normal(_) => {
                    used_normal = true;
                    Ok(())
                }
            },
        );
        assert!(res.is_ok());
        assert!(!used_nowait, "open_nowait ne doit pas etre appele quand acces aleatoire echoue");
        assert!(used_normal, "open normal doit etre appele en repli quand acces aleatoire echoue");
    }
}

#[cfg(test)]
fn test_video() -> VideoInfo {
    VideoInfo {
        width: 640,
        height: 360,
        codec: Codec::H264,
        pixel_format: utsushi_ipc::PixelFormat::Unknown,
        sar: None,
        rotation: utsushi_ipc::Rotation::Deg0,
    }
}

#[cfg(test)]
mod debug_tests {
    use super::*;

    #[test]
    fn le_debug_d_une_commande_ne_montre_jamais_le_chemin_du_fichier() {
        let command = Command::Open {
            path: PathBuf::from(r"C:\Exemple\ZZ-TEST-prive\film.mp4"),
            serial: 7,
            resume_secs: None,
            intro_secs: None,
        };
        let shown = format!("{command:?}");
        assert!(
            !shown.contains("ZZ-TEST-prive") && !shown.contains("film.mp4") && !shown.contains("Exemple"),
            "{shown}"
        );
        assert!(shown.contains("Open") && shown.contains('7'), "le reste de la commande reste lisible : {shown}");
        assert_eq!(format!("{:?}", Command::Pause), "Pause");
        assert_eq!(format!("{:?}", Command::Volume(50)), "Volume(50)");
    }

    fn resize(width: u32, height: u32) -> Command {
        Command::Resize { width, height }
    }

    #[test]
    fn une_rafale_de_redimensionnements_ne_garde_que_la_taille_finale_et_laisse_la_pause_en_file() {
        let (tx, rx) = std::sync::mpsc::channel();
        for width in [800, 900, 1000] {
            tx.send(resize(width, 600)).expect("envoi");
        }
        tx.send(Command::Pause).expect("envoi");
        tx.send(resize(1200, 700)).expect("envoi");
        let first = rx.recv().expect("première");
        let (merged, next) = coalesce_resizes(first, &rx);
        assert!(matches!(merged, Command::Resize { width: 1000, height: 600 }), "{merged:?}");
        assert!(matches!(next, Some(Command::Pause)), "la Pause est rendue, à sa place : {next:?}");
        let after = rx.try_recv().expect("le Resize suivant la Pause reste en file");
        assert!(matches!(after, Command::Resize { width: 1200, height: 700 }), "{after:?}");
        assert!(rx.try_recv().is_err(), "plus rien en file");
    }

    #[test]
    fn une_commande_ordinaire_laisse_la_file_intacte() {
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(resize(640, 480)).expect("envoi");
        tx.send(Command::Close).expect("envoi");
        let (same, none) = coalesce_resizes(Command::Pause, &rx);
        assert!(matches!(same, Command::Pause) && none.is_none(), "{same:?} {none:?}");
        assert!(matches!(rx.try_recv(), Ok(Command::Resize { width: 640, height: 480 })), "Resize intact");
        assert!(matches!(rx.try_recv(), Ok(Command::Close)), "Close intact");
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn un_resize_arrive_apres_le_vidage_de_la_file_est_traite() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (first, none) = coalesce_resizes(resize(800, 600), &rx);
        assert!(matches!(first, Command::Resize { width: 800, height: 600 }) && none.is_none(), "file vide");
        tx.send(resize(900, 500)).expect("envoi");
        let late = rx.recv().expect("tardif");
        let (late, none) = coalesce_resizes(late, &rx);
        assert!(matches!(late, Command::Resize { width: 900, height: 500 }) && none.is_none(), "{late:?}");
    }
}

/// C72 de bout en bout, sans GPU ni décodeur réel : un décodeur simulé qui ne produit que 120 images par seconde
/// d'une vidéo à 60 i/s (donc 2x au mieux) sur une horloge simulée, la vitesse 4x demandée par le modèle de
/// l'interface, le cadencement du moteur (`pace`), puis les événements rendus au modèle.
#[cfg(test)]
mod repli_de_vitesse_tests {
    use std::sync::{Arc, Mutex};

    use utsushi_ui::osd::OsdMessage;
    use utsushi_ui::{ActionId, ActionTable, Effect, Model};

    use super::*;

    const CONTENT_FRAME_US: i64 = 16_667;
    const DECODER_FRAME_US: u64 = 8_333;
    const FRAMES: i64 = 600;

    struct Run {
        events: Vec<Event>,
        pacer: Pacer,
        /// (instant simulé, horodatage de la vidéo) de chaque image montrée.
        shown: Vec<(u64, i64)>,
    }

    fn playing_model() -> Model {
        let mut model = Model::new(ActionTable::standard().expect("table"));
        model.opening();
        model.started(10_000_000);
        model
    }

    /// Ce que le moteur ferait de la commande `Rate` que le modèle émet (voir `Worker::on_command`).
    fn engine_receives(effects: &[Effect], pacer: &mut Pacer) -> i32 {
        let percent = effects
            .iter()
            .find_map(|effect| if let Effect::Rate(percent) = effect { Some(*percent) } else { None })
            .expect("le modèle demande la vitesse au moteur");
        pacer.set_rate_percent(percent.clamp(25, 400) as u32);
        percent
    }

    /// Joue la vidéo : l'image `n` arrive du décodeur à `n * 8,3 ms` et le moteur la cadence à la demande.
    fn play_with_a_saturated_decoder(requested: i32, pacer: Pacer) -> Run {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink: Sink = {
            let events = Arc::clone(&events);
            Box::new(move |event| events.lock().expect("événements").push(event))
        };
        let mut pacer = pacer;
        let (mut now, mut shown) = (0_u64, Vec::new());
        for n in 0..FRAMES {
            now = now.max(n as u64 * DECODER_FRAME_US);
            let pts = n * CONTENT_FRAME_US;
            loop {
                match pace(&mut pacer, requested, pts, now, &sink) {
                    Decision::Wait(wait) => now += wait.as_micros() as u64,
                    Decision::Show => {
                        shown.push((now, pts));
                        break;
                    }
                    Decision::Drop => break,
                }
            }
        }
        let events = events.lock().expect("événements").clone();
        Run { events, pacer, shown }
    }

    #[test]
    fn given_4x_on_a_decoder_that_gives_2x_when_played_then_the_engine_falls_back_once_and_the_interface_shows_what_is_applied()
     {
        let mut model = playing_model();
        let mut pacer = Pacer::default();
        let requested = engine_receives(&model.set_rate(400), &mut pacer);
        assert_eq!((requested, pacer.rate_percent()), (400, 400));

        let run = play_with_a_saturated_decoder(requested, pacer);

        // Le moteur émet un seul avis, avec la vitesse mesurée (2x, à 5 % près) et la demande ramenée.
        let limits: Vec<_> = run.events.iter().filter(|e| matches!(e, Event::Limited { .. })).collect();
        let [Event::Limited { percent, requested: asked }] = limits[..] else { panic!("avis : {limits:?}") };
        assert!((190..=210).contains(percent), "vitesse mesurée {percent} %");
        assert_eq!(*asked, 400);
        assert_eq!(i64::from(run.pacer.rate_percent()), i64::from(*percent), "le cadencement applique l'avis");

        // Pendant ce temps, l'utilisateur a fait un seek : l'avis arrive avec un numéro de seek périmé.
        model.seek_absolute(5_000_000);

        // L'interface rend la vitesse appliquée et l'OSD dit « limited » avec la vitesse réelle et la demande.
        let effects = model.limited(*percent, *asked);
        assert_eq!(i64::from(model.rate), i64::from(run.pacer.rate_percent()), "affichée = appliquée");
        let [Effect::Osd(ref message)] = effects[..] else { panic!("effets : {effects:?}") };
        assert_eq!(*message, OsdMessage::Limited { percent: *percent, requested: 400 });
        assert_eq!((message.kind(), message.amount()), ("limited", *percent));

        // Après le repli, la lecture avance à la vitesse appliquée, à 5 % près, sans autre repli.
        let after: Vec<_> = run.shown.iter().filter(|(now, _)| *now > 1_100_000).collect();
        let (first, last) = (after.first().expect("images montrées"), after.last().expect("images montrées"));
        let speed = (last.1 - first.1) as f64 / (last.0 - first.0) as f64;
        assert!((1.9..=2.1).contains(&speed), "vitesse de lecture après le repli : {speed}");
        // Les images d'avant le repli sont jetées (retard), jamais montrées en rafale.
        assert!(run.shown.len() > 300, "{} images montrées", run.shown.len());
    }

    #[test]
    fn given_a_decoder_that_holds_the_speed_when_played_then_no_fallback_is_sent() {
        let mut pacer = Pacer::default();
        pacer.set_rate_percent(200);
        let run = play_with_a_saturated_decoder(200, pacer);
        assert!(!run.events.iter().any(|e| matches!(e, Event::Limited { .. })), "{:?}", run.events);
        assert_eq!(run.pacer.rate_percent(), 200);
    }

    #[test]
    fn given_the_user_changing_the_speed_after_the_notice_left_when_it_arrives_then_the_displayed_speed_follows_the_new_request()
     {
        let mut model = playing_model();
        let mut pacer = Pacer::default();
        let requested = engine_receives(&model.set_rate(400), &mut pacer);
        let run = play_with_a_saturated_decoder(requested, pacer);
        let Some(Event::Limited { percent, requested: asked }) =
            run.events.iter().find(|e| matches!(e, Event::Limited { .. })).cloned()
        else {
            panic!("aucun avis")
        };
        // L'utilisateur revient à 1x avant que l'avis n'arrive : le moteur appliquera 1x, l'avis est périmé.
        let mut engine_pacer = run.pacer;
        engine_receives(&model.perform(ActionId::NormalRate), &mut engine_pacer);
        assert!(model.limited(percent, asked).is_empty());
        assert_eq!((i64::from(model.rate), i64::from(engine_pacer.rate_percent())), (100, 100));
    }
}

#[cfg(test)]
mod recyclage_fils_tests {
    use super::*;

    #[test]
    fn given_handles_above_threshold_when_paused_then_recycles() {
        assert!(should_recycle_decode_child(DECODE_HANDLE_RECYCLE_THRESHOLD + 1, RecyclePoint::Pause, false));
        assert!(should_recycle_decode_child(10_000, RecyclePoint::Pause, false));
    }

    #[test]
    fn given_handles_above_threshold_when_paused_during_seek_then_does_not_recycle() {
        assert!(!should_recycle_decode_child(DECODE_HANDLE_RECYCLE_THRESHOLD + 1, RecyclePoint::Pause, true));
        assert!(!should_recycle_decode_child(10_000, RecyclePoint::Pause, true));
    }

    #[test]
    fn given_handles_at_or_below_threshold_when_paused_then_does_not_recycle() {
        assert!(!should_recycle_decode_child(0, RecyclePoint::Pause, false));
        assert!(!should_recycle_decode_child(DECODE_HANDLE_RECYCLE_THRESHOLD, RecyclePoint::Pause, false));
    }

    #[test]
    fn given_handles_above_threshold_when_playing_then_never_recycles() {
        assert!(!should_recycle_decode_child(DECODE_HANDLE_RECYCLE_THRESHOLD + 1, RecyclePoint::Playback, false));
        assert!(!should_recycle_decode_child(DECODE_HANDLE_RECYCLE_THRESHOLD, RecyclePoint::Playback, false));
    }

    #[test]
    fn given_recycling_child_when_seek_received_before_pool_ready_then_last_target_applies_on_pool_ready() {
        let mut seek = SeekState::new();
        assert_eq!(seek.on_pool_ready(), None);
        assert!(seek.is_pool_ready());

        seek.on_recycle();
        assert!(!seek.is_pool_ready());

        // Deux seeks reçus pendant le recyclage : mémorisés, la dernière cible gagne.
        assert_eq!(seek.request_seek(10_000_000), None);
        assert_eq!(seek.request_seek(25_000_000), None);

        // Dès que le pool du nouveau fils est prêt, le dernier seek est appliqué.
        assert_eq!(seek.on_pool_ready(), Some(25_000_000));
        assert!(seek.is_pool_ready());
        assert!(seek.is_in_flight());

        // Un seek suivant pendant le vol est enchaîné via SeekGate, puis l'atterrissage le libère.
        assert_eq!(seek.request_seek(30_000_000), None);
        assert_eq!(seek.on_seek_landed(), Some(30_000_000));
        assert_eq!(seek.on_seek_landed(), None);
        assert!(!seek.is_in_flight());
    }

    use std::sync::{Arc, Mutex};
    use utsushi_ipc::{ColorMatrix, PixelFormat, PoolInit, Rotation};
    use utsushi_render::{MatrixSource, ResolvedMatrix};

    #[derive(Default)]
    struct FakeChild {
        /// Fences dites atteintes au fils, pour sa surveillance.
        signaled: Vec<u64>,
        sent: Vec<Message>,
        events: VecDeque<ChildEvent>,
    }

    impl DecodeChild for FakeChild {
        fn source_process(&self) -> SourceProcess<'_> {
            SourceProcess::Current
        }

        fn next_event(&mut self, _wait: Duration) -> Option<ChildEvent> {
            self.events.pop_front()
        }

        fn open(&mut self, _file: &File, epoch: u32, start_us: i64) -> Result<(), utsushi_process::SendError> {
            self.sent.push(Message::Open { epoch, file_handle: 0, start_us });
            Ok(())
        }

        fn open_pipe_duplex(
            &mut self,
            _pipe: &DuplexPipeEnd,
            epoch: u32,
            start_us: i64,
        ) -> Result<(), utsushi_process::SendError> {
            self.sent.push(Message::Open { epoch, file_handle: 1, start_us });
            Ok(())
        }

        fn seek(&mut self, epoch: u32, mode: SeekMode, target_us: i64) -> Result<(), utsushi_process::SendError> {
            self.sent.push(Message::Seek { epoch, mode, target_us });
            Ok(())
        }

        fn send(&mut self, message: Message) -> Result<(), utsushi_process::SendError> {
            self.sent.push(message);
            Ok(())
        }

        fn fence_signaled(&mut self, value: u64) {
            self.signaled.push(value);
        }
    }

    pub(super) struct FakeRenderer {
        completed: Option<u64>,
        outcomes: VecDeque<Presented>,
        preserved: bool,
        has_current: bool,
        black_draws: usize,
        retired: Vec<Release>,
        /// Simule un décodeur déjà mort : la duplication de ses poignées est rejetée.
        reject_handles: bool,
    }

    impl FakeRenderer {
        pub(super) fn new(outcomes: impl IntoIterator<Item = Presented>, preserved: bool) -> Self {
            Self {
                completed: None,
                outcomes: outcomes.into_iter().collect(),
                preserved,
                has_current: false,
                black_draws: 0,
                retired: Vec::new(),
                reject_handles: false,
            }
        }
    }

    impl VideoRenderer for FakeRenderer {
        fn import_pool(&mut self, pool: &PoolInit, _source: SourceProcess<'_>) -> Result<PoolReport, RenderError> {
            if self.reject_handles {
                return Err(RenderError::HandleRejected {
                    object: utsushi_render::SharedObject::Fence,
                    detail: "duplication : processus terminé".into(),
                });
            }
            Ok(PoolReport {
                width: pool.width,
                height: pool.height,
                slots: pool.handles.len(),
                matrix: ResolvedMatrix { matrix: Matrix::Bt709, source: MatrixSource::Stream },
                full_range: pool.full_range,
            })
        }

        fn set_display_aspect(&mut self, _aspect: (u32, u32)) {}

        fn quiesce_for_seek(&mut self) -> Result<(), RenderError> {
            self.has_current = false;
            if !self.has_current && !self.preserved {
                self.black_draws += 1;
            }
            Ok(())
        }

        fn fence_completed(&self) -> Option<u64> {
            self.completed
        }

        fn take_releasable(&mut self) -> Result<Vec<Release>, RenderError> {
            Ok(std::mem::take(&mut self.retired))
        }

        fn show(&mut self, _slot: u32, _fence_val: u64) -> Result<Presented, RenderError> {
            let outcome = self.outcomes.pop_front().unwrap_or(Presented::Yes);
            if outcome == Presented::Yes {
                self.has_current = true;
                self.preserved = false;
            }
            Ok(outcome)
        }
    }

    fn test_play(child: FakeChild, paused: bool) -> Play<FakeChild> {
        let dir = std::env::temp_dir();
        let file = File::open(dir.join("utsushi_fake_test_file")).unwrap_or_else(|_| {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(dir.join("utsushi_fake_test_file"))
                .expect("fichier temporaire")
        });
        Play {
            child,
            container: Container::Mkv,
            video: test_video(),
            packet_channel: None,
            audio: None,
            audio_retry: None,
            audio_tracks: AudioTracks::default(),
            pending_switch: None,
            relaunches: Relaunches::default(),
            held_after_end: false,
            audio_volume: 100,
            audio_processing: AudioProcessing::default(),
            normalization_gain_db: 0.0,
            normalized_track: None,
            pending_measure: None,
            pending_audio_notice: None,
            demux_finished: false,
            _file: file,
            open_start_us: 0,
            from_intro: false,
            epoch: 1,
            duration_us: 60_000_000,
            queue: VecDeque::new(),
            pacer: Pacer::default(),
            requested_rate: 100,
            paused,
            eos: false,
            ended_sent: false,
            started: true,
            seek: SeekState::new(),
            seeking: false,
            seek_pending_present: false,
            show_one: false,
            pending_steps: 0,
            child_stepping: false,
            last_shown_pts: None,
            last_position_sent: None,
            resume_target_us: 0,
            announce_position: false,
            confirmed_fence: 0,
            matrix: Some((640, 360, Matrix::Bt709, false)),
            sar: None,
            aspect: (16, 9),
            chapters: Vec::new(),
            audio_sync: AudioSyncState::default(),
            speed_mute: SpeedMute::default(),
            audio_delay_us: 0,
            audio_tail: AudioTail::default(),
            audio_spawner: None,
            external_audio: None,
            external_audio_active: false,
            pending_audio_swap: None,
            queued_audio_swap: None,
            stopping_audio: StoppingAudio::default(),
            audio_swap_timeout: EXTERNAL_AUDIO_OPEN_TIMEOUT,
        }
    }

    /// #215 : le pool contredit la sonde ; il est refusé avant que le rendu n'ouvre la moindre poignée.
    #[test]
    fn given_a_pool_that_contradicts_the_probe_when_announced_then_it_is_refused_before_any_import() {
        let sink: Sink = Box::new(|_| {});
        for pool in [
            PoolInit { pixel_format: PixelFormat::P010, ..test_pool_init() },
            PoolInit { width: 1280, height: 720, ..test_pool_init() },
        ] {
            let mut play = test_play(FakeChild::default(), false);
            // Un import tenté donnerait une autre erreur (`HandleRejected`).
            let mut renderer = FakeRenderer::new([], false);
            renderer.reject_handles = true;
            let refused = play.on_message(Message::PoolInit(pool), &mut renderer, &sink, 1);
            assert!(matches!(refused, Err(Stop::Kind(ErrorKind::Unsupported))), "pool importé malgré la sonde");
        }
    }

    pub(super) fn test_pool_init() -> PoolInit {
        PoolInit {
            epoch: 1,
            luid: 1,
            width: 640,
            height: 360,
            matrix: ColorMatrix::Bt709,
            full_range: false,
            pixel_format: PixelFormat::Nv12,
            sar: None,
            rotation: Rotation::Deg0,
            handles: vec![2, 3],
            fence: 1,
            decoder: "fake".into(),
        }
    }

    #[test]
    fn given_paused_seek_when_show_is_skipped_then_frame_stays_queued_and_is_presented_on_next_redraw() {
        let mut play = test_play(FakeChild::default(), true);
        play.show_one = true;
        play.announce_position = true;
        play.queue.push_back(Frame { slot: 0, fence_val: 1, pts_us: 12_000_000 });

        let events: Arc<Mutex<Vec<Event>>> = Arc::new(Mutex::new(Vec::new()));
        let sink: Sink = {
            let events = events.clone();
            Box::new(move |e| events.lock().expect("events").push(e))
        };
        let mut renderer = FakeRenderer::new([Presented::Skipped, Presented::Yes], true);
        let origin = Instant::now();

        // 1er appel : `Skipped`. L'image ne doit être ni consommée, ni annoncée, ni relâchée.
        play.present(&mut renderer, &sink, 7, origin).expect("present 1");
        assert!(play.show_one, "show_one doit rester actif après Skipped");
        assert_eq!(play.queue.len(), 1, "l'image doit rester en file pour le prochain redessin");
        assert!(events.lock().expect("events").is_empty(), "aucune position ne doit être annoncée sur Skipped");
        assert!(renderer.preserved, "l'ancienne image préservée doit rester affichée");

        // 2e appel : `Presented::Yes`. La première image du nouveau fils s'affiche et s'annonce enfin.
        play.present(&mut renderer, &sink, 7, origin).expect("present 2");
        assert!(!play.show_one);
        assert!(play.queue.is_empty());
        assert!(!renderer.preserved);
        assert_eq!(play.last_shown_pts, Some(12_000_000));
        assert_eq!(*events.lock().expect("events"), vec![Event::Position { us: 12_000_000, serial: 7 }]);
    }

    #[test]
    fn given_resumed_after_pause_when_stale_frame_arrives_then_it_is_ignored() {
        let mut play = test_play(FakeChild::default(), true);
        play.seek.on_pool_ready();
        play.child_stepping = true;
        play.last_shown_pts = Some(1_000_000);
        let sink: Sink = Box::new(|_| {});
        let mut renderer = FakeRenderer::new([Presented::Yes], true);

        play.request_resume(&mut renderer).expect("reprise");
        assert!(!play.paused);
        assert_eq!(play.epoch, 2, "la reprise après pas à pas relance un seek d'époque 2");
        assert!(play.seeking);

        // Une image de l'ancienne époque est injectée directement dans le moteur après la reprise.
        play.on_message(
            Message::FrameReady { epoch: 1, slot: 0, fence_val: 1, pts_us: 1_000_000 },
            &mut renderer,
            &sink,
            1,
        )
        .expect("image périmée ignorée");
        assert!(play.queue.is_empty(), "l'image périmée ne doit pas entrer dans la file de présentation");
        assert!(play.seeking, "le seek de reprise attend toujours sa première image");

        play.on_message(
            Message::FrameReady { epoch: 2, slot: 1, fence_val: 2, pts_us: 1_000_001 },
            &mut renderer,
            &sink,
            1,
        )
        .expect("image de l'époque courante");
        assert_eq!(play.queue.len(), 1);
        play.present(&mut renderer, &sink, 1, Instant::now()).expect("présentation");
        assert_eq!(play.last_shown_pts, Some(1_000_001));
        assert!(!play.seeking);
    }

    #[test]
    fn given_recycling_child_when_seek_before_pool_init_then_pool_init_sends_ipc_seek_without_black() {
        let mut play = test_play(FakeChild::default(), true);
        play.seek.on_recycle();
        play.seeking = true;

        let events: Arc<Mutex<Vec<Event>>> = Arc::new(Mutex::new(Vec::new()));
        let sink: Sink = {
            let events = events.clone();
            Box::new(move |e| events.lock().expect("events").push(e))
        };
        let mut renderer = FakeRenderer::new([Presented::Yes], true);

        // `Command::Seek` pendant le recyclage (avant `PoolInit`) : mémorisé sans toucher au rendu.
        play.request_seek(25_000_000, &mut renderer).expect("seek mémorisé");
        assert!(play.child.sent.is_empty());
        assert_eq!(renderer.black_draws, 0);
        assert!(renderer.preserved);

        // Arrivée de `PoolInit` du nouveau fils : envoi du message IPC `Seek` avec la cible, sans noir.
        play.on_message(Message::PoolInit(test_pool_init()), &mut renderer, &sink, 9).expect("PoolInit");
        assert_eq!(play.child.sent, vec![Message::Seek { epoch: 2, mode: SeekMode::Precise, target_us: 25_000_000 }]);
        assert_eq!(renderer.black_draws, 0, "aucun écran noir pendant le recyclage");
        assert!(renderer.preserved, "l'image préservée reste jusqu'à la première image réelle");

        // Première image du nouveau fils : présentée en pause, libère l'image préservée.
        play.on_message(
            Message::FrameReady { epoch: 2, slot: 0, fence_val: 1, pts_us: 25_000_000 },
            &mut renderer,
            &sink,
            9,
        )
        .expect("FrameReady");
        play.present(&mut renderer, &sink, 9, Instant::now()).expect("present");
        assert!(!renderer.preserved);
        assert_eq!(*events.lock().expect("events"), vec![Event::Position { us: 25_000_000, serial: 9 }]);
    }

    // --- #26 : perte du GPU --------------------------------------------------------------------------------------------

    #[test]
    fn given_a_gpu_that_never_comes_back_when_recovering_then_the_attempts_stop_at_the_limit() {
        let mut recovery = GpuRecovery::default();
        let mut attempts = 0;
        let mut last_attempt = Instant::now();
        assert!(!recovery.run(|| {
            attempts += 1;
            last_attempt = Instant::now();
            false
        }));
        assert_eq!(attempts, GPU_RECOVERIES);
        assert!(last_attempt.elapsed() < GPU_RETRY_DELAY, "aucune attente après le dernier essai manqué");
        assert!(!recovery.run(|| panic!("aucun essai de plus dans la même minute")));
    }

    #[test]
    fn given_the_limit_reached_when_the_window_has_passed_then_a_new_loss_can_be_recovered() {
        let mut recovery = GpuRecovery::default();
        let start = Instant::now();
        for _ in 0..GPU_RECOVERIES {
            assert!(recovery.allow(start));
        }
        assert!(!recovery.allow(start + GPU_RECOVERY_WINDOW - Duration::from_millis(1)));
        assert!(recovery.allow(start + GPU_RECOVERY_WINDOW));
    }

    #[test]
    fn given_a_gpu_that_comes_back_at_the_second_attempt_when_recovering_then_it_succeeds() {
        let mut results = [false, true].into_iter();
        assert!(GpuRecovery::default().run(|| results.next().expect("deux essais au plus")));
    }

    /// Perte pendant la lecture : le nouveau fils reçoit la position de la dernière image montrée et la lecture n'est pas
    /// mise en pause (contrairement au recyclage, qui n'arrive qu'en pause).
    #[test]
    fn given_a_playing_video_when_restarted_after_a_loss_then_the_new_child_starts_at_the_last_shown_image() {
        let mut play = test_play(FakeChild::default(), false);
        play.seek.on_pool_ready();
        play.epoch = 4;
        play.resume_target_us = 9_000_000;
        play.queue.push_back(Frame { slot: 0, fence_val: 9, pts_us: 9_040_000 });

        let target = play.restart_target_us();
        play.recycle_with(FakeChild::default());
        play.restart_at(target, false);
        assert!(!play.paused && play.queue.is_empty());
        assert_eq!(play.open_start_us, 9_000_000);

        // Perte suivante avant la première image : même position.
        assert_eq!(play.restart_target_us(), 9_000_000);

        let mut renderer = FakeRenderer::new([Presented::Yes], false);
        let sink: Sink = Box::new(|_| {});
        play.on_message(Message::PoolInit(test_pool_init()), &mut renderer, &sink, 1).expect("PoolInit");
        assert_eq!(play.child.sent, vec![Message::Seek { epoch: 2, mode: SeekMode::Precise, target_us: 9_000_000 }]);
        assert_eq!(play.restart_target_us(), 9_000_000);
    }

    #[test]
    fn given_seeks_in_flight_when_the_gpu_is_lost_then_the_last_requested_target_is_kept() {
        let mut play = test_play(FakeChild::default(), true);
        let mut renderer = FakeRenderer::new([], false);
        play.seek.on_pool_ready();
        play.request_seek(5_000_000, &mut renderer).expect("saut envoyé");
        play.request_seek(20_000_000, &mut renderer).expect("saut en attente");
        let target = play.restart_target_us();
        assert_eq!(target, 20_000_000);
        play.recycle_with(FakeChild::default());
        play.restart_at(target, true);
        assert!(play.paused);
        // Un saut demandé pendant la relance remplace le précédent.
        play.request_seek(30_000_000, &mut renderer).expect("saut mémorisé");
        assert_eq!(play.restart_target_us(), 30_000_000);
    }

    #[test]
    fn given_hidden_surface_at_open_when_show_is_skipped_then_started_is_emitted_and_late_frames_do_not_block() {
        let mut play = test_play(FakeChild::default(), false);
        play.started = false;
        play.matrix = None;

        let events: Arc<Mutex<Vec<Event>>> = Arc::new(Mutex::new(Vec::new()));
        let sink: Sink = {
            let events = events.clone();
            Box::new(move |e| events.lock().expect("events").push(e))
        };
        let mut renderer = FakeRenderer::new([Presented::Skipped, Presented::Yes], false);

        play.on_message(Message::PoolInit(test_pool_init()), &mut renderer, &sink, 1).expect("PoolInit");
        play.on_message(Message::FrameReady { epoch: 1, slot: 0, fence_val: 1, pts_us: 0 }, &mut renderer, &sink, 1)
            .expect("FrameReady 0");

        let origin = Instant::now();
        play.present(&mut renderer, &sink, 1, origin).expect("present 1 (Skipped)");

        let expected_started = Event::Started(Started {
            serial: 1,
            start_us: 0,
            from_intro: false,
            duration_us: 60_000_000,
            width: 640,
            height: 360,
            aspect: (16, 9),
            matrix: Matrix::Bt709,
            matrix_guessed: false,
            chapters: Vec::new(),
        });
        assert_eq!(
            *events.lock().expect("events"),
            vec![expected_started.clone()],
            "Started doit partir sans attendre une présentation réussie (sinon interblocage avec la fenêtre masquée)"
        );
        assert_eq!(play.queue.len(), 1, "la trame sautée reste en file");

        // La trame 0 devient trop en retard (> 50 ms) : le cadencement la jette et rend son slot au décodeur.
        let late_origin = origin.checked_sub(Duration::from_millis(200)).unwrap_or(origin);
        play.present(&mut renderer, &sink, 1, late_origin).expect("present 2 (Drop)");
        assert!(play.queue.is_empty());
        assert_eq!(play.child.sent, vec![Message::FrameRelease { epoch: 1, slot: 0, fence_val: 1 }]);

        // La fenêtre est désormais visible : la trame suivante est présentée sans ré-émettre Started.
        play.on_message(
            Message::FrameReady { epoch: 1, slot: 1, fence_val: 2, pts_us: 200_000 },
            &mut renderer,
            &sink,
            1,
        )
        .expect("FrameReady 1");
        play.present(&mut renderer, &sink, 1, late_origin).expect("present 3 (Yes)");
        assert_eq!(*events.lock().expect("events"), vec![expected_started, Event::Position { us: 200_000, serial: 1 }]);
    }

    #[test]
    fn given_seek_when_first_frame_is_skipped_and_paused_then_recycle_is_refused_until_presented() {
        let mut play = test_play(FakeChild::default(), false);
        play.last_position_sent = Some(5_000_000);
        let events: Arc<Mutex<Vec<Event>>> = Arc::new(Mutex::new(Vec::new()));
        let sink: Sink = {
            let events = events.clone();
            Box::new(move |e| events.lock().expect("events").push(e))
        };
        let mut renderer = FakeRenderer::new([Presented::Skipped, Presented::Yes], false);

        play.on_message(Message::PoolInit(test_pool_init()), &mut renderer, &sink, 3).expect("PoolInit");
        play.request_seek(25_000_000, &mut renderer).expect("seek");
        play.on_message(
            Message::FrameReady { epoch: 2, slot: 0, fence_val: 1, pts_us: 25_000_000 },
            &mut renderer,
            &sink,
            3,
        )
        .expect("FrameReady");

        // Première présentation sautée (`Skipped`) puis pause : le seek n'est pas encore présenté.
        let origin = Instant::now();
        play.present(&mut renderer, &sink, 3, origin).expect("present Skipped");
        play.paused = true;
        assert!(
            !should_recycle_decode_child(
                DECODE_HANDLE_RECYCLE_THRESHOLD + 1,
                RecyclePoint::Pause,
                play.seek_in_progress(),
            ),
            "le recyclage doit être refusé tant que l'image post-seek n'a pas été présentée"
        );

        // Dès qu'une image post-seek est présentée, le recyclage redevient autorisé.
        play.paused = false;
        play.present(&mut renderer, &sink, 3, origin).expect("present Yes");
        assert_eq!(play.last_shown_pts, Some(25_000_000));
        assert!(should_recycle_decode_child(
            DECODE_HANDLE_RECYCLE_THRESHOLD + 1,
            RecyclePoint::Pause,
            play.seek_in_progress(),
        ));
    }

    #[test]
    fn given_seek_then_eos_without_frame_when_paused_above_threshold_then_recycle_resumes_at_seek_target() {
        let mut play = test_play(FakeChild::default(), false);
        let events: Arc<Mutex<Vec<Event>>> = Arc::new(Mutex::new(Vec::new()));
        let sink: Sink = {
            let events = events.clone();
            Box::new(move |e| events.lock().expect("events").push(e))
        };
        let mut renderer = FakeRenderer::new([Presented::Yes], false);
        let origin = Instant::now();

        // Lecture normale jusqu'à 5 s : une image est présentée et sa position annoncée.
        play.on_message(Message::PoolInit(test_pool_init()), &mut renderer, &sink, 4).expect("PoolInit");
        play.on_message(
            Message::FrameReady { epoch: 1, slot: 0, fence_val: 1, pts_us: 5_000_000 },
            &mut renderer,
            &sink,
            4,
        )
        .expect("FrameReady 5s");
        play.present(&mut renderer, &sink, 4, origin).expect("present 5s");
        assert_eq!(play.last_shown_pts, Some(5_000_000));
        assert_eq!(play.last_position_sent, Some(5_000_000));
        events.lock().expect("events").clear();

        // Seek vers T = 25 s puis Eos sans aucune image postérieure au seek.
        play.request_seek(25_000_000, &mut renderer).expect("seek 25s");
        assert!(events.lock().expect("events").is_empty(), "begin_seek ne doit pas annoncer de Position");
        play.on_message(Message::Eos { epoch: 2 }, &mut renderer, &sink, 4).expect("Eos");
        play.present(&mut renderer, &sink, 4, origin).expect("present Eos");
        assert_eq!(*events.lock().expect("events"), vec![Event::Ended]);
        events.lock().expect("events").clear();

        // Pause au-dessus du seuil : le recyclage est autorisé et doit reprendre à T (pas à 5 s).
        play.paused = true;
        assert!(should_recycle_decode_child(
            DECODE_HANDLE_RECYCLE_THRESHOLD + 1,
            RecyclePoint::Pause,
            play.seek_in_progress(),
        ));
        play.recycle_with(FakeChild::default());
        assert_eq!(play.open_start_us, 25_000_000);
        assert!(play.paused, "le recyclage après Eos ne doit pas relancer la lecture");

        // Le nouveau fils ouvre à T, reçoit Eos et reste en pause sans reculer ni réémettre Ended.
        play.on_message(Message::Hello { role: utsushi_ipc::Role::Decode }, &mut renderer, &sink, 4).expect("Hello");
        assert_eq!(play.child.sent, vec![Message::Open { epoch: 1, file_handle: 0, start_us: 25_000_000 }]);
        play.on_message(Message::PoolInit(test_pool_init()), &mut renderer, &sink, 4).expect("PoolInit 2");
        play.on_message(Message::Eos { epoch: 1 }, &mut renderer, &sink, 4).expect("Eos 2");
        play.present(&mut renderer, &sink, 4, origin).expect("present Eos 2");
        assert!(play.paused);
        assert!(play.eos);
        assert!(events.lock().expect("events").is_empty(), "aucune régression de Position ni doublon Ended");
    }

    #[test]
    fn given_a_saved_position_when_the_duration_is_known_then_the_file_is_opened_there() {
        assert_eq!(start_position(Some(720), None, 3_600_000_000), (720_000_000, false));
    }

    #[test]
    fn given_no_saved_position_or_one_beyond_the_duration_then_the_file_is_opened_at_the_beginning() {
        assert_eq!(start_position(None, None, 3_600_000_000), (0, false));
        assert_eq!(start_position(Some(720), None, 60_000_000), (0, false));
        assert_eq!(start_position(Some(720), None, 0), (0, false));
    }

    #[test]
    fn given_an_intro_and_a_saved_position_when_opening_then_the_saved_position_wins() {
        assert_eq!(start_position(None, Some(42), 3_600_000_000), (42_000_000, true), "D4");
        assert_eq!(start_position(Some(720), Some(42), 3_600_000_000), (720_000_000, false), "D6");
        assert_eq!(start_position(Some(720), Some(42), 600_000_000), (42_000_000, true), "reprise hors durée");
        assert_eq!(start_position(None, Some(42), 60_000_000), (0, false), "D7");
    }

    fn collecting_sink() -> (Sink, Arc<Mutex<Vec<Event>>>) {
        let events: Arc<Mutex<Vec<Event>>> = Arc::new(Mutex::new(Vec::new()));
        let collected = events.clone();
        (Box::new(move |e| collected.lock().expect("events").push(e)), events)
    }

    fn opened_at(start_us: i64) -> Play<FakeChild> {
        let mut play = test_play(FakeChild::default(), false);
        play.started = false;
        play.open_start_us = start_us;
        play.resume_target_us = start_us;
        play
    }

    #[test]
    fn given_a_stream_without_any_image_when_it_ends_then_corrupt_and_never_a_silent_end() {
        for start_us in [0, 8_000_000] {
            let mut play = opened_at(start_us);
            let (sink, events) = collecting_sink();
            let mut renderer = FakeRenderer::new([], false);
            play.on_message(Message::PoolInit(test_pool_init()), &mut renderer, &sink, 1).expect("PoolInit");
            if start_us > 0 {
                // Rien après la position d'ouverture : on repart d'abord du début (D2).
                play.on_message(Message::Eos { epoch: 1 }, &mut renderer, &sink, 1).expect("retour au début");
            }
            let end = play.on_message(Message::Eos { epoch: play.epoch }, &mut renderer, &sink, 1);
            assert!(matches!(end, Err(Stop::Kind(ErrorKind::Corrupt))), "ouverture à {start_us}");
            assert!(events.lock().expect("events").is_empty());
        }
    }

    #[test]
    fn given_a_seek_past_the_end_before_the_first_image_when_it_ends_then_ended_and_no_error() {
        let mut play = opened_at(0);
        let (sink, events) = collecting_sink();
        let mut renderer = FakeRenderer::new([], false);
        play.on_message(Message::PoolInit(test_pool_init()), &mut renderer, &sink, 1).expect("PoolInit");
        play.request_seek(25_000_000, &mut renderer).expect("seek");
        play.on_message(Message::Eos { epoch: 2 }, &mut renderer, &sink, 1).expect("Eos");
        play.present(&mut renderer, &sink, 1, Instant::now()).expect("present");
        assert_eq!(*events.lock().expect("events"), vec![Event::Ended]);
    }

    #[test]
    fn given_a_start_position_when_the_first_image_is_shown_then_started_and_position_report_it() {
        let mut play = opened_at(8_000_000);
        let (sink, events) = collecting_sink();
        let mut renderer = FakeRenderer::new([Presented::Yes], false);

        play.on_message(Message::PoolInit(test_pool_init()), &mut renderer, &sink, 1).expect("PoolInit");
        let frame = Message::FrameReady { epoch: 1, slot: 0, fence_val: 1, pts_us: 8_000_000 };
        play.on_message(frame, &mut renderer, &sink, 1).expect("image");
        play.present(&mut renderer, &sink, 1, Instant::now()).expect("present");

        let events = events.lock().expect("events");
        assert!(matches!(&events[0], Event::Started(s) if s.start_us == 8_000_000), "{events:?}");
        assert_eq!(events[1], Event::Position { us: 8_000_000, serial: 1 });
    }

    /// Une pause arrivée avant la première image la montre quand même : sinon le décodeur attend sa clôture et échoue.
    #[test]
    fn given_a_pause_before_the_first_image_when_it_arrives_then_it_is_shown() {
        let mut play = opened_at(8_000_000);
        let (sink, events) = collecting_sink();
        let mut renderer = FakeRenderer::new([Presented::Yes], false);

        play.on_message(Message::PoolInit(test_pool_init()), &mut renderer, &sink, 1).expect("PoolInit");
        play.request_pause();
        let frame = Message::FrameReady { epoch: 1, slot: 0, fence_val: 1, pts_us: 8_000_000 };
        play.on_message(frame, &mut renderer, &sink, 1).expect("image");
        play.present(&mut renderer, &sink, 1, Instant::now()).expect("present");

        assert!(events.lock().expect("events").contains(&Event::Position { us: 8_000_000, serial: 1 }));
        assert!(play.queue.is_empty() && play.paused);
    }

    /// Le GPU peut atteindre une fence avant que l'image qui l'annonce ne soit reçue : la surveillance n'est alors
    /// désarmée que si l'atteinte lui est redite, sinon une pause finit en « défaut d'affichage ».
    #[test]
    fn given_a_fence_already_completed_when_its_image_arrives_later_then_it_is_told_again() {
        let mut play = opened_at(0);
        let mut renderer = FakeRenderer::new([Presented::Yes], false);
        renderer.completed = Some(5);

        play.confirm_fences(&renderer);
        // Ici arrivent les images 2 à 5, que la surveillance arme à leur réception.
        play.confirm_fences(&renderer);

        assert_eq!(play.child.signaled, [5, 5]);
    }

    #[test]
    fn given_an_intro_start_when_the_first_image_is_shown_then_started_says_so() {
        let mut play = opened_at(8_000_000);
        play.from_intro = true;
        let (sink, events) = collecting_sink();
        let mut renderer = FakeRenderer::new([Presented::Yes], false);

        play.on_message(Message::PoolInit(test_pool_init()), &mut renderer, &sink, 1).expect("PoolInit");
        let frame = Message::FrameReady { epoch: 1, slot: 0, fence_val: 1, pts_us: 8_000_000 };
        play.on_message(frame, &mut renderer, &sink, 1).expect("image");
        play.present(&mut renderer, &sink, 1, Instant::now()).expect("present");

        let events = events.lock().expect("events");
        assert!(matches!(&events[0], Event::Started(s) if s.from_intro), "{events:?}");
    }

    #[test]
    fn given_a_start_position_past_the_real_content_when_no_image_comes_then_it_restarts_from_the_beginning() {
        let mut play = opened_at(8_000_000);
        play.from_intro = true;
        let (sink, events) = collecting_sink();
        let mut renderer = FakeRenderer::new([Presented::Yes], false);

        play.on_message(Message::PoolInit(test_pool_init()), &mut renderer, &sink, 1).expect("PoolInit");
        play.on_message(Message::Eos { epoch: 1 }, &mut renderer, &sink, 1).expect("Eos");
        play.present(&mut renderer, &sink, 1, Instant::now()).expect("present");

        assert!(
            play.child.sent.contains(&Message::Seek { epoch: 2, mode: SeekMode::Precise, target_us: 0 }),
            "{:?}",
            play.child.sent
        );
        assert!(events.lock().expect("events").is_empty(), "ni fin ni erreur");

        let frame = Message::FrameReady { epoch: 2, slot: 0, fence_val: 1, pts_us: 0 };
        play.on_message(frame, &mut renderer, &sink, 1).expect("image");
        play.present(&mut renderer, &sink, 1, Instant::now()).expect("present");
        let events = events.lock().expect("events");
        assert!(matches!(&events[0], Event::Started(s) if s.start_us == 0 && !s.from_intro), "{events:?}");
    }

    #[test]
    fn given_decode_child_spec_when_built_then_it_uses_decode_appcontainer_and_strict_policies() {
        let spec = decode_child_spec(PathBuf::from(r"C:\Program Files\Utsushi\utsushi-decode.exe"), 0x185cd);
        assert_eq!(spec.args, vec!["--luid", "185cd"]);
        assert_eq!(spec.policies, Policies::STRICT);
        assert_eq!(spec.confinement, Confinement::AppContainer(AppContainerProfile::DECODE));
    }

    struct FakeDemux {
        /// Séquence d'événements retournés par `next_event` (`None` simule l'absence d'événement au 1er poll).
        responses: VecDeque<Option<ChildEvent>>,
        exited: bool,
        /// Code de sortie lisible dès que le processus est terminé (`None` : vivant).
        exit_code: Option<u32>,
        waits: Vec<Duration>,
    }

    impl DemuxPeer for FakeDemux {
        fn next_event(&mut self, wait: Duration) -> Option<ChildEvent> {
            self.waits.push(wait);
            self.responses.pop_front().flatten()
        }

        fn open(&mut self, _file: &File, _epoch: u32, _start_us: i64) -> Result<(), utsushi_process::SendError> {
            Ok(())
        }

        fn seek(&mut self, _epoch: u32, _mode: SeekMode, _target_us: i64) -> Result<(), utsushi_process::SendError> {
            Ok(())
        }

        fn has_exited(&self) -> bool {
            self.exited
        }

        fn exit_code(&self) -> Option<u32> {
            self.exit_code
        }
    }

    fn test_play_with_demux(
        decode_events: impl IntoIterator<Item = ChildEvent>,
        demux: FakeDemux,
    ) -> Play<FakeChild, FakeDemux> {
        let file = File::open(std::env::current_exe().expect("exe")).expect("open exe");
        Play {
            child: FakeChild { signaled: Vec::new(), sent: Vec::new(), events: decode_events.into_iter().collect() },
            container: Container::Mkv,
            video: test_video(),
            packet_channel: Some(PacketPair { demux, decode_pipe: None, hevc_store_dir: None }),
            audio: None,
            audio_retry: None,
            audio_tracks: AudioTracks::default(),
            pending_switch: None,
            relaunches: Relaunches::default(),
            held_after_end: false,
            audio_volume: 100,
            audio_processing: AudioProcessing::default(),
            normalization_gain_db: 0.0,
            normalized_track: None,
            pending_measure: None,
            pending_audio_notice: None,
            demux_finished: false,
            _file: file,
            open_start_us: 0,
            from_intro: false,
            epoch: 1,
            duration_us: 10_000_000,
            queue: VecDeque::new(),
            pacer: Pacer::default(),
            requested_rate: 100,
            paused: false,
            eos: false,
            ended_sent: false,
            started: true,
            seek: SeekState::new(),
            seeking: false,
            seek_pending_present: false,
            show_one: false,
            pending_steps: 0,
            child_stepping: false,
            last_shown_pts: None,
            last_position_sent: None,
            resume_target_us: 0,
            announce_position: false,
            confirmed_fence: 0,
            matrix: None,
            sar: None,
            aspect: (16, 9),
            chapters: Vec::new(),
            audio_sync: AudioSyncState::default(),
            speed_mute: SpeedMute::default(),
            audio_delay_us: 0,
            audio_tail: AudioTail::default(),
            audio_spawner: None,
            external_audio: None,
            external_audio_active: false,
            pending_audio_swap: None,
            queued_audio_swap: None,
            stopping_audio: StoppingAudio::default(),
            audio_swap_timeout: EXTERNAL_AUDIO_OPEN_TIMEOUT,
        }
    }

    /// Critère 5 (pool refusé) : un décodeur qui a rapporté `DecoderFailed` juste après `PoolInit` est déjà mort ; la
    /// duplication de ses poignées échoue, mais c'est son erreur que l'écran affiche, pas `DecoderFault`.
    #[test]
    fn given_pool_init_then_decoder_failed_when_the_handles_are_rejected_then_the_decoder_error_is_shown() {
        let sink: Sink = Box::new(|_| {});
        let mut renderer = FakeRenderer::new([], false);
        renderer.reject_handles = true;
        let origin = Instant::now();
        let mut play = test_play_with_demux(
            [
                ChildEvent::Message(Message::PoolInit(test_pool_init())),
                ChildEvent::Failed(utsushi_process::Failure::Reported(utsushi_ipc::ErrorCode::DecoderFailed)),
            ],
            FakeDemux {
                responses: VecDeque::from([Some(ChildEvent::Failed(utsushi_process::Failure::Exited(0))), None]),
                exited: true,
                exit_code: Some(1),
                waits: Vec::new(),
            },
        );
        let stop = play.step_once(&mut renderer, &sink, 1, origin, Duration::ZERO).expect_err("échec attendu");
        assert_eq!(stop.kind(), ErrorKind::DecoderFailed);
    }

    /// Correctif 2a : Windows signale la sortie du démultiplexeur (code 0) avant que son `Exited(0)` soit lisible :
    /// ce n'est pas une panne, l'erreur rapportée par le décodeur reste affichée. Un code non nul, lui, est une panne.
    #[test]
    fn given_demux_exit_0_not_yet_readable_when_decoder_reports_then_decoder_error_shown_and_crash_still_stopped() {
        let sink: Sink = Box::new(|_| {});
        let mut renderer = FakeRenderer::new([], false);
        let origin = Instant::now();
        let reported = || ChildEvent::Failed(utsushi_process::Failure::Reported(utsushi_ipc::ErrorCode::DecoderFailed));
        let mut clean = test_play_with_demux(
            [reported()],
            FakeDemux { responses: VecDeque::new(), exited: true, exit_code: Some(0), waits: Vec::new() },
        );
        let stop = clean.step_once(&mut renderer, &sink, 1, origin, Duration::ZERO).expect_err("échec attendu");
        assert_eq!(stop.kind(), ErrorKind::DecoderFailed);
        let mut crashed = test_play_with_demux(
            [reported()],
            FakeDemux { responses: VecDeque::new(), exited: true, exit_code: Some(0xC000_0005), waits: Vec::new() },
        );
        let stop = crashed.step_once(&mut renderer, &sink, 2, origin, Duration::ZERO).expect_err("échec attendu");
        assert_eq!(stop.kind(), ErrorKind::DecoderStopped);
    }

    /// F.6b.4 : MOV, MKV et AVI MPEG-4 Part 2 empruntent le canal de paquets ; MP4 et AVI H.264 restent
    /// sur `IMFSourceReader`.
    #[test]
    fn given_probe_info_when_routing_decode_path_then_avi_mpeg4_part2_uses_packet_channel_only() {
        let probe_of = |container: Container, codec: Codec| ProbeInfo {
            container,
            duration_ms: 5_000,
            video: Some(utsushi_ipc::VideoInfo {
                width: 512,
                height: 272,
                codec,
                pixel_format: utsushi_ipc::PixelFormat::Unknown,
                sar: None,
                rotation: utsushi_ipc::Rotation::Deg0,
            }),
            tracks: vec![utsushi_ipc::TrackInfo::basic(
                utsushi_ipc::TrackKind::Video,
                None,
                utsushi_ipc::Title::default(),
            )],
            chapters: Vec::new(),
        };
        assert!(uses_packet_channel(&probe_of(Container::Avi, Codec::Mpeg4Part2)));
        assert!(uses_packet_channel(&probe_of(Container::Mkv, Codec::H264)));
        assert!(uses_packet_channel(&probe_of(Container::Mov, Codec::Hevc)));
        assert!(!uses_packet_channel(&probe_of(Container::Avi, Codec::H264)));
        assert!(!uses_packet_channel(&probe_of(Container::Mp4, Codec::H264)));
        assert!(!uses_packet_channel(&probe_of(Container::Avi, Codec::Unknown)));
    }

    /// CF6b-4 (DLL `mp4sdecd.dll` absente, Windows N) : quand `utsushi-decode --packet-ipc` renvoie
    /// `ErrorCode::DecoderFailed` avant `PoolInit`, `Play::step_once` remonte immediatement
    /// `ErrorKind::DecoderFailed`, arrete le flux sans boucle de redemarrage ni blocage.
    #[test]
    fn given_missing_mp4sdecd_dll_when_decode_reports_decoder_failed_then_error_surfaces_without_retry() {
        let sink: Sink = Box::new(|_| {});
        let mut renderer = FakeRenderer::new([], false);
        let origin = Instant::now();
        let mut play = test_play_with_demux(
            [ChildEvent::Failed(utsushi_process::Failure::Reported(utsushi_ipc::ErrorCode::DecoderFailed))],
            FakeDemux { responses: VecDeque::new(), exited: false, exit_code: None, waits: Vec::new() },
        );
        let stop =
            play.step_once(&mut renderer, &sink, 1, origin, Duration::ZERO).expect_err("echec DecoderFailed attendu");
        assert_eq!(stop.kind(), ErrorKind::DecoderFailed);
        assert!(play.child.events.is_empty(), "aucune tentative supplementaire sur le fils");
        assert!(play.child.sent.is_empty(), "aucune commande renvoyee au fils en echec");
    }

    /// Correctif 2b : `demux_finished` ne survit pas au recyclage et ne masque pas un crash du nouveau démultiplexeur.
    #[test]
    fn given_demux_finished_before_recycle_when_new_demux_crashes_then_decoder_stopped() {
        let sink: Sink = Box::new(|_| {});
        let mut renderer = FakeRenderer::new([], false);
        let origin = Instant::now();
        let mut play = test_play_with_demux(
            [],
            FakeDemux {
                responses: VecDeque::from([Some(ChildEvent::Failed(utsushi_process::Failure::Exited(0)))]),
                exited: true,
                exit_code: Some(0),
                waits: Vec::new(),
            },
        );
        play.poll_demux().expect("fin normale");
        assert!(play.demux_finished);
        play.recycle_with(FakeChild {
            signaled: Vec::new(),
            sent: Vec::new(),
            events: VecDeque::from([ChildEvent::Failed(utsushi_process::Failure::Reported(
                utsushi_ipc::ErrorCode::DecoderFailed,
            ))]),
        });
        play.packet_channel = Some(PacketPair {
            demux: FakeDemux { responses: VecDeque::new(), exited: true, exit_code: Some(1), waits: Vec::new() },
            decode_pipe: None,
            hevc_store_dir: None,
        });
        let stop = play.step_once(&mut renderer, &sink, 1, origin, Duration::ZERO).expect_err("échec attendu");
        assert_eq!(stop.kind(), ErrorKind::DecoderStopped);
    }

    /// Correctif 2c : après un échec de rendu, un crash du décodeur déjà disponible l'emporte (pas seulement
    /// une erreur rapportée) : un vrai crash est une panne, pas un `DecoderFault`.
    #[test]
    fn given_render_failure_when_a_decoder_crash_event_is_available_then_decoder_stopped() {
        let sink: Sink = Box::new(|_| {});
        let mut renderer = FakeRenderer::new([], false);
        renderer.reject_handles = true;
        let origin = Instant::now();
        let mut play = test_play_with_demux(
            [
                ChildEvent::Message(Message::PoolInit(test_pool_init())),
                ChildEvent::Failed(utsushi_process::Failure::Exited(0xC000_0005)),
            ],
            FakeDemux { responses: VecDeque::new(), exited: false, exit_code: None, waits: Vec::new() },
        );
        let stop = play.step_once(&mut renderer, &sink, 1, origin, Duration::ZERO).expect_err("échec attendu");
        assert_eq!(stop.kind(), ErrorKind::DecoderStopped);
    }

    /// Critère 5 (fin du démultiplexeur) : `Exited(0)` du démultiplexeur n'est pas une panne et ne masque pas
    /// l'erreur rapportée par le décodeur, qu'elle soit lue avant ou après la fin du démultiplexeur.
    #[test]
    fn given_decoder_failed_after_pool_init_when_the_demuxer_exits_with_code_0_then_decoder_failed_is_shown() {
        let sink: Sink = Box::new(|_| {});
        let mut renderer = FakeRenderer::new([], false);
        let origin = Instant::now();
        let decoder_failed =
            || ChildEvent::Failed(utsushi_process::Failure::Reported(utsushi_ipc::ErrorCode::DecoderFailed));
        let demux_exit_0 = || Some(ChildEvent::Failed(utsushi_process::Failure::Exited(0)));
        // Fin du démultiplexeur vue par `poll_demux` avant l'erreur du décodeur.
        let mut before = test_play_with_demux(
            [decoder_failed()],
            FakeDemux {
                responses: VecDeque::from([demux_exit_0(), None]),
                exited: true,
                exit_code: Some(1),
                waits: Vec::new(),
            },
        );
        let stop = before.step_once(&mut renderer, &sink, 1, origin, Duration::ZERO).expect_err("échec attendu");
        assert_eq!(stop.kind(), ErrorKind::DecoderFailed);
        // Fin du démultiplexeur vue seulement au moment d'attribuer l'erreur du décodeur.
        let mut after = test_play_with_demux(
            [decoder_failed()],
            FakeDemux {
                responses: VecDeque::from([None, demux_exit_0()]),
                exited: true,
                exit_code: Some(1),
                waits: Vec::new(),
            },
        );
        let stop = after.step_once(&mut renderer, &sink, 2, origin, Duration::ZERO).expect_err("échec attendu");
        assert_eq!(stop.kind(), ErrorKind::DecoderFailed);
    }

    #[test]
    fn given_demux_crashes_between_polls_and_decode_reports_corrupt_then_engine_attributes_decoder_stopped() {
        let sink: Sink = Box::new(|_| {});
        let mut renderer = FakeRenderer::new([], false);
        let origin = Instant::now();

        // Cas A : EOF sur le tube paquets AVANT que la fin du processus démultiplexeur ne soit visible
        // côté OS (`exited: false, exit_code: None`, aucun événement demux encore reçu). Le pont ferme proprement sans
        // `CorruptMedia` (`Failure::Exited(0)` / `Failure::Lost`) -> `DecoderStopped`, sans attente arbitraire.
        let mut play_eof_first = test_play_with_demux(
            [ChildEvent::Failed(utsushi_process::Failure::Exited(0))],
            FakeDemux { responses: VecDeque::from([None, None]), exited: false, exit_code: None, waits: Vec::new() },
        );
        let err_eof_first = play_eof_first
            .step_once(&mut renderer, &sink, 1, origin, Duration::ZERO)
            .expect_err("EOF avant fin processus demux doit échouer");
        assert_eq!(err_eof_first.kind(), ErrorKind::DecoderStopped);
        assert!(
            play_eof_first.packet_channel.as_ref().expect("pair").demux.waits.iter().all(|w| w.is_zero()),
            "aucune fenêtre d'attente arbitraire autorisée"
        );

        // Cas B : `poll_demux()` ne voit rien (None), puis le décodeur remonte `CorruptMedia`,
        // et le démultiplexeur livre `Failure::Lost` juste après.
        let mut play_a = test_play_with_demux(
            [ChildEvent::Failed(utsushi_process::Failure::Reported(utsushi_ipc::ErrorCode::CorruptMedia))],
            FakeDemux {
                responses: VecDeque::from([None, Some(ChildEvent::Failed(utsushi_process::Failure::Lost))]),
                exited: true,
                exit_code: Some(1),
                waits: Vec::new(),
            },
        );
        let err_a =
            play_a.step_once(&mut renderer, &sink, 2, origin, Duration::ZERO).expect_err("crash analyze doit échouer");
        assert_eq!(err_a.kind(), ErrorKind::DecoderStopped);
        assert!(
            play_a.packet_channel.as_ref().expect("pair").demux.waits.iter().all(|w| w.is_zero()),
            "aucune fenêtre d'attente arbitraire autorisée"
        );

        // Cas C : `poll_demux()` ne voit rien, le décodeur remonte `CorruptMedia`, et le thread lecteur
        // du démultiplexeur n'a même pas encore poussé son événement, mais le processus OS est déjà mort.
        let mut play_b = test_play_with_demux(
            [ChildEvent::Failed(utsushi_process::Failure::Reported(utsushi_ipc::ErrorCode::CorruptMedia))],
            FakeDemux { responses: VecDeque::from([None, None]), exited: true, exit_code: Some(1), waits: Vec::new() },
        );
        let err_b = play_b
            .step_once(&mut renderer, &sink, 3, origin, Duration::ZERO)
            .expect_err("crash analyze (processus mort sans event) doit échouer");
        assert_eq!(err_b.kind(), ErrorKind::DecoderStopped);
        assert!(
            play_b.packet_channel.as_ref().expect("pair").demux.waits.iter().all(|w| w.is_zero()),
            "aucune fenêtre d'attente arbitraire autorisée"
        );

        // Cas D (contrôle négatif) : le démultiplexeur est bien vivant ; une vraie erreur `CorruptMedia`
        // (trame invalide reçue) du décodeur reste bien `ErrorKind::Corrupt`, sans attente arbitraire.
        let mut play_c = test_play_with_demux(
            [ChildEvent::Failed(utsushi_process::Failure::Reported(utsushi_ipc::ErrorCode::CorruptMedia))],
            FakeDemux { responses: VecDeque::from([None, None]), exited: false, exit_code: None, waits: Vec::new() },
        );
        let err_c = play_c
            .step_once(&mut renderer, &sink, 4, origin, Duration::ZERO)
            .expect_err("vrai média corrompu doit échouer");
        assert_eq!(err_c.kind(), ErrorKind::Corrupt);
        assert!(
            play_c.packet_channel.as_ref().expect("pair").demux.waits.iter().all(|w| w.is_zero()),
            "aucune fenêtre d'attente arbitraire autorisée"
        );

        // Cas E (CF2d.3-3) : EOF de transport en cours de trame (en-tête ou corps coupé) pendant que
        // `has_exited()` vaut encore `false` -> `PacketError::Io(UnexpectedEof)` -> sortie sans
        // `CorruptMedia` -> `ErrorKind::DecoderStopped` ; alors qu'une vraie trame reçue en entier mais
        // invalide (`PacketError::Truncated`) reste `ErrorKind::Corrupt`.
        let mut wire = Vec::new();
        utsushi_ipc::packet::write_packet_message(
            &mut wire,
            &utsushi_ipc::packet::PacketMessage::VideoPacket(utsushi_ipc::packet::VideoPacket {
                epoch: 1,
                pts_us: 33_333,
                dts_us: Some(33_333),
                is_keyframe: true,
                discontinuity: false,
                data: vec![0xAA; 32],
            }),
        )
        .expect("encode video packet");
        let bridge_outcome = |bytes: &[u8]| -> utsushi_process::Failure {
            match utsushi_ipc::packet::read_packet_message(&mut std::io::Cursor::new(bytes)) {
                Err(utsushi_ipc::packet::PacketError::Io(
                    std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::UnexpectedEof,
                ))
                | Err(utsushi_ipc::packet::PacketError::Closed)
                | Ok(None) => utsushi_process::Failure::Exited(0),
                Err(err) => utsushi_process::Failure::Reported(err.to_error_code()),
                Ok(Some(_)) => panic!("trame attendue en erreur"),
            }
        };
        for cut in [2usize, wire.len() / 2] {
            let mut play_mid_eof = test_play_with_demux(
                [ChildEvent::Failed(bridge_outcome(&wire[..cut]))],
                FakeDemux {
                    responses: VecDeque::from([None, None]),
                    exited: false,
                    exit_code: None,
                    waits: Vec::new(),
                },
            );
            let err_mid = play_mid_eof
                .step_once(&mut renderer, &sink, 5, origin, Duration::ZERO)
                .expect_err("EOF en cours de trame doit arrêter le lecteur");
            assert_eq!(
                err_mid.kind(),
                ErrorKind::DecoderStopped,
                "EOF en cours de trame (cut={cut}) avec has_exited()==false doit rendre DecoderStopped"
            );
        }
        let mut invalid_complete = wire.clone();
        invalid_complete[26..30].copy_from_slice(&64u32.to_le_bytes());
        let mut play_invalid = test_play_with_demux(
            [ChildEvent::Failed(bridge_outcome(&invalid_complete))],
            FakeDemux { responses: VecDeque::from([None, None]), exited: false, exit_code: None, waits: Vec::new() },
        );
        let err_invalid = play_invalid
            .step_once(&mut renderer, &sink, 6, origin, Duration::ZERO)
            .expect_err("trame invalide complète doit échouer");
        assert_eq!(err_invalid.kind(), ErrorKind::Corrupt);
    }
}

#[cfg(test)]
mod son_s3_tests {
    use std::sync::{Arc, Mutex};

    use utsushi_audio::{AudioOutputError, PcmError, PcmFormat, RingError, ValidatedPcmBlock};
    use utsushi_ipc::{AudioRingInit, ErrorCode, Role};

    use super::*;
    use crate::audio::{AudioOutput, AudioPeer, AudioPipeline, AudioRing};

    struct FakeAudioChild {
        events: VecDeque<ChildEvent>,
        opened: Vec<(u32, i64)>,
        seeks: Arc<Mutex<Vec<(u32, SeekMode, i64)>>>,
        sent: Vec<Message>,
        stopped: Arc<std::sync::atomic::AtomicBool>,
        exit_code: Option<u32>,
        /// Le fils est mort : tout saut est refusé.
        dead_on_seek: bool,
    }

    impl FakeAudioChild {
        fn new(events: impl IntoIterator<Item = ChildEvent>) -> (Self, Arc<std::sync::atomic::AtomicBool>) {
            let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
            (
                Self {
                    events: events.into_iter().collect(),
                    opened: Vec::new(),
                    seeks: Arc::new(Mutex::new(Vec::new())),
                    sent: Vec::new(),
                    stopped: Arc::clone(&stopped),
                    exit_code: None,
                    dead_on_seek: false,
                },
                stopped,
            )
        }
    }

    impl AudioPeer for FakeAudioChild {
        fn next_event(&mut self, _wait: Duration) -> Option<ChildEvent> {
            self.events.pop_front()
        }

        fn open(&mut self, _file: &File, epoch: u32, start_us: i64) -> Result<(), utsushi_process::SendError> {
            self.opened.push((epoch, start_us));
            Ok(())
        }

        fn seek(&mut self, epoch: u32, mode: SeekMode, target_us: i64) -> Result<(), utsushi_process::SendError> {
            if self.dead_on_seek {
                return Err(utsushi_process::SendError::Dead(utsushi_process::Failure::Exited(
                    utsushi_audio::EXIT_DECODER_STUCK,
                )));
            }
            self.seeks.lock().expect("seeks").push((epoch, mode, target_us));
            Ok(())
        }

        fn send(&mut self, message: Message) -> Result<(), utsushi_process::SendError> {
            self.sent.push(message);
            Ok(())
        }

        fn stop(&mut self) {
            self.stopped.store(true, std::sync::atomic::Ordering::SeqCst);
        }

        fn exit_code(&self) -> Option<u32> {
            self.exit_code
        }
    }

    struct FakeRing {
        format: Option<PcmFormat>,
        fail_read: bool,
        resets: u32,
    }

    impl FakeRing {
        fn new(fail_read: bool) -> Self {
            Self { format: None, fail_read, resets: 0 }
        }
    }

    impl AudioRing for FakeRing {
        fn accept_init(&mut self, ring: &AudioRingInit, expected_handle: u64) -> Result<PcmFormat, RingError> {
            if ring.handle != expected_handle {
                return Err(RingError::UntrustedHandle);
            }
            let fmt = PcmFormat::new(ring.sample_rate, ring.channels).map_err(|_| RingError::OutOfBounds)?;
            self.format = Some(fmt);
            Ok(fmt)
        }

        fn read_block<'a>(
            &mut self,
            _offset_bytes: u32,
            frames: u32,
            _pts_us: i64,
            out: &'a mut Vec<f32>,
        ) -> Result<ValidatedPcmBlock<'a>, RingError> {
            if self.fail_read {
                return Err(RingError::NonFiniteSample);
            }
            let fmt = self.format.ok_or(RingError::InvalidParam("unconfigured"))?;
            out.clear();
            out.resize((frames as usize) * usize::from(fmt.channels()), 0.25);
            ValidatedPcmBlock::validate(fmt, out.as_slice()).map_err(|_| RingError::OutOfBounds)
        }

        fn reset_pts(&mut self) {
            self.resets += 1;
        }
    }

    #[derive(Default)]
    struct FakeOutputLog {
        pushed_samples: usize,
        plays: u32,
        pauses: u32,
        clears: u32,
        stops: u32,
    }

    struct FakeOutput {
        log: Arc<Mutex<FakeOutputLog>>,
    }

    thread_local! {
        static TEST_OUTPUT_LOG: std::cell::RefCell<Option<Arc<Mutex<FakeOutputLog>>>> = const { std::cell::RefCell::new(None) };
    }

    fn set_test_output_log(log: Arc<Mutex<FakeOutputLog>>) {
        TEST_OUTPUT_LOG.with(|slot| *slot.borrow_mut() = Some(log));
    }

    fn open_fake_output() -> Result<FakeOutput, AudioOutputError> {
        let log = TEST_OUTPUT_LOG
            .with(|slot| slot.borrow().clone())
            .unwrap_or_else(|| Arc::new(Mutex::new(FakeOutputLog::default())));
        Ok(FakeOutput { log })
    }

    impl AudioOutput for FakeOutput {
        fn sample_rate(&self) -> u32 {
            48_000
        }

        fn channels(&self) -> u8 {
            2
        }

        fn push_interleaved(&mut self, samples: &[f32]) -> Result<usize, PcmError> {
            self.log.lock().expect("log").pushed_samples += samples.len();
            Ok(samples.len())
        }

        fn play(&mut self) -> Result<(), AudioOutputError> {
            self.log.lock().expect("log").plays += 1;
            Ok(())
        }

        fn pause(&mut self) -> Result<(), AudioOutputError> {
            self.log.lock().expect("log").pauses += 1;
            Ok(())
        }

        fn clear(&mut self) {
            self.log.lock().expect("log").clears += 1;
        }

        fn stop(&mut self) {
            self.log.lock().expect("log").stops += 1;
        }

        fn is_device_lost(&self) -> bool {
            false
        }

        fn check_and_recover(&mut self) -> Result<bool, AudioOutputError> {
            Ok(false)
        }
    }

    struct SimpleVideoChild {
        events: VecDeque<ChildEvent>,
    }

    impl DecodeChild for SimpleVideoChild {
        fn source_process(&self) -> SourceProcess<'_> {
            SourceProcess::Current
        }

        fn next_event(&mut self, _wait: Duration) -> Option<ChildEvent> {
            self.events.pop_front()
        }

        fn open(&mut self, _file: &File, _epoch: u32, _start_us: i64) -> Result<(), utsushi_process::SendError> {
            Ok(())
        }

        fn open_pipe_duplex(
            &mut self,
            _pipe: &DuplexPipeEnd,
            _epoch: u32,
            _start_us: i64,
        ) -> Result<(), utsushi_process::SendError> {
            Ok(())
        }

        fn seek(&mut self, _epoch: u32, _mode: SeekMode, _target_us: i64) -> Result<(), utsushi_process::SendError> {
            Ok(())
        }

        fn send(&mut self, _message: Message) -> Result<(), utsushi_process::SendError> {
            Ok(())
        }

        fn fence_signaled(&mut self, _value: u64) {}
    }

    struct SimpleRenderer {
        shown: Vec<u32>,
    }

    impl VideoRenderer for SimpleRenderer {
        fn import_pool(&mut self, _pool: &PoolInit, _source: SourceProcess<'_>) -> Result<PoolReport, RenderError> {
            Ok(PoolReport {
                width: 640,
                height: 360,
                slots: 2,
                matrix: utsushi_render::ResolvedMatrix {
                    matrix: Matrix::Bt709,
                    source: utsushi_render::MatrixSource::Stream,
                },
                full_range: false,
            })
        }

        fn set_display_aspect(&mut self, _aspect: (u32, u32)) {}

        fn quiesce_for_seek(&mut self) -> Result<(), RenderError> {
            Ok(())
        }

        fn fence_completed(&self) -> Option<u64> {
            None
        }

        fn take_releasable(&mut self) -> Result<Vec<Release>, RenderError> {
            Ok(Vec::new())
        }

        fn show(&mut self, slot: u32, _fence_val: u64) -> Result<Presented, RenderError> {
            self.shown.push(slot);
            Ok(Presented::Yes)
        }
    }

    #[derive(Default)]
    struct ScriptedChild {
        sent: Vec<Message>,
    }

    impl DecodeChild for ScriptedChild {
        fn source_process(&self) -> SourceProcess<'_> {
            SourceProcess::Current
        }

        fn next_event(&mut self, _wait: Duration) -> Option<ChildEvent> {
            None
        }

        fn open(&mut self, _file: &File, _epoch: u32, _start_us: i64) -> Result<(), utsushi_process::SendError> {
            Ok(())
        }

        fn open_pipe_duplex(
            &mut self,
            _pipe: &DuplexPipeEnd,
            _epoch: u32,
            _start_us: i64,
        ) -> Result<(), utsushi_process::SendError> {
            Ok(())
        }

        fn seek(&mut self, epoch: u32, mode: SeekMode, target_us: i64) -> Result<(), utsushi_process::SendError> {
            self.sent.push(Message::Seek { epoch, mode, target_us });
            Ok(())
        }

        fn send(&mut self, message: Message) -> Result<(), utsushi_process::SendError> {
            self.sent.push(message);
            Ok(())
        }

        fn fence_signaled(&mut self, _value: u64) {}
    }

    #[derive(Default)]
    struct ScriptedAudio {
        position: Option<i64>,
        finished: bool,
        fail_poll: bool,
        seek_target: Option<i64>,
        blocks: u64,
        track_id: Option<u32>,
        selected: Vec<u32>,
        results: VecDeque<Result<u32, ErrorKind>>,
        /// Ordres reçus : pause, saut, volume et vitesse.
        calls: Vec<String>,
        rate: Option<i32>,
        ended: bool,
        shown: Vec<i64>,
        stuck: bool,
        /// Raison de l'échec de `fail_poll`, à défaut d'un arrêt du son.
        failure: Option<ErrorKind>,
        received_end: Option<i64>,
        /// Gains de normalisation (#7) envoyés au fil audio, dans l'ordre.
        normalization_gains: Vec<f32>,
    }

    impl AudioControl for ScriptedAudio {
        fn set_paused(&mut self, paused: bool) {
            self.calls.push(format!("pause {paused}"));
        }

        fn set_normalization_gain_db(&mut self, gain_db: f32) {
            self.normalization_gains.push(gain_db);
        }

        fn seek(&mut self, target_us: i64) -> Result<(), ErrorKind> {
            self.calls.push(format!("saut {target_us}"));
            self.seek_target = Some(target_us);
            self.position = None;
            Ok(())
        }

        fn set_volume(&mut self, percent: i32) {
            self.calls.push(format!("volume {percent}"));
        }

        fn set_rate(&mut self, percent: i32) {
            self.calls.push(format!("vitesse {percent}"));
            self.rate = Some(percent);
        }

        fn rate_percent(&self) -> i32 {
            self.rate.unwrap_or(100)
        }

        fn poll(&mut self, _file: &File) -> Result<(), ErrorKind> {
            if self.fail_poll { Err(self.failure.unwrap_or(ErrorKind::AudioStopped)) } else { Ok(()) }
        }

        fn clock_position_us(&self) -> Option<i64> {
            self.position
        }

        fn clock_finished(&self) -> bool {
            self.finished
        }

        fn blocks_received(&self) -> u64 {
            self.blocks
        }

        fn select_track(&mut self, track_id: u32) {
            self.selected.push(track_id);
        }

        fn take_track_result(&mut self) -> Option<Result<u32, ErrorKind>> {
            self.results.pop_front()
        }

        fn select_track_at(&mut self, track_id: u32, shown_us: i64) {
            self.shown.push(shown_us);
            self.select_track(track_id);
        }

        fn has_ended(&self) -> bool {
            self.ended
        }

        fn decoder_stuck(&self) -> bool {
            self.stuck
        }

        fn received_end_us(&self) -> Option<i64> {
            self.received_end
        }
    }

    fn make_play_with_scripted_audio(audio: ScriptedAudio) -> Play<ScriptedChild, DemuxChild, ScriptedAudio> {
        make_play_of(audio)
    }

    fn make_play_of<S: AudioControl>(audio: S) -> Play<ScriptedChild, DemuxChild, S> {
        let file = File::open(std::env::current_exe().expect("exe")).expect("open exe");
        let mut seek = SeekState::new();
        let _ = seek.on_pool_ready();
        Play {
            child: ScriptedChild::default(),
            container: Container::Mkv,
            video: test_video(),
            packet_channel: None,
            audio: Some(audio),
            audio_retry: None,
            audio_tracks: AudioTracks::default(),
            pending_switch: None,
            relaunches: Relaunches::default(),
            held_after_end: false,
            audio_volume: 100,
            audio_processing: AudioProcessing::default(),
            normalization_gain_db: 0.0,
            normalized_track: None,
            pending_measure: None,
            pending_audio_notice: None,
            demux_finished: false,
            _file: file,
            open_start_us: 0,
            from_intro: false,
            epoch: 1,
            duration_us: 10_000_000,
            queue: VecDeque::new(),
            pacer: Pacer::default(),
            requested_rate: 100,
            paused: false,
            eos: false,
            ended_sent: false,
            started: true,
            seek,
            seeking: false,
            seek_pending_present: false,
            show_one: false,
            pending_steps: 0,
            child_stepping: false,
            last_shown_pts: None,
            last_position_sent: None,
            resume_target_us: 0,
            announce_position: false,
            confirmed_fence: 0,
            matrix: Some((640, 360, Matrix::Bt709, false)),
            sar: None,
            aspect: (16, 9),
            chapters: Vec::new(),
            audio_sync: AudioSyncState::default(),
            speed_mute: SpeedMute::default(),
            audio_delay_us: 0,
            audio_tail: AudioTail::default(),
            audio_spawner: None,
            external_audio: None,
            external_audio_active: false,
            pending_audio_swap: None,
            queued_audio_swap: None,
            stopping_audio: StoppingAudio::default(),
            audio_swap_timeout: EXTERNAL_AUDIO_OPEN_TIMEOUT,
        }
    }

    fn test_sink() -> (Sink, Arc<Mutex<Vec<Event>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink: Sink = {
            let events = Arc::clone(&events);
            Box::new(move |event| events.lock().expect("events").push(event))
        };
        (sink, events)
    }

    #[test]
    fn given_a_stream_without_any_image_but_a_sound_when_it_ends_then_the_sound_goes_on_until_it_is_lost() {
        let mut play = make_play_with_scripted_audio(ScriptedAudio { blocks: 5, ..Default::default() });
        play.started = false;
        let (sink, events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        let origin = Instant::now();
        play.on_message(Message::Eos { epoch: 1 }, &mut renderer, &sink, 1).expect("le son reste");
        for _ in 0..50 {
            play.step_once(&mut renderer, &sink, 1, origin, Duration::ZERO).expect("le son continue");
        }
        assert_eq!(play.audio.as_ref().expect("son").calls, Vec::<String>::new(), "ni pause, ni saut");
        assert_eq!(*events.lock().expect("events"), vec![Event::Ended]);

        play.audio.as_mut().expect("son").fail_poll = true;
        let end = play.step_once(&mut renderer, &sink, 1, origin, Duration::ZERO);
        assert!(matches!(end, Err(Stop::Kind(ErrorKind::Corrupt))), "ni image ni son");
    }

    #[test]
    fn given_audio_clock_master_when_presenting_then_video_follows_audio_position() {
        let mut play = make_play_with_scripted_audio(ScriptedAudio { position: Some(1_000_000), ..Default::default() });
        let (sink, _events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        let origin = Instant::now();
        play.queue.push_back(Frame { slot: 0, fence_val: 1, pts_us: 1_000_000 });
        play.present(&mut renderer, &sink, 1, origin).expect("present 1");
        assert_eq!(renderer.shown, vec![0]);

        play.queue.push_back(Frame { slot: 1, fence_val: 2, pts_us: 1_020_000 });
        play.present(&mut renderer, &sink, 1, origin).expect("present 2");
        assert_eq!(renderer.shown, vec![0], "l'image en avance attend l'horloge audio");
        assert_eq!(play.queue.len(), 1);

        play.audio.as_mut().expect("audio").position = Some(1_020_000);
        play.present(&mut renderer, &sink, 1, origin).expect("present 3");
        assert_eq!(renderer.shown, vec![0, 1]);

        play.audio.as_mut().expect("audio").position = Some(1_200_000);
        play.queue.push_back(Frame { slot: 0, fence_val: 3, pts_us: 1_080_000 });
        play.present(&mut renderer, &sink, 1, origin).expect("present 4");
        assert_eq!(renderer.shown, vec![0, 1], "une image trop en retard est jetée");
        assert!(play.queue.is_empty());
    }

    #[test]
    fn given_frozen_audio_clock_when_playback_presents_then_video_falls_back_to_wall_after_bounded_delay() {
        let mut play = make_play_with_scripted_audio(ScriptedAudio { position: Some(1_000_000), ..Default::default() });
        let (sink, _events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        let origin = Instant::now();
        play.queue.push_back(Frame { slot: 0, fence_val: 1, pts_us: 1_100_000 });
        play.present(&mut renderer, &sink, 1, origin).expect("première tentative");
        assert!(renderer.shown.is_empty(), "l'image attend une horloge audio immobile");

        let stalled = origin.checked_sub(Duration::from_millis(600)).expect("origine reculée");
        play.present(&mut renderer, &sink, 1, stalled).expect("détection du gel");
        assert!(renderer.shown.is_empty(), "le repli démarre à la dernière position audio");

        let later = origin.checked_sub(Duration::from_millis(700)).expect("origine reculée");
        play.present(&mut renderer, &sink, 1, later).expect("repli sur l'horloge murale");
        assert_eq!(renderer.shown, vec![0], "l'image n'est plus bloquée par une horloge audio figée");
    }

    #[test]
    fn given_stalled_audio_clock_when_audio_advances_again_then_clock_returns_without_regressing() {
        let mut play = make_play_with_scripted_audio(ScriptedAudio { position: Some(1_000_000), ..Default::default() });
        assert_eq!(play.audio_master_clock_us(0), Some(1_000_000));
        assert_eq!(play.audio_master_clock_us(600_000), Some(1_000_000), "gel détecté après 500 ms");
        assert_eq!(play.audio_master_clock_us(700_000), Some(1_100_000), "repli mural pendant le gel");

        // Le son repart en retard sur le repli : l'horloge publiée ne recule pas et attend qu'il rattrape.
        play.audio.as_mut().expect("audio").position = Some(1_050_000);
        assert_eq!(play.audio_master_clock_us(710_000), Some(1_100_000), "la position ne recule pas");
        assert_eq!(play.audio_master_clock_us(720_000), Some(1_100_000), "plancher tant que l'audio n'a pas rattrapé");
        play.audio.as_mut().expect("audio").position = Some(1_120_000);
        assert_eq!(play.audio_master_clock_us(730_000), Some(1_120_000), "retour effectif à l'horloge audio");
    }

    #[test]
    fn given_audio_clock_returns_after_device_loss_behind_fallback_then_clock_never_regresses() {
        let mut play = make_play_with_scripted_audio(ScriptedAudio { position: Some(1_000_000), ..Default::default() });
        assert_eq!(play.audio_master_clock_us(0), Some(1_000_000));
        play.audio.as_mut().expect("audio").position = None;
        assert_eq!(play.audio_master_clock_us(300_000), Some(1_000_000), "repli pendant la perte");
        assert_eq!(play.audio_master_clock_us(400_000), Some(1_100_000), "le repli avance");

        // Le périphérique revient avec une position audio en retard sur le repli : pas de recul publié.
        play.audio.as_mut().expect("audio").position = Some(1_050_000);
        assert_eq!(play.audio_master_clock_us(450_000), Some(1_100_000), "jonction sans recul");
        assert_eq!(play.audio_master_clock_us(500_000), Some(1_100_000), "plancher jusqu'au rattrapage");
        play.audio.as_mut().expect("audio").position = Some(1_150_000);
        assert_eq!(play.audio_master_clock_us(550_000), Some(1_150_000), "l'horloge audio reprend la main");
    }

    #[test]
    fn given_audio_stalls_again_during_catchup_then_fallback_restarts_from_published_floor() {
        let mut play = make_play_with_scripted_audio(ScriptedAudio { position: Some(1_000_000), ..Default::default() });
        assert_eq!(play.audio_master_clock_us(0), Some(1_000_000));
        assert_eq!(play.audio_master_clock_us(600_000), Some(1_000_000), "gel détecté");
        assert_eq!(play.audio_master_clock_us(2_000_000), Some(2_400_000), "repli mural avancé");

        // L'audio revient en retard (1,1 s pour un plancher publié à 2,4 s), puis se fige pendant le rattrapage.
        play.audio.as_mut().expect("audio").position = Some(1_100_000);
        assert_eq!(play.audio_master_clock_us(2_000_000), Some(2_400_000));
        assert_eq!(play.audio_master_clock_us(2_400_000), Some(2_400_000), "gel borné par le délai de 500 ms");
        assert_eq!(play.audio_master_clock_us(2_500_000), Some(2_400_000), "détection du nouveau gel");
        assert_eq!(
            play.audio_master_clock_us(2_600_000),
            Some(2_500_000),
            "le repli repart du plancher publié, sans gel prolongé du rattrapage"
        );
    }

    #[test]
    fn given_audio_fallback_when_paused_then_clock_does_not_advance_during_the_pause() {
        let mut play = make_play_with_scripted_audio(ScriptedAudio {
            position: Some(1_000_000),
            finished: true,
            ..Default::default()
        });
        let (sink, _events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        let origin = Instant::now();
        play.queue.push_back(Frame { slot: 0, fence_val: 1, pts_us: 1_000_000 });
        play.present(&mut renderer, &sink, 1, origin).expect("image 0");
        assert_eq!(renderer.shown, vec![0]);
        play.queue.push_back(Frame { slot: 1, fence_val: 2, pts_us: 1_200_000 });
        play.present(&mut renderer, &sink, 1, origin).expect("attente avant pause");
        assert_eq!(renderer.shown, vec![0]);

        play.request_pause();
        let at_pause = origin.checked_sub(Duration::from_millis(200)).expect("origine reculée");
        play.present(&mut renderer, &sink, 1, at_pause).expect("présentation en pause");
        assert_eq!(renderer.shown, vec![0], "aucune image ne sort en pause");

        play.request_resume(&mut renderer).expect("reprise");
        let after_pause = origin.checked_sub(Duration::from_millis(1_200)).expect("origine reculée");
        play.present(&mut renderer, &sink, 1, after_pause).expect("présentation après reprise");
        assert_eq!(renderer.shown, vec![0, 1], "le repli ne doit pas avoir avancé pendant la pause");
    }

    use crate::piste_audio::AudioCandidate;
    use utsushi_ipc::{Codec, TrackInfo, TrackKind};

    fn audio_info(codec: Codec, default: bool, track_id: u32, title: &str) -> TrackInfo {
        TrackInfo {
            kind: TrackKind::Audio,
            language: Some(*b"eng"),
            title: utsushi_ipc::Title::sanitized(title),
            codec,
            channels: 2,
            sample_rate: 48_000,
            default,
            track_id,
            forced: false,
            hearing_impaired: false,
        }
    }

    /// Un `Play` avec trois pistes (FLAC par défaut, Opus illisible, MP3), la première jouant.
    fn play_with_three_tracks() -> Play<ScriptedChild, DemuxChild, ScriptedAudio> {
        // Le son joue déjà (au moins un bloc reçu) : le tampon est prêt à une bascule.
        let mut play = make_play_with_scripted_audio(ScriptedAudio { blocks: 1, ..Default::default() });
        play.audio_tracks = AudioTracks::from_probe(&[
            audio_info(Codec::Flac, true, 2, "Original"),
            audio_info(Codec::Opus, false, 3, "Opus"),
            audio_info(Codec::Mp3, false, 4, "Commentary"),
        ]);
        play.audio_tracks.set_active(0);
        play
    }

    fn track_events(events: &Arc<Mutex<Vec<Event>>>) -> Vec<Event> {
        events
            .lock()
            .expect("events")
            .iter()
            .filter(|e| matches!(e, Event::AudioTrack { .. } | Event::AudioTrackSingle { .. }))
            .cloned()
            .collect()
    }

    /// Trois pistes, l'image est finie.
    fn play_ended_with_three_tracks() -> Play<ScriptedChild, DemuxChild, ScriptedAudio> {
        let mut play = play_with_three_tracks();
        (play.eos, play.ended_sent) = (true, true);
        play
    }

    fn seek_back(play: &mut Play<ScriptedChild, DemuxChild, ScriptedAudio>) {
        let mut renderer = super::recyclage_fils_tests::FakeRenderer::new([], true);
        play.begin_seek(10_000_000, &mut renderer).expect("saut");
    }

    /// #26. GIVEN une vidéo terminée WHEN le GPU est perdu, même deux fois THEN la dernière image revient sans second
    /// `Ended` ni son ; un saut demandé avant ou après la reprise relance la lecture, qui se termine normalement.
    #[test]
    fn given_the_picture_ended_when_the_gpu_is_lost_then_it_stays_ended_and_silent_until_the_next_seek() {
        const LAST_US: i64 = 59_960_000;
        for (losses, seeks_while_restarting) in [(1, false), (2, false), (1, true), (2, true)] {
            let context = format!("{losses} perte(s), saut pendant la reprise : {seeks_while_restarting}");
            let mut play = play_ended_with_three_tracks();
            play.resume_target_us = LAST_US;
            let (sink, events) = test_sink();
            let ended = |events: &Mutex<Vec<Event>>| {
                events.lock().expect("events").iter().filter(|e| matches!(e, Event::Ended)).count()
            };
            let mut renderer =
                super::recyclage_fils_tests::FakeRenderer::new([Presented::Yes, Presented::Yes, Presented::Yes], true);
            // Une image puis la fin du flux, pour l'époque du dernier saut envoyé.
            let last_image = |play: &mut Play<_, _, _>, renderer: &mut _, pts_us| {
                let epoch = play.epoch;
                let frame = Message::FrameReady { epoch, slot: 0, fence_val: 1, pts_us };
                play.on_message(frame, renderer, &sink, 1).expect("image");
                play.present(renderer, &sink, 1, Instant::now()).expect("affichage");
                play.on_message(Message::Eos { epoch }, renderer, &sink, 1).expect("fin");
                play.present(renderer, &sink, 1, Instant::now()).expect("fin affichée");
            };
            for loss in 1..=losses {
                let (target_us, paused) = (play.restart_target_us(), play.paused);
                play.recycle_with(ScriptedChild::default());
                play.restart_at(target_us, paused);
                if loss == 1 && seeks_while_restarting {
                    play.request_seek(10_000_000, &mut renderer).expect("saut mémorisé");
                }
            }
            let pool = super::recyclage_fils_tests::test_pool_init();
            play.on_message(Message::PoolInit(pool), &mut renderer, &sink, 1).expect("PoolInit");
            if !seeks_while_restarting {
                last_image(&mut play, &mut renderer, LAST_US);
                assert_eq!(ended(&events), 0, "{context} : second Ended");
                let silent = calls(&mut play);
                assert!(!silent.contains(&"pause false".to_owned()), "{context} : {silent:?}");
                assert!(silent.contains(&"pause true".to_owned()), "{context} : {silent:?}");
                play.request_seek(10_000_000, &mut renderer).expect("saut");
            }
            assert_eq!(calls(&mut play).last().map(String::as_str), Some("pause false"), "{context}");
            last_image(&mut play, &mut renderer, 10_000_000);
            assert_eq!(ended(&events), 1, "{context} : la lecture relancée se termine");
        }
    }

    #[test]
    fn given_the_picture_ended_when_another_track_is_chosen_then_it_is_kept_silent_until_the_next_seek() {
        let mut play = play_ended_with_three_tracks();
        let (sink, events) = test_sink();
        play.request_next_audio_track(&sink, 1);
        assert_eq!(
            calls(&mut play),
            ["pause true"],
            "en pause avant la demande : la nouvelle piste ne se fait pas entendre"
        );
        assert_eq!(play.audio.as_ref().expect("audio").selected, [4]);
        play.audio.as_mut().expect("audio").results.push_back(Ok(4));
        play.poll_audio(&sink, 1);
        assert_eq!(play.audio_tracks.active(), Some(2));
        assert!(audio_notices(&events).is_empty());
        // Changer la vitesse après la fin ne relance pas le son, une reprise non plus.
        play.set_rate(150, &sink, 1);
        play.rejoin_sound(0);
        let mut renderer = super::recyclage_fils_tests::FakeRenderer::new([], true);
        play.request_resume(&mut renderer).expect("reprise");
        let after_end = calls(&mut play);
        assert!(!after_end.contains(&"pause false".to_owned()), "{after_end:?}");
        seek_back(&mut play);
        let after_seek = calls(&mut play);
        assert_eq!(after_seek.first().map(String::as_str), Some("saut 10000000"));
        assert_eq!(after_seek.last().map(String::as_str), Some("pause false"));
    }

    #[test]
    fn given_the_picture_ended_at_4x_when_another_track_is_chosen_then_it_stays_cut_until_back_to_1x() {
        let mut play = play_ended_with_three_tracks();
        let (sink, _events) = test_sink();
        play.set_rate(400, &sink, 1);
        play.request_next_audio_track(&sink, 1);
        play.audio.as_mut().expect("audio").results.push_back(Ok(4));
        play.poll_audio(&sink, 1);
        calls(&mut play);
        seek_back(&mut play);
        assert_eq!(calls(&mut play).last().map(String::as_str), Some("pause true"), "à 4x le son reste coupé");
        play.set_rate(100, &sink, 1);
        play.speed_mute.rejoin(i64::MAX, play.audio.as_mut(), &mut play.audio_sync);
        assert_eq!(calls(&mut play).last().map(String::as_str), Some("pause false"));
    }

    /// Fils tombé sans un bloc pendant que la piste est retenue : la suivante ne se fait pas entendre non plus.
    #[test]
    fn given_a_held_track_when_its_child_fails_without_a_block_then_the_next_one_starts_paused() {
        let starts = Arc::new(Mutex::new(Vec::new()));
        let mut play = play_with_retry(&[7], false, Arc::clone(&starts));
        (play.eos, play.ended_sent, play.held_after_end) = (true, true, true);
        let (sink, _events) = test_sink();
        play.poll_audio(&sink, 1);
        let started = starts.lock().expect("starts").clone();
        assert_eq!((started.len(), started[0].paused), (1, true));
        seek_back(&mut play);
        assert_eq!(calls(&mut play).last().map(String::as_str), Some("pause false"));
    }

    #[test]
    fn given_the_picture_ended_when_an_unreadable_track_is_chosen_then_it_is_refused_and_the_sound_is_as_before() {
        let mut play = play_ended_with_three_tracks();
        let (sink, events) = test_sink();
        play.request_next_audio_track(&sink, 1);
        play.audio.as_mut().expect("audio").results.push_back(Err(ErrorKind::UnsupportedAudio));
        play.poll_audio(&sink, 1);
        assert_eq!(audio_notices(&events), [ErrorKind::UnsupportedAudio]);
        assert_eq!(play.audio_tracks.active(), Some(0));
        assert_eq!(calls(&mut play), ["pause true", "pause false"]);
    }

    /// 4.1/4.2 GIVEN trois pistes dont la 2 est illisible WHEN piste suivante THEN la piste 3 est demandée (la 2 sautée),
    /// et à la réponse positive l'événement dit « 3 sur 3 » avec l'intitulé ; un second appui revient à la piste 1.
    #[test]
    fn given_three_tracks_when_next_is_asked_then_the_readable_one_is_selected_and_announced() {
        let mut play = play_with_three_tracks();
        let (sink, events) = test_sink();
        play.request_next_audio_track(&sink, 1);
        assert_eq!(play.audio.as_ref().expect("audio").selected, [4]);
        assert_eq!(play.pending_switch, Some(2));
        // Une seconde demande pendant la bascule est ignorée.
        play.request_next_audio_track(&sink, 1);
        assert_eq!(play.audio.as_ref().expect("audio").selected, [4]);
        play.audio.as_mut().expect("audio").results.push_back(Ok(4));
        play.poll_audio(&sink, 1);
        assert_eq!(
            track_events(&events),
            [Event::AudioTrack {
                index: 3,
                total: 3,
                label: utsushi_ui::osd::HiddenText("eng - Commentary".to_owned()),
                language: Some(SubtitleLanguage::ENGLISH),
                track_id: Some(4),
                serial: 1
            }]
        );
        assert_eq!(play.audio_tracks.active(), Some(2));
        play.request_next_audio_track(&sink, 1);
        assert_eq!(play.audio.as_ref().expect("audio").selected, [4, 2]);
    }

    /// Revue #236 GIVEN « piste suivante » avant le premier bloc (tampon pas prêt) THEN rien n'est demandé et rien n'est
    /// banni ; GIVEN un son tombé en panne pendant une bascule THEN la bascule en attente est oubliée ; GIVEN un échec de
    /// transport (`AudioStopped`) THEN la piste reste proposée.
    #[test]
    fn given_a_switch_before_the_first_block_or_a_transport_failure_when_requested_then_no_track_is_banned() {
        let mut play = play_with_three_tracks();
        play.audio.as_mut().expect("audio").blocks = 0;
        let (sink, _events) = test_sink();
        play.request_next_audio_track(&sink, 1);
        assert_eq!(play.pending_switch, None, "avant le premier bloc : ignoré");
        assert!(play.audio.as_ref().expect("audio").selected.is_empty());
        play.audio.as_mut().expect("audio").blocks = 1;
        play.request_next_audio_track(&sink, 1);
        play.audio.as_mut().expect("audio").results.push_back(Err(ErrorKind::AudioStopped));
        play.poll_audio(&sink, 1);
        assert!(play.audio_tracks.entries()[2].readable, "un échec de transport ne bannit pas la piste");
        assert_eq!(play.pending_switch, None);
        play.request_next_audio_track(&sink, 1);
        assert_eq!(play.pending_switch, Some(2));
        play.audio.as_mut().expect("audio").fail_poll = true;
        play.poll_audio(&sink, 1);
        assert!(play.audio.is_none());
        assert_eq!(play.pending_switch, None, "panne du son : la bascule en attente est oubliée");
    }

    /// M.2 GIVEN le menu WHEN une piste est choisie par son identifiant THEN elle est demandée au son ; une piste
    /// inconnue, illisible, déjà jouée, ou une bascule en cours : sans effet.
    #[test]
    fn given_a_track_chosen_by_id_when_requested_then_only_a_readable_other_track_is_selected() {
        let mut play = play_with_three_tracks();
        let (sink, _events) = test_sink();
        for ignored in [2u32, 3, 99, 0] {
            play.request_audio_track(ignored, &sink, 1);
            assert!(play.audio.as_ref().expect("audio").selected.is_empty(), "{ignored}");
            assert_eq!(play.pending_switch, None);
        }
        play.request_audio_track(4, &sink, 1);
        assert_eq!(play.audio.as_ref().expect("audio").selected, [4]);
        assert_eq!(play.pending_switch, Some(2));
        play.request_audio_track(4, &sink, 1);
        assert_eq!(play.audio.as_ref().expect("audio").selected, [4], "une bascule à la fois");
    }

    /// Point 6 : GIVEN la piste deja active WHEN l'utilisateur la rechoisit a la main THEN Event::AudioTrack est emis
    /// (pour la retenir) sans relancer le son ni lancer de bascule.
    #[test]
    fn given_active_audio_track_when_reselected_manually_then_event_is_emitted_without_restarting_audio() {
        let mut play = play_with_three_tracks();
        let (sink, events) = test_sink();
        play.request_audio_track(2, &sink, 9);
        assert!(play.audio.as_ref().expect("audio").selected.is_empty(), "le son ne doit pas etre relance");
        assert_eq!(play.pending_switch, None);
        assert!(
            matches!(
                track_events(&events).as_slice(),
                [Event::AudioTrack { index: 1, total: 3, track_id: Some(2), serial: 9, .. }]
            ),
            "Event::AudioTrack attendu pour la piste deja jouee : {:?}",
            track_events(&events)
        );
    }

    /// GIVEN le son arrete apres une panne WHEN l'utilisateur rechoisit la piste deja cochee et que le relancement
    /// reussit THEN un fils audio est relance sur cette piste (sans fausse annonce prematuree) et la piste est
    /// annoncee des le premier bloc.
    #[test]
    fn given_stopped_audio_when_active_track_reselected_and_relaunch_succeeds_then_audio_restarts() {
        let starts = Arc::new(Mutex::new(Vec::new()));
        let mut play = play_with_sound(&starts);
        play.audio = None;
        let (sink, events) = test_sink();

        play.request_audio_track(2, &sink, 9);

        assert!(play.audio.is_some(), "le son doit etre relance sur la piste deja cochee");
        let launched = starts.lock().expect("starts");
        assert_eq!(launched.len(), 1, "un relancement attendu : {launched:?}");
        assert_eq!(launched[0].track_id, Some(2));
        drop(launched);
        assert!(track_events(&events).is_empty(), "pas d'annonce avant que le son ne reparte");
        assert!(audio_notices(&events).is_empty(), "pas d'avis d'erreur si la relance demarre");

        play.audio.as_mut().expect("audio relance").blocks = 1;
        play.poll_audio(&sink, 9);
        assert!(
            matches!(
                track_events(&events).as_slice(),
                [Event::AudioTrack { index: 1, total: 3, track_id: Some(2), serial: 9, .. }]
            ),
            "Event::AudioTrack attendu apres redemarrage effectif : {:?}",
            track_events(&events)
        );
    }

    /// GIVEN le son arrete apres une panne et impossible a relancer WHEN l'utilisateur rechoisit la piste deja cochee
    /// THEN un avis AudioStopped dit pourquoi le son ne peut pas repartir et aucune fausse annonce AudioTrack ne part.
    #[test]
    fn given_stopped_audio_when_active_track_reselected_and_relaunch_fails_then_audio_stopped_notice_is_emitted() {
        let mut play = play_with_three_tracks();
        play.audio = None;
        play.audio_retry = None;
        let (sink, events) = test_sink();

        play.request_audio_track(2, &sink, 9);

        assert!(play.audio.is_none());
        assert_eq!(audio_notices(&events), [ErrorKind::AudioStopped]);
        assert!(track_events(&events).is_empty(), "aucune annonce AudioTrack si la relance echoue");
    }

    /// Point 5 : GIVEN Worker qui recoit SetAudioLanguage et SetAudioTrackId WHEN begin_decode planifie l'audio
    /// THEN il passe bien la piste du fichier (consommee une fois) puis la langue retenue a plan_audio_with_preferences.
    #[test]
    fn given_worker_audio_preferences_when_planning_open_then_begin_decode_uses_track_id_once_then_language() {
        let source = include_str!("engine.rs");
        let source = &source[..source.find("mod tests {").unwrap_or(source.len())];
        let begin = &source[source.find("fn begin_decode(").expect("begin_decode")..];
        let begin = &begin[..begin.find("let mut audio_tracks =").expect("audio_tracks")];
        assert!(
            begin.contains("self.plan_audio_for_open(&info.tracks)"),
            "begin_decode doit passer par self.plan_audio_for_open(&info.tracks)"
        );

        let config = EngineConfig {
            decode_exe: PathBuf::from(r"C:\ZZ-TEST\decode.exe"),
            analyze_exe: PathBuf::from(r"C:\ZZ-TEST\analyze.exe"),
            audio_exe: PathBuf::from(r"C:\ZZ-TEST\audio.exe"),
            timeouts: Timeouts::default(),
            color: ColorSetting::Auto,
            window: None,
        };
        let (sink, _events) = test_sink();
        let supervisor = std::sync::Arc::new(Supervisor::new().expect("supervisor"));
        let mut worker = Worker::new(config, sink, supervisor);

        let tracks = [
            TrackInfo { language: Some(*b"fra"), ..audio_info(Codec::Aac, true, 2, "") },
            TrackInfo { language: Some(*b"eng"), ..audio_info(Codec::Aac, false, 3, "") },
            TrackInfo { language: None, ..audio_info(Codec::Aac, false, 4, "") },
        ];

        worker.handle(Command::SetAudioLanguage(Some(SubtitleLanguage::ENGLISH)));
        worker.handle(Command::SetAudioTrackId(Some(4)));
        let first = worker.plan_audio_for_open(&tracks);
        assert_eq!(first.candidates.front().and_then(|c| c.track_id), Some(4));

        // Second fichier : audio_track_id a ete consomme (take), la langue generale `eng` prend le relais.
        let second = worker.plan_audio_for_open(&tracks);
        assert_eq!(second.candidates.front().and_then(|c| c.track_id), Some(3));
    }

    /// M.2 GIVEN une bascule réussie WHEN le résultat arrive THEN les pistes du menu sont republiées, la nouvelle cochée.
    #[test]
    fn given_a_track_switch_when_it_succeeds_then_the_menu_entries_are_republished() {
        let mut play = play_with_three_tracks();
        let (sink, events) = test_sink();
        play.request_audio_track(4, &sink, 1);
        play.audio.as_mut().expect("audio").results.push_back(Ok(4));
        play.poll_audio(&sink, 1);
        let published = events.lock().expect("events").iter().rev().find_map(|e| match e {
            Event::AudioTracks { entries, .. } => Some(entries.clone()),
            _ => None,
        });
        let entries = published.expect("pistes republiées");
        assert_eq!(entries.iter().map(|e| e.active).collect::<Vec<_>>(), [false, false, true]);
    }

    /// 4.3 GIVEN une seule piste lisible WHEN piste suivante THEN « une seule piste », aucune sélection.
    #[test]
    fn given_a_single_readable_track_when_next_is_asked_then_a_single_track_event_and_no_selection() {
        let mut play = make_play_with_scripted_audio(ScriptedAudio::default());
        play.audio_tracks = AudioTracks::from_probe(&[audio_info(Codec::Flac, true, 2, "Original")]);
        play.audio_tracks.set_active(0);
        let (sink, events) = test_sink();
        play.request_next_audio_track(&sink, 5);
        assert_eq!(track_events(&events), [Event::AudioTrackSingle { serial: 5 }]);
        assert!(play.audio.as_ref().expect("audio").selected.is_empty());
    }

    /// 4.6 GIVEN un fichier sans piste audio WHEN piste suivante THEN rien (ni événement ni erreur).
    #[test]
    fn given_no_audio_tracks_when_next_is_asked_then_nothing_happens() {
        let mut play = make_play_with_scripted_audio(ScriptedAudio::default());
        let (sink, events) = test_sink();
        play.request_next_audio_track(&sink, 1);
        assert!(events.lock().expect("events").is_empty());
        assert_eq!(play.pending_switch, None);
    }

    /// Durée inconnue (0) : un refus est dit comme les autres.
    #[test]
    fn given_an_unknown_duration_when_a_track_switch_is_refused_then_it_is_told() {
        let mut play = play_with_three_tracks();
        play.duration_us = 0;
        play.last_position_sent = Some(5_000_000);
        let (sink, events) = test_sink();
        play.request_next_audio_track(&sink, 1);
        play.audio.as_mut().expect("audio").results.push_back(Err(ErrorKind::AudioStopped));
        play.poll_audio(&sink, 1);
        assert_eq!(audio_notices(&events), [ErrorKind::AudioStopped]);
    }

    /// Reprise au-delà de la fin de la piste par défaut : aucun bloc, mais le fils a tout lu. La bascule part, avec la
    /// position de l'image.
    #[test]
    fn given_a_track_that_never_sounded_but_ended_when_switching_then_it_is_asked_at_the_picture() {
        let mut play = play_with_three_tracks();
        play.audio.as_mut().expect("audio").blocks = 0;
        play.audio.as_mut().expect("audio").ended = true;
        play.resume_target_us = 30_000_000;
        let (sink, _events) = test_sink();
        play.request_next_audio_track(&sink, 1);
        assert_eq!(play.pending_switch, Some(2));
        assert_eq!(play.audio.as_ref().expect("audio").shown, [30_000_000]);
    }

    /// 4.4 GIVEN une piste refusée à l'exécution WHEN la réponse arrive THEN avis traduit, la piste précédente reste
    /// active, la piste refusée n'est plus proposée.
    #[test]
    fn given_a_track_refused_at_runtime_when_the_result_arrives_then_a_notice_and_the_previous_track_stays() {
        let mut play = play_with_three_tracks();
        let (sink, events) = test_sink();
        play.request_next_audio_track(&sink, 1);
        play.audio.as_mut().expect("audio").results.push_back(Err(ErrorKind::UnsupportedAudio));
        play.poll_audio(&sink, 1);
        assert_eq!(audio_notices(&events), [ErrorKind::UnsupportedAudio]);
        assert!(track_events(&events).is_empty());
        assert_eq!(play.audio_tracks.active(), Some(0));
        assert!(!play.audio_tracks.entries()[2].readable);
        // Le menu est republié : la piste refusée y porte la raison « refusée », la piste jouée reste cochée.
        let published = events.lock().expect("events").iter().rev().find_map(|e| match e {
            Event::AudioTracks { entries, .. } => Some(entries.clone()),
            _ => None,
        });
        let entries = published.expect("pistes republiées au refus");
        assert_eq!(entries[2].reason, Some(utsushi_ui::menu::AudioReason::Refused));
        assert!(entries[0].active && !entries[2].active);
        play.request_next_audio_track(&sink, 1);
        assert_eq!(track_events(&events), [Event::AudioTrackSingle { serial: 1 }], "plus aucune autre piste");
    }

    /// GIVEN le son tombé en panne (plus de fils audio) WHEN piste suivante THEN aucune sélection ni blocage.
    #[test]
    fn given_no_audio_thread_when_next_is_asked_then_no_selection_and_no_pending_switch() {
        let mut play = play_with_three_tracks();
        play.audio = None;
        let (sink, _events) = test_sink();
        play.request_next_audio_track(&sink, 1);
        assert_eq!(play.pending_switch, None);
    }

    /// Un `Play` dont le son est refusé à l'ouverture (`fail_poll`, aucun bloc) et dont les pistes suivantes sont
    /// `next_ids` ; le lanceur factice enregistre les démarrages demandés.
    fn play_with_retry(
        next_ids: &[u32],
        notice_due: bool,
        starts: Arc<Mutex<Vec<crate::piste_audio::AudioStart>>>,
    ) -> Play<ScriptedChild, DemuxChild, ScriptedAudio> {
        let mut play = make_play_with_scripted_audio(ScriptedAudio { fail_poll: true, ..Default::default() });
        let remaining =
            next_ids.iter().enumerate().map(|(i, &id)| AudioCandidate { rank: i + 1, track_id: Some(id) }).collect();
        play.audio_retry = Some(AudioRetry::new(
            remaining,
            notice_due,
            Box::new(move |start| {
                starts.lock().expect("starts").push(start);
                Ok(ScriptedAudio { track_id: start.track_id, ..Default::default() })
            }),
        ));
        play
    }

    /// Piste refusée à vitesse modifiée : la suivante démarre en pause, elle ne se fait pas entendre.
    #[test]
    fn given_a_muted_speed_when_another_track_starts_then_it_starts_paused_at_the_same_volume() {
        let starts = Arc::new(Mutex::new(Vec::new()));
        let mut play = play_with_retry(&[7], false, Arc::clone(&starts));
        play.audio_volume = 40;
        let (sink, _events) = test_sink();
        play.set_rate(200, &sink, 1);
        play.poll_audio(&sink, 1);
        assert_eq!(
            *starts.lock().expect("starts"),
            [crate::piste_audio::AudioStart { track_id: Some(7), start_us: 0, paused: true, volume: 40 }]
        );
    }

    fn audio_notices(events: &Arc<Mutex<Vec<Event>>>) -> Vec<ErrorKind> {
        events
            .lock()
            .expect("events")
            .iter()
            .filter_map(|e| if let Event::AudioNotice { error, .. } = e { Some(error.kind) } else { None })
            .collect()
    }

    type Starts = Arc<Mutex<Vec<crate::piste_audio::AudioStart>>>;

    /// Un son qui a joué sur la piste 1 (active) d'un film à trois pistes, et une piste 7 de repli.
    fn play_with_sound(starts: &Starts) -> Play<ScriptedChild, DemuxChild, ScriptedAudio> {
        let mut play = play_with_retry(&[7], false, Arc::clone(starts));
        play.audio_tracks = play_with_three_tracks().audio_tracks;
        play.audio = Some(ScriptedAudio { blocks: 10, ..Default::default() });
        play.audio_volume = 40;
        play.duration_us = 3_600_000_000;
        play
    }

    /// Avance l'image de `seconds` secondes, un tour de boucle tous les 40 ms.
    fn advance(play: &mut Play<ScriptedChild, DemuxChild, ScriptedAudio>, sink: &Sink, seconds: f64) {
        for _ in 0..(seconds * 25.0).round() as u32 {
            play.resume_target_us += 40_000;
            play.poll_audio(sink, 7);
            play.speed_mute.rejoin(play.resume_target_us, play.audio.as_mut(), &mut play.audio_sync);
        }
    }

    /// Le fils se termine parce que son décodeur est coincé.
    fn stick(play: &mut Play<ScriptedChild, DemuxChild, ScriptedAudio>, sink: &Sink) {
        let audio = play.audio.as_mut().expect("son");
        (audio.fail_poll, audio.stuck) = (true, true);
        play.poll_audio(sink, 7);
    }

    fn first_block(play: &mut Play<ScriptedChild, DemuxChild, ScriptedAudio>, sink: &Sink) {
        play.audio.as_mut().expect("son relancé").blocks = 1;
        play.poll_audio(sink, 7);
    }

    fn started(starts: &Starts) -> Vec<crate::piste_audio::AudioStart> {
        starts.lock().expect("starts").clone()
    }

    fn track(play: &Play<ScriptedChild, DemuxChild, ScriptedAudio>, index: usize) -> Option<u32> {
        play.audio_tracks.entries()[index].track_id
    }

    #[test]
    fn given_a_stuck_decoder_at_each_speed_then_the_same_track_restarts_ahead_of_the_picture() {
        for (rate, lead_us) in [(100u32, 400_000i64), (150, 600_000), (200, 800_000)] {
            let (sink, events) = test_sink();
            let starts = Starts::default();
            let mut play = play_with_sound(&starts);
            play.pacer.set_rate_percent(rate);
            play.audio.as_mut().expect("son").rate = Some(rate as i32);
            play.resume_target_us = 30_000_000;
            stick(&mut play, &sink);
            let expected = crate::piste_audio::AudioStart {
                track_id: track(&play, 0),
                start_us: 30_000_000 + lead_us,
                paused: true,
                volume: 40,
            };
            assert_eq!(started(&starts), [expected], "{rate} %");
            assert!(play.speed_mute.is_silent(), "l'image ne suit pas l'heure d'un son pas encore reparti");
            advance(&mut play, &sink, 1.0);
            assert_eq!(play.audio.as_ref().expect("son").calls.last().map(String::as_str), Some("pause false"));
            assert!(audio_notices(&events).is_empty());
        }
    }

    #[test]
    fn given_sound_received_ahead_of_the_picture_when_stuck_then_the_new_child_starts_past_it() {
        let (sink, _events) = test_sink();
        let starts = Starts::default();
        let mut play = play_with_sound(&starts);
        play.paused = true;
        play.resume_target_us = 30_000_000;
        play.audio.as_mut().expect("son").received_end = Some(32_500_000);
        stick(&mut play, &sink);
        assert_eq!(started(&starts)[0].start_us, 34_500_000);
        // Encore coincé sans un bloc : plus loin, sinon le même paquet le recoince.
        stick(&mut play, &sink);
        assert_eq!(started(&starts)[1].start_us, 36_500_000);
    }

    #[test]
    fn given_no_stuck_exit_then_a_silent_child_is_never_relaunched() {
        let (sink, events) = test_sink();
        let starts = Starts::default();
        let mut play = play_with_sound(&starts);
        advance(&mut play, &sink, 600.0);
        assert!(started(&starts).is_empty());
        assert!(audio_notices(&events).is_empty());
    }

    #[test]
    fn given_a_relaunched_child_that_dies_without_a_block_then_never_another_track() {
        let (sink, events) = test_sink();
        let starts = Starts::default();
        let mut play = play_with_sound(&starts);
        stick(&mut play, &sink);
        for _ in 0..3 {
            play.audio.as_mut().expect("son").fail_poll = true;
            play.poll_audio(&sink, 7);
        }
        let ids: Vec<_> = started(&starts).iter().map(|s| s.track_id).collect();
        assert_eq!(ids, vec![track(&play, 0); 3], "trois relances de la même piste, pas la piste de repli");
        assert!(play.audio.is_none());
        assert_eq!(audio_notices(&events), [ErrorKind::AudioStopped]);
    }

    #[test]
    fn given_a_decoder_stuck_before_any_sound_then_the_fallback_track_is_tried() {
        let (sink, events) = test_sink();
        let starts = Starts::default();
        let mut play = play_with_sound(&starts);
        play.audio.as_mut().expect("son").blocks = 0;
        stick(&mut play, &sink);
        assert_eq!(started(&starts).iter().map(|s| s.track_id).collect::<Vec<_>>(), [Some(7)]);
        assert!(
            track_events(&events).is_empty(),
            "le secours automatique sur une autre piste ne doit jamais emettre Event::AudioTrack"
        );
    }

    /// GIVEN l'utilisateur choisit EN, EN se bloque et le decodeur est relance (ou une piste demandee pendant la
    /// relance est illisible et le moteur repart sur la piste active) THEN aucun Event::AudioTrack n'est emis sur
    /// relance ni sur repli (seul le choix demande par l'utilisateur est annonce).
    #[test]
    fn given_manual_choice_en_when_relaunch_or_unreadable_switch_falls_back_then_fr_is_never_announced() {
        let (sink, events) = test_sink();
        let starts = Starts::default();
        let mut play = play_with_sound(&starts);

        // 1. Choix manuel de EN (track_id = 4, index = 2) -> Event::AudioTrack { language: ENGLISH }.
        play.request_audio_track(4, &sink, 7);
        play.audio.as_mut().expect("son").results.push_back(Ok(4));
        play.poll_audio(&sink, 7);
        assert_eq!(
            track_events(&events),
            [Event::AudioTrack {
                index: 3,
                total: 3,
                label: utsushi_ui::osd::HiddenText("eng - Commentary".to_owned()),
                language: Some(SubtitleLanguage::ENGLISH),
                track_id: Some(4),
                serial: 7,
            }]
        );

        // 2. EN se bloque et le decodeur est relance -> aucun nouvel Event::AudioTrack.
        events.lock().expect("events").clear();
        stick(&mut play, &sink);
        first_block(&mut play, &sink);
        assert!(track_events(&events).is_empty(), "une relance du decodeur ne doit pas re-emettre Event::AudioTrack");

        // 3. Pendant une nouvelle relance, l'utilisateur demande la piste 0 (FR), elle echoue (UnsupportedAudio) et le
        // moteur repart sur la piste active (EN) sans annoncer ni FR ni EN.
        stick(&mut play, &sink);
        play.request_audio_track(2, &sink, 7);
        let audio = play.audio.as_mut().expect("son");
        audio.fail_poll = true;
        audio.failure = Some(ErrorKind::UnsupportedAudio);
        play.poll_audio(&sink, 7);
        first_block(&mut play, &sink);
        assert!(
            track_events(&events).is_empty(),
            "un repli apres piste illisible pendant relance ne doit pas emettre Event::AudioTrack"
        );
    }

    #[test]
    fn given_a_switch_asked_while_the_decoder_is_stuck_then_the_asked_track_plays_and_is_announced() {
        let (sink, events) = test_sink();
        let starts = Starts::default();
        let mut play = play_with_sound(&starts);
        play.request_next_audio_track(&sink, 7);
        stick(&mut play, &sink);
        assert_eq!(started(&starts)[0].track_id, track(&play, 2));
        first_block(&mut play, &sink);
        assert_eq!(play.audio_tracks.active(), Some(2));
        assert!(track_events(&events).iter().any(|e| matches!(e, Event::AudioTrack { index: 3, .. })));
    }

    #[test]
    fn given_a_switch_asked_before_the_first_block_of_a_relaunch_then_that_track_is_started() {
        let (sink, _events) = test_sink();
        let starts = Starts::default();
        let mut play = play_with_sound(&starts);
        stick(&mut play, &sink);
        play.request_next_audio_track(&sink, 7);
        assert_eq!(started(&starts)[1].track_id, track(&play, 2));
        first_block(&mut play, &sink);
        assert_eq!(play.audio_tracks.active(), Some(2));
    }

    #[test]
    fn given_four_damaged_places_a_minute_of_sound_apart_then_the_sound_comes_back_each_time() {
        let (sink, events) = test_sink();
        let starts = Starts::default();
        let mut play = play_with_sound(&starts);
        for _ in 0..4 {
            advance(&mut play, &sink, 1.0);
            stick(&mut play, &sink);
            first_block(&mut play, &sink);
            advance(&mut play, &sink, 62.0);
        }
        assert_eq!(started(&starts).len(), 4);
        assert!(audio_notices(&events).is_empty());
    }

    #[test]
    fn given_four_damaged_places_close_together_then_one_notice_after_three_relaunches() {
        let (sink, events) = test_sink();
        let starts = Starts::default();
        let mut play = play_with_sound(&starts);
        for _ in 0..4 {
            stick(&mut play, &sink);
            if play.audio.is_some() {
                first_block(&mut play, &sink);
                advance(&mut play, &sink, 20.0);
            }
        }
        assert_eq!(started(&starts).len(), 3);
        assert_eq!(audio_notices(&events), [ErrorKind::AudioStopped]);
    }

    #[test]
    fn given_a_held_track_when_the_child_is_stuck_and_relaunched_then_silent_until_the_next_seek() {
        for chosen_while_relaunching in [false, true] {
            let (sink, _events) = test_sink();
            let starts = Starts::default();
            let mut play = play_with_sound(&starts);
            (play.eos, play.ended_sent) = (true, true);
            if chosen_while_relaunching {
                stick(&mut play, &sink);
                play.request_next_audio_track(&sink, 7);
            } else {
                play.request_next_audio_track(&sink, 7);
                stick(&mut play, &sink);
            }
            first_block(&mut play, &sink);
            play.rejoin_sound(0);
            let calls_after_end = calls(&mut play);
            assert!(!calls_after_end.contains(&"pause false".to_owned()), "{calls_after_end:?}");
            seek_back(&mut play);
            assert_eq!(calls(&mut play).last().map(String::as_str), Some("pause false"));
        }
    }

    #[test]
    fn given_an_unreadable_track_asked_during_a_relaunch_then_it_is_refused_and_the_active_one_restarts() {
        let (sink, events) = test_sink();
        let starts = Starts::default();
        let mut play = play_with_sound(&starts);
        stick(&mut play, &sink);
        play.request_next_audio_track(&sink, 7);
        let audio = play.audio.as_mut().expect("son relancé");
        (audio.fail_poll, audio.failure) = (true, Some(ErrorKind::UnsupportedAudio));
        play.poll_audio(&sink, 7);
        let ids: Vec<_> = started(&starts).iter().map(|s| s.track_id).collect();
        assert_eq!(ids, [track(&play, 0), track(&play, 2), track(&play, 0)]);
        assert_eq!(audio_notices(&events), [ErrorKind::UnsupportedAudio]);
        assert!(play.audio_tracks.menu_entries()[2].reason.is_some(), "piste retirée du menu");
        first_block(&mut play, &sink);
        assert_eq!(play.audio_tracks.active(), Some(0));
    }

    /// Un vrai fil audio sur un faux fils, sorti avec le code du décodeur coincé.
    fn exited_audio(events: Vec<ChildEvent>, dead_on_seek: bool) -> AudioThread {
        let (mut child, _stopped) = FakeAudioChild::new(events);
        (child.exit_code, child.dead_on_seek) = (Some(utsushi_audio::EXIT_DECODER_STUCK), dead_on_seek);
        let file = File::open(std::env::current_exe().expect("exe")).expect("open exe");
        AudioThread::spawn_from_parts(child, FakeRing::new(false), 42, open_fake_output, file, 0, false)
            .expect("fil audio")
    }

    #[test]
    fn given_a_child_exited_with_code_5_when_the_engine_polls_then_the_same_track_is_relaunched() {
        let hello = || ChildEvent::Message(Message::Hello { role: Role::Audio });
        let ring = ChildEvent::Message(Message::AudioRingInit(AudioRingInit {
            epoch: 1,
            handle: 42,
            capacity_bytes: 256 * 1024,
            sample_rate: 48_000,
            channels: 2,
            decoder: "test".to_owned(),
        }));
        let exited = ChildEvent::Failed(utsushi_process::Failure::Exited(utsushi_audio::EXIT_DECODER_STUCK));
        // La mort est vue par le sondage du fils, ou par l'envoi d'une commande.
        for by_command in [false, true] {
            let events = if by_command { vec![hello(), ring.clone()] } else { vec![hello(), exited.clone()] };
            let mut play = make_play_of(exited_audio(events, by_command));
            play.audio_tracks = play_with_three_tracks().audio_tracks;
            (play.relaunches.heard, play.resume_target_us, play.duration_us) = (true, 30_000_000, 3_600_000_000);
            let starts = Starts::default();
            let recorded = Arc::clone(&starts);
            play.audio_retry = Some(AudioRetry::new(
                VecDeque::from([AudioCandidate { rank: 1, track_id: Some(7) }]),
                false,
                Box::new(move |start| {
                    recorded.lock().expect("starts").push(start);
                    Ok(exited_audio(Vec::new(), false))
                }),
            ));
            if by_command {
                // Le tampon doit être prêt pour que le saut parte au fils.
                std::thread::sleep(Duration::from_millis(300));
                play.audio.as_mut().expect("son").seek(1_000_000).expect("saut demandé");
            }
            let (sink, events) = test_sink();
            let deadline = Instant::now() + Duration::from_secs(5);
            while started(&starts).is_empty() && Instant::now() < deadline {
                play.poll_audio(&sink, 7);
                std::thread::sleep(Duration::from_millis(5));
            }
            let ids: Vec<_> = started(&starts).iter().map(|s| s.track_id).collect();
            assert_eq!(ids, [play.audio_tracks.entries()[0].track_id], "par commande : {by_command}");
            assert!(audio_notices(&events).is_empty());
        }
    }

    #[test]
    fn given_an_image_late_on_the_wall_clock_when_the_sound_is_relaunched_then_no_picture_is_dropped() {
        let (sink, _events) = test_sink();
        let starts = Starts::default();
        let mut play = play_with_sound(&starts);
        // L'origine de l'image date du son perdu ; il s'est figé, l'image a pris une seconde de retard.
        let _ = play.pacer.decide(0, 0);
        stick(&mut play, &sink);
        let origin = Instant::now().checked_sub(Duration::from_secs(1)).expect("origine");
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        play.queue.push_back(Frame { slot: 0, fence_val: 1, pts_us: 40_000 });
        play.present(&mut renderer, &sink, 7, origin).expect("présentation");
        assert_eq!(renderer.shown, vec![0]);
    }

    /// 3.4 GIVEN une piste refusée à l'ouverture WHEN le son est interrogé THEN la piste suivante démarre à la
    /// position, en pause et au volume courants, sans avis tant que rien ne joue ; puis un seul avis au premier bloc.
    #[test]
    fn given_an_audio_track_refused_at_open_when_polled_then_the_next_track_starts_and_one_notice_follows() {
        let starts = Arc::new(Mutex::new(Vec::new()));
        let mut play = play_with_retry(&[7, 8], false, Arc::clone(&starts));
        play.resume_target_us = 2_000_000;
        play.paused = true;
        play.audio_volume = 40;
        let (sink, events) = test_sink();
        play.poll_audio(&sink, 1);
        assert_eq!(play.audio.as_ref().expect("audio").track_id, Some(7));
        assert_eq!(
            *starts.lock().expect("starts"),
            [crate::piste_audio::AudioStart { track_id: Some(7), start_us: 2_000_000, paused: true, volume: 40 }]
        );
        assert!(audio_notices(&events).is_empty(), "pas d'avis tant que rien ne joue");
        play.poll_audio(&sink, 1);
        assert!(audio_notices(&events).is_empty());
        play.audio.as_mut().expect("audio").blocks = 3;
        play.poll_audio(&sink, 1);
        play.poll_audio(&sink, 1);
        assert_eq!(audio_notices(&events), [ErrorKind::AudioTrackSkipped], "un seul avis");
    }

    /// 3.1 GIVEN la piste par défaut illisible d'après la sonde (avis dû) WHEN la piste choisie joue THEN l'avis est
    /// donné une fois, sans changer de piste.
    #[test]
    fn given_a_skipped_default_track_when_the_chosen_one_plays_then_one_notice() {
        let starts = Arc::new(Mutex::new(Vec::new()));
        let mut play = play_with_retry(&[], true, starts);
        play.audio = Some(ScriptedAudio { blocks: 1, ..Default::default() });
        let (sink, events) = test_sink();
        play.poll_audio(&sink, 1);
        play.poll_audio(&sink, 1);
        assert_eq!(audio_notices(&events), [ErrorKind::AudioTrackSkipped]);
    }

    /// 3.5 GIVEN toutes les pistes restantes refusées WHEN le son est interrogé THEN le dernier refus est annoncé une
    /// seule fois, sans boucle ni avis de bascule, et la vidéo continue sans son.
    #[test]
    fn given_every_track_refused_when_polled_then_one_failure_notice_and_no_audio() {
        let starts = Arc::new(Mutex::new(Vec::new()));
        let mut play = play_with_retry(&[7, 8], false, starts);
        let (sink, events) = test_sink();
        // Chaque piste lancée est refusée à son tour.
        for _ in 0..6 {
            if let Some(audio) = play.audio.as_mut() {
                audio.fail_poll = true;
            }
            play.poll_audio(&sink, 1);
        }
        assert!(play.audio.is_none());
        assert_eq!(audio_notices(&events), [ErrorKind::AudioStopped], "un seul avis, celui du dernier refus");
    }

    /// GIVEN un son qui a déjà joué WHEN il tombe en panne THEN aucun repli : l'avis de panne, comme avant.
    #[test]
    fn given_audio_that_played_when_it_fails_then_no_fallback() {
        let starts = Arc::new(Mutex::new(Vec::new()));
        let mut play = play_with_retry(&[7], false, Arc::clone(&starts));
        play.audio.as_mut().expect("audio").blocks = 5;
        let (sink, events) = test_sink();
        play.poll_audio(&sink, 1);
        assert!(play.audio.is_none() && starts.lock().expect("starts").is_empty());
        assert_eq!(audio_notices(&events), [ErrorKind::AudioStopped]);
    }

    #[test]
    fn given_no_audio_track_when_presenting_then_wall_clock_keeps_existing_behavior() {
        let mut play = make_play_with_scripted_audio(ScriptedAudio::default());
        play.audio = None;
        let (sink, _events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        play.queue.push_back(Frame { slot: 0, fence_val: 1, pts_us: 5_000_000 });
        play.present(&mut renderer, &sink, 1, Instant::now()).expect("present");
        assert_eq!(renderer.shown, vec![0]);
    }

    #[test]
    fn given_audio_without_available_clock_when_presenting_then_video_falls_back_to_wall_clock() {
        let mut play = make_play_with_scripted_audio(ScriptedAudio::default());
        let (sink, _events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        play.queue.push_back(Frame { slot: 0, fence_val: 1, pts_us: 5_000_000 });
        play.present(&mut renderer, &sink, 1, Instant::now()).expect("present");
        assert_eq!(renderer.shown, vec![0], "sans périphérique audio, la vidéo continue sur l'horloge murale");
    }

    #[test]
    fn given_audio_finished_when_presenting_then_fallback_starts_at_last_audio_position_without_jump() {
        let mut play = make_play_with_scripted_audio(ScriptedAudio { position: Some(1_000_000), ..Default::default() });
        let (sink, _events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        let origin = Instant::now();
        play.queue.push_back(Frame { slot: 0, fence_val: 1, pts_us: 1_000_000 });
        play.present(&mut renderer, &sink, 1, origin).expect("present 1");
        assert_eq!(renderer.shown, vec![0]);

        play.audio.as_mut().expect("audio").finished = true;
        play.queue.push_back(Frame { slot: 1, fence_val: 2, pts_us: 1_050_000 });
        play.present(&mut renderer, &sink, 1, origin).expect("present 2");
        assert_eq!(renderer.shown, vec![0], "l'image attend l'écoulement de l'horloge de repli");
        let later_origin = origin.checked_sub(Duration::from_millis(60)).expect("origine reculée");
        play.present(&mut renderer, &sink, 1, later_origin).expect("present 3");
        assert_eq!(renderer.shown, vec![0, 1]);
    }

    #[test]
    fn given_audio_lost_after_playing_when_polled_then_notice_and_wall_fallback_without_blocking() {
        let mut play = make_play_with_scripted_audio(ScriptedAudio { position: Some(1_000_000), ..Default::default() });
        let (sink, events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        let origin = Instant::now();
        play.queue.push_back(Frame { slot: 0, fence_val: 1, pts_us: 1_000_000 });
        play.present(&mut renderer, &sink, 1, origin).expect("present 1");
        assert_eq!(renderer.shown, vec![0]);

        play.audio.as_mut().expect("audio").fail_poll = true;
        play.poll_audio(&sink, 1);
        assert!(play.audio.is_none(), "la panne retire le pipeline audio");
        assert!(
            events.lock().expect("events").iter().any(|event| matches!(
                event,
                Event::AudioNotice { error, .. } if error.kind == ErrorKind::AudioStopped
            )),
            "un avis audio traduit est émis : {:?}",
            *events.lock().expect("events")
        );

        play.queue.push_back(Frame { slot: 1, fence_val: 2, pts_us: 1_030_000 });
        play.present(&mut renderer, &sink, 1, origin).expect("present 2");
        assert_eq!(renderer.shown, vec![0], "le repli est ancré sur la dernière position audio");
        let later_origin = origin.checked_sub(Duration::from_millis(40)).expect("origine reculée");
        play.present(&mut renderer, &sink, 1, later_origin).expect("present 3");
        assert_eq!(renderer.shown, vec![0, 1]);
    }

    #[test]
    fn given_seek_when_resuming_then_stale_audio_clock_is_cleared() {
        let mut play =
            make_play_with_scripted_audio(ScriptedAudio { position: Some(10_000_000), ..Default::default() });
        let (sink, _events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        let origin = Instant::now();
        play.queue.push_back(Frame { slot: 0, fence_val: 1, pts_us: 10_000_000 });
        play.present(&mut renderer, &sink, 1, origin).expect("present 1");
        assert_eq!(renderer.shown, vec![0]);

        play.begin_seek(5_000_000, &mut renderer).expect("seek");
        assert_eq!(play.audio.as_ref().expect("audio").seek_target, Some(5_000_000));
        assert!(play.audio_sync.last_audio_position_us.is_none(), "l'ancienne position audio est oubliée");
        assert_eq!(play.audio.as_ref().expect("audio").clock_position_us(), None);
        play.seeking = false;
        play.queue.push_back(Frame { slot: 1, fence_val: 2, pts_us: 5_000_000 });
        play.present(&mut renderer, &sink, 1, origin).expect("present 2");
        assert_eq!(renderer.shown, vec![0, 1], "la cible du seek n'est pas jugée en retard face à l'ancienne horloge");
    }

    // --- Son coupé hors de 1x ---------------------------------------------------------------------------------

    fn calls(play: &mut Play<ScriptedChild, DemuxChild, ScriptedAudio>) -> Vec<String> {
        std::mem::take(&mut play.audio.as_mut().expect("audio").calls)
    }

    fn mutings(events: &Mutex<Vec<Event>>) -> Vec<i32> {
        std::mem::take(&mut *events.lock().expect("events"))
            .into_iter()
            .filter_map(|event| match event {
                Event::SoundMuted { percent, .. } => Some(percent),
                _ => None,
            })
            .collect()
    }

    fn resync(percent: i32, at_us: i64) -> [String; 3] {
        ["pause true".to_owned(), format!("vitesse {percent}"), format!("saut {at_us}")]
    }

    #[test]
    fn given_sound_when_the_speed_leaves_the_audible_range_then_it_is_paused_and_said_once() {
        let mut play = make_play_with_scripted_audio(ScriptedAudio::default());
        let (sink, events) = test_sink();
        play.set_rate(400, &sink, 1);
        play.set_rate(300, &sink, 1);
        assert_eq!(calls(&mut play), ["pause true"]);
        assert_eq!(mutings(&events), [400]);
    }

    #[test]
    fn given_an_audible_speed_when_it_changes_then_the_video_goes_on_and_the_sound_joins_it_at_that_speed() {
        for (rate, shown_us) in [(200, 2_000_000), (50, 1_200_000), (150, 1_500_000)] {
            let mut play =
                make_play_with_scripted_audio(ScriptedAudio { position: Some(1_000_000), ..Default::default() });
            let (sink, events) = test_sink();
            let mut renderer = SimpleRenderer { shown: Vec::new() };
            let origin = Instant::now();
            play.queue.push_back(Frame { slot: 0, fence_val: 1, pts_us: 1_000_000 });
            play.present(&mut renderer, &sink, 1, origin).expect("1x");
            calls(&mut play);

            play.set_rate(rate, &sink, 1);
            let target = 1_000_000 + REJOIN_LEAD_US * i64::from(rate) / 100;
            assert_eq!(calls(&mut play), resync(rate, target), "{rate}");
            play.queue.push_back(Frame { slot: 1, fence_val: 2, pts_us: shown_us });
            play.present(&mut renderer, &sink, 1, origin).expect("autre vitesse");
            assert_eq!(renderer.shown, vec![0, 1], "{rate} : ni gel ni image jetée");
            let later = origin.checked_sub(Duration::from_micros(REJOIN_LEAD_US as u64 + 10_000)).expect("origine");
            play.present(&mut renderer, &sink, 1, later).expect("rejointe");
            assert_eq!(calls(&mut play), ["pause false"], "{rate}");
            assert_eq!(mutings(&events), Vec::<i32>::new(), "{rate}");

            // Le son revenu, l'image suit son heure : une image en avance sur lui attend.
            play.audio.as_mut().expect("audio").position = Some(target);
            play.queue.push_back(Frame { slot: 2, fence_val: 3, pts_us: target + 100_000 });
            play.present(&mut renderer, &sink, 1, origin).expect("horloge du son");
            assert_eq!(renderer.shown, vec![0, 1], "{rate}");
            play.audio.as_mut().expect("audio").position = Some(target + 100_000);
            play.present(&mut renderer, &sink, 1, origin).expect("à l'heure");
            assert_eq!(renderer.shown, vec![0, 1, 2], "{rate}");
        }
    }

    #[test]
    fn given_a_muted_speed_when_pausing_resuming_and_seeking_then_sound_stays_off_until_1x() {
        let mut play = make_play_with_scripted_audio(ScriptedAudio::default());
        let (sink, events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        play.set_rate(400, &sink, 1);
        play.request_pause();
        play.request_resume(&mut renderer).expect("reprise");
        play.begin_seek(5_000_000, &mut renderer).expect("saut");
        play.request_pause();
        assert_eq!(calls(&mut play), ["pause true", "pause true", "pause true", "saut 5000000", "pause true"]);
        assert_eq!(mutings(&events), [400], "une seule annonce");

        play.set_rate(100, &sink, 1);
        assert_eq!(calls(&mut play), ["pause true", "vitesse 100", "saut 5000000", "pause true"], "reste en pause");
        play.request_resume(&mut renderer).expect("reprise à 1x");
        assert_eq!(calls(&mut play), ["pause false"]);
    }

    #[test]
    fn given_sound_about_to_rejoin_when_pausing_or_seeking_then_it_follows_the_picture() {
        let mut play = make_play_with_scripted_audio(ScriptedAudio::default());
        let (sink, _events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        play.resume_target_us = 3_000_000;
        play.set_rate(150, &sink, 1);
        calls(&mut play);
        play.request_pause();
        assert_eq!(calls(&mut play), ["saut 3000000", "pause true"]);
        play.request_resume(&mut renderer).expect("reprise");
        assert_eq!(calls(&mut play), ["pause false"]);

        play.set_rate(100, &sink, 1);
        calls(&mut play);
        play.begin_seek(5_000_000, &mut renderer).expect("saut");
        assert_eq!(calls(&mut play), ["saut 5000000", "pause false"]);
    }

    #[test]
    fn given_no_sound_when_the_speed_changes_then_nothing_is_said() {
        let mut play = make_play_with_scripted_audio(ScriptedAudio::default());
        play.audio = None;
        let (sink, events) = test_sink();
        play.set_rate(400, &sink, 1);
        play.set_rate(100, &sink, 1);
        assert_eq!(mutings(&events), Vec::<i32>::new());
    }

    /// C72 : le décodeur ramène la vitesse. Le son suit la vitesse appliquée, sans message faux.
    #[test]
    fn given_the_decoder_limiting_the_speed_when_followed_then_sound_takes_the_applied_speed() {
        for (limited, expected) in [(300_u32, Vec::new()), (150, resync(150, 600_000).to_vec())] {
            let mut play = make_play_with_scripted_audio(ScriptedAudio::default());
            let (sink, events) = test_sink();
            play.set_rate(400, &sink, 1);
            calls(&mut play);
            mutings(&events);
            play.pacer.set_rate_percent(limited);
            play.follow_speed(&sink, 1);
            assert_eq!(calls(&mut play), expected, "{limited}");
            assert_eq!(mutings(&events), Vec::<i32>::new(), "{limited}");
        }
    }

    /// 60 s à 2x puis retour à 1x, le temps étant simulé. Rend les images montrées, les ordres reçus au passage à 2x, puis au retour.
    fn a_minute_at_double_speed(is_sound_lost: bool) -> (Vec<u32>, Vec<String>, Vec<String>) {
        const MINUTE: Duration = Duration::from_secs(60);
        let mut play = make_play_with_scripted_audio(ScriptedAudio { position: Some(1_000_000), ..Default::default() });
        let (sink, _events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        let start = Instant::now();
        let mut show = |play: &mut Play<ScriptedChild, DemuxChild, ScriptedAudio>, slot, pts_us, elapsed| {
            play.queue.push_back(Frame { slot, fence_val: u64::from(slot) + 1, pts_us });
            let origin = start.checked_sub(elapsed).expect("origine reculée");
            play.present(&mut renderer, &sink, 1, origin).expect("image");
        };
        show(&mut play, 0, 1_000_000, Duration::ZERO);
        if is_sound_lost {
            play.audio = None;
        }
        show(&mut play, 1, 1_000_000, Duration::from_millis(20));
        let take_calls = |play: &mut Play<ScriptedChild, DemuxChild, ScriptedAudio>| {
            if is_sound_lost { Vec::new() } else { calls(play) }
        };
        take_calls(&mut play);
        play.set_rate(200, &sink, 1);
        show(&mut play, 2, 121_040_000, MINUTE + Duration::from_millis(40));
        let at_double_speed = take_calls(&mut play);
        play.set_rate(100, &sink, 1);
        show(&mut play, 3, 121_080_000, MINUTE + Duration::from_millis(130));
        show(&mut play, 4, 121_120_000, MINUTE + Duration::from_millis(170));
        let at_return = take_calls(&mut play);
        (renderer.shown, at_double_speed, at_return)
    }

    /// GIVEN un son perdu en cours de film WHEN 60 s à 2x puis retour à 1x THEN l'image continue sans se figer.
    #[test]
    fn given_lost_sound_when_a_minute_at_2x_then_back_to_1x_then_the_picture_does_not_freeze() {
        assert_eq!(a_minute_at_double_speed(true).0, vec![0, 1, 2, 3, 4]);
    }

    /// GIVEN un son présent, même scénario THEN le son suit à 2x puis à 1x, préparé devant l'image, qui continue.
    #[test]
    fn given_sound_when_a_minute_at_2x_then_back_to_1x_then_it_rejoins_the_picture() {
        let (shown, at_double_speed, at_return) = a_minute_at_double_speed(false);
        assert_eq!(shown, vec![0, 1, 2, 3, 4]);
        let ahead = 1_000_000 + 2 * REJOIN_LEAD_US;
        assert_eq!(at_double_speed, ["pause true", "vitesse 200", &format!("saut {ahead}"), "pause false"]);
        let ahead = 121_040_000 + REJOIN_LEAD_US;
        assert_eq!(at_return, ["pause true", "vitesse 100", &format!("saut {ahead}")]);
    }

    /// C72 sur l'horloge du son : des images toujours en retard qui n'avancent que de 1,2 s par seconde.
    #[test]
    fn given_double_speed_on_the_sound_clock_when_the_decoder_is_too_slow_then_the_speed_is_limited() {
        let mut play = make_play_with_scripted_audio(ScriptedAudio { rate: Some(200), ..Default::default() });
        let (sink, events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        play.requested_rate = 200;
        play.pacer.set_rate_percent(200);
        let now = Instant::now();
        for second in 0..3_i64 {
            let origin = now.checked_sub(Duration::from_secs(second as u64)).expect("origine");
            play.audio.as_mut().expect("audio").position = Some(2_000_000 * second + 500_000);
            play.queue.push_back(Frame { slot: 0, fence_val: 1, pts_us: 1_200_000 * second });
            play.present(&mut renderer, &sink, 1, origin).expect("en retard");
        }
        let limited: Vec<_> = events
            .lock()
            .expect("events")
            .iter()
            .filter_map(
                |e| if let Event::Limited { percent, requested } = e { Some((*percent, *requested)) } else { None },
            )
            .collect();
        assert_eq!(limited.len(), 1, "{limited:?}");
        assert!((115..=125).contains(&limited[0].0) && limited[0].1 == 200, "{limited:?}");
        assert!(play.audio.as_ref().expect("audio").calls.contains(&format!("vitesse {}", limited[0].0)));
    }

    /// Fin du film en accéléré : la piste finie avant la dernière image, l'horloge continue à la même vitesse.
    #[test]
    fn given_the_sound_ending_at_double_speed_when_frames_remain_then_the_video_ends_at_that_speed() {
        let mut play = make_play_with_scripted_audio(ScriptedAudio {
            position: Some(1_000_000),
            rate: Some(200),
            ..Default::default()
        });
        let (sink, events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        play.requested_rate = 200;
        play.pacer.set_rate_percent(200);
        let origin = Instant::now();
        play.queue.push_back(Frame { slot: 0, fence_val: 1, pts_us: 1_000_000 });
        play.present(&mut renderer, &sink, 1, origin).expect("son");
        play.audio.as_mut().expect("audio").finished = true;
        play.eos = true;
        play.queue.push_back(Frame { slot: 1, fence_val: 2, pts_us: 1_100_000 });
        play.present(&mut renderer, &sink, 1, origin).expect("repli");
        assert_eq!(renderer.shown, vec![0]);
        // 60 ms réelles valent 120 ms de film.
        let later = origin.checked_sub(Duration::from_millis(60)).expect("origine");
        play.present(&mut renderer, &sink, 1, later).expect("fin");
        assert_eq!(renderer.shown, vec![0, 1]);
        assert!(events.lock().expect("events").contains(&Event::Ended));
    }

    fn make_play_with_audio(
        video_events: impl IntoIterator<Item = ChildEvent>,
        audio: AudioPipeline<FakeAudioChild, FakeRing, FakeOutput>,
    ) -> Play<SimpleVideoChild, DemuxChild, AudioPipeline<FakeAudioChild, FakeRing, FakeOutput>> {
        let file = File::open(std::env::current_exe().expect("exe")).expect("open exe");
        let mut seek = SeekState::new();
        let _ = seek.on_pool_ready();
        Play {
            child: SimpleVideoChild { events: video_events.into_iter().collect() },
            container: Container::Mkv,
            video: test_video(),
            packet_channel: None,
            audio: Some(audio),
            audio_retry: None,
            audio_tracks: AudioTracks::default(),
            pending_switch: None,
            relaunches: Relaunches::default(),
            held_after_end: false,
            audio_volume: 100,
            audio_processing: AudioProcessing::default(),
            normalization_gain_db: 0.0,
            normalized_track: None,
            pending_measure: None,
            pending_audio_notice: None,
            demux_finished: false,
            _file: file,
            open_start_us: 0,
            from_intro: false,
            epoch: 1,
            duration_us: 10_000_000,
            queue: VecDeque::new(),
            pacer: Pacer::default(),
            requested_rate: 100,
            paused: false,
            eos: false,
            ended_sent: false,
            started: true,
            seek,
            seeking: false,
            seek_pending_present: false,
            show_one: false,
            pending_steps: 0,
            child_stepping: false,
            last_shown_pts: None,
            last_position_sent: None,
            resume_target_us: 0,
            announce_position: false,
            confirmed_fence: 0,
            matrix: Some((640, 360, Matrix::Bt709, false)),
            sar: None,
            aspect: (16, 9),
            chapters: Vec::new(),
            audio_sync: AudioSyncState::default(),
            speed_mute: SpeedMute::default(),
            audio_delay_us: 0,
            audio_tail: AudioTail::default(),
            audio_spawner: None,
            external_audio: None,
            external_audio_active: false,
            pending_audio_swap: None,
            queued_audio_swap: None,
            stopping_audio: StoppingAudio::default(),
            audio_swap_timeout: EXTERNAL_AUDIO_OPEN_TIMEOUT,
        }
    }

    /// Critère 1 : vidéo avec piste AAC -> le fil audio est lancé, reçoit Open, AudioRingInit et les blocs PCM.
    #[test]
    fn given_aac_audio_track_when_playing_then_audio_pipeline_opens_and_receives_blocks() {
        let log = Arc::new(Mutex::new(FakeOutputLog::default()));
        set_test_output_log(Arc::clone(&log));

        let (child, _stopped) = FakeAudioChild::new([
            ChildEvent::Message(Message::Hello { role: Role::Audio }),
            ChildEvent::Message(Message::AudioRingInit(AudioRingInit {
                epoch: 1,
                handle: 42,
                capacity_bytes: 256 * 1024,
                sample_rate: 48_000,
                channels: 2,
                decoder: "mft-aac".to_string(),
            })),
            ChildEvent::Message(Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 960, pts_us: 0 }),
        ]);
        let audio = AudioPipeline::from_parts(child, FakeRing::new(false), 42, open_fake_output, 0, false);
        let mut play = make_play_with_audio([], audio);
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink: Sink = {
            let events = Arc::clone(&events);
            Box::new(move |ev| events.lock().expect("ev").push(ev))
        };

        play.step_once(&mut renderer, &sink, 1, Instant::now(), Duration::ZERO).expect("lecture continue");
        let audio = play.audio.as_ref().expect("pipeline audio actif");
        assert_eq!(audio.blocks_received(), 1);
        assert_eq!(log.lock().expect("log").pushed_samples, 960 * 2);
        assert!(events.lock().expect("ev").is_empty(), "aucun avis d'erreur attendu");
    }

    /// Critère 2 : flux AC-3 brut (ou DTS) refusé -> la vidéo continue sans plantage et un avis clair « non pris en
    /// charge » est émis.
    #[test]
    fn given_ac3_or_dts_audio_when_opened_then_video_continues_and_unsupported_notice_is_emitted() {
        for (code, expected_kind) in [
            (ErrorCode::UnsupportedAudioAc3, ErrorKind::UnsupportedAudioAc3),
            (ErrorCode::UnsupportedAudio, ErrorKind::UnsupportedAudio),
        ] {
            let (child, stopped) = FakeAudioChild::new([ChildEvent::Failed(Failure::Reported(code))]);
            let audio = AudioPipeline::from_parts(child, FakeRing::new(false), 42, open_fake_output, 0, false);
            let mut play = make_play_with_audio(
                [ChildEvent::Message(Message::FrameReady { epoch: 1, slot: 0, fence_val: 1, pts_us: 0 })],
                audio,
            );
            let mut renderer = SimpleRenderer { shown: Vec::new() };
            let events = Arc::new(Mutex::new(Vec::new()));
            let sink: Sink = {
                let events = Arc::clone(&events);
                Box::new(move |ev| events.lock().expect("ev").push(ev))
            };

            play.step_once(&mut renderer, &sink, 7, Instant::now(), Duration::ZERO)
                .expect("la vidéo ne doit pas s'arrêter sur un format audio non pris en charge");
            assert!(play.audio.is_none(), "le fils audio doit être fermé proprement");
            assert!(stopped.load(std::sync::atomic::Ordering::SeqCst), "child.stop() appelé au drop");
            assert_eq!(renderer.shown, vec![0], "l'image vidéo est présentée normalement");

            let emitted = events.lock().expect("ev");
            assert!(
                emitted
                    .iter()
                    .any(|e| matches!(e, Event::AudioNotice { error, serial: 7 } if error.kind == expected_kind)),
                "avis audio {expected_kind:?} attendu, reçu {emitted:?}"
            );
            assert!(!emitted.iter().any(|e| matches!(e, Event::Failed { .. })), "aucune erreur fatale vidéo attendue");
        }
    }

    /// Critère 3 : pause, reprise, saut et fermeture sont propagés au fil audio sans processus orphelin.
    #[test]
    fn given_playing_audio_when_pause_seek_and_close_then_audio_follows_and_stops_cleanly() {
        let log = Arc::new(Mutex::new(FakeOutputLog::default()));
        set_test_output_log(Arc::clone(&log));

        let (child, stopped) = FakeAudioChild::new([
            ChildEvent::Message(Message::Hello { role: Role::Audio }),
            ChildEvent::Message(Message::AudioRingInit(AudioRingInit {
                epoch: 1,
                handle: 42,
                capacity_bytes: 256 * 1024,
                sample_rate: 48_000,
                channels: 2,
                decoder: "mft-aac".to_string(),
            })),
        ]);
        let seeks = Arc::clone(&child.seeks);
        let audio = AudioPipeline::from_parts(child, FakeRing::new(false), 42, open_fake_output, 0, false);
        let mut play = make_play_with_audio([], audio);
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        let sink: Sink = Box::new(|_| {});

        play.step_once(&mut renderer, &sink, 1, Instant::now(), Duration::ZERO).expect("init");
        play.request_pause();
        play.request_resume(&mut renderer).expect("resume");
        play.request_seek(2_500_000, &mut renderer).expect("seek");

        {
            let guard = log.lock().expect("log");
            assert!(guard.pauses >= 1, "pause propagée à la sortie");
            assert!(guard.plays >= 2, "play initial + reprise propagés à la sortie");
            assert_eq!(guard.clears, 1, "clear propagé à la sortie lors du seek");
        }
        assert_eq!(
            *seeks.lock().expect("seeks"),
            vec![(2, SeekMode::Precise, 2_500_000)],
            "Seek doit être envoyé au fils audio avec l'époque incrémentée"
        );

        drop(play);
        assert!(stopped.load(std::sync::atomic::Ordering::SeqCst), "fils audio arrêté à la fermeture");
        assert_eq!(log.lock().expect("log").stops, 1, "sortie audio arrêtée à la fermeture");
    }

    /// Critère 4 : crash ou trame NaN du fils audio -> vidéo continue et panne attribuée au son (`AudioStopped`).
    #[test]
    fn given_audio_child_crash_when_playing_then_video_continues_and_fault_is_attributed_to_audio() {
        let (child, stopped) = FakeAudioChild::new([ChildEvent::Failed(Failure::Exited(3))]);
        let audio = AudioPipeline::from_parts(child, FakeRing::new(false), 42, open_fake_output, 0, false);
        let mut play = make_play_with_audio(
            [ChildEvent::Message(Message::FrameReady { epoch: 1, slot: 0, fence_val: 1, pts_us: 0 })],
            audio,
        );
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink: Sink = {
            let events = Arc::clone(&events);
            Box::new(move |ev| events.lock().expect("ev").push(ev))
        };

        play.step_once(&mut renderer, &sink, 9, Instant::now(), Duration::ZERO)
            .expect("la vidéo continue malgré le crash audio");
        assert!(play.audio.is_none());
        assert!(stopped.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(renderer.shown, vec![0], "la lecture vidéo continue");

        let emitted = events.lock().expect("ev");
        assert!(
            emitted
                .iter()
                .any(|e| matches!(e, Event::AudioNotice { error, serial: 9 } if error.kind == ErrorKind::AudioStopped)),
            "la panne doit être attribuée au son (AudioStopped), reçu {emitted:?}"
        );
        assert!(!emitted.iter().any(|e| matches!(e, Event::Failed { .. })));
    }

    /// Critere 4 : GIVEN une video sans piste audio (`audio: None`) WHEN sauts et reprise
    /// THEN 0 `AudioNotice` et la video reprend.
    #[test]
    fn given_video_without_audio_track_when_seeks_and_resume_then_no_audio_notice_and_video_resumes() {
        let file = File::open(std::env::current_exe().expect("exe")).expect("open exe");
        let mut seek = SeekState::new();
        let _ = seek.on_pool_ready();
        let mut play: Play<SimpleVideoChild, DemuxChild, AudioPipeline<FakeAudioChild, FakeRing, FakeOutput>> = Play {
            child: SimpleVideoChild {
                events: VecDeque::from([
                    ChildEvent::Message(Message::FrameReady { epoch: 1, slot: 0, fence_val: 1, pts_us: 0 }),
                    ChildEvent::Message(Message::FrameReady { epoch: 2, slot: 1, fence_val: 2, pts_us: 1_500_000 }),
                ]),
            },
            container: Container::Mkv,
            video: test_video(),
            packet_channel: None,
            audio: None,
            audio_retry: None,
            audio_tracks: AudioTracks::default(),
            pending_switch: None,
            relaunches: Relaunches::default(),
            held_after_end: false,
            audio_volume: 100,
            audio_processing: AudioProcessing::default(),
            normalization_gain_db: 0.0,
            normalized_track: None,
            pending_measure: None,
            pending_audio_notice: None,
            demux_finished: false,
            _file: file,
            open_start_us: 0,
            from_intro: false,
            epoch: 1,
            duration_us: 10_000_000,
            queue: VecDeque::new(),
            pacer: Pacer::default(),
            requested_rate: 100,
            paused: false,
            eos: false,
            ended_sent: false,
            started: true,
            seek,
            seeking: false,
            seek_pending_present: false,
            show_one: false,
            pending_steps: 0,
            child_stepping: false,
            last_shown_pts: None,
            last_position_sent: None,
            resume_target_us: 0,
            announce_position: false,
            confirmed_fence: 0,
            matrix: Some((640, 360, Matrix::Bt709, false)),
            sar: None,
            aspect: (16, 9),
            chapters: Vec::new(),
            audio_sync: AudioSyncState::default(),
            speed_mute: SpeedMute::default(),
            audio_delay_us: 0,
            audio_tail: AudioTail::default(),
            audio_spawner: None,
            external_audio: None,
            external_audio_active: false,
            pending_audio_swap: None,
            queued_audio_swap: None,
            stopping_audio: StoppingAudio::default(),
            audio_swap_timeout: EXTERNAL_AUDIO_OPEN_TIMEOUT,
        };
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink: Sink = {
            let events = Arc::clone(&events);
            Box::new(move |ev| events.lock().expect("ev").push(ev))
        };

        play.set_volume(50);
        assert!(play.audio.is_none(), "régler le volume ne lance aucun pipeline audio sans piste son");
        play.step_once(&mut renderer, &sink, 3, Instant::now(), Duration::ZERO).expect("image initiale");
        play.request_pause();
        play.request_seek(1_500_000, &mut renderer).expect("seek sans audio");
        play.request_resume(&mut renderer).expect("reprise sans audio");
        play.step_once(&mut renderer, &sink, 3, Instant::now(), Duration::ZERO).expect("image apres reprise");

        assert!(play.audio.is_none(), "aucun pipeline audio ne doit exister");
        assert_eq!(renderer.shown, vec![0, 1], "la video doit reprendre apres saut et reprise");
        let emitted = events.lock().expect("ev");
        assert!(!emitted.iter().any(|e| matches!(e, Event::AudioNotice { .. })), "0 AudioNotice attendu : {emitted:?}");
        assert!(!emitted.iter().any(|e| matches!(e, Event::Failed { .. })), "0 Failed attendu : {emitted:?}");
    }

    /// Critere 3 (#70) : GIVEN une video sans piste son (`audio: None`) WHEN M est presse
    /// THEN pas de plantage, aucun processus son lance et l'etat reste coherent avec l'OSD.
    #[test]
    fn given_video_without_audio_track_when_m_is_pressed_then_no_audio_is_spawned_and_osd_stays_coherent() {
        use utsushi_ui::actions::{ActionTable, Input, KeyCode, Modifiers};
        use utsushi_ui::model::{Effect, Model};
        use utsushi_ui::osd::OsdMessage;

        let file = File::open(std::env::current_exe().expect("exe")).expect("open exe");
        let mut seek = SeekState::new();
        let _ = seek.on_pool_ready();
        let mut play: Play<SimpleVideoChild, DemuxChild, AudioPipeline<FakeAudioChild, FakeRing, FakeOutput>> = Play {
            child: SimpleVideoChild {
                events: VecDeque::from([
                    ChildEvent::Message(Message::FrameReady { epoch: 1, slot: 0, fence_val: 1, pts_us: 0 }),
                    ChildEvent::Message(Message::FrameReady { epoch: 1, slot: 1, fence_val: 2, pts_us: 33_333 }),
                ]),
            },
            container: Container::Mkv,
            video: test_video(),
            packet_channel: None,
            audio: None,
            audio_retry: None,
            audio_tracks: AudioTracks::default(),
            pending_switch: None,
            relaunches: Relaunches::default(),
            held_after_end: false,
            audio_volume: 100,
            audio_processing: AudioProcessing::default(),
            normalization_gain_db: 0.0,
            normalized_track: None,
            pending_measure: None,
            pending_audio_notice: None,
            demux_finished: false,
            _file: file,
            open_start_us: 0,
            from_intro: false,
            epoch: 1,
            duration_us: 10_000_000,
            queue: VecDeque::new(),
            pacer: Pacer::default(),
            requested_rate: 100,
            paused: false,
            eos: false,
            ended_sent: false,
            started: true,
            seek,
            seeking: false,
            seek_pending_present: false,
            show_one: false,
            pending_steps: 0,
            child_stepping: false,
            last_shown_pts: None,
            last_position_sent: None,
            resume_target_us: 0,
            announce_position: false,
            confirmed_fence: 0,
            matrix: Some((640, 360, Matrix::Bt709, false)),
            sar: None,
            aspect: (16, 9),
            chapters: Vec::new(),
            audio_sync: AudioSyncState::default(),
            speed_mute: SpeedMute::default(),
            audio_delay_us: 0,
            audio_tail: AudioTail::default(),
            audio_spawner: None,
            external_audio: None,
            external_audio_active: false,
            pending_audio_swap: None,
            queued_audio_swap: None,
            stopping_audio: StoppingAudio::default(),
            audio_swap_timeout: EXTERNAL_AUDIO_OPEN_TIMEOUT,
        };
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink: Sink = {
            let events = Arc::clone(&events);
            Box::new(move |ev| events.lock().expect("ev").push(ev))
        };

        let mut model = Model::new(ActionTable::standard().expect("table"));
        model.opening();
        model.started(10_000_000);

        let mute_key = Input::Key(KeyCode::Char('m'), Modifiers::NONE);
        let on = model.handle_key(mute_key, false, Duration::ZERO);
        assert_eq!(on, [Effect::Volume(0), Effect::Osd(OsdMessage::Muted)]);
        assert!(model.is_muted());
        for effect in on {
            if let Effect::Volume(percent) = effect {
                play.set_volume(percent);
            }
        }
        assert!(play.audio.is_none(), "M sur video sans piste son ne lance aucun pipeline audio");
        play.step_once(&mut renderer, &sink, 3, Instant::now(), Duration::ZERO).expect("image 1 sans audio");

        let off = model.handle_key(mute_key, false, Duration::from_millis(100));
        assert_eq!(off, [Effect::Volume(100), Effect::Osd(OsdMessage::Volume { percent: 100 })]);
        assert!(!model.is_muted());
        for effect in off {
            if let Effect::Volume(percent) = effect {
                play.set_volume(percent);
            }
        }
        assert!(play.audio.is_none(), "retablir le son sans piste audio ne lance rien");
        play.step_once(&mut renderer, &sink, 3, Instant::now(), Duration::from_millis(40)).expect("image 2 sans audio");

        let emitted = events.lock().expect("ev");
        assert!(!emitted.iter().any(|e| matches!(e, Event::AudioNotice { .. })), "0 AudioNotice attendu : {emitted:?}");
        assert!(!emitted.iter().any(|e| matches!(e, Event::Failed { .. })), "0 Failed attendu : {emitted:?}");
    }

    // --- PR 4 : decalage audio/video dans Play (CA1 a CA4, reprise, sans audio) ---

    /// CA1, CA2, CA3, CA4 et reprise sans decalage :
    /// +100 ms puis -150 ms => +100 ms puis -50 ms (horloge video decalee, sans saut audio ni relance decodeur) ;
    /// remise a zero depuis +300 ms => saut audio seul via SpeedMute ;
    /// bornes +/- 5000 ms ; sans piste audio => aucun effet ; changement de piste conserve le decalage ;
    /// resume_target_us garde la position de l'image sans le decalage.
    #[test]
    fn given_play_with_audio_when_delay_adjusted_reset_bounded_or_switched_then_ca1_to_ca4_and_resume_hold() {
        let mut play = make_play_with_scripted_audio(ScriptedAudio {
            position: Some(10_000_000),
            blocks: 4,
            ..Default::default()
        });
        play.resume_target_us = 10_000_000;
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink: Sink = {
            let events = Arc::clone(&events);
            Box::new(move |ev| events.lock().expect("ev").push(ev))
        };

        // CA1 : +100 ms puis -150 ms => +100 ms puis -50 ms (pas courts <= 200 ms : aucun saut audio).
        play.adjust_audio_delay(100, &sink, 7);
        assert_eq!(play.audio_delay_us, 100_000);
        assert_eq!(play.audio_master_clock_us(0), Some(10_100_000));
        assert!(play.audio.as_ref().expect("audio").calls.is_empty(), "pas court : aucun saut audio");

        play.adjust_audio_delay(-150, &sink, 7);
        assert_eq!(play.audio_delay_us, -50_000);
        assert_eq!(play.audio_master_clock_us(10_000), Some(9_950_000));
        assert!(play.audio.as_ref().expect("audio").calls.is_empty(), "pas court : aucun saut audio");

        // CA2 : remise a zero depuis +300 ms (> 200 ms) => 0 ms et saut du fils audio seul via SpeedMute.
        play.audio_delay_us = 300_000;
        play.reset_audio_delay(&sink, 7);
        assert_eq!(play.audio_delay_us, 0);
        assert!(play.speed_mute.is_silent(), "grand ecart > 200 ms : SpeedMute recale le son");
        assert!(
            play.audio.as_ref().expect("audio").calls.iter().any(|c| c.starts_with("saut ")),
            "seul le fils audio saute"
        );
        play.speed_mute.rejoin(i64::MAX, play.audio.as_mut(), &mut play.audio_sync);

        // CA3 : bornes +5000 ms et -5000 ms.
        play.audio_delay_us = 5_000_000;
        play.adjust_audio_delay(50, &sink, 7);
        assert_eq!(play.audio_delay_us, 5_000_000);
        play.audio_delay_us = -5_000_000;
        play.adjust_audio_delay(-50, &sink, 7);
        assert_eq!(play.audio_delay_us, -5_000_000);

        // CA4 : changement de piste dans le meme fichier conserve +150 ms.
        play.audio_delay_us = 150_000;
        play.audio_tracks = AudioTracks::from_probe(&[
            audio_info(Codec::Flac, true, 2, "Piste 1"),
            audio_info(Codec::Flac, false, 2, "Piste 2"),
        ]);
        play.request_next_audio_track(&sink, 7);
        assert_eq!(play.audio_delay_us, 150_000, "le decalage est conserve au changement de piste");

        // Reprise : resume_target_us reste la position de l'image, sans le decalage.
        play.queue.push_back(Frame { slot: 0, pts_us: 10_150_000, fence_val: 1 });
        play.audio.as_mut().expect("audio").position = Some(10_000_000);
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        play.present(&mut renderer, &sink, 7, Instant::now()).expect("present");
        assert_eq!(play.resume_target_us, 10_150_000, "position de reprise = image, sans le decalage");

        let emitted: Vec<_> = events
            .lock()
            .expect("ev")
            .iter()
            .filter_map(|e| match e {
                Event::AudioDelay { ms, bounded, serial } => Some((*ms, *bounded, *serial)),
                _ => None,
            })
            .collect();
        assert_eq!(emitted, [(100, false, 7), (-50, false, 7), (0, false, 7), (5000, true, 7), (-5000, true, 7)]);

        // CA3 : sans piste audio, aucun effet et aucun Event::AudioDelay.
        play.audio = None;
        play.audio_delay_us = 0;
        let before = events.lock().expect("ev").len();
        play.adjust_audio_delay(50, &sink, 7);
        play.reset_audio_delay(&sink, 7);
        assert_eq!(play.audio_delay_us, 0);
        assert_eq!(events.lock().expect("ev").len(), before, "aucun evenement sans piste audio");
    }

    /// PR 4 (Rejoining + petits pas) :
    /// GIVEN un son en attente a 0 avec +2000 ms (due_us vers 2 s)
    /// WHEN 40 appuis de -50 ms ramenent le decalage a 0 ms (chaque pas <= 200 ms)
    /// THEN due_us est recalcule a chaque pas et le son repart immediatement a 0 sans attendre 2 s.
    #[test]
    fn given_rejoining_audio_when_delay_adjusted_by_small_steps_then_due_time_updates_and_resumes_immediately() {
        let mut play = make_play_with_scripted_audio(ScriptedAudio { blocks: 4, ..Default::default() });
        play.resume_target_us = 0;
        play.audio_delay_us = 2_000_000;
        let sink: Sink = Box::new(|_| {});

        // Saut a 0 avec +2000 ms : le son attend a 0 que l'image atteigne 2 s.
        play.speed_mute.seek_with_delay(100, 0, false, play.audio.as_mut(), 2_000_000).expect("seek");
        assert!(play.speed_mute.is_silent());

        // 10 pas de -50 ms => +1500 ms : l'attente recule vers 1,5 s sans seek audio inutile.
        play.audio.as_mut().expect("audio").calls.clear();
        for _ in 0..10 {
            play.adjust_audio_delay(-50, &sink, 7);
        }
        assert_eq!(play.audio_delay_us, 1_500_000);
        assert!(
            play.audio.as_ref().expect("audio").calls.is_empty(),
            "at_us=0 reste valide tant que video_pos <= new_delay"
        );
        let due_1500 = 1_500_000 - crate::audio_sync::OUTPUT_START_US;
        play.speed_mute.rejoin(due_1500 - 1, play.audio.as_mut(), &mut play.audio_sync);
        assert!(play.speed_mute.is_silent(), "pas encore a 1,5 s");

        // 30 pas de -50 ms supplementaires (40 au total) => 0 ms : le son repart aussitot a t=0.
        for _ in 0..30 {
            play.adjust_audio_delay(-50, &sink, 7);
        }
        assert_eq!(play.audio_delay_us, 0);
        play.speed_mute.rejoin(0, play.audio.as_mut(), &mut play.audio_sync);
        assert!(!play.speed_mute.is_silent(), "le son doit repartir a t=0 sans attendre 2 s");
        assert_eq!(
            play.audio.as_ref().expect("audio").calls.last().map(String::as_str),
            Some("pause false"),
            "la sortie audio doit etre relancee"
        );
    }

    /// PR 4 (Rejoining + petits pas quand l'image a avance) :
    /// GIVEN un son en attente a 0 avec image a 1 s et decalage +1050 ms
    /// WHEN deux petits pas de -50 ms ramenent le decalage a +950 ms (< position image)
    /// THEN le son est recale en avance au lieu de repartir a 0 et de figer l'image.
    #[test]
    fn given_rejoining_audio_when_small_step_moves_target_behind_video_then_audio_reseeks_ahead() {
        let mut play = make_play_with_scripted_audio(ScriptedAudio { blocks: 4, ..Default::default() });
        play.resume_target_us = 1_000_000;
        play.audio_delay_us = 1_050_000;
        let sink: Sink = Box::new(|_| {});

        play.speed_mute.seek_with_delay(100, 1_000_000, false, play.audio.as_mut(), 1_050_000).expect("seek");
        play.audio.as_mut().expect("audio").calls.clear();

        // -50 ms => +1000 ms (rejoin_video = 1_000_000 == video_pos : encore valide sans seek).
        play.adjust_audio_delay(-50, &sink, 7);
        assert!(play.audio.as_ref().expect("audio").calls.is_empty());

        // -50 ms => +950 ms (rejoin_video = 950_000 < 1_000_000 : doit recaler en avance).
        play.adjust_audio_delay(-50, &sink, 7);
        let expected_at = (1_000_000 + crate::audio_sync::REJOIN_LEAD_US) - 950_000;
        assert_eq!(
            play.audio.as_ref().expect("audio").calls,
            vec!["pause true".to_string(), format!("saut {expected_at}")]
        );
        let expected_due = (1_000_000 + crate::audio_sync::REJOIN_LEAD_US) - crate::audio_sync::OUTPUT_START_US;
        play.speed_mute.rejoin(expected_due - 1, play.audio.as_mut(), &mut play.audio_sync);
        assert!(play.speed_mute.is_silent());
        play.speed_mute.rejoin(expected_due, play.audio.as_mut(), &mut play.audio_sync);
        assert!(!play.speed_mute.is_silent());
    }

    /// PR 4 (Rejoining + petits pas apres changement de vitesse, pause/reprise et relance past_damage) :
    /// Verifie que due_us et la reprise restent exacts dans chacun de ces cas.
    #[test]
    fn given_rejoining_after_rate_pause_or_relaunch_when_small_delay_steps_applied_then_rejoin_stays_exact() {
        let sink: Sink = Box::new(|_| {});

        // 1) Changement de vitesse 1x -> 2x en Rejoining puis petits pas : due_us tient compte de 2x.
        let mut play = make_play_with_scripted_audio(ScriptedAudio { blocks: 4, ..Default::default() });
        play.resume_target_us = 0;
        play.audio_delay_us = 2_000_000;
        play.speed_mute.seek_with_delay(100, 0, false, play.audio.as_mut(), 2_000_000).expect("seek");
        play.set_rate(200, &sink, 7);
        for _ in 0..10 {
            play.adjust_audio_delay(-50, &sink, 7);
        }
        assert_eq!(play.audio_delay_us, 1_500_000);
        let due_2x = 1_500_000 - crate::audio_sync::OUTPUT_START_US * 2;
        play.speed_mute.rejoin(due_2x - 1, play.audio.as_mut(), &mut play.audio_sync);
        assert!(play.speed_mute.is_silent(), "a 2x, ne doit pas repartir avant due_2x");
        play.speed_mute.rejoin(due_2x, play.audio.as_mut(), &mut play.audio_sync);
        assert!(!play.speed_mute.is_silent(), "a 2x, doit repartir exactement a due_2x");

        // 2) Pause en Rejoining + petits pas jusqu'a 0 ms + reprise : repart immediatement.
        let mut play_pause = make_play_with_scripted_audio(ScriptedAudio { blocks: 4, ..Default::default() });
        play_pause.resume_target_us = 0;
        play_pause.audio_delay_us = 2_000_000;
        play_pause.speed_mute.seek_with_delay(100, 0, false, play_pause.audio.as_mut(), 2_000_000).expect("seek");
        play_pause.request_pause();
        for _ in 0..40 {
            play_pause.adjust_audio_delay(-50, &sink, 7);
        }
        assert_eq!(play_pause.audio_delay_us, 0);
        play_pause.audio.as_mut().expect("audio").calls.clear();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        play_pause.request_resume(&mut renderer).expect("resume");
        assert!(!play_pause.speed_mute.is_silent(), "apres pause + retour a 0 ms, plus rien a attendre");
        assert_eq!(
            play_pause.audio.as_ref().expect("audio").calls,
            vec!["pause false".to_string()],
            "reprise doit relancer le son immediatement"
        );

        // 2b) Pause en Rejoining + petits pas partiels (+1500 ms) + reprise : reste en attente jusqu'a 1,5 s.
        let mut play_pause_partial = make_play_with_scripted_audio(ScriptedAudio { blocks: 4, ..Default::default() });
        play_pause_partial.resume_target_us = 0;
        play_pause_partial.audio_delay_us = 2_000_000;
        play_pause_partial
            .speed_mute
            .seek_with_delay(100, 0, false, play_pause_partial.audio.as_mut(), 2_000_000)
            .expect("seek");
        play_pause_partial.request_pause();
        for _ in 0..10 {
            play_pause_partial.adjust_audio_delay(-50, &sink, 7);
        }
        assert_eq!(play_pause_partial.audio_delay_us, 1_500_000);
        play_pause_partial.request_resume(&mut renderer).expect("resume");
        assert!(play_pause_partial.speed_mute.is_silent(), "reste en attente apres reprise tant que < 1,5 s");
        let due_1500 = 1_500_000 - crate::audio_sync::OUTPUT_START_US;
        play_pause_partial.speed_mute.rejoin(
            due_1500 - 1,
            play_pause_partial.audio.as_mut(),
            &mut play_pause_partial.audio_sync,
        );
        assert!(play_pause_partial.speed_mute.is_silent());
        play_pause_partial.speed_mute.rejoin(
            due_1500,
            play_pause_partial.audio.as_mut(),
            &mut play_pause_partial.audio_sync,
        );
        assert!(!play_pause_partial.speed_mute.is_silent());

        // 2c) Saut apres petits pas en Rejoining : utilise le nouveau decalage (+1500 ms) pour la nouvelle attente.
        play_pause_partial
            .speed_mute
            .seek_with_delay(100, 500_000, false, play_pause_partial.audio.as_mut(), play_pause_partial.audio_delay_us)
            .expect("seek");
        assert!(play_pause_partial.speed_mute.is_silent());
        play_pause_partial.speed_mute.rejoin(
            due_1500 - 1,
            play_pause_partial.audio.as_mut(),
            &mut play_pause_partial.audio_sync,
        );
        assert!(play_pause_partial.speed_mute.is_silent());
        play_pause_partial.speed_mute.rejoin(
            due_1500,
            play_pause_partial.audio.as_mut(),
            &mut play_pause_partial.audio_sync,
        );
        assert!(!play_pause_partial.speed_mute.is_silent());

        // 3) Relance past_damage (floor_us) + petit pas : due_us avance sans reculer sur le paquet bloquant.
        let mut play_relaunch = make_play_with_scripted_audio(ScriptedAudio { blocks: 4, ..Default::default() });
        play_relaunch.resume_target_us = 10_000_000;
        play_relaunch.audio_delay_us = 0;
        let at = play_relaunch.speed_mute.lead_with_delay(100, 10_000_000, Some(10_600_000), 0);
        assert_eq!(at, 10_600_000);
        play_relaunch.audio.as_mut().expect("audio").calls.clear();
        play_relaunch.adjust_audio_delay(100, &sink, 7);
        assert!(
            play_relaunch.audio.as_ref().expect("audio").calls.is_empty(),
            "past_damage ne doit pas reculer ni reseeker si at_us + delay >= video_pos"
        );
        let due_relaunch = 10_700_000 - crate::audio_sync::OUTPUT_START_US;
        play_relaunch.speed_mute.rejoin(due_relaunch - 1, play_relaunch.audio.as_mut(), &mut play_relaunch.audio_sync);
        assert!(play_relaunch.speed_mute.is_silent());
        play_relaunch.speed_mute.rejoin(due_relaunch, play_relaunch.audio.as_mut(), &mut play_relaunch.audio_sync);
        assert!(!play_relaunch.speed_mute.is_silent());
    }

    /// Point 1 : saut a 0 avec +2000 ms, puis 10x +100 ms -> repart selon +3000 ms ; meme essai avec 10x -100 ms -> +1000 ms.
    #[test]
    fn given_rejoining_audio_when_10_steps_of_100ms_each_way_then_due_updates_to_3000ms_and_1000ms() {
        let sink: Sink = Box::new(|_| {});

        // +2000 ms puis 10 fois +100 ms => +3000 ms.
        let mut play = make_play_with_scripted_audio(ScriptedAudio { blocks: 4, ..Default::default() });
        play.resume_target_us = 0;
        play.audio_delay_us = 2_000_000;
        play.speed_mute.seek_with_delay(100, 0, false, play.audio.as_mut(), 2_000_000).expect("seek");
        for _ in 0..10 {
            play.adjust_audio_delay(100, &sink, 7);
        }
        assert_eq!(play.audio_delay_us, 3_000_000);
        let due_3000 = 3_000_000 - crate::audio_sync::OUTPUT_START_US;
        play.speed_mute.rejoin(due_3000 - 1, play.audio.as_mut(), &mut play.audio_sync);
        assert!(play.speed_mute.is_silent(), "ne doit pas repartir avant +3000 ms");
        play.speed_mute.rejoin(due_3000, play.audio.as_mut(), &mut play.audio_sync);
        assert!(!play.speed_mute.is_silent(), "doit repartir exactement selon +3000 ms");

        // +2000 ms puis 10 fois -100 ms => +1000 ms.
        let mut play2 = make_play_with_scripted_audio(ScriptedAudio { blocks: 4, ..Default::default() });
        play2.resume_target_us = 0;
        play2.audio_delay_us = 2_000_000;
        play2.speed_mute.seek_with_delay(100, 0, false, play2.audio.as_mut(), 2_000_000).expect("seek");
        for _ in 0..10 {
            play2.adjust_audio_delay(-100, &sink, 7);
        }
        assert_eq!(play2.audio_delay_us, 1_000_000);
        let due_1000 = 1_000_000 - crate::audio_sync::OUTPUT_START_US;
        play2.speed_mute.rejoin(due_1000 - 1, play2.audio.as_mut(), &mut play2.audio_sync);
        assert!(play2.speed_mute.is_silent(), "ne doit pas repartir avant +1000 ms");
        play2.speed_mute.rejoin(due_1000, play2.audio.as_mut(), &mut play2.audio_sync);
        assert!(!play2.speed_mute.is_silent(), "doit repartir exactement selon +1000 ms");
    }

    /// Point 2 : `begin_switch` et le repli d'ouverture `retry.next` doivent soustraire `audio_delay_us`
    /// a `resume_target_us` pour conserver le decalage.
    #[test]
    fn given_positive_delay_when_switching_track_or_retrying_open_then_audio_target_subtracts_delay() {
        let (sink, _events) = test_sink();

        // 1) begin_switch : select_track_at recoit resume_target_us - audio_delay_us.
        let mut play = make_play_with_scripted_audio(ScriptedAudio { position: None, blocks: 4, ..Default::default() });
        play.resume_target_us = 10_000_000;
        play.audio_delay_us = 2_000_000;
        play.audio_tracks = AudioTracks::from_probe(&[
            audio_info(Codec::Flac, true, 2, "Piste 1"),
            audio_info(Codec::Flac, false, 2, "Piste 2"),
        ]);
        play.request_next_audio_track(&sink, 7);
        assert_eq!(
            play.audio.as_ref().expect("audio").shown,
            vec![8_000_000],
            "begin_switch doit passer resume_target_us - audio_delay_us"
        );

        // 2) Repli d'ouverture (retry.next) : la piste suivante demarre a resume_target_us - audio_delay_us.
        let starts = Arc::new(Mutex::new(Vec::new()));
        let mut play_retry = play_with_retry(&[7], false, Arc::clone(&starts));
        play_retry.resume_target_us = 10_000_000;
        play_retry.audio_delay_us = 2_000_000;
        play_retry.poll_audio(&sink, 1);
        let started = starts.lock().expect("starts").clone();
        assert_eq!(started.len(), 1);
        assert_eq!(started[0].start_us, 8_000_000, "retry.next doit demarrer a resume_target_us - audio_delay_us");
    }

    /// Point 3 : avec +2 s, la fin du son est jouee avant `Event::Ended` ; sur une video plus courte que le decalage,
    /// aucun son ne repart apres la fin.
    #[test]
    fn given_positive_delay_at_video_end_when_audio_playing_then_ended_waits_and_short_video_stays_silent() {
        let (sink, events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };

        // 1) Video terminee (eos + queue vide) avec +2 s et son encore en cours : Ended attend clock_finished().
        let mut play = make_play_with_scripted_audio(ScriptedAudio {
            position: Some(8_000_000),
            blocks: 4,
            finished: false,
            ..Default::default()
        });
        play.audio_delay_us = 2_000_000;
        play.eos = true;
        play.present(&mut renderer, &sink, 1, Instant::now()).expect("present 1");
        assert!(
            !events.lock().expect("ev").contains(&Event::Ended),
            "Event::Ended ne doit pas couper le son restant avec decalage positif"
        );
        play.audio.as_mut().expect("audio").finished = true;
        play.present(&mut renderer, &sink, 1, Instant::now()).expect("present 2");
        assert!(
            events.lock().expect("ev").contains(&Event::Ended),
            "Event::Ended doit etre emis des que le son a fini"
        );

        // 2) Video plus courte que le decalage (+2 s) : le son en Rejoining ne repart pas apres la fin.
        let (sink2, events2) = test_sink();
        let mut play_short = make_play_with_scripted_audio(ScriptedAudio { blocks: 4, ..Default::default() });
        play_short.resume_target_us = 1_000_000;
        play_short.audio_delay_us = 2_000_000;
        play_short.speed_mute.seek_with_delay(100, 0, false, play_short.audio.as_mut(), 2_000_000).expect("seek");
        play_short.audio.as_mut().expect("audio").calls.clear();
        play_short.eos = true;
        play_short.present(&mut renderer, &sink2, 1, Instant::now()).expect("present short");
        assert!(
            play_short.speed_mute.is_silent(),
            "sur video plus courte que le decalage, le son ne doit pas repartir apres la fin"
        );
        assert!(
            !play_short.audio.as_ref().expect("audio").calls.contains(&"pause false".to_owned()),
            "aucun pause false apres la fin"
        );
        assert!(events2.lock().expect("ev").contains(&Event::Ended), "Event::Ended est emis sans blocage");
    }

    /// Point 5 : 4975 + 50 -> 5000 (et -4975 - 50 -> -5000) doit signaler `bounded: true` tout de suite.
    #[test]
    fn given_delay_4975ms_when_adjusted_by_plus_50ms_then_bounded_is_true_immediately() {
        let (sink, events) = test_sink();
        let mut play = make_play_with_scripted_audio(ScriptedAudio { blocks: 4, ..Default::default() });

        play.audio_delay_us = 4_975_000;
        play.adjust_audio_delay(50, &sink, 7);
        assert_eq!(play.audio_delay_us, 5_000_000);

        play.audio_delay_us = -4_975_000;
        play.adjust_audio_delay(-50, &sink, 7);
        assert_eq!(play.audio_delay_us, -5_000_000);

        let emitted: Vec<_> = events
            .lock()
            .expect("ev")
            .iter()
            .filter_map(|e| match e {
                Event::AudioDelay { ms, bounded, .. } => Some((*ms, *bounded)),
                _ => None,
            })
            .collect();
        assert_eq!(emitted, [(5000, true), (-5000, true)]);
    }

    /// Point 7 : pas a pas en pause qui franchit le decalage positif puis reprise -> le son repart a `pos - delay`,
    /// pas a 0.
    #[test]
    fn given_step_in_pause_crossing_positive_delay_when_resumed_then_audio_starts_at_pos_minus_delay() {
        let (sink, _events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        let mut play = make_play_with_scripted_audio(ScriptedAudio { blocks: 4, ..Default::default() });
        play.resume_target_us = 0;
        play.audio_delay_us = 2_000_000;
        play.speed_mute.seek_with_delay(100, 0, false, play.audio.as_mut(), 2_000_000).expect("seek");
        play.request_pause();

        // Pas a pas en pause qui franchit le decalage de +2000 ms (image a 2,5 s).
        play.queue.push_back(Frame { slot: 0, pts_us: 2_500_000, fence_val: 1 });
        play.pending_steps = 1;
        play.present(&mut renderer, &sink, 1, Instant::now()).expect("step 1");
        assert_eq!(play.resume_target_us, 2_500_000);

        // Reprise (cas sans seek decodeur, ex. child_stepping == false) : le son doit sauter a 2,5 s - 2,0 s = 0,5 s.
        play.audio.as_mut().expect("audio").calls.clear();
        play.request_resume(&mut renderer).expect("resume");
        assert!(!play.speed_mute.is_silent(), "apres franchissement du decalage, plus en Rejoining");
        assert_eq!(
            play.audio.as_ref().expect("audio").seek_target,
            Some(500_000),
            "le son doit repartir a pos - delay (500_000), pas a 0"
        );
        assert_eq!(play.audio.as_ref().expect("audio").calls.last().map(String::as_str), Some("pause false"));
    }

    /// Boucle A-B et boucle de fichier avec decalage audio/video :
    /// - Boucle A-B (retour a A >= delay) : le son saute a A - delay et conserve le decalage.
    /// - Boucle A-B (retour a A < delay) : le son saute a 0 et attend en Rejoining jusqu'a delay.
    /// - Boucle de fichier avec +2 s : attend la fin du son avant Ended, puis le retour a 0 remet en Rejoining.
    #[test]
    fn given_ab_loop_and_file_loop_with_positive_delay_then_delay_and_tail_are_preserved() {
        let (sink, events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };

        // 1) Boucle A-B : retour a A = 2 s avec +500 ms -> son a 1,5 s et horloge video a 2 s.
        let mut play_ab = make_play_with_scripted_audio(ScriptedAudio { blocks: 4, ..Default::default() });
        play_ab.audio_delay_us = 500_000;
        play_ab
            .speed_mute
            .seek_with_delay(100, 2_000_000, false, play_ab.audio.as_mut(), play_ab.audio_delay_us)
            .expect("seek A");
        assert_eq!(play_ab.audio_delay_us, 500_000);
        assert_eq!(play_ab.audio.as_ref().expect("audio").seek_target, Some(1_500_000));
        assert!(!play_ab.speed_mute.is_silent());
        play_ab.audio.as_mut().expect("audio").position = Some(1_500_000);
        assert_eq!(play_ab.audio_master_clock_us(0), Some(2_000_000));

        // Boucle A-B avec A = 200 ms < delay (+500 ms) : le son saute a 0 et attend 500 ms.
        play_ab
            .speed_mute
            .seek_with_delay(100, 200_000, false, play_ab.audio.as_mut(), play_ab.audio_delay_us)
            .expect("seek A court");
        assert_eq!(play_ab.audio.as_ref().expect("audio").seek_target, Some(0));
        assert!(play_ab.speed_mute.is_rejoining());

        // 2) Boucle de fichier avec +2 s : la fin du son joue avant Ended, puis le retour a 0 remet en Rejoining.
        let mut play_loop = make_play_with_scripted_audio(ScriptedAudio {
            position: Some(8_000_000),
            blocks: 4,
            finished: false,
            ..Default::default()
        });
        play_loop.audio_delay_us = 2_000_000;
        play_loop.eos = true;
        play_loop.present(&mut renderer, &sink, 1, Instant::now()).expect("present avant fin son");
        assert!(!events.lock().expect("ev").contains(&Event::Ended), "fin de son jouee avant la boucle");
        play_loop.audio.as_mut().expect("audio").finished = true;
        play_loop.present(&mut renderer, &sink, 1, Instant::now()).expect("present apres fin son");
        assert!(events.lock().expect("ev").contains(&Event::Ended), "Ended declenche la boucle de fichier");

        // Retour a 0 (comme begin_seek de la boucle) : conserve +2 s et attend en Rejoining a 0.
        play_loop
            .speed_mute
            .seek_with_delay(100, 0, false, play_loop.audio.as_mut(), play_loop.audio_delay_us)
            .expect("seek boucle 0");
        assert_eq!(play_loop.audio_delay_us, 2_000_000);
        assert_eq!(play_loop.audio.as_ref().expect("audio").seek_target, Some(0));
        assert!(play_loop.speed_mute.is_rejoining());
        let due_2s = 2_000_000 - crate::audio_sync::OUTPUT_START_US;
        play_loop.speed_mute.rejoin(due_2s - 1, play_loop.audio.as_mut(), &mut play_loop.audio_sync);
        assert!(play_loop.speed_mute.is_silent());
        play_loop.speed_mute.rejoin(due_2s, play_loop.audio.as_mut(), &mut play_loop.audio_sync);
        assert!(!play_loop.speed_mute.is_silent());
    }

    /// Cas 1 : piste audio plus longue que la video (+50 ms) -> Ended part des que le son rattrape la fin video
    /// (ou que D s'est ecoule), sans attendre le reste de la piste audio.
    #[test]
    fn given_audio_longer_than_video_and_positive_delay_when_audio_catches_video_end_then_ended_is_emitted() {
        let (sink, events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        let mut play = make_play_with_scripted_audio(ScriptedAudio {
            position: Some(9_950_000),
            blocks: 4,
            finished: false,
            ..Default::default()
        });
        play.last_shown_pts = Some(10_000_000);
        play.resume_target_us = 10_000_000;
        play.audio_delay_us = 50_000;
        play.eos = true;

        play.present_at(&mut renderer, &sink, 1, 10_000_000).expect("present 1");
        assert!(!events.lock().expect("ev").contains(&Event::Ended), "attend le rattrapage des 50 ms");

        // Le son atteint la fin de la video alors que la piste audio continue bien au-dela (`finished == false`).
        play.audio.as_mut().expect("audio").position = Some(10_000_000);
        play.present_at(&mut renderer, &sink, 1, 10_030_000).expect("present 2");
        assert!(
            events.lock().expect("ev").contains(&Event::Ended),
            "Event::Ended doit partir sans attendre le reste de la piste audio plus longue"
        );
    }

    /// Cas 2 : peripherique audio perdu pendant la fin (horloge indisponible) -> Ended part quand D s'est ecoule.
    #[test]
    fn given_audio_device_lost_during_tail_when_delay_elapses_then_ended_is_emitted() {
        let (sink, events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        let mut play = make_play_with_scripted_audio(ScriptedAudio {
            position: None,
            blocks: 4,
            finished: false,
            ..Default::default()
        });
        play.last_shown_pts = Some(10_000_000);
        play.resume_target_us = 10_000_000;
        play.audio_delay_us = 500_000;
        play.eos = true;

        play.present_at(&mut renderer, &sink, 1, 10_000_000).expect("present 1");
        play.present_at(&mut renderer, &sink, 1, 10_499_999).expect("present 2");
        assert!(!events.lock().expect("ev").contains(&Event::Ended), "pas encore ecoule");

        play.present_at(&mut renderer, &sink, 1, 10_500_000).expect("present 3");
        assert!(
            events.lock().expect("ev").contains(&Event::Ended),
            "Event::Ended doit partir quand D (500 ms) s'est ecoule malgre la perte de l'horloge audio"
        );
    }

    /// Cas 3 : fils audio bloque (horloge figee) -> Ended part quand D s'est ecoule.
    #[test]
    fn given_audio_clock_stuck_during_tail_when_delay_elapses_then_ended_is_emitted() {
        let (sink, events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        let mut play = make_play_with_scripted_audio(ScriptedAudio {
            position: Some(9_500_000),
            blocks: 4,
            finished: false,
            ..Default::default()
        });
        play.last_shown_pts = Some(10_000_000);
        play.resume_target_us = 10_000_000;
        play.audio_delay_us = 500_000;
        play.eos = true;

        play.present_at(&mut renderer, &sink, 1, 10_000_000).expect("present 1");
        play.present_at(&mut renderer, &sink, 1, 10_499_999).expect("present 2");
        assert!(!events.lock().expect("ev").contains(&Event::Ended), "pas encore ecoule");

        play.present_at(&mut renderer, &sink, 1, 10_500_000).expect("present 3");
        assert!(
            events.lock().expect("ev").contains(&Event::Ended),
            "Event::Ended doit partir quand D s'est ecoule malgre un fils audio bloque"
        );
    }

    /// Cas 4 : vitesse 2x -> D en temps du film s'ecoule 2x plus vite en temps mural.
    #[test]
    fn given_double_speed_during_tail_when_half_wall_delay_elapses_then_ended_is_emitted() {
        let (sink, events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        let mut play = make_play_with_scripted_audio(ScriptedAudio {
            position: Some(8_000_000),
            blocks: 4,
            finished: false,
            rate: Some(200),
            ..Default::default()
        });
        play.requested_rate = 200;
        play.pacer.set_rate_percent(200);
        play.last_shown_pts = Some(10_000_000);
        play.resume_target_us = 10_000_000;
        play.audio_delay_us = 2_000_000;
        play.eos = true;

        play.present_at(&mut renderer, &sink, 1, 10_000_000).expect("present 1");
        play.present_at(&mut renderer, &sink, 1, 10_999_000).expect("present 2");
        assert!(!events.lock().expect("ev").contains(&Event::Ended), "1998 ms film < 2000 ms");

        play.present_at(&mut renderer, &sink, 1, 11_000_000).expect("present 3");
        assert!(
            events.lock().expect("ev").contains(&Event::Ended),
            "a 2x, 1000 ms mural = 2000 ms film : Event::Ended doit partir"
        );
    }

    /// Cas 5 : pause pendant la fin -> le temps passe en pause ne compte pas, puis le reliquat s'ecoule a la reprise.
    #[test]
    fn given_pause_during_tail_then_paused_time_does_not_count_toward_delay() {
        let (sink, events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        let mut play = make_play_with_scripted_audio(ScriptedAudio {
            position: Some(9_000_000),
            blocks: 4,
            finished: false,
            ..Default::default()
        });
        play.last_shown_pts = Some(10_000_000);
        play.resume_target_us = 10_000_000;
        play.audio_delay_us = 1_000_000;
        play.eos = true;

        // 400 ms de lecture ecoules.
        play.present_at(&mut renderer, &sink, 1, 10_000_000).expect("present 1");
        play.present_at(&mut renderer, &sink, 1, 10_400_000).expect("present 2");
        assert!(!events.lock().expect("ev").contains(&Event::Ended));

        // Pause de plusieurs secondes : ne compte pas.
        play.request_pause();
        play.present_at(&mut renderer, &sink, 1, 15_000_000).expect("present en pause");
        assert!(!events.lock().expect("ev").contains(&Event::Ended), "aucun Ended pendant la pause");

        // Reprise a t = 20 s : il reste 600 ms a ecouler.
        play.request_resume(&mut renderer).expect("reprise");
        play.present_at(&mut renderer, &sink, 1, 20_000_000).expect("present reprise");
        play.present_at(&mut renderer, &sink, 1, 20_599_000).expect("present reliquat -1 ms");
        assert!(!events.lock().expect("ev").contains(&Event::Ended), "il reste 1 ms apres la reprise");

        play.present_at(&mut renderer, &sink, 1, 20_600_000).expect("present reliquat atteint");
        assert!(
            events.lock().expect("ev").contains(&Event::Ended),
            "Event::Ended doit partir une fois le reliquat ecoule apres la reprise"
        );
    }

    /// Cas 6 : boucle de fichier avec decalage positif et piste audio plus longue que la video.
    #[test]
    fn given_file_loop_with_positive_delay_and_longer_audio_then_each_pass_ends_and_resets_tail() {
        let (sink, events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        let mut play = make_play_with_scripted_audio(ScriptedAudio {
            position: Some(9_500_000),
            blocks: 4,
            finished: false,
            ..Default::default()
        });
        play.last_shown_pts = Some(10_000_000);
        play.resume_target_us = 10_000_000;
        play.audio_delay_us = 500_000;
        play.eos = true;

        // Tour 1 : la piste audio est plus longue (`finished == false`), mais l'horloge atteint 10 s -> Ended #1.
        play.present_at(&mut renderer, &sink, 1, 10_000_000).expect("tour 1 avant");
        assert_eq!(events.lock().expect("ev").iter().filter(|e| **e == Event::Ended).count(), 0);
        play.audio.as_mut().expect("audio").position = Some(10_000_000);
        play.present_at(&mut renderer, &sink, 1, 10_500_000).expect("tour 1 fin");
        assert_eq!(events.lock().expect("ev").iter().filter(|e| **e == Event::Ended).count(), 1);

        // Boucle au debut (seek 0) : audio_tail est reinitialise, audio_delay_us est conserve.
        play.begin_seek(0, &mut renderer).expect("seek boucle 0");
        assert_eq!(play.audio_delay_us, 500_000);
        assert!(play.speed_mute.is_rejoining());

        // Reprise du son au franchissement de +500 ms, puis nouvelle fin video a 10 s avec piste audio toujours longue.
        play.seeking = false;
        play.speed_mute.rejoin(500_000, play.audio.as_mut(), &mut play.audio_sync);
        assert!(!play.speed_mute.is_silent());
        play.audio.as_mut().expect("audio").position = Some(9_500_000);
        play.last_shown_pts = Some(10_000_000);
        play.resume_target_us = 10_000_000;
        play.eos = true;

        // Le budget de fin a bien ete remis a zero pour le tour 2.
        play.present_at(&mut renderer, &sink, 1, 20_000_000).expect("tour 2 debut fin");
        play.present_at(&mut renderer, &sink, 1, 20_499_000).expect("tour 2 avant fin");
        assert_eq!(events.lock().expect("ev").iter().filter(|e| **e == Event::Ended).count(), 1);

        play.present_at(&mut renderer, &sink, 1, 20_500_000).expect("tour 2 fin");
        assert_eq!(events.lock().expect("ev").iter().filter(|e| **e == Event::Ended).count(), 2);
    }

    /// Point 2 : avec un petit decalage positif, un son prepare dont l'echeance est atteinte avant/a la fin video
    /// repart normalement a l'EOS ; seule une video plus courte que le decalage (ou une echeance au-dela de la fin)
    /// reste muette.
    #[test]
    fn given_small_positive_delay_near_end_when_rejoin_due_before_video_end_then_sound_resumes_else_stays_silent() {
        let (sink, events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };

        // 1) Petit decalage +100 ms + changement de vitesse dans la derniere seconde (a 9,5 s sur une video de 10 s) :
        //    echeance de reprise = 9,5 s + 400 ms - 80 ms = 9,82 s <= 10 s -> le son prepare repart a l'EOS.
        let mut play = make_play_with_scripted_audio(ScriptedAudio {
            position: Some(9_400_000),
            blocks: 4,
            rate: Some(150),
            ..Default::default()
        });
        play.audio_delay_us = 100_000;
        play.last_shown_pts = Some(9_500_000);
        play.resume_target_us = 9_500_000;
        play.set_rate(100, &sink, 1);
        assert!(play.speed_mute.is_rejoining(), "le changement de vitesse prepare le son en Rejoining");
        play.audio.as_mut().expect("audio").calls.clear();

        // La derniere image (10 s) passe et EOS arrive.
        play.last_shown_pts = Some(10_000_000);
        play.resume_target_us = 10_000_000;
        play.eos = true;
        play.present_at(&mut renderer, &sink, 1, 10_000_000).expect("present eos");
        assert!(
            !play.speed_mute.is_silent(),
            "le son prepare dont l'echeance (9,82 s) precede la fin video (10 s) doit repartir"
        );
        assert!(
            play.audio.as_ref().expect("audio").calls.contains(&"pause false".to_owned()),
            "le fils audio doit etre relance (pause false)"
        );

        // 2) Video plus courte que le decalage (50 ms < +100 ms, alors meme que due_us = 20 ms) : reste muette.
        let (sink_short, events_short) = test_sink();
        let mut play_short = make_play_with_scripted_audio(ScriptedAudio { blocks: 4, ..Default::default() });
        play_short.audio_delay_us = 100_000;
        play_short.speed_mute.seek_with_delay(100, 0, false, play_short.audio.as_mut(), 100_000).expect("seek");
        play_short.audio.as_mut().expect("audio").calls.clear();
        play_short.last_shown_pts = Some(50_000);
        play_short.resume_target_us = 50_000;
        play_short.eos = true;
        play_short.present_at(&mut renderer, &sink_short, 1, 50_000).expect("present short");
        assert!(play_short.speed_mute.is_silent(), "une video plus courte que le decalage reste muette");
        assert!(
            !play_short.audio.as_ref().expect("audio").calls.contains(&"pause false".to_owned()),
            "aucun pause false sur video plus courte que le decalage"
        );
        assert!(events_short.lock().expect("ev").contains(&Event::Ended));

        // 3) Echeance de reprise au-dela de la fin video (changement de vitesse a 9,8 s -> due_us = 10,12 s > 10 s) :
        //    reste muet et emet Ended.
        let (sink_late, events_late) = test_sink();
        let mut play_late = make_play_with_scripted_audio(ScriptedAudio {
            position: Some(9_700_000),
            blocks: 4,
            rate: Some(150),
            ..Default::default()
        });
        play_late.audio_delay_us = 100_000;
        play_late.last_shown_pts = Some(9_800_000);
        play_late.resume_target_us = 9_800_000;
        play_late.set_rate(100, &sink_late, 1);
        play_late.audio.as_mut().expect("audio").calls.clear();
        play_late.last_shown_pts = Some(10_000_000);
        play_late.resume_target_us = 10_000_000;
        play_late.eos = true;
        play_late.present_at(&mut renderer, &sink_late, 1, 10_000_000).expect("present late");
        assert!(play_late.speed_mute.is_silent(), "echeance au-dela de la fin video -> reste muet");
        assert!(events_late.lock().expect("ev").contains(&Event::Ended));
        let _ = events;
    }

    /// Relecture 2 - Point 1 : `request_resume` ne doit pas appeler `hold_sound()` (et donc pas de saut audio)
    /// a 0 ms ni quand `held_after_end` est actif.
    #[test]
    fn given_resume_at_zero_delay_or_held_after_end_when_rejoining_then_hold_sound_is_not_called() {
        let mut renderer = SimpleRenderer { shown: Vec::new() };

        // 1) A 0 ms : comme `main`, `request_resume` ne rappelle pas `hold_sound()` ni `seek`.
        let mut play_zero = make_play_with_scripted_audio(ScriptedAudio { blocks: 4, ..Default::default() });
        play_zero.audio_delay_us = 0;
        play_zero.resume_target_us = 2_000_000;
        play_zero.speed_mute.lead_with_delay(100, 2_000_000, None, 0);
        play_zero.paused = true;
        play_zero.audio.as_mut().expect("audio").calls.clear();
        play_zero.request_resume(&mut renderer).expect("resume 0 ms");
        assert!(
            play_zero.speed_mute.is_rejoining(),
            "a 0 ms, request_resume ne doit pas quitter Rejoining via hold_sound"
        );
        assert!(
            !play_zero.audio.as_ref().expect("audio").calls.iter().any(|c| c.starts_with("saut ")),
            "a 0 ms, request_resume ne doit pas lancer de saut audio : {:?}",
            play_zero.audio.as_ref().expect("audio").calls
        );

        // 2) Avec `held_after_end = true` et decalage positif : aucun saut sur image figee.
        let mut play_held = make_play_with_scripted_audio(ScriptedAudio { blocks: 4, ..Default::default() });
        play_held.audio_delay_us = 2_000_000;
        play_held.resume_target_us = 5_000_000;
        play_held.held_after_end = true;
        play_held.speed_mute.seek_with_delay(100, 0, false, play_held.audio.as_mut(), 2_000_000).expect("seek");
        play_held.paused = true;
        play_held.audio.as_mut().expect("audio").calls.clear();
        play_held.request_resume(&mut renderer).expect("resume held_after_end");
        assert!(
            !play_held.audio.as_ref().expect("audio").calls.iter().any(|c| c.starts_with("saut ")),
            "avec held_after_end, request_resume ne doit pas sauter le son : {:?}",
            play_held.audio.as_ref().expect("audio").calls
        );
        assert!(
            !play_held.audio.as_ref().expect("audio").calls.contains(&"pause false".to_owned()),
            "avec held_after_end, le son reste en pause"
        );
    }

    /// Relecture 2 - Point 4 : apres un saut au-dela de la fin de la piste audio (`has_ended == true`,
    /// `clock_finished == false`, `blocks_received > 0`), `Event::Ended` part quand `D` s'est ecoule sans blocage.
    #[test]
    fn given_seek_past_audio_end_with_nonzero_blocks_and_positive_delay_when_delay_elapses_then_ended_is_emitted() {
        let (sink, events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        let mut play = make_play_with_scripted_audio(ScriptedAudio {
            position: None,
            blocks: 4,
            ended: true,
            finished: false,
            ..Default::default()
        });
        play.last_shown_pts = Some(10_000_000);
        play.resume_target_us = 10_000_000;
        play.audio_delay_us = 500_000;
        play.eos = true;

        play.present_at(&mut renderer, &sink, 1, 10_000_000).expect("present 1");
        play.present_at(&mut renderer, &sink, 1, 10_499_999).expect("present 2");
        assert!(!events.lock().expect("ev").contains(&Event::Ended), "avant D");

        play.present_at(&mut renderer, &sink, 1, 10_500_000).expect("present 3");
        assert!(
            events.lock().expect("ev").contains(&Event::Ended),
            "Event::Ended doit partir a D meme si has_ended=true avec blocks_received>0 et clock_finished=false"
        );
    }

    /// Relecture 3 - Point 1 : apres `Ended` et recyclage du decodeur, si la fin revient sans image presentee
    /// (image en retard abandonnee avant `Eos` avec `seeking == false`), `seek_in_progress()` redevient faux
    /// et `Ended` n'est pas renvoye (a decalage 0 comme avec un decalage positif).
    fn assert_recycle_after_ended_clears_seek_in_progress_without_resending_ended(audio_delay_us: i64) {
        let (sink, events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        let mut play = make_play_with_scripted_audio(ScriptedAudio {
            position: Some(10_000_000),
            blocks: 4,
            ..Default::default()
        });
        play.audio_delay_us = audio_delay_us;
        play.last_shown_pts = Some(10_000_000);
        play.resume_target_us = 10_000_000;
        play.eos = true;

        play.present_at(&mut renderer, &sink, 1, 10_000_000).expect("present initial end");
        assert_eq!(*events.lock().expect("ev"), vec![Event::Ended]);
        events.lock().expect("ev").clear();

        play.paused = true;
        assert!(!play.seek_in_progress(), "avant recyclage");
        play.recycle_with(ScriptedChild::default());
        assert!(play.seek_in_progress(), "juste apres recyclage");

        // PoolInit puis une image (qui efface `seeking`) puis Eos (qui saute le bloc `if self.seeking`),
        // puis l'image en retard est abandonnee sans etre presentee (`Decision::Drop`).
        let pool = PoolInit {
            epoch: 1,
            luid: 1,
            width: 640,
            height: 360,
            matrix: utsushi_ipc::ColorMatrix::Bt709,
            full_range: false,
            pixel_format: utsushi_ipc::PixelFormat::Nv12,
            sar: None,
            rotation: utsushi_ipc::Rotation::Deg0,
            handles: vec![2, 3],
            fence: 1,
            decoder: "fake".into(),
        };
        play.on_message(Message::PoolInit(pool), &mut renderer, &sink, 1).expect("PoolInit");
        play.on_message(
            Message::FrameReady { epoch: 1, slot: 0, fence_val: 1, pts_us: 9_000_000 },
            &mut renderer,
            &sink,
            1,
        )
        .expect("FrameReady");
        play.on_message(Message::Eos { epoch: 1 }, &mut renderer, &sink, 1).expect("Eos");
        play.paused = false;
        play.present_at(&mut renderer, &sink, 1, 10_000_000).expect("present after recycle");

        assert!(renderer.shown.is_empty(), "aucune image ne doit avoir ete presentee");
        assert!(play.queue.is_empty(), "la file doit etre vide apres abandon de l'image");
        assert!(
            !play.seek_in_progress(),
            "seek_in_progress() doit redevenir faux apres la fin sans image presentee (delay={audio_delay_us})"
        );
        assert!(events.lock().expect("ev").is_empty(), "Event::Ended ne doit pas etre renvoye");
    }

    #[test]
    fn given_ended_zero_delay_when_recycled_and_eos_returns_without_present_then_seek_in_progress_clears() {
        assert_recycle_after_ended_clears_seek_in_progress_without_resending_ended(0);
    }

    #[test]
    fn given_ended_positive_delay_when_recycled_and_eos_returns_without_present_then_seek_in_progress_clears() {
        assert_recycle_after_ended_clears_seek_in_progress_without_resending_ended(500_000);
    }

    #[test]
    fn son_pr3_ended_part_exactement_une_fois_avec_decalage_positif_et_queue_limiteur() {
        // Point 3 : avec un décalage positif (+200 ms) et une queue du limiteur (~3 ms) vidangée en fin
        // de fichier, `Ended` attend `clock_finished` et part exactement une seule fois.
        let (sink, events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        let mut play = make_play_with_scripted_audio(ScriptedAudio {
            position: Some(9_997_000),
            blocks: 10,
            ended: true,
            finished: false,
            ..Default::default()
        });
        play.last_shown_pts = Some(10_000_000);
        play.resume_target_us = 10_000_000;
        play.audio_delay_us = 200_000;
        play.eos = true;

        // Tant que le limiteur vidange ses dernières trames (clock_finished == false), Ended ne part pas.
        play.present_at(&mut renderer, &sink, 1, 10_000_000).expect("present 1");
        play.present_at(&mut renderer, &sink, 1, 10_003_146).expect("present 2");
        assert_eq!(events.lock().unwrap().iter().filter(|e| matches!(e, Event::Ended)).count(), 0);

        // Une fois la queue du limiteur jouée (clock_finished == true), Ended part exactement une fois.
        if let Some(audio) = play.audio.as_mut() {
            audio.finished = true;
        }
        play.present_at(&mut renderer, &sink, 1, 10_004_000).expect("present 3");
        play.present_at(&mut renderer, &sink, 1, 10_300_000).expect("present 4");
        assert_eq!(events.lock().unwrap().iter().filter(|e| matches!(e, Event::Ended)).count(), 1);
    }

    // --- Tests PR 5 : piste audio externe (CB1-CB7 + 5 cas du brief) ---

    struct TrackedAudioState {
        paused: bool,
        rate: i32,
        blocks: u64,
        ended: bool,
        finished: bool,
        stuck: bool,
        clock_us: Option<i64>,
        poll_err: Option<ErrorKind>,
        seeks: Vec<i64>,
        dropped: bool,
        processing: AudioProcessing,
        processing_at_first_poll: Option<AudioProcessing>,
        input_channels: u8,
    }

    struct TrackedAudio {
        state: Arc<Mutex<TrackedAudioState>>,
        live: Arc<std::sync::atomic::AtomicUsize>,
        exit_flag: Option<Arc<AtomicBool>>,
    }

    impl TrackedAudio {
        fn new(
            start: AudioStart,
            live: Arc<std::sync::atomic::AtomicUsize>,
            peak: &Arc<std::sync::atomic::AtomicUsize>,
        ) -> (Self, Arc<Mutex<TrackedAudioState>>) {
            let now = live.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
            peak.fetch_max(now, std::sync::atomic::Ordering::AcqRel);
            let state = Arc::new(Mutex::new(TrackedAudioState {
                paused: start.paused,
                rate: 100,
                blocks: 0,
                ended: false,
                finished: false,
                stuck: false,
                clock_us: Some(start.start_us),
                poll_err: None,
                seeks: Vec::new(),
                dropped: false,
                processing: AudioProcessing::default(),
                processing_at_first_poll: None,
                input_channels: 2,
            }));
            (Self { state: Arc::clone(&state), live, exit_flag: None }, state)
        }

        /// Comme [`Self::new`], mais l'arrêt au `Drop` est asynchrone : `live` reste incrémenté jusqu'à ce que le
        /// test appelle la fermeture réelle (`finish_async`).
        fn new_async(
            start: AudioStart,
            live: Arc<std::sync::atomic::AtomicUsize>,
            peak: &Arc<std::sync::atomic::AtomicUsize>,
        ) -> (Self, Arc<Mutex<TrackedAudioState>>, Arc<AtomicBool>) {
            let (mut audio, state) = Self::new(start, live, peak);
            let flag = Arc::new(AtomicBool::new(false));
            audio.exit_flag = Some(Arc::clone(&flag));
            (audio, state, flag)
        }
    }

    impl Drop for TrackedAudio {
        fn drop(&mut self) {
            self.state.lock().expect("state").dropped = true;
            if self.exit_flag.is_none() {
                self.live.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
            }
        }
    }

    impl AudioControl for TrackedAudio {
        fn set_paused(&mut self, paused: bool) {
            self.state.lock().expect("state").paused = paused;
        }
        fn seek(&mut self, target_us: i64) -> Result<(), ErrorKind> {
            let mut st = self.state.lock().expect("state");
            st.seeks.push(target_us);
            st.clock_us = Some(target_us);
            Ok(())
        }
        fn set_volume(&mut self, _percent: i32) {}
        fn set_processing(&mut self, processing: AudioProcessing) {
            self.state.lock().expect("state").processing = processing;
        }
        fn set_rate(&mut self, percent: i32) {
            self.state.lock().expect("state").rate = percent;
        }
        fn rate_percent(&self) -> i32 {
            self.state.lock().expect("state").rate
        }
        fn poll(&mut self, _file: &File) -> Result<(), ErrorKind> {
            let mut st = self.state.lock().expect("state");
            if st.processing_at_first_poll.is_none() {
                st.processing_at_first_poll = Some(st.processing);
            }
            if let Some(err) = st.poll_err.take() {
                return Err(err);
            }
            Ok(())
        }
        fn clock_position_us(&self) -> Option<i64> {
            self.state.lock().expect("state").clock_us
        }
        fn clock_finished(&self) -> bool {
            self.state.lock().expect("state").finished
        }
        fn blocks_received(&self) -> u64 {
            self.state.lock().expect("state").blocks
        }
        fn input_channels(&self) -> u8 {
            self.state.lock().expect("state").input_channels
        }
        fn has_ended(&self) -> bool {
            self.state.lock().expect("state").ended
        }
        fn decoder_stuck(&self) -> bool {
            self.state.lock().expect("state").stuck
        }
        fn exit_flag(&self) -> Option<Arc<AtomicBool>> {
            self.exit_flag.clone()
        }
    }

    fn dummy_ro_file(tag: &str) -> File {
        let dir = std::env::temp_dir().join(format!("ZZ-TEST-engine-ext-audio-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(format!("ZZ-TEST-{tag}.bin"));
        let _ = std::fs::write(&path, b"ZZ-TEST");
        File::open(&path).expect("fichier temporaire RO")
    }

    fn make_play_tracked(
        initial_audio: Option<TrackedAudio>,
        tracks: AudioTracks,
        spawner: ExternalAudioSpawner<TrackedAudio>,
    ) -> Play<ScriptedChild, DemuxChild, TrackedAudio> {
        Play {
            child: ScriptedChild::default(),
            container: Container::Mkv,
            video: test_video(),
            packet_channel: None,
            audio: initial_audio,
            audio_retry: None,
            audio_spawner: Some(spawner),
            external_audio: None,
            external_audio_active: false,
            pending_audio_swap: None,
            queued_audio_swap: None,
            stopping_audio: StoppingAudio::default(),
            audio_swap_timeout: EXTERNAL_AUDIO_OPEN_TIMEOUT,
            audio_tracks: tracks,
            pending_switch: None,
            relaunches: Relaunches::default(),
            held_after_end: false,
            audio_volume: 80,
            normalization_gain_db: 0.0,
            normalized_track: None,
            pending_measure: None,
            pending_audio_notice: None,
            demux_finished: false,
            _file: dummy_ro_file("video"),
            open_start_us: 0,
            from_intro: false,
            epoch: 1,
            duration_us: 30_000_000,
            queue: VecDeque::new(),
            pacer: Pacer::default(),
            requested_rate: 100,
            paused: false,
            eos: false,
            ended_sent: false,
            started: true,
            seek: SeekState::new(),
            seeking: false,
            seek_pending_present: false,
            show_one: false,
            pending_steps: 0,
            child_stepping: false,
            last_shown_pts: Some(5_000_000),
            last_position_sent: None,
            resume_target_us: 5_000_000,
            announce_position: false,
            confirmed_fence: 0,
            matrix: Some((640, 360, Matrix::Bt709, false)),
            sar: None,
            aspect: (16, 9),
            chapters: Vec::new(),
            audio_sync: AudioSyncState::default(),
            speed_mute: SpeedMute::default(),
            audio_delay_us: 0,
            audio_tail: AudioTail::default(),
            audio_processing: AudioProcessing::default(),
        }
    }

    fn internal_tracks_2() -> AudioTracks {
        let mut tracks = AudioTracks::from_probe(&[
            utsushi_ipc::TrackInfo {
                kind: utsushi_ipc::TrackKind::Audio,
                language: Some(*b"eng"),
                title: utsushi_ipc::Title::default(),
                codec: Codec::Aac,
                channels: 2,
                sample_rate: 48_000,
                default: true,
                track_id: 1,
                forced: false,
                hearing_impaired: false,
            },
            utsushi_ipc::TrackInfo {
                kind: utsushi_ipc::TrackKind::Audio,
                language: Some(*b"fra"),
                title: utsushi_ipc::Title::default(),
                codec: Codec::Flac,
                channels: 2,
                sample_rate: 48_000,
                default: false,
                track_id: 2,
                forced: false,
                hearing_impaired: false,
            },
        ]);
        tracks.set_active(0);
        tracks
    }

    type SpawnedLog = Arc<Mutex<Vec<(AudioStart, Arc<Mutex<TrackedAudioState>>)>>>;

    /// CB1 + Cas 1 + Cas 2 + Cas 3 (decalage conserve) + CB7 (jamais Event::AudioTrack pour externe) :
    /// L'ancien fils reste actif jusqu'au premier bloc valide du nouveau ; au plus 2 fils vivants ;
    /// le decalage AV est conserve en passant a la piste externe puis au retour vers une piste interne.
    #[test]
    fn given_external_audio_when_validated_then_old_stops_after_first_block_delay_is_kept_and_internal_return_works() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let spawned: SpawnedLog = Arc::default();

        let (initial, initial_st) = TrackedAudio::new(
            AudioStart { track_id: Some(1), start_us: 5_000_000, paused: false, volume: 80 },
            Arc::clone(&live),
            &peak,
        );
        initial_st.lock().unwrap().blocks = 10;

        let spawner: ExternalAudioSpawner<TrackedAudio> = {
            let live = Arc::clone(&live);
            let peak = Arc::clone(&peak);
            let spawned = Arc::clone(&spawned);
            Box::new(move |_file, start| {
                let (audio, st) = TrackedAudio::new(start, Arc::clone(&live), &peak);
                spawned.lock().unwrap().push((start, st));
                Ok(audio)
            })
        };

        let (sink, events) = test_sink();
        let mut play = make_play_tracked(Some(initial), internal_tracks_2(), spawner);
        play.audio_delay_us = 250_000; // +250 ms (#357)

        // Ouvre la piste externe : 2 fils vivants, l'ancien joue encore, le nouveau est en pause a 5s - 250ms.
        play.request_open_external_audio(dummy_ro_file("vf"), "ZZ-TEST-vf.flac".into(), &sink, 1);
        assert_eq!(live.load(Ordering::Acquire), 2);
        assert!(!initial_st.lock().unwrap().dropped);
        let (ext_start, ext_st) = spawned.lock().unwrap()[0].clone();
        assert_eq!(ext_start.track_id, None);
        assert_eq!(ext_start.start_us, 4_750_000, "decalage +250 ms applique a l'ouverture externe");
        assert!(ext_start.paused, "le candidat demarre en pause pour ne pas couvrir l'ancien fils");

        // Avant le premier bloc valide : l'ancien fils reste vivant.
        play.poll_audio(&sink, 1);
        assert_eq!(live.load(Ordering::Acquire), 2);
        assert!(!initial_st.lock().unwrap().dropped);

        // Premier bloc valide du nouveau fils -> l'ancien est arrete, le nouveau joue, ExternalAudioTrack emis (jamais AudioTrack).
        ext_st.lock().unwrap().blocks = 1;
        play.poll_audio(&sink, 1);
        assert_eq!(live.load(Ordering::Acquire), 1);
        assert!(initial_st.lock().unwrap().dropped);
        assert!(!ext_st.lock().unwrap().paused);
        assert_eq!(play.audio_delay_us, 250_000, "decalage conserve");
        assert!(play.external_audio_active);
        assert_eq!(play.audio_tracks.active(), None, "aucune piste interne cochee");
        {
            let evs = events.lock().unwrap();
            assert!(
                evs.iter()
                    .any(|e| matches!(e, Event::ExternalAudioTrack { label, .. } if label.0 == "ZZ-TEST-vf.flac")),
                "ExternalAudioTrack attendu : {evs:?}"
            );
            assert!(
                !evs.iter().any(|e| matches!(e, Event::AudioTrack { .. })),
                "CB7 : une piste externe ne doit jamais emettre Event::AudioTrack"
            );
        }
        events.lock().unwrap().clear();

        // Cas 2 : choisir une piste interne (track_id = 2) revient au fichier video en gardant le decalage +250 ms.
        play.request_audio_track(2, &sink, 1);
        assert_eq!(live.load(Ordering::Acquire), 2);
        assert!(!ext_st.lock().unwrap().dropped, "la piste externe continue tant que l'interne n'a pas donne un bloc");
        let (ret_start, ret_st) = spawned.lock().unwrap()[1].clone();
        assert_eq!(ret_start.track_id, Some(2));
        assert_eq!(ret_start.start_us, 4_750_000, "decalage conserve au retour vers l'interne");
        ret_st.lock().unwrap().blocks = 1;
        play.poll_audio(&sink, 1);
        assert_eq!(live.load(Ordering::Acquire), 1);
        assert!(ext_st.lock().unwrap().dropped);
        assert!(!play.external_audio_active);
        assert_eq!(play.audio_tracks.active(), Some(1));
        assert_eq!(play.audio_delay_us, 250_000);
        assert!(events.lock().unwrap().iter().any(|e| matches!(e, Event::AudioTrack { track_id: Some(2), .. })));
        assert!(peak.load(Ordering::Acquire) <= 2, "jamais plus de 2 fils audio vivants");

        drop(play);
        assert_eq!(live.load(Ordering::Acquire), 0, "aucun fils ne survit a la fermeture");
    }

    /// CB2 + Cas 1 + Cas 5 : refus du fichier externe, delai depasse, choix tres rapide et fermeture :
    /// au plus 2 fils vivants, aucun orphelin, piste d'origine intacte et avis clair sans chemin.
    #[test]
    fn given_refusal_timeout_rapid_choices_and_close_then_at_most_two_children_and_original_stays_intact() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let spawned: Arc<Mutex<Vec<Arc<Mutex<TrackedAudioState>>>>> = Arc::default();

        let (initial, initial_st) = TrackedAudio::new(
            AudioStart { track_id: Some(1), start_us: 1_000_000, paused: false, volume: 80 },
            Arc::clone(&live),
            &peak,
        );
        initial_st.lock().unwrap().blocks = 5;

        let spawner: ExternalAudioSpawner<TrackedAudio> = {
            let live = Arc::clone(&live);
            let peak = Arc::clone(&peak);
            let spawned = Arc::clone(&spawned);
            Box::new(move |_file, start| {
                let (audio, st) = TrackedAudio::new(start, Arc::clone(&live), &peak);
                spawned.lock().unwrap().push(st);
                Ok(audio)
            })
        };

        let (sink, events) = test_sink();
        let mut play = make_play_tracked(Some(initial), internal_tracks_2(), spawner);

        // 1. Refus (format non pris en charge, ex. DTS) : candidat tue, original intact, avis ExternalAudioUnsupported.
        play.request_open_external_audio(dummy_ro_file("dts"), "ZZ-TEST-corrompu.dts".into(), &sink, 1);
        spawned.lock().unwrap()[0].lock().unwrap().poll_err = Some(ErrorKind::UnsupportedAudio);
        play.poll_audio(&sink, 1);
        assert_eq!(live.load(Ordering::Acquire), 1);
        assert!(!initial_st.lock().unwrap().dropped);
        assert!(spawned.lock().unwrap()[0].lock().unwrap().dropped);
        assert!(events.lock().unwrap().iter().any(|e| matches!(
            e,
            Event::AudioNotice { error, .. } if error.kind == ErrorKind::ExternalAudioUnsupported
        )));
        events.lock().unwrap().clear();

        // 2. Choix tres rapide (2e avant validation du 1er) : 1er tue aussitot, jamais plus de 2 fils vivants.
        play.request_open_external_audio(dummy_ro_file("fast1"), "ZZ-TEST-1.flac".into(), &sink, 1);
        assert_eq!(live.load(Ordering::Acquire), 2);
        play.request_open_external_audio(dummy_ro_file("fast2"), "ZZ-TEST-2.flac".into(), &sink, 1);
        assert_eq!(live.load(Ordering::Acquire), 2);
        assert!(spawned.lock().unwrap()[1].lock().unwrap().dropped, "le 1er choix rapide est tue avant le 2e");
        assert!(!spawned.lock().unwrap()[2].lock().unwrap().dropped);

        // 3. Delai depasse : candidat tue, original intact, avis ExternalAudioFailed.
        play.audio_swap_timeout = Duration::ZERO;
        play.poll_audio(&sink, 1);
        assert_eq!(live.load(Ordering::Acquire), 1);
        assert!(spawned.lock().unwrap()[2].lock().unwrap().dropped);
        assert!(!initial_st.lock().unwrap().dropped);
        assert!(events.lock().unwrap().iter().any(|e| matches!(
            e,
            Event::AudioNotice { error, .. } if error.kind == ErrorKind::ExternalAudioFailed
        )));

        // 4. Fermeture pendant un swap en attente : 0 fils vivant.
        play.audio_swap_timeout = EXTERNAL_AUDIO_OPEN_TIMEOUT;
        play.request_open_external_audio(dummy_ro_file("close"), "ZZ-TEST-3.flac".into(), &sink, 1);
        assert_eq!(live.load(Ordering::Acquire), 2);
        assert_eq!(peak.load(Ordering::Acquire), 2, "au plus deux fils audio vivants");
        drop(play);
        assert_eq!(live.load(Ordering::Acquire), 0);
    }

    /// CB4 + CB5 + Cas 3 (externe plus court ou plus long que la video) :
    /// Video sans piste interne -> piste externe joue ; Ended part une seule fois dans les deux cas.
    #[test]
    fn given_silent_video_and_shorter_or_longer_external_audio_then_plays_and_ended_fires_once() {
        use std::sync::atomic::AtomicUsize;
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let spawned: Arc<Mutex<Vec<Arc<Mutex<TrackedAudioState>>>>> = Arc::default();

        let spawner: ExternalAudioSpawner<TrackedAudio> = {
            let live = Arc::clone(&live);
            let peak = Arc::clone(&peak);
            let spawned = Arc::clone(&spawned);
            Box::new(move |_file, start| {
                let (audio, st) = TrackedAudio::new(start, Arc::clone(&live), &peak);
                spawned.lock().unwrap().push(st);
                Ok(audio)
            })
        };

        let (sink, events) = test_sink();
        let mut renderer = SimpleRenderer { shown: Vec::new() };
        // CB4 : video sans piste audio interne (`audio: None`, `AudioTracks::default()`).
        let mut play = make_play_tracked(None, AudioTracks::default(), spawner);
        play.request_open_external_audio(dummy_ro_file("short"), "ZZ-TEST-court.flac".into(), &sink, 1);
        let ext_st = spawned.lock().unwrap()[0].clone();
        ext_st.lock().unwrap().blocks = 2;
        play.poll_audio(&sink, 1);
        assert!(play.external_audio_active && play.audio.is_some());

        // CB5 : piste externe plus courte (terminee avant la fin video) -> horloge ne bloque pas, Ended une seule fois.
        ext_st.lock().unwrap().ended = true;
        ext_st.lock().unwrap().finished = true;
        play.eos = true;
        play.present_at(&mut renderer, &sink, 1, 10_000_000).unwrap();
        play.present_at(&mut renderer, &sink, 1, 11_000_000).unwrap();
        let ended_count = events.lock().unwrap().iter().filter(|e| matches!(e, Event::Ended)).count();
        assert_eq!(ended_count, 1, "CB5 : Ended doit partir une seule fois quand l'externe est plus court");

        // Cas 3 : piste externe plus longue que la video -> Ended part une seule fois ET le son externe est mis en pause.
        events.lock().unwrap().clear();
        play.ended_sent = false;
        play.held_after_end = false;
        ext_st.lock().unwrap().ended = false;
        ext_st.lock().unwrap().finished = false;
        ext_st.lock().unwrap().paused = false;
        play.present_at(&mut renderer, &sink, 1, 12_000_000).unwrap();
        play.present_at(&mut renderer, &sink, 1, 13_000_000).unwrap();
        let ended_count = events.lock().unwrap().iter().filter(|e| matches!(e, Event::Ended)).count();
        assert_eq!(ended_count, 1, "Ended doit partir une seule fois quand l'externe est plus long");
        assert!(ext_st.lock().unwrap().paused, "le son externe plus long doit etre mis en pause a la fin video");
    }

    /// Cas 4 : saut, pause, vitesse, boucle A-B, recyclage du decodeur et panne du son avec piste externe active :
    /// le son reste et reprend toujours sur la piste externe, jamais sur une piste interne.
    #[test]
    fn given_active_external_audio_when_seek_pause_rate_recycle_or_stuck_fault_then_external_audio_resumes_never_internal()
     {
        use std::sync::atomic::AtomicUsize;
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let spawned: SpawnedLog = Arc::default();

        let spawner: ExternalAudioSpawner<TrackedAudio> = {
            let live = Arc::clone(&live);
            let peak = Arc::clone(&peak);
            let spawned = Arc::clone(&spawned);
            Box::new(move |_file, start| {
                let (audio, st) = TrackedAudio::new(start, Arc::clone(&live), &peak);
                spawned.lock().unwrap().push((start, st));
                Ok(audio)
            })
        };

        let (sink, events) = test_sink();
        let mut play = make_play_tracked(None, internal_tracks_2(), spawner);
        play.request_open_external_audio(dummy_ro_file("ext"), "ZZ-TEST-ext.flac".into(), &sink, 1);
        let ext_st = spawned.lock().unwrap()[0].1.clone();
        ext_st.lock().unwrap().blocks = 3;
        play.poll_audio(&sink, 1);
        assert!(play.external_audio_active);

        // Pause
        play.request_pause();
        assert!(ext_st.lock().unwrap().paused);

        // Vitesse 150 % puis 250 % (muet) puis 100 %
        play.set_rate(150, &sink, 1);
        assert_eq!(ext_st.lock().unwrap().rate, 150);
        play.set_rate(250, &sink, 1);
        assert!(ext_st.lock().unwrap().paused);
        play.set_rate(100, &sink, 1);
        assert_eq!(ext_st.lock().unwrap().rate, 100);

        // Recyclage du decodeur video : la piste externe reste attachee et active.
        play.recycle_with(ScriptedChild::default());
        assert!(play.external_audio_active && play.audio.is_some());

        // Panne decodeur audio coince (`decoder_stuck`) : relance sur la piste externe (`track_id: None`), jamais interne !
        ext_st.lock().unwrap().stuck = true;
        ext_st.lock().unwrap().poll_err = Some(ErrorKind::AudioStopped);
        play.poll_audio(&sink, 1);
        assert!(play.external_audio_active);
        assert_eq!(spawned.lock().unwrap().len(), 2, "un fils de relance doit etre lance");
        assert_eq!(
            spawned.lock().unwrap()[1].0.track_id,
            None,
            "relance sur la piste externe, jamais une piste interne"
        );
        assert!(!events.lock().unwrap().iter().any(|e| matches!(e, Event::AudioTrack { .. })));
    }

    /// Point 5 : saut pendant l'ouverture de la piste externe en pause OU a 250 % (`rate = 2.5`) :
    /// apres la bascule et la reprise, le son est au bon endroit (40 s, jamais reste a 5 s).
    #[test]
    fn given_seek_during_external_audio_open_while_paused_or_at_250_percent_then_audio_resumes_at_seek_target() {
        use std::sync::atomic::AtomicUsize;

        // 1. En pause : ouverture a 5 s, saut a 40 s pendant l'ouverture, bascule puis reprise.
        {
            let live = Arc::new(AtomicUsize::new(0));
            let peak = Arc::new(AtomicUsize::new(0));
            let spawned: SpawnedLog = Arc::default();
            let spawner: ExternalAudioSpawner<TrackedAudio> = {
                let live = Arc::clone(&live);
                let peak = Arc::clone(&peak);
                let spawned = Arc::clone(&spawned);
                Box::new(move |_file, start| {
                    let (audio, st) = TrackedAudio::new(start, Arc::clone(&live), &peak);
                    spawned.lock().unwrap().push((start, st));
                    Ok(audio)
                })
            };
            let (sink, _events) = test_sink();
            let mut renderer = SimpleRenderer { shown: Vec::new() };
            let mut play = make_play_tracked(None, internal_tracks_2(), spawner);
            play.paused = true;
            play.resume_target_us = 5_000_000;

            play.request_open_external_audio(dummy_ro_file("pause-seek"), "ZZ-TEST-pause.flac".into(), &sink, 1);
            let ext_st = spawned.lock().unwrap()[0].1.clone();
            // Saut a 40 s pendant l'ouverture, toujours en pause.
            play.resume_target_us = 40_000_000;
            ext_st.lock().unwrap().blocks = 1;
            play.poll_audio(&sink, 1);
            assert!(play.external_audio_active);
            assert!(ext_st.lock().unwrap().paused, "doit rester en pause tant que l'utilisateur n'a pas repris");

            play.request_resume(&mut renderer).unwrap();
            let st = ext_st.lock().unwrap();
            assert!(!st.paused, "doit reprendre a la reprise");
            assert_eq!(
                st.clock_us,
                Some(40_000_000),
                "le son externe doit etre cale a 40 s apres reprise, pas reste a 5 s (seeks={:?})",
                st.seeks
            );
        }

        // 2. A 250 % (`rate = 2.5`, muet) : ouverture a 5 s, saut a 40 s pendant l'ouverture, bascule puis retour a 100 %.
        {
            let live = Arc::new(AtomicUsize::new(0));
            let peak = Arc::new(AtomicUsize::new(0));
            let spawned: SpawnedLog = Arc::default();
            let spawner: ExternalAudioSpawner<TrackedAudio> = {
                let live = Arc::clone(&live);
                let peak = Arc::clone(&peak);
                let spawned = Arc::clone(&spawned);
                Box::new(move |_file, start| {
                    let (audio, st) = TrackedAudio::new(start, Arc::clone(&live), &peak);
                    spawned.lock().unwrap().push((start, st));
                    Ok(audio)
                })
            };
            let (sink, _events) = test_sink();
            let mut play = make_play_tracked(None, internal_tracks_2(), spawner);
            play.resume_target_us = 5_000_000;
            play.set_rate(250, &sink, 1);

            play.request_open_external_audio(dummy_ro_file("rate250-seek"), "ZZ-TEST-250.flac".into(), &sink, 1);
            let ext_st = spawned.lock().unwrap()[0].1.clone();
            // Saut a 40 s pendant l'ouverture a 250 %.
            play.resume_target_us = 40_000_000;
            ext_st.lock().unwrap().blocks = 1;
            play.poll_audio(&sink, 1);
            assert!(play.external_audio_active);
            assert!(ext_st.lock().unwrap().paused, "muet a 250 %");
            assert_eq!(
                ext_st.lock().unwrap().clock_us,
                Some(40_000_000),
                "meme a 250 %, le candidat valide doit etre cale a 40 s"
            );

            // Retour a 100 % : le son repart autour de 40 s (avec l'avance de reprise de SpeedMute).
            play.set_rate(100, &sink, 1);
            let clock = ext_st.lock().unwrap().clock_us.expect("horloge positionnee");
            assert!(clock >= 40_000_000, "retour a 100 % doit rester au voisinage de 40 s, obtenu {clock}");
        }
    }

    /// Point 2 : GIVEN une piste choisie pour la video A (`session = 1`) WHEN la video B (`session = 2`) est
    /// ouverte avant le traitement de la commande THEN la piste ne s'attache pas a B et sa poignee est fermee.
    #[test]
    fn given_stale_open_external_audio_for_video_a_when_video_b_is_playing_then_ignored_and_handle_closed() {
        use std::sync::atomic::AtomicUsize;

        let dir = std::env::temp_dir().join(format!("ZZ-TEST-engine-stale-ext-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path_a = dir.join("ZZ-TEST-piste-pour-video-A.flac");
        std::fs::write(&path_a, b"fLaC").unwrap();
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ seul (sans FILE_SHARE_DELETE) : `remove_file` echoue tant que la poignee est ouverte.
        let file_a = std::fs::OpenOptions::new().read(true).share_mode(1).open(&path_a).expect("ouverture RO piste A");

        assert!(std::fs::remove_file(&path_a).is_err(), "la poignee doit encore etre ouverte avant dispatch");

        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let spawned: SpawnedLog = Arc::default();
        let spawner: ExternalAudioSpawner<TrackedAudio> = {
            let live = Arc::clone(&live);
            let peak = Arc::clone(&peak);
            let spawned = Arc::clone(&spawned);
            Box::new(move |_file, start| {
                let (audio, st) = TrackedAudio::new(start, Arc::clone(&live), &peak);
                spawned.lock().unwrap().push((start, st));
                Ok(audio)
            })
        };

        let (sink, events) = test_sink();
        let mut play_b = make_play_tracked(None, internal_tracks_2(), spawner);

        // Video B joue (session 2) mais la commande porte la session 1 (video A).
        dispatch_open_external_audio(2, 1, &mut play_b, file_a, "ZZ-TEST-piste-A.flac".into(), &sink, 2);

        assert!(spawned.lock().unwrap().is_empty(), "aucun fils audio ne doit etre lance pour B");
        assert!(play_b.pending_audio_swap.is_none());
        assert!(play_b.queued_audio_swap.is_none());
        assert!(play_b.external_audio.is_none());
        assert!(!play_b.external_audio_active);
        assert!(events.lock().unwrap().is_empty(), "aucun evenement emis pour une commande perimee");
        // Preuve reelle que la poignee de file_a a ete fermee : la suppression sur disque reussit maintenant.
        std::fs::remove_file(&path_a).expect("la poignee de la commande perimee doit etre fermee");

        // En contraste, avec la bonne session (2 == 2), le candidat est bien lance.
        let path_b = dir.join("ZZ-TEST-piste-pour-video-B.flac");
        std::fs::write(&path_b, b"fLaC").unwrap();
        let file_b = File::open(&path_b).expect("ouverture RO piste B");
        dispatch_open_external_audio(2, 2, &mut play_b, file_b, "ZZ-TEST-piste-B.flac".into(), &sink, 2);
        assert_eq!(spawned.lock().unwrap().len(), 1);
        drop(play_b);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Point 3 : choix rapides avec arret asynchrone du candidat precedent :
    /// au plus 2 pilotes audio vivants a tout instant, son actif non coupe, moteur non bloque,
    /// et toute poignee remplacee en file d'attente est fermee immediatement.
    #[test]
    fn given_rapid_external_audio_choices_with_async_stop_then_at_most_two_live_and_replaced_handle_closed() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = std::env::temp_dir().join(format!("ZZ-TEST-engine-async-swap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path1 = dir.join("ZZ-TEST-cand-1.flac");
        let path2 = dir.join("ZZ-TEST-cand-2.flac");
        let path3 = dir.join("ZZ-TEST-cand-3.flac");
        for p in [&path1, &path2, &path3] {
            std::fs::write(p, b"fLaC").unwrap();
        }

        type AsyncTrackedLog = Arc<Mutex<Vec<(Arc<Mutex<TrackedAudioState>>, Arc<AtomicBool>)>>>;
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let flags: AsyncTrackedLog = Arc::default();

        let (active, active_st, active_flag) = TrackedAudio::new_async(
            AudioStart { track_id: Some(1), start_us: 5_000_000, paused: false, volume: 80 },
            Arc::clone(&live),
            &peak,
        );
        active_st.lock().unwrap().blocks = 5;

        let spawner: ExternalAudioSpawner<TrackedAudio> = {
            let live = Arc::clone(&live);
            let peak = Arc::clone(&peak);
            let flags = Arc::clone(&flags);
            Box::new(move |_file, start| {
                let (audio, st, flag) = TrackedAudio::new_async(start, Arc::clone(&live), &peak);
                flags.lock().unwrap().push((st, flag));
                Ok(audio)
            })
        };

        let (sink, events) = test_sink();
        let mut play = make_play_tracked(Some(active), internal_tracks_2(), spawner);

        use std::os::windows::fs::OpenOptionsExt;
        let open_no_delete = |p: &std::path::Path| {
            std::fs::OpenOptions::new().read(true).share_mode(1).open(p).expect("ouverture RO sans FILE_SHARE_DELETE")
        };

        // Choix 1 : lance immediatement (2 vivants : actif + cand1).
        play.request_open_external_audio(open_no_delete(&path1), "ZZ-TEST-1.flac".into(), &sink, 1);
        assert_eq!(flags.lock().unwrap().len(), 1);
        assert_eq!(live.load(Ordering::Acquire), 2);
        assert!(!active_st.lock().unwrap().dropped, "le son actif ne doit pas etre coupe");

        // Choix 2 pendant que cand1 est en cours : cand1 est droppe (arret asynchrone, pas encore fini),
        // donc cand2 est mis en file d'attente sans lancer un 3e processus !
        play.request_open_external_audio(open_no_delete(&path2), "ZZ-TEST-2.flac".into(), &sink, 1);
        assert!(flags.lock().unwrap()[0].0.lock().unwrap().dropped, "cand1 doit recevoir l'ordre d'arret");
        assert_eq!(flags.lock().unwrap().len(), 1, "cand2 ne doit pas spawner tant que cand1 n'est pas fini");
        assert_eq!(live.load(Ordering::Acquire), 2);
        assert!(std::fs::remove_file(&path2).is_err(), "la poignee de cand2 est encore tenue dans la file");

        // Choix 3 pendant que cand1 finit encore : remplace cand2 dans la file et ferme la poignee de cand2.
        play.request_open_external_audio(open_no_delete(&path3), "ZZ-TEST-3.flac".into(), &sink, 1);
        assert_eq!(flags.lock().unwrap().len(), 1, "toujours pas de 3e processus");
        std::fs::remove_file(&path2).expect("la poignee remplacee de cand2 doit etre fermee immediatement");

        // Un poll pendant que cand1 n'est pas fini ne bloque pas et ne lance rien ; le son actif continue.
        play.poll_audio(&sink, 1);
        assert_eq!(flags.lock().unwrap().len(), 1);
        assert!(!active_st.lock().unwrap().dropped);

        // Fin reelle de cand1 -> le poll suivant lance cand3 !
        flags.lock().unwrap()[0].1.store(true, Ordering::Release);
        live.fetch_sub(1, Ordering::AcqRel);
        play.poll_audio(&sink, 1);
        assert_eq!(flags.lock().unwrap().len(), 2, "cand3 doit demarrer une fois cand1 reellement termine");
        assert_eq!(live.load(Ordering::Acquire), 2);
        assert_eq!(peak.load(Ordering::Acquire), 2, "JAMAIS plus de 2 processus audio en vie simultanement");

        // cand3 livre un bloc -> bascule sur cand3 (et l'ancien actif passe en stopping_audio).
        flags.lock().unwrap()[1].0.lock().unwrap().blocks = 1;
        play.poll_audio(&sink, 1);
        assert!(active_st.lock().unwrap().dropped);
        assert!(events.lock().unwrap().iter().any(|e| matches!(
            e,
            Event::ExternalAudioTrack { label, .. } if label.0 == "ZZ-TEST-3.flac"
        )));

        active_flag.store(true, Ordering::Release);
        live.fetch_sub(1, Ordering::AcqRel);
        flags.lock().unwrap()[1].1.store(true, Ordering::Release);
        live.fetch_sub(1, Ordering::AcqRel);
        drop(play);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Point 2 (delai de `queued_audio_swap` + `request_next_audio_track` pendant une file) :
    /// GIVEN un ancien processus qui ne se termine pas WHEN une piste est demandee
    /// THEN erreur visible apres le delai, poignee fermee et le son en cours continue.
    /// Et GIVEN une demande en file WHEN `request_next_audio_track` est appele
    /// THEN la derniere demande l'emporte et ferme la poignee en file.
    #[test]
    fn given_stuck_stopping_audio_when_queued_swap_times_out_then_error_emitted_handle_closed_and_active_audio_continues()
     {
        use std::os::windows::fs::OpenOptionsExt;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = std::env::temp_dir().join(format!("ZZ-TEST-engine-queued-timeout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path1 = dir.join("ZZ-TEST-stuck-cand1.flac");
        let path2 = dir.join("ZZ-TEST-queued-timeout.flac");
        let path3 = dir.join("ZZ-TEST-queued-next-cancels.flac");
        for p in [&path1, &path2, &path3] {
            std::fs::write(p, b"fLaC").unwrap();
        }
        let open_no_delete = |p: &std::path::Path| {
            std::fs::OpenOptions::new().read(true).share_mode(1).open(p).expect("ouverture RO sans FILE_SHARE_DELETE")
        };

        type AsyncTrackedLog = Arc<Mutex<Vec<(Arc<Mutex<TrackedAudioState>>, Arc<AtomicBool>)>>>;
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let flags: AsyncTrackedLog = Arc::default();

        let (active, active_st, active_flag) = TrackedAudio::new_async(
            AudioStart { track_id: Some(1), start_us: 5_000_000, paused: false, volume: 80 },
            Arc::clone(&live),
            &peak,
        );
        active_st.lock().unwrap().blocks = 5;

        let spawner: ExternalAudioSpawner<TrackedAudio> = {
            let live = Arc::clone(&live);
            let peak = Arc::clone(&peak);
            let flags = Arc::clone(&flags);
            Box::new(move |_file, start| {
                let (audio, st, flag) = TrackedAudio::new_async(start, Arc::clone(&live), &peak);
                flags.lock().unwrap().push((st, flag));
                Ok(audio)
            })
        };

        let (sink, events) = test_sink();
        let mut play = make_play_tracked(Some(active), internal_tracks_2(), spawner);
        play.audio_tracks.set_active(0);
        play.audio_swap_timeout = Duration::from_millis(15);

        // 1. cand1 demarre (2 vivants), puis cand2 le remplace -> cand1 bloque en stopping_audio, cand2 est en file.
        play.request_open_external_audio(open_no_delete(&path1), "ZZ-TEST-1.flac".into(), &sink, 1);
        play.request_open_external_audio(open_no_delete(&path2), "ZZ-TEST-2.flac".into(), &sink, 1);
        assert!(play.queued_audio_swap.is_some());
        assert!(std::fs::remove_file(&path2).is_err(), "la poignee de cand2 est tenue en file");

        // 2. Depassement du delai alors que cand1 ne se termine toujours pas -> erreur visible, poignee fermee, son actif intact.
        std::thread::sleep(Duration::from_millis(25));
        play.poll_audio(&sink, 1);
        assert!(play.queued_audio_swap.is_none(), "la file doit etre videe apres delai");
        std::fs::remove_file(&path2).expect("la poignee en file doit etre fermee apres delai");
        assert!(!active_st.lock().unwrap().dropped, "le son en cours doit continuer intact");
        assert!(
            events.lock().unwrap().iter().any(|e| matches!(
                e,
                Event::AudioNotice { error, .. } if error.kind == ErrorKind::ExternalAudioFailed
            )),
            "une erreur visible doit etre emise apres delai"
        );

        // 3. Nouvelle demande en file (cand3), puis `request_next_audio_track` pendant que cand3 attend :
        //    la derniere demande l'emporte et ferme la poignee de cand3 immediatement.
        play.audio_swap_timeout = Duration::from_secs(5);
        play.request_open_external_audio(open_no_delete(&path3), "ZZ-TEST-3.flac".into(), &sink, 1);
        assert!(play.queued_audio_swap.is_some());
        assert!(std::fs::remove_file(&path3).is_err(), "poignee de cand3 tenue en file");
        play.request_next_audio_track(&sink, 1);
        assert!(play.queued_audio_swap.is_none(), "request_next_audio_track doit annuler la file");
        std::fs::remove_file(&path3).expect("la poignee de cand3 doit etre fermee immediatement");
        assert_eq!(play.pending_switch, Some(1), "bascule vers la piste interne suivante lancee");
        assert_eq!(peak.load(Ordering::Acquire), 2, "jamais plus de 2 processus vivants");

        // Nettoyage.
        flags.lock().unwrap()[0].1.store(true, Ordering::Release);
        live.fetch_sub(1, Ordering::AcqRel);
        active_flag.store(true, Ordering::Release);
        live.fetch_sub(1, Ordering::AcqRel);
        drop(play);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Point 2 (<= 2 processus vivants sur choix rapides melant piste interne, piste externe et nouvelle video) :
    /// GIVEN des choix rapides melant piste interne, piste externe et ouverture d'une nouvelle video B
    /// THEN jamais plus de 2 processus audio vivants a tout instant, et la nouvelle video demarre son son des qu'une
    /// place se libere.
    #[test]
    fn given_rapid_mixed_internal_external_and_new_video_switches_then_at_most_two_audio_processes_live() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        type AsyncTrackedLog = Arc<Mutex<Vec<(Arc<Mutex<TrackedAudioState>>, Arc<AtomicBool>)>>>;
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let flags: AsyncTrackedLog = Arc::default();
        let shared_stopping = StoppingAudio::default();

        let make_spawner = |live: Arc<AtomicUsize>, peak: Arc<AtomicUsize>, flags: AsyncTrackedLog| {
            let spawner: ExternalAudioSpawner<TrackedAudio> = Box::new(move |_file, start| {
                let (audio, st, flag) = TrackedAudio::new_async(start, Arc::clone(&live), &peak);
                flags.lock().unwrap().push((st, flag));
                Ok(audio)
            });
            spawner
        };

        let (active_a, active_a_st, active_a_flag) = TrackedAudio::new_async(
            AudioStart { track_id: Some(1), start_us: 5_000_000, paused: false, volume: 80 },
            Arc::clone(&live),
            &peak,
        );
        active_a_st.lock().unwrap().blocks = 5;

        let (sink, events) = test_sink();
        let mut play_a = make_play_tracked(
            Some(active_a),
            internal_tracks_2(),
            make_spawner(Arc::clone(&live), Arc::clone(&peak), Arc::clone(&flags)),
        );
        play_a.stopping_audio = shared_stopping.clone();
        play_a.audio_tracks.set_active(0);

        // 1. Video A : choix externe 1 (2 vivants : active_a + ext1), puis choix interne 2 via menu -> ext1 passe
        //    dans stopping_audio (point unique).
        play_a.request_open_external_audio(dummy_ro_file("mix-ext1"), "ZZ-TEST-ext1.flac".into(), &sink, 1);
        assert_eq!(live.load(Ordering::Acquire), 2);
        play_a.request_audio_track(2, &sink, 1);
        assert_eq!(shared_stopping.reap(), 1, "ext1 doit etre inscrit dans stopping_audio par request_audio_track");
        assert_eq!(live.load(Ordering::Acquire), 2);

        // 2. Choix externe 2 pendant que ext1 termine encore -> mis en file sans depasser 2.
        play_a.request_open_external_audio(dummy_ro_file("mix-ext2"), "ZZ-TEST-ext2.flac".into(), &sink, 1);
        assert_eq!(flags.lock().unwrap().len(), 1, "aucun 3e processus ne doit etre lance");
        assert_eq!(peak.load(Ordering::Acquire), 2);

        // 3. Fermeture rapide de la video A (`close_session` -> `retire_all_audio`) alors que active_a et ext1 ne
        //    sont pas encore sortis : tous deux passent dans `shared_stopping` (2 processus en cours d'arret).
        play_a.retire_all_audio();
        drop(play_a);
        assert_eq!(shared_stopping.reap(), 2, "retire_all_audio doit inscrire active_a dans stopping_audio partage");

        // 4. Ouverture immediate de la video B partageant le meme `StoppingAudio` (comme `Worker::begin_decode`) :
        //    tant que les 2 anciens processus de A sont vivants, l'audio initial de B reste en file (<= 2).
        let mut play_b = make_play_tracked(
            None,
            internal_tracks_2(),
            make_spawner(Arc::clone(&live), Arc::clone(&peak), Arc::clone(&flags)),
        );
        play_b.stopping_audio = shared_stopping.clone();
        play_b.queued_audio_swap = Some(QueuedAudioSwap {
            target: SwapTarget::Initial { rank: 0, track_id: Some(1) },
            queued_at: Instant::now(),
        });
        play_b.poll_audio(&sink, 2);
        assert_eq!(flags.lock().unwrap().len(), 1, "video B ne doit pas spawner tant que 2 anciens vivent");
        assert_eq!(peak.load(Ordering::Acquire), 2);

        // 5. Un ancien processus de A (ext1) termine -> video B lance son audio (toujours <= 2).
        flags.lock().unwrap()[0].1.store(true, Ordering::Release);
        live.fetch_sub(1, Ordering::AcqRel);
        play_b.poll_audio(&sink, 2);
        assert_eq!(flags.lock().unwrap().len(), 2, "video B doit demarrer son audio des qu'une place se libere");
        assert_eq!(live.load(Ordering::Acquire), 2);
        assert_eq!(peak.load(Ordering::Acquire), 2, "JAMAIS plus de 2 processus audio vivants");

        // 6. L'audio de video B livre un bloc -> valide sur video B.
        flags.lock().unwrap()[1].0.lock().unwrap().blocks = 1;
        play_b.poll_audio(&sink, 2);
        assert!(play_b.audio.is_some());
        assert_eq!(play_b.audio_tracks.active(), Some(0));
        assert!(events.lock().unwrap().iter().any(|e| matches!(e, Event::AudioTracks { serial: 2, .. })));

        // Nettoyage.
        active_a_flag.store(true, Ordering::Release);
        live.fetch_sub(1, Ordering::AcqRel);
        flags.lock().unwrap()[1].1.store(true, Ordering::Release);
        live.fetch_sub(1, Ordering::AcqRel);
        drop(play_b);
    }

    #[test]
    fn given_two_stopping_audio_processes_when_deferred_initial_first_track_fails_then_second_track_plays_with_notice_and_at_most_two_live()
     {
        use std::sync::atomic::{AtomicUsize, Ordering};

        type AsyncTrackedLog = Arc<Mutex<Vec<(Option<u32>, Arc<Mutex<TrackedAudioState>>, Arc<AtomicBool>)>>>;
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let spawned: AsyncTrackedLog = Arc::default();
        let shared_stopping = StoppingAudio::default();

        // Deux anciens processus encore en cours d'arret asynchrone (2 vivants).
        let (old1, _, old1_flag) = TrackedAudio::new_async(
            AudioStart { track_id: Some(10), start_us: 0, paused: false, volume: 80 },
            Arc::clone(&live),
            &peak,
        );
        let (old2, _, old2_flag) = TrackedAudio::new_async(
            AudioStart { track_id: Some(11), start_us: 0, paused: false, volume: 80 },
            Arc::clone(&live),
            &peak,
        );
        shared_stopping.retire(old1);
        shared_stopping.retire(old2);
        assert_eq!(live.load(Ordering::Acquire), 2);

        let make_spawn = |live: Arc<AtomicUsize>, peak: Arc<AtomicUsize>, spawned: AsyncTrackedLog| {
            move |start: AudioStart| -> Result<TrackedAudio, ErrorKind> {
                let (audio, st, flag) = TrackedAudio::new_async(start, Arc::clone(&live), &peak);
                if start.track_id == Some(1) {
                    st.lock().unwrap().poll_err = Some(ErrorKind::UnsupportedAudio);
                }
                spawned.lock().unwrap().push((start.track_id, st, flag));
                Ok(audio)
            }
        };

        let spawner_fn = make_spawn(Arc::clone(&live), Arc::clone(&peak), Arc::clone(&spawned));
        let spawner: ExternalAudioSpawner<TrackedAudio> = Box::new(move |_file, start| spawner_fn(start));

        let (sink, events) = test_sink();
        let mut play = make_play_tracked(None, internal_tracks_2(), spawner);
        play.stopping_audio = shared_stopping.clone();
        play.audio_retry = Some(AudioRetry::new(
            VecDeque::from([AudioCandidate { rank: 1, track_id: Some(2) }]),
            false,
            Box::new(make_spawn(Arc::clone(&live), Arc::clone(&peak), Arc::clone(&spawned))),
        ));
        play.queued_audio_swap = Some(QueuedAudioSwap {
            target: SwapTarget::Initial { rank: 0, track_id: Some(1) },
            queued_at: Instant::now(),
        });

        // Tant que les 2 anciens processus vivent, rien ne demarre.
        play.poll_audio(&sink, 2);
        assert!(spawned.lock().unwrap().is_empty());
        assert_eq!(peak.load(Ordering::Acquire), 2);

        // Une place se libere (old1 termine) -> piste 1 demarre (live = 2 : old2 + piste 1) et echoue au poll.
        old1_flag.store(true, Ordering::Release);
        live.fetch_sub(1, Ordering::AcqRel);
        play.poll_audio(&sink, 2);
        assert_eq!(spawned.lock().unwrap().len(), 1, "seule la 1re piste doit demarrer pendant que old2 vit");
        assert_eq!(spawned.lock().unwrap()[0].0, Some(1));
        assert_eq!(live.load(Ordering::Acquire), 2, "old2 + piste 1 en cours d'arret");
        assert_eq!(peak.load(Ordering::Acquire), 2, "jamais plus de 2 processus vivants");
        assert!(audio_notices(&events).is_empty(), "pas d'erreur definitive tant qu'une piste de repli reste");

        // La 1re piste termine son arret -> une place se libere, la 2e piste demarre (toujours <= 2).
        spawned.lock().unwrap()[0].2.store(true, Ordering::Release);
        live.fetch_sub(1, Ordering::AcqRel);
        play.poll_audio(&sink, 2);
        assert_eq!(spawned.lock().unwrap().len(), 2, "la 2e piste doit demarrer par audio_retry");
        assert_eq!(spawned.lock().unwrap()[1].0, Some(2));
        assert_eq!(peak.load(Ordering::Acquire), 2, "jamais plus de 2 processus vivants");

        // La 2e piste livre un bloc -> activee avec le meme avis SKIPPED_NOTICE que d'habitude.
        spawned.lock().unwrap()[1].1.lock().unwrap().blocks = 1;
        play.poll_audio(&sink, 2);
        assert!(play.audio.is_some());
        assert_eq!(play.audio_tracks.active(), Some(1));
        assert_eq!(audio_notices(&events), vec![SKIPPED_NOTICE]);
        assert_eq!(peak.load(Ordering::Acquire), 2);

        // Nettoyage.
        old2_flag.store(true, Ordering::Release);
        live.fetch_sub(1, Ordering::AcqRel);
        spawned.lock().unwrap()[1].2.store(true, Ordering::Release);
        live.fetch_sub(1, Ordering::AcqRel);
        drop(play);
    }

    #[test]
    fn given_two_stopping_audio_processes_when_all_deferred_initial_tracks_fail_then_single_error_no_loop_and_at_most_two_live()
     {
        use std::sync::atomic::{AtomicUsize, Ordering};

        type AsyncTrackedLog = Arc<Mutex<Vec<(Option<u32>, Arc<Mutex<TrackedAudioState>>, Arc<AtomicBool>)>>>;
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let spawned: AsyncTrackedLog = Arc::default();
        let shared_stopping = StoppingAudio::default();

        let (old1, _, old1_flag) = TrackedAudio::new_async(
            AudioStart { track_id: Some(10), start_us: 0, paused: false, volume: 80 },
            Arc::clone(&live),
            &peak,
        );
        let (old2, _, old2_flag) = TrackedAudio::new_async(
            AudioStart { track_id: Some(11), start_us: 0, paused: false, volume: 80 },
            Arc::clone(&live),
            &peak,
        );
        shared_stopping.retire(old1);
        shared_stopping.retire(old2);

        let make_spawn = |live: Arc<AtomicUsize>, peak: Arc<AtomicUsize>, spawned: AsyncTrackedLog| {
            move |start: AudioStart| -> Result<TrackedAudio, ErrorKind> {
                let (audio, st, flag) = TrackedAudio::new_async(start, Arc::clone(&live), &peak);
                st.lock().unwrap().poll_err = Some(ErrorKind::UnsupportedAudio);
                spawned.lock().unwrap().push((start.track_id, st, flag));
                Ok(audio)
            }
        };

        let spawner_fn = make_spawn(Arc::clone(&live), Arc::clone(&peak), Arc::clone(&spawned));
        let spawner: ExternalAudioSpawner<TrackedAudio> = Box::new(move |_file, start| spawner_fn(start));

        let (sink, events) = test_sink();
        let mut play = make_play_tracked(None, internal_tracks_2(), spawner);
        play.stopping_audio = shared_stopping.clone();
        play.audio_retry = Some(AudioRetry::new(
            VecDeque::from([AudioCandidate { rank: 1, track_id: Some(2) }]),
            false,
            Box::new(make_spawn(Arc::clone(&live), Arc::clone(&peak), Arc::clone(&spawned))),
        ));
        play.queued_audio_swap = Some(QueuedAudioSwap {
            target: SwapTarget::Initial { rank: 0, track_id: Some(1) },
            queued_at: Instant::now(),
        });

        // 1re place libre -> piste 1 demarre et echoue.
        old1_flag.store(true, Ordering::Release);
        live.fetch_sub(1, Ordering::AcqRel);
        play.poll_audio(&sink, 2);
        assert_eq!(spawned.lock().unwrap().len(), 1);
        assert!(audio_notices(&events).is_empty());
        assert_eq!(peak.load(Ordering::Acquire), 2);

        // Piste 1 termine -> piste 2 demarre et echoue a son tour.
        spawned.lock().unwrap()[0].2.store(true, Ordering::Release);
        live.fetch_sub(1, Ordering::AcqRel);
        play.poll_audio(&sink, 2);
        assert_eq!(spawned.lock().unwrap().len(), 2);
        assert_eq!(audio_notices(&events), vec![ErrorKind::UnsupportedAudio], "une seule erreur finale");
        assert_eq!(peak.load(Ordering::Acquire), 2);

        // Piste 2 et old2 terminent -> aucun nouvel essai ni nouvelle erreur (pas de boucle).
        spawned.lock().unwrap()[1].2.store(true, Ordering::Release);
        live.fetch_sub(1, Ordering::AcqRel);
        old2_flag.store(true, Ordering::Release);
        live.fetch_sub(1, Ordering::AcqRel);
        for _ in 0..5 {
            play.poll_audio(&sink, 2);
        }
        assert_eq!(spawned.lock().unwrap().len(), 2, "aucune boucle apres epuisement des pistes");
        assert_eq!(audio_notices(&events), vec![ErrorKind::UnsupportedAudio], "toujours une seule erreur");
        assert!(play.audio.is_none());
        assert!(play.pending_audio_swap.is_none());
        assert!(play.queued_audio_swap.is_none());
        assert_eq!(peak.load(Ordering::Acquire), 2);
        drop(play);
    }

    #[test]
    fn given_two_stopping_audio_processes_when_deferred_initial_first_track_fails_at_spawn_then_second_track_plays_with_notice_and_at_most_two_live()
     {
        use std::sync::atomic::{AtomicUsize, Ordering};

        type AsyncTrackedLog = Arc<Mutex<Vec<(Option<u32>, Arc<Mutex<TrackedAudioState>>, Arc<AtomicBool>)>>>;
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let spawned: AsyncTrackedLog = Arc::default();
        let shared_stopping = StoppingAudio::default();

        let (old1, _, old1_flag) = TrackedAudio::new_async(
            AudioStart { track_id: Some(10), start_us: 0, paused: false, volume: 80 },
            Arc::clone(&live),
            &peak,
        );
        let (old2, _, old2_flag) = TrackedAudio::new_async(
            AudioStart { track_id: Some(11), start_us: 0, paused: false, volume: 80 },
            Arc::clone(&live),
            &peak,
        );
        shared_stopping.retire(old1);
        shared_stopping.retire(old2);

        let make_spawn = |live: Arc<AtomicUsize>, peak: Arc<AtomicUsize>, spawned: AsyncTrackedLog| {
            move |start: AudioStart| -> Result<TrackedAudio, ErrorKind> {
                if start.track_id == Some(1) {
                    return Err(ErrorKind::UnsupportedAudio);
                }
                let (audio, st, flag) = TrackedAudio::new_async(start, Arc::clone(&live), &peak);
                spawned.lock().unwrap().push((start.track_id, st, flag));
                Ok(audio)
            }
        };

        let spawner_fn = make_spawn(Arc::clone(&live), Arc::clone(&peak), Arc::clone(&spawned));
        let spawner: ExternalAudioSpawner<TrackedAudio> = Box::new(move |_file, start| spawner_fn(start));

        let (sink, events) = test_sink();
        let mut play = make_play_tracked(None, internal_tracks_2(), spawner);
        play.stopping_audio = shared_stopping.clone();
        play.audio_retry = Some(AudioRetry::new(
            VecDeque::from([AudioCandidate { rank: 1, track_id: Some(2) }]),
            false,
            Box::new(make_spawn(Arc::clone(&live), Arc::clone(&peak), Arc::clone(&spawned))),
        ));
        play.queued_audio_swap = Some(QueuedAudioSwap {
            target: SwapTarget::Initial { rank: 0, track_id: Some(1) },
            queued_at: Instant::now(),
        });

        // Une place se libere -> la 1re piste echoue au spawn, la 2e demarre aussitot (live = 2 : old2 + piste 2).
        old1_flag.store(true, Ordering::Release);
        live.fetch_sub(1, Ordering::AcqRel);
        play.poll_audio(&sink, 2);
        assert_eq!(spawned.lock().unwrap().len(), 1);
        assert_eq!(spawned.lock().unwrap()[0].0, Some(2));
        assert_eq!(peak.load(Ordering::Acquire), 2);

        spawned.lock().unwrap()[0].1.lock().unwrap().blocks = 1;
        play.poll_audio(&sink, 2);
        assert!(play.audio.is_some());
        assert_eq!(play.audio_tracks.active(), Some(1));
        assert_eq!(audio_notices(&events), vec![SKIPPED_NOTICE]);
        assert_eq!(peak.load(Ordering::Acquire), 2);

        old2_flag.store(true, Ordering::Release);
        live.fetch_sub(1, Ordering::AcqRel);
        spawned.lock().unwrap()[0].2.store(true, Ordering::Release);
        live.fetch_sub(1, Ordering::AcqRel);
        drop(play);
    }

    // --- Tests PR 3 x PR 5 : sémantique traitement audio sur piste externe / différée / retour interne ---

    fn audio_multichannel_events(events: &Arc<Mutex<Vec<Event>>>) -> Vec<bool> {
        events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                Event::AudioTracks { multichannel, .. } => Some(*multichannel),
                _ => None,
            })
            .collect()
    }

    fn make_tracked_spawner(
        live: Arc<std::sync::atomic::AtomicUsize>,
        peak: Arc<std::sync::atomic::AtomicUsize>,
    ) -> (ExternalAudioSpawner<TrackedAudio>, SpawnedLog) {
        let spawned: SpawnedLog = Arc::default();
        let spawned_c = Arc::clone(&spawned);
        let spawner: ExternalAudioSpawner<TrackedAudio> = Box::new(move |_file, start| {
            let (audio, st) = TrackedAudio::new(start, Arc::clone(&live), &peak);
            spawned_c.lock().unwrap().push((start, st));
            Ok(audio)
        });
        (spawner, spawned)
    }

    /// (a) GIVEN mode nuit actif WHEN on ouvre une piste externe THEN elle est traitée dès son premier bloc.
    #[test]
    fn son_pr3_externe_mode_nuit_des_le_premier_bloc() {
        let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let peak = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (old_audio, _old_st) = TrackedAudio::new(
            AudioStart { track_id: Some(1), start_us: 5_000_000, paused: false, volume: 80 },
            Arc::clone(&live),
            &peak,
        );
        let (spawner, spawned) = make_tracked_spawner(Arc::clone(&live), Arc::clone(&peak));
        let mut play = make_play_tracked(Some(old_audio), internal_tracks_2(), spawner);
        let (sink, _events) = test_sink();

        let active_processing = AudioProcessing {
            clear_voices: true,
            clear_voices_db: 5,
            night_mode: true,
            night_strength: utsushi_audio::NightStrength::Strong,
            equalizer_db: [0; 5],
        };
        play.set_audio_processing(active_processing);

        play.request_open_external_audio(dummy_ro_file("ext-night"), "ZZ-TEST-nuit.flac".into(), &sink, 1);
        let ext_st = Arc::clone(&spawned.lock().unwrap()[0].1);

        // Premier poll avant même l'arrivée du premier bloc : les réglages doivent déjà être appliqués.
        play.poll_audio(&sink, 1);
        assert_eq!(
            ext_st.lock().unwrap().processing_at_first_poll,
            Some(active_processing),
            "la piste externe doit avoir le mode nuit et voix claires avant son premier bloc"
        );

        // Premier bloc reçu -> commit de la piste externe : les réglages restent actifs.
        ext_st.lock().unwrap().blocks = 1;
        play.poll_audio(&sink, 1);
        assert!(play.external_audio_active);
        assert_eq!(ext_st.lock().unwrap().processing, active_processing);
    }

    /// (b) GIVEN le réglage change pendant l'ouverture d'une piste externe THEN la nouvelle piste a la dernière valeur.
    #[test]
    fn son_pr3_externe_reglage_change_pendant_ouverture() {
        let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let peak = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (old_audio, _old_st) = TrackedAudio::new(
            AudioStart { track_id: Some(1), start_us: 5_000_000, paused: false, volume: 80 },
            Arc::clone(&live),
            &peak,
        );
        let (spawner, spawned) = make_tracked_spawner(Arc::clone(&live), Arc::clone(&peak));
        let mut play = make_play_tracked(Some(old_audio), internal_tracks_2(), spawner);
        let (sink, _events) = test_sink();

        let initial_proc = AudioProcessing {
            clear_voices: false,
            clear_voices_db: 4,
            night_mode: true,
            night_strength: utsushi_audio::NightStrength::Light,
            equalizer_db: [0; 5],
        };
        play.set_audio_processing(initial_proc);
        play.request_open_external_audio(dummy_ro_file("ext-change"), "ZZ-TEST-change.flac".into(), &sink, 1);
        let ext_st = Arc::clone(&spawned.lock().unwrap()[0].1);

        // Changement de réglage pendant l'ouverture (avant le premier bloc).
        let updated_proc = AudioProcessing {
            clear_voices: true,
            clear_voices_db: 6,
            night_mode: true,
            night_strength: utsushi_audio::NightStrength::Strong,
            equalizer_db: [0; 5],
        };
        play.set_audio_processing(updated_proc);
        assert_eq!(
            ext_st.lock().unwrap().processing,
            updated_proc,
            "le candidat en cours d'ouverture doit recevoir immédiatement le nouveau réglage"
        );

        ext_st.lock().unwrap().blocks = 1;
        play.poll_audio(&sink, 1);
        assert!(play.external_audio_active);
        assert_eq!(ext_st.lock().unwrap().processing, updated_proc);
    }

    /// (c) GIVEN l'audio initial différé (`SwapTarget::Initial` / `InitialRetry`) THEN les réglages s'appliquent.
    #[test]
    fn son_pr3_initial_differe_et_retry_recoivent_reglages() {
        use std::sync::atomic::Ordering;

        let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let peak = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (old1, _st1, old1_flag) = TrackedAudio::new_async(
            AudioStart { track_id: Some(10), start_us: 0, paused: false, volume: 80 },
            Arc::clone(&live),
            &peak,
        );
        let (old2, _st2, old2_flag) = TrackedAudio::new_async(
            AudioStart { track_id: Some(11), start_us: 0, paused: false, volume: 80 },
            Arc::clone(&live),
            &peak,
        );

        type AsyncTrackedLog = Arc<Mutex<Vec<(Option<u32>, Arc<Mutex<TrackedAudioState>>, Arc<AtomicBool>)>>>;
        let spawned: AsyncTrackedLog = Arc::new(Mutex::new(Vec::new()));
        let live_c = Arc::clone(&live);
        let peak_c = Arc::clone(&peak);
        let spawned_c = Arc::clone(&spawned);
        let retry_spawn = Box::new(move |start: AudioStart| -> Result<TrackedAudio, ErrorKind> {
            let (audio, st, flag) = TrackedAudio::new_async(start, Arc::clone(&live_c), &peak_c);
            spawned_c.lock().unwrap().push((start.track_id, st, flag));
            Ok(audio)
        });
        let plan = AudioRetry::new(VecDeque::from([AudioCandidate { rank: 1, track_id: Some(2) }]), false, retry_spawn);
        let (spawner, _unused) = make_tracked_spawner(Arc::clone(&live), Arc::clone(&peak));
        let mut play = make_play_tracked(None, internal_tracks_2(), spawner);
        play.audio_spawner = None;
        play.audio_retry = Some(plan);
        play.stopping_audio.retire(old1);
        play.stopping_audio.retire(old2);

        let desired = AudioProcessing {
            clear_voices: true,
            clear_voices_db: 3,
            night_mode: true,
            night_strength: utsushi_audio::NightStrength::Medium,
            equalizer_db: [0; 5],
        };
        play.set_audio_processing(desired);

        // 1. Audio initial différé (`SwapTarget::Initial`) en file d'attente.
        play.queued_audio_swap = Some(QueuedAudioSwap {
            target: SwapTarget::Initial { rank: 0, track_id: Some(1) },
            queued_at: Instant::now(),
        });

        let (sink, _events) = test_sink();
        // Une place se libère -> `SwapTarget::Initial` démarre.
        old1_flag.store(true, Ordering::Release);
        live.fetch_sub(1, Ordering::AcqRel);
        play.poll_audio(&sink, 1);
        assert_eq!(spawned.lock().unwrap().len(), 1);
        let first_st = Arc::clone(&spawned.lock().unwrap()[0].1);
        let first_flag = Arc::clone(&spawned.lock().unwrap()[0].2);
        assert_eq!(
            first_st.lock().unwrap().processing,
            desired,
            "SwapTarget::Initial doit recevoir audio_processing dès sa création"
        );

        // 2. La 1re piste échoue au poll -> `InitialRetry` mis en file (car old2 + first sont en arrêt).
        first_st.lock().unwrap().poll_err = Some(ErrorKind::UnsupportedAudio);
        play.poll_audio(&sink, 1);
        assert!(matches!(play.queued_audio_swap.as_ref().map(|q| &q.target), Some(SwapTarget::InitialRetry { .. })));

        // 3. Changement de réglage pendant que `InitialRetry` attend, puis libération d'une place.
        let updated = AudioProcessing {
            clear_voices: true,
            clear_voices_db: 6,
            night_mode: true,
            night_strength: utsushi_audio::NightStrength::Strong,
            equalizer_db: [0; 5],
        };
        play.set_audio_processing(updated);
        first_flag.store(true, Ordering::Release);
        live.fetch_sub(1, Ordering::AcqRel);
        play.poll_audio(&sink, 1);
        assert_eq!(spawned.lock().unwrap().len(), 2);
        let retry_st = Arc::clone(&spawned.lock().unwrap()[1].1);
        let retry_flag = Arc::clone(&spawned.lock().unwrap()[1].2);
        assert_eq!(
            retry_st.lock().unwrap().processing,
            updated,
            "InitialRetry doit recevoir la dernière valeur de audio_processing"
        );

        retry_st.lock().unwrap().blocks = 1;
        play.poll_audio(&sink, 1);
        assert!(play.audio.is_some());
        assert_eq!(retry_st.lock().unwrap().processing, updated);

        old2_flag.store(true, Ordering::Release);
        live.fetch_sub(1, Ordering::AcqRel);
        retry_flag.store(true, Ordering::Release);
        live.fetch_sub(1, Ordering::AcqRel);
        drop(play);
    }

    /// (d) Retour à la piste interne + `audio_multichannel` suit la piste réellement jouée (interne ou externe).
    #[test]
    fn son_pr3_retour_interne_et_multichannel_suit_piste_jouee() {
        let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let peak = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (old_audio, _old_st) = TrackedAudio::new(
            AudioStart { track_id: Some(1), start_us: 5_000_000, paused: false, volume: 80 },
            Arc::clone(&live),
            &peak,
        );
        let (spawner, spawned) = make_tracked_spawner(Arc::clone(&live), Arc::clone(&peak));
        // Piste interne 0 = stéréo (2 ch), piste interne 1 = 5.1 (6 ch).
        let mut tracks = AudioTracks::from_probe(&[
            utsushi_ipc::TrackInfo {
                kind: utsushi_ipc::TrackKind::Audio,
                language: Some(*b"fra"),
                title: utsushi_ipc::Title::default(),
                codec: Codec::Aac,
                channels: 2,
                sample_rate: 48_000,
                default: true,
                track_id: 1,
                forced: false,
                hearing_impaired: false,
            },
            utsushi_ipc::TrackInfo {
                kind: utsushi_ipc::TrackKind::Audio,
                language: Some(*b"eng"),
                title: utsushi_ipc::Title::default(),
                codec: Codec::Flac,
                channels: 6,
                sample_rate: 48_000,
                default: false,
                track_id: 2,
                forced: false,
                hearing_impaired: false,
            },
        ]);
        tracks.set_active(0);
        let mut play = make_play_tracked(Some(old_audio), tracks, spawner);
        let (sink, events) = test_sink();

        let proc = AudioProcessing {
            clear_voices: true,
            clear_voices_db: 4,
            night_mode: true,
            night_strength: utsushi_audio::NightStrength::Medium,
            equalizer_db: [0; 5],
        };
        play.set_audio_processing(proc);

        // 1. Ouverture d'une piste externe 5.1 (6 canaux) -> multichannel passe à true.
        play.request_open_external_audio(dummy_ro_file("ext-51"), "ZZ-TEST-51.flac".into(), &sink, 1);
        {
            let ext_st = Arc::clone(&spawned.lock().unwrap()[0].1);
            let mut st = ext_st.lock().unwrap();
            st.input_channels = 6;
            st.blocks = 1;
        }
        play.poll_audio(&sink, 1);
        assert!(play.external_audio_active);
        assert_eq!(
            audio_multichannel_events(&events).last().copied(),
            Some(true),
            "piste externe 5.1 -> audio_multichannel doit être true"
        );

        // 2. Ouverture d'une piste externe stéréo (2 canaux) -> multichannel passe à false.
        play.request_open_external_audio(dummy_ro_file("ext-20"), "ZZ-TEST-20.flac".into(), &sink, 1);
        {
            let ext_st = Arc::clone(&spawned.lock().unwrap()[1].1);
            let mut st = ext_st.lock().unwrap();
            st.input_channels = 2;
            st.blocks = 1;
        }
        play.poll_audio(&sink, 1);
        assert_eq!(
            audio_multichannel_events(&events).last().copied(),
            Some(false),
            "piste externe stéréo -> audio_multichannel doit être false"
        );

        // 3. Retour vers piste interne 5.1 (track_id 2) -> réglages appliqués dès le 1er bloc + multichannel = true.
        play.request_audio_track(2, &sink, 1);
        let ret51_st = Arc::clone(&spawned.lock().unwrap()[2].1);
        play.poll_audio(&sink, 1);
        assert_eq!(
            ret51_st.lock().unwrap().processing_at_first_poll,
            Some(proc),
            "le retour vers une piste interne doit appliquer les réglages dès le premier bloc"
        );
        ret51_st.lock().unwrap().blocks = 1;
        play.poll_audio(&sink, 1);
        assert!(!play.external_audio_active);
        assert_eq!(
            audio_multichannel_events(&events).last().copied(),
            Some(true),
            "retour vers piste interne 5.1 -> audio_multichannel doit être true"
        );

        // 4. Retour vers piste externe 5.1 puis retour piste interne stéréo (track_id 1) -> multichannel = false.
        play.request_open_external_audio(dummy_ro_file("ext-51b"), "ZZ-TEST-51b.flac".into(), &sink, 1);
        {
            let ext_st = Arc::clone(&spawned.lock().unwrap()[3].1);
            let mut st = ext_st.lock().unwrap();
            st.input_channels = 6;
            st.blocks = 1;
        }
        play.poll_audio(&sink, 1);
        assert_eq!(audio_multichannel_events(&events).last().copied(), Some(true));

        play.request_audio_track(1, &sink, 1);
        let ret20_st = Arc::clone(&spawned.lock().unwrap()[4].1);
        ret20_st.lock().unwrap().blocks = 1;
        play.poll_audio(&sink, 1);
        assert!(!play.external_audio_active);
        assert_eq!(ret20_st.lock().unwrap().processing, proc);
        assert_eq!(
            audio_multichannel_events(&events).last().copied(),
            Some(false),
            "retour vers piste interne stéréo -> audio_multichannel doit être false"
        );
    }

    // --- Normalisation entre fichiers (#7, PR 3) : essais moteur avec ScriptedAudio + MeasureRunner simulé -------

    struct RecordedMeasureRunner {
        /// Pistes mesurées dans l'ordre (`Some(id)` interne ou `None` externe/défaut).
        measured_tracks: Mutex<Vec<Option<u32>>>,
        /// Mesure renvoyée par track_id (ou valeur par défaut).
        reply_by_track:
            Mutex<std::collections::HashMap<Option<u32>, Option<utsushi_audio::normalize::LoudnessMeasure>>>,
        default_reply: Mutex<Option<utsushi_audio::normalize::LoudnessMeasure>>,
        /// Barrière optionnelle pour suspendre une mesure en vol jusqu'à libération explicite.
        gate: Mutex<Option<Arc<std::sync::atomic::AtomicBool>>>,
    }

    impl RecordedMeasureRunner {
        fn new(default_lufs: f32) -> Arc<Self> {
            Arc::new(Self {
                measured_tracks: Mutex::new(Vec::new()),
                reply_by_track: Mutex::new(std::collections::HashMap::new()),
                default_reply: Mutex::new(Some(utsushi_audio::normalize::LoudnessMeasure {
                    integrated_lufs: default_lufs,
                    true_peak_dbtp: -12.0,
                })),
                gate: Mutex::new(None),
            })
        }

        fn set_track_lufs(&self, track_id: Option<u32>, lufs: f32) {
            self.reply_by_track.lock().expect("lock").insert(
                track_id,
                Some(utsushi_audio::normalize::LoudnessMeasure { integrated_lufs: lufs, true_peak_dbtp: -12.0 }),
            );
        }

        fn set_gate(&self, gate: Option<Arc<std::sync::atomic::AtomicBool>>) {
            *self.gate.lock().expect("lock") = gate;
        }

        fn tracks(&self) -> Vec<Option<u32>> {
            self.measured_tracks.lock().expect("lock").clone()
        }
    }

    impl crate::normalization::MeasureRunner for RecordedMeasureRunner {
        fn measure(
            &self,
            _file: File,
            track_id: Option<u32>,
            cancelled: Arc<std::sync::atomic::AtomicBool>,
        ) -> Option<utsushi_audio::normalize::LoudnessMeasure> {
            self.measured_tracks.lock().expect("lock").push(track_id);
            let gate = self.gate.lock().expect("lock").clone();
            if let Some(gate) = gate {
                while !gate.load(std::sync::atomic::Ordering::Acquire) {
                    if cancelled.load(std::sync::atomic::Ordering::Acquire) {
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            if cancelled.load(std::sync::atomic::Ordering::Acquire) {
                return None;
            }
            if let Some(m) = self.reply_by_track.lock().expect("lock").get(&track_id).copied() {
                return m;
            }
            *self.default_reply.lock().expect("lock")
        }
    }

    fn wait_normalization_sync(
        play: &mut Play<ScriptedChild, DemuxChild, ScriptedAudio>,
        ctrl: &mut NormalizationController,
        sink: &Sink,
        serial: u32,
    ) {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            sync_normalization(play, ctrl, sink, serial);
            if !matches!(ctrl.status(), NormalizationStatus::Analyzing) {
                return;
            }
            assert!(Instant::now() < deadline, "timeout en attente de fin d'analyse");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn norm_events(events: &Arc<Mutex<Vec<Event>>>) -> Vec<NormalizationStatus> {
        events
            .lock()
            .expect("events")
            .iter()
            .filter_map(|e| if let Event::AudioNormalization { status, .. } = e { Some(*status) } else { None })
            .collect()
    }

    /// Point 1 : première piste refusée à l'ouverture (`poll_audio`, branche `retry.next`) ->
    /// c'est la piste réellement active qui doit être mesurée et recevoir son gain, pas la piste refusée.
    #[test]
    fn given_first_track_refused_on_open_when_retry_next_activates_second_then_active_track_is_measured() {
        let starts = Arc::new(Mutex::new(Vec::new()));
        let mut play = play_with_retry(&[3], true, Arc::clone(&starts));
        play.audio_tracks = play_with_three_tracks().audio_tracks; // rang 0 -> id 2, rang 1 -> id 3, rang 2 -> id 4
        play.audio_tracks.set_active(0);
        let (sink, events) = test_sink();

        let runner = RecordedMeasureRunner::new(-24.0);
        runner.set_track_lufs(Some(2), -12.0); // piste refusée : -6 dB
        runner.set_track_lufs(Some(3), -24.0); // piste active : +6 dB
        let mut ctrl = NormalizationController::new(NormalizationSettings::default(), runner.clone());

        // Mesure initiale lancée sur la piste 0 (id 2), puis celle-ci échoue à l'ouverture.
        let _ = ctrl.start_source(&play._file, play.audio_tracks.active_track_id());
        play.poll_audio(&sink, 1);

        assert_eq!(play.audio_tracks.active_track_id(), Some(3));
        assert!(
            matches!(play.pending_measure, Some(PendingMeasure::Internal { track_id: Some(3) })),
            "pending_measure doit cibler la piste réellement active (Some(3))"
        );

        wait_normalization_sync(&mut play, &mut ctrl, &sink, 1);
        assert!(
            runner.tracks().contains(&Some(3)),
            "la piste active Some(3) doit être mesurée : {:?}",
            runner.tracks()
        );
        assert_eq!(ctrl.status(), NormalizationStatus::Applied { gain_db: 6 });
        assert_eq!(play.audio.as_ref().unwrap().normalization_gains.last().copied(), Some(6.0));
        assert_eq!(norm_events(&events).last().copied(), Some(NormalizationStatus::Applied { gain_db: 6 }));
    }

    /// Point 2 : repli différé (`retry_initial_audio`) -> `commit_audio_swap` doit mesurer `active_track_id()`
    /// après `set_active_rank(rank)`, pas `None`.
    #[test]
    fn given_deferred_initial_fallback_when_committed_then_active_track_id_is_measured() {
        let starts = Arc::new(Mutex::new(Vec::new()));
        let mut play = play_with_retry(&[3], true, Arc::clone(&starts));
        play.audio_tracks = play_with_three_tracks().audio_tracks; // rang 0 -> id 2, rang 1 -> id 3
        play.audio = None;
        play.pending_audio_swap = Some(PendingAudioSwap {
            audio: ScriptedAudio { fail_poll: true, ..Default::default() },
            target: SwapTarget::Initial { rank: 0, track_id: Some(2) },
            started_at: Instant::now(),
            open_target_us: 0,
        });
        let (sink, _events) = test_sink();

        let runner = RecordedMeasureRunner::new(-24.0);
        runner.set_track_lufs(Some(3), -23.0); // +5 dB
        let mut ctrl = NormalizationController::new(NormalizationSettings::default(), runner.clone());

        // Premier poll : candidat initial échoue -> retry_initial_audio crée un SwapTarget::Initial de rang 1.
        play.poll_audio(&sink, 1);
        // Le candidat de repli reçoit un bloc -> commit_audio_swap.
        play.pending_audio_swap.as_mut().expect("candidat repli").audio.blocks = 1;
        play.poll_audio(&sink, 1);

        assert_eq!(play.audio_tracks.active_track_id(), Some(3));
        assert!(
            matches!(play.pending_measure, Some(PendingMeasure::Internal { track_id: Some(3) })),
            "commit_audio_swap après retry_initial_audio doit programmer track_id = Some(3), pas None"
        );

        wait_normalization_sync(&mut play, &mut ctrl, &sink, 1);
        assert_eq!(runner.tracks(), vec![Some(3)]);
        assert_eq!(ctrl.status(), NormalizationStatus::Applied { gain_db: 5 });
        assert_eq!(play.audio.as_ref().unwrap().normalization_gains.last().copied(), Some(5.0));
    }

    /// Point 3a : relance du son sur la même piste (`start_same_audio` : décodeur coincé, son retombé, piste externe) ->
    /// le gain connu est rendu au nouveau fil avant le premier son sans nouvelle analyse ; une analyse en cours continue.
    #[test]
    fn given_known_gain_when_same_audio_relaunches_then_gain_is_reapplied_without_reanalyzing() {
        let starts = Arc::new(Mutex::new(Vec::new()));
        let mut play = play_with_sound(&starts);
        let (sink, _events) = test_sink();

        let runner = RecordedMeasureRunner::new(-24.0); // +6 dB
        let mut ctrl = NormalizationController::new(NormalizationSettings::default(), runner.clone());
        let init = ctrl.start_source(&play._file, play.audio_tracks.active_track_id());
        play.set_normalization_gain_db(init.gain_db);
        wait_normalization_sync(&mut play, &mut ctrl, &sink, 1);
        assert_eq!(ctrl.status(), NormalizationStatus::Applied { gain_db: 6 });
        assert_eq!(runner.tracks().len(), 1);

        // 1) Décodeur coincé : relance automatique sur la même piste.
        {
            let audio = play.audio.as_mut().unwrap();
            audio.stuck = true;
            audio.fail_poll = true;
        }
        play.poll_audio(&sink, 1);
        assert!(play.pending_measure.is_none(), "même piste : aucune nouvelle analyse");
        assert_eq!(
            play.audio.as_ref().unwrap().normalization_gains,
            vec![6.0],
            "le nouveau fil doit recevoir +6 dB avant son premier son"
        );
        sync_normalization(&mut play, &mut ctrl, &sink, 1);
        assert_eq!(runner.tracks().len(), 1, "aucune analyse supplémentaire");

        // 2) Son retombé puis reclic sur la piste déjà active (`request_audio_track` -> `start_same_audio(Some(0), None)`).
        play.clear_active_audio();
        play.reap_stopping_audio();
        play.request_audio_track(2, &sink, 1);
        assert!(play.pending_measure.is_none(), "reclic sur la même piste : aucune nouvelle analyse");
        assert_eq!(play.audio.as_ref().unwrap().normalization_gains, vec![6.0]);
        assert_eq!(runner.tracks().len(), 1);

        // 3) Piste externe relancée après panne (`request_select_external_audio` -> `start_same_audio(None, None)`).
        play.external_audio =
            Some(ExternalAudioSource { file: dummy_ro_file("relaunch-ext"), label: "ZZ-TEST-ext.wav".into() });
        play.external_audio_active = true;
        play.audio_spawner =
            Some(Box::new(|_f, start| Ok(ScriptedAudio { track_id: start.track_id, ..Default::default() })));
        play.clear_active_audio();
        play.reap_stopping_audio();
        play.request_select_external_audio(&sink, 1);
        assert!(play.pending_measure.is_none(), "relance piste externe : aucune nouvelle analyse");
        assert_eq!(play.audio.as_ref().unwrap().normalization_gains, vec![6.0]);
        assert_eq!(runner.tracks().len(), 1);

        // 4) Une analyse en cours sur la même piste continue pendant la relance et s'applique ensuite.
        play.external_audio_active = false;
        let gate = Arc::new(std::sync::atomic::AtomicBool::new(false));
        runner.set_gate(Some(Arc::clone(&gate)));
        runner.set_track_lufs(Some(2), -22.0); // +4 dB
        let start_u = ctrl.start_source(&play._file, Some(2));
        play.set_normalization_gain_db(start_u.gain_db);
        assert_eq!(ctrl.status(), NormalizationStatus::Analyzing);
        {
            let audio = play.audio.as_mut().unwrap();
            audio.blocks = 5;
            audio.stuck = true;
            audio.fail_poll = true;
        }
        play.poll_audio(&sink, 1);
        assert!(play.pending_measure.is_none(), "l'analyse en cours ne doit pas être relancée");
        gate.store(true, std::sync::atomic::Ordering::Release);
        wait_normalization_sync(&mut play, &mut ctrl, &sink, 1);
        assert_eq!(runner.tracks().len(), 2, "aucune analyse supplémentaire pendant la relance");
        assert_eq!(ctrl.status(), NormalizationStatus::Applied { gain_db: 4 });
        assert_eq!(play.audio.as_ref().unwrap().normalization_gains.last().copied(), Some(4.0));
    }

    /// Point 3b : relance vers une autre piste (`begin_switch` avant le premier bloc -> `start_same_audio(Some(autre))`) ->
    /// 0 dB, ancien résultat ignoré, nouvelle piste analysée ; si elle est refusée et que l'ancienne repart,
    /// c'est l'ancienne qui est normalisée.
    #[test]
    fn given_switch_during_relaunch_when_accepted_or_refused_then_active_track_is_normalized() {
        let starts = Arc::new(Mutex::new(Vec::new()));
        let mut play = play_with_sound(&starts);
        let (sink, _events) = test_sink();

        let runner = RecordedMeasureRunner::new(-24.0);
        runner.set_track_lufs(Some(2), -24.0); // piste 0 (id 2) -> +6 dB
        runner.set_track_lufs(Some(3), -14.0); // piste 1 (id 3) -> -4 dB
        let mut ctrl = NormalizationController::new(NormalizationSettings::default(), runner.clone());
        let init = ctrl.start_source(&play._file, Some(2));
        play.set_normalization_gain_db(init.gain_db);
        wait_normalization_sync(&mut play, &mut ctrl, &sink, 1);
        assert_eq!(ctrl.status(), NormalizationStatus::Applied { gain_db: 6 });

        // Le son se coince et se relance (0 bloc reçu pour l'instant).
        {
            let audio = play.audio.as_mut().unwrap();
            audio.stuck = true;
            audio.fail_poll = true;
        }
        play.poll_audio(&sink, 1);
        assert_eq!(play.audio.as_ref().unwrap().blocks, 0);

        // Avant le premier bloc, l'utilisateur bascule sur la piste 1 (id 3).
        play.begin_switch(1);
        assert!(
            matches!(play.pending_measure, Some(PendingMeasure::Internal { track_id: Some(3) })),
            "autre piste : la nouvelle piste (Some(3)) doit être analysée"
        );
        // Le nouveau fil repart à 0 dB (ne reçoit PAS l'ancien +6 dB).
        assert!(
            play.audio.as_ref().unwrap().normalization_gains.iter().all(|&g| g == 0.0),
            "autre piste : ne doit pas hériter du gain de l'ancienne piste : {:?}",
            play.audio.as_ref().unwrap().normalization_gains
        );
        wait_normalization_sync(&mut play, &mut ctrl, &sink, 1);
        assert_eq!(ctrl.status(), NormalizationStatus::Applied { gain_db: -4 });
        assert_eq!(play.audio.as_ref().unwrap().normalization_gains.last().copied(), Some(-4.0));

        // Maintenant cette piste 1 est refusée avant son premier bloc -> l'ancienne (piste 0, id 2) repart.
        {
            let audio = play.audio.as_mut().unwrap();
            audio.blocks = 0;
            audio.fail_poll = true;
            audio.failure = Some(ErrorKind::UnsupportedAudio);
        }
        play.poll_audio(&sink, 1);
        assert_eq!(play.audio_tracks.active_track_id(), Some(2));
        assert!(
            matches!(play.pending_measure, Some(PendingMeasure::Internal { track_id: Some(2) })),
            "si la nouvelle piste est refusée et l'ancienne repart, l'ancienne (Some(2)) doit être normalisée"
        );
        wait_normalization_sync(&mut play, &mut ctrl, &sink, 1);
        assert_eq!(ctrl.status(), NormalizationStatus::Applied { gain_db: 6 });
        assert_eq!(play.audio.as_ref().unwrap().normalization_gains.last().copied(), Some(6.0));
    }

    /// Point 4 : bascule refusée (`begin_switch` -> `Err(kind)`) : ne rien annuler au début de la bascule,
    /// ne pas appliquer de résultat tant que `pending_switch` est présent, puis reprise normale si `Err`
    /// (y compris changement du volume visé).
    #[test]
    fn given_refused_switch_when_error_returns_then_previous_analysis_resumes_and_target_change_works() {
        let mut play = play_with_three_tracks(); // piste 0 active (id 2)
        let (sink, events) = test_sink();

        let runner = RecordedMeasureRunner::new(-24.0); // +6 dB à -18 LUFS
        let gate = Arc::new(std::sync::atomic::AtomicBool::new(false));
        runner.set_gate(Some(Arc::clone(&gate)));
        let mut ctrl = NormalizationController::new(NormalizationSettings::default(), runner.clone());

        let init = ctrl.start_source(&play._file, Some(2));
        play.set_normalization_gain_db(init.gain_db);
        assert_eq!(ctrl.status(), NormalizationStatus::Analyzing);

        // Début de bascule vers la piste 1 (id 3) : l'analyse précédente ne doit PAS être annulée.
        play.begin_switch(1);
        assert!(play.pending_switch.is_some());
        sync_normalization(&mut play, &mut ctrl, &sink, 1);

        // Le résultat de la piste précédente arrive PENDANT pending_switch : il ne doit pas encore être appliqué.
        gate.store(true, std::sync::atomic::Ordering::Release);
        std::thread::sleep(Duration::from_millis(30));
        sync_normalization(&mut play, &mut ctrl, &sink, 1);
        assert_eq!(
            ctrl.status(),
            NormalizationStatus::Analyzing,
            "tant que pending_switch est présent, le résultat ne doit pas être appliqué"
        );

        // La bascule est refusée (`Err(UnsupportedAudio)`) : la piste précédente continue et récupère son résultat.
        play.audio.as_mut().unwrap().results.push_back(Err(ErrorKind::UnsupportedAudio));
        play.poll_audio(&sink, 1);
        assert!(play.pending_switch.is_none());
        wait_normalization_sync(&mut play, &mut ctrl, &sink, 1);
        assert_eq!(ctrl.status(), NormalizationStatus::Applied { gain_db: 6 });
        assert_eq!(play.audio.as_ref().unwrap().normalization_gains.last().copied(), Some(6.0));
        assert_eq!(norm_events(&events).last().copied(), Some(NormalizationStatus::Applied { gain_db: 6 }));

        // Changement du volume visé après bascule refusée (-18 -> -16 LUFS => +8 dB) : doit avoir un effet immédiat.
        let updated = ctrl
            .update_settings(NormalizationSettings { enabled: true, target_lufs: -16.0 })
            .expect("le changement de cible doit recalculer le gain");
        play.set_normalization_gain_db(updated.gain_db);
        assert_eq!(updated.status, NormalizationStatus::Applied { gain_db: 8 });
        assert_eq!(play.audio.as_ref().unwrap().normalization_gains.last().copied(), Some(8.0));
        assert_eq!(runner.tracks(), vec![Some(2)], "aucune nouvelle analyse après refus de bascule");
    }

    /// Bascule interne réussie (`begin_switch` -> `Ok(track_id)`) : la nouvelle piste est mesurée et son gain appliqué.
    #[test]
    fn given_internal_switch_when_ok_then_new_track_is_measured_and_applied() {
        let mut play = play_with_three_tracks(); // piste 0 active (id 2), piste 2 (id 4)
        let (sink, _events) = test_sink();

        let runner = RecordedMeasureRunner::new(-24.0);
        runner.set_track_lufs(Some(2), -24.0); // +6 dB
        runner.set_track_lufs(Some(4), -13.0); // -5 dB
        let mut ctrl = NormalizationController::new(NormalizationSettings::default(), runner.clone());

        let init = ctrl.start_source(&play._file, Some(2));
        play.set_normalization_gain_db(init.gain_db);
        wait_normalization_sync(&mut play, &mut ctrl, &sink, 1);
        assert_eq!(ctrl.status(), NormalizationStatus::Applied { gain_db: 6 });

        play.begin_switch(2);
        play.audio.as_mut().unwrap().results.push_back(Ok(4));
        play.poll_audio(&sink, 1);
        assert!(matches!(play.pending_measure, Some(PendingMeasure::Internal { track_id: Some(4) })));

        wait_normalization_sync(&mut play, &mut ctrl, &sink, 1);
        assert_eq!(runner.tracks(), vec![Some(2), Some(4)]);
        assert_eq!(ctrl.status(), NormalizationStatus::Applied { gain_db: -5 });
        assert_eq!(play.audio.as_ref().unwrap().normalization_gains.last().copied(), Some(-5.0));
    }

    /// Piste externe (`request_open_external_audio` -> `commit_audio_swap`) : mesure externe (`track_id: None`) et gain appliqué.
    #[test]
    fn given_external_audio_when_committed_then_external_file_is_measured_and_applied() {
        let mut play = play_with_three_tracks();
        play.audio_spawner =
            Some(Box::new(|_f, start| Ok(ScriptedAudio { track_id: start.track_id, blocks: 1, ..Default::default() })));
        let (sink, _events) = test_sink();

        let runner = RecordedMeasureRunner::new(-24.0);
        runner.set_track_lufs(None, -27.0); // +9 dB pour la piste externe
        let mut ctrl = NormalizationController::new(NormalizationSettings::default(), runner.clone());

        play.request_open_external_audio(dummy_ro_file("norm-ext"), "ZZ-TEST-ext.flac".into(), &sink, 1);
        play.poll_audio(&sink, 1);
        assert!(play.external_audio_active);
        assert!(matches!(play.pending_measure, Some(PendingMeasure::External { .. })));

        wait_normalization_sync(&mut play, &mut ctrl, &sink, 1);
        assert_eq!(runner.tracks(), vec![None]);
        assert_eq!(ctrl.status(), NormalizationStatus::Applied { gain_db: 9 });
        assert_eq!(play.audio.as_ref().unwrap().normalization_gains.last().copied(), Some(9.0));
    }

    /// Cas A : piste A active, relance, bascule vers B avant le premier bloc, B mesurée, puis B retombe et
    /// `relaunch_stuck_audio` abandonne -> reclic sur A doit rejouer A à 0 dB, mesurer A et appliquer son gain.
    #[test]
    fn given_abandoned_relaunch_after_switch_when_user_reclicks_active_track_then_it_replays_at_zero_db_and_is_remeasured()
     {
        let starts = Arc::new(Mutex::new(Vec::new()));
        let mut play = play_with_sound(&starts);
        let (sink, _events) = test_sink();

        let runner = RecordedMeasureRunner::new(-24.0);
        runner.set_track_lufs(Some(2), -24.0); // piste A (index 0, id 2) -> +6 dB
        runner.set_track_lufs(Some(3), -14.0); // piste B (index 1, id 3) -> -4 dB
        let mut ctrl = NormalizationController::new(NormalizationSettings::default(), runner.clone());
        let init = ctrl.start_source(&play._file, Some(2));
        play.set_normalization_gain_db(init.gain_db);
        wait_normalization_sync(&mut play, &mut ctrl, &sink, 1);
        assert_eq!(ctrl.status(), NormalizationStatus::Applied { gain_db: 6 });

        // Décodeur coincé sur A -> relance sans bloc reçu.
        {
            let audio = play.audio.as_mut().unwrap();
            audio.stuck = true;
            audio.fail_poll = true;
        }
        play.poll_audio(&sink, 1);
        assert_eq!(play.audio.as_ref().unwrap().blocks, 0);

        // Bascule vers B avant le premier bloc -> B est mesurée (-4 dB).
        play.begin_switch(1);
        wait_normalization_sync(&mut play, &mut ctrl, &sink, 1);
        assert_eq!(ctrl.status(), NormalizationStatus::Applied { gain_db: -4 });
        assert_eq!(play.audio.as_ref().unwrap().normalization_gains.last().copied(), Some(-4.0));

        // B retombe sans bloc et `relaunch_stuck_audio` abandonne immédiatement (lancement impossible) :
        // `normalization_gain_db` vaut toujours -4 dB (celui de B).
        let saved_retry = play.audio_retry.take();
        {
            let audio = play.audio.as_mut().unwrap();
            audio.blocks = 0;
            audio.fail_poll = true;
            audio.failure = Some(ErrorKind::AudioStopped);
        }
        play.poll_audio(&sink, 1);
        assert!(play.audio.is_none(), "relaunch_stuck_audio doit abandonner");
        assert_eq!(play.audio_tracks.active_track_id(), Some(2));

        // Reclic sur A : doit repartir à 0 dB (pas -4 dB de B), programmer la mesure de A, puis appliquer +6 dB.
        play.audio_retry = saved_retry;
        play.request_audio_track(2, &sink, 1);
        assert!(play.audio.is_some(), "le reclic sur A doit relancer le son");
        assert!(
            play.audio.as_ref().unwrap().normalization_gains.iter().all(|&g| g == 0.0),
            "A ne doit pas rejouer avec le gain de B : {:?}",
            play.audio.as_ref().unwrap().normalization_gains
        );
        assert!(
            matches!(play.pending_measure, Some(PendingMeasure::Internal { track_id: Some(2) })),
            "pending_measure doit cibler A (Some(2))"
        );

        wait_normalization_sync(&mut play, &mut ctrl, &sink, 1);
        assert_eq!(runner.tracks().last().copied(), Some(Some(2)), "c'est bien A qui doit être mesurée");
        assert_eq!(ctrl.status(), NormalizationStatus::Applied { gain_db: 6 });
        assert_eq!(play.audio.as_ref().unwrap().normalization_gains.last().copied(), Some(6.0));
    }

    /// Cas B : dans `poll_audio`, branche "refusée, et la piste active repart", si `start_same_audio(None, ..)`
    /// échoue, le contrôleur garde la source refusée B -> un reclic ultérieur sur A doit repartir à 0 dB,
    /// mesurer A et appliquer son gain.
    #[test]
    fn given_refused_switch_when_relaunch_of_active_track_fails_then_reclick_replays_at_zero_db_and_measures_active_track()
     {
        let starts = Arc::new(Mutex::new(Vec::new()));
        let mut play = play_with_sound(&starts);
        let (sink, _events) = test_sink();

        let runner = RecordedMeasureRunner::new(-24.0);
        runner.set_track_lufs(Some(2), -24.0); // piste A (index 0, id 2) -> +6 dB
        runner.set_track_lufs(Some(3), -14.0); // piste B (index 1, id 3) -> -4 dB
        let mut ctrl = NormalizationController::new(NormalizationSettings::default(), runner.clone());
        let init = ctrl.start_source(&play._file, Some(2));
        play.set_normalization_gain_db(init.gain_db);
        wait_normalization_sync(&mut play, &mut ctrl, &sink, 1);
        assert_eq!(ctrl.status(), NormalizationStatus::Applied { gain_db: 6 });

        // Décodeur coincé sur A -> relance, puis bascule vers B avant le premier bloc -> B mesurée (-4 dB).
        {
            let audio = play.audio.as_mut().unwrap();
            audio.stuck = true;
            audio.fail_poll = true;
        }
        play.poll_audio(&sink, 1);
        play.begin_switch(1);
        wait_normalization_sync(&mut play, &mut ctrl, &sink, 1);
        assert_eq!(ctrl.status(), NormalizationStatus::Applied { gain_db: -4 });

        // B est refusée avant son premier bloc, mais la relance de A (`start_same_audio(None, ..)`) échoue.
        let saved_retry = play.audio_retry.take();
        {
            let audio = play.audio.as_mut().unwrap();
            audio.blocks = 0;
            audio.fail_poll = true;
            audio.failure = Some(ErrorKind::UnsupportedAudio);
        }
        play.poll_audio(&sink, 1);
        assert!(play.audio.is_none());
        assert!(matches!(play.pending_measure, Some(PendingMeasure::Cancel)));
        sync_normalization(&mut play, &mut ctrl, &sink, 1);
        assert_eq!(ctrl.status(), NormalizationStatus::NoEffect);

        // L'utilisateur reclique sur A lorsque le lancement redevient possible.
        play.audio_retry = saved_retry;
        play.request_audio_track(2, &sink, 1);
        assert!(play.audio.is_some(), "le reclic sur A doit relancer le son");
        assert!(
            play.audio.as_ref().unwrap().normalization_gains.iter().all(|&g| g == 0.0),
            "A doit repartir à 0 dB : {:?}",
            play.audio.as_ref().unwrap().normalization_gains
        );
        assert!(
            matches!(play.pending_measure, Some(PendingMeasure::Internal { track_id: Some(2) })),
            "pending_measure doit cibler A (Some(2))"
        );

        wait_normalization_sync(&mut play, &mut ctrl, &sink, 1);
        assert_eq!(runner.tracks().last().copied(), Some(Some(2)), "c'est bien A qui doit être mesurée");
        assert_eq!(ctrl.status(), NormalizationStatus::Applied { gain_db: 6 });
        assert_eq!(play.audio.as_ref().unwrap().normalization_gains.last().copied(), Some(6.0));
    }

    /// Correctif `engine.rs:1791` : après panne sur la piste active A + reclic sur A (`announce == Some(0)`),
    /// si A est refusée avant le premier bloc puis relancée par `start_same_audio(None, ..)`, A doit retrouver
    /// son gain connu (+6 dB, cohérent avec le menu) et non 0 dB.
    #[test]
    fn given_active_track_reclicked_after_failure_when_refused_before_first_block_then_relaunch_keeps_known_gain() {
        let starts = Arc::new(Mutex::new(Vec::new()));
        let mut play = play_with_sound(&starts);
        let (sink, _events) = test_sink();

        let runner = RecordedMeasureRunner::new(-24.0);
        runner.set_track_lufs(Some(2), -24.0); // piste A (index 0, id 2) -> +6 dB
        let mut ctrl = NormalizationController::new(NormalizationSettings::default(), runner);
        let init = ctrl.start_source(&play._file, Some(2));
        play.set_normalization_gain_db(init.gain_db);
        wait_normalization_sync(&mut play, &mut ctrl, &sink, 1);
        assert_eq!(ctrl.status(), NormalizationStatus::Applied { gain_db: 6 });
        assert_eq!(play.audio.as_ref().unwrap().normalization_gains.last().copied(), Some(6.0));

        // Panne sur A sans bloc reçu après relance impossible -> `play.audio` devient `None`, A reste active.
        let saved_retry = play.audio_retry.take();
        {
            let audio = play.audio.as_mut().unwrap();
            audio.fail_poll = true;
            audio.failure = Some(ErrorKind::AudioStopped);
        }
        play.poll_audio(&sink, 1);
        assert!(play.audio.is_none());
        assert_eq!(play.audio_tracks.active(), Some(0));

        // Reclic sur la même piste active A (`announce == Some(0)`), qui échoue en `UnsupportedAudio` avant le 1er bloc.
        play.audio_retry = saved_retry;
        play.request_audio_track(2, &sink, 1);
        assert!(play.audio.is_some());
        {
            let audio = play.audio.as_mut().unwrap();
            audio.blocks = 0;
            audio.fail_poll = true;
            audio.failure = Some(ErrorKind::UnsupportedAudio);
        }
        play.poll_audio(&sink, 1);

        // `start_same_audio(None, ..)` a relancé A : le gain appliqué doit rester +6 dB, cohérent avec le menu.
        assert_eq!(ctrl.status(), NormalizationStatus::Applied { gain_db: 6 });
        assert_eq!(
            play.audio.as_ref().unwrap().normalization_gains.last().copied(),
            Some(6.0),
            "la piste active relancée doit conserver son gain connu (+6 dB), pas repartir à 0 dB"
        );
    }

    /// Defaut 1 : si la copie du descripteur d'un fichier audio externe echoue, l'ancienne mesure est annulee,
    /// tout resultat tardif de l'ancienne piste est ignore, le gain reste a 0 dB et le menu n'affiche plus l'ancien gain.
    #[test]
    fn given_external_audio_when_descriptor_clone_fails_then_previous_measure_cancelled_and_menu_reset() {
        let starts = Arc::new(Mutex::new(Vec::new()));
        let mut play = play_with_sound(&starts);
        let (sink, events) = test_sink();

        let runner = RecordedMeasureRunner::new(-24.0); // +6 dB
        let gate = Arc::new(std::sync::atomic::AtomicBool::new(false));
        runner.set_gate(Some(Arc::clone(&gate)));
        let mut ctrl = NormalizationController::new(NormalizationSettings::default(), runner);

        // 1. Piste interne deja mesuree a +6 dB, puis seconde mesure interne en cours (bloquee sur gate).
        let init = ctrl.start_source(&play._file, Some(2));
        play.set_normalization_gain_db(init.gain_db);
        assert_eq!(ctrl.status(), NormalizationStatus::Analyzing);

        // 2. Bascule vers un fichier audio externe dont `try_clone()` echoue.
        play.normalization_gain_db = 0.0;
        play.normalized_track = None;
        play.pending_measure = pending_measure_for_external(Err(std::io::Error::other("clone failed")));
        sync_normalization(&mut play, &mut ctrl, &sink, 1);

        // 3. Le resultat tardif de l'ancienne piste arrive apres le changement vers la piste externe.
        gate.store(true, std::sync::atomic::Ordering::Release);
        std::thread::sleep(Duration::from_millis(30));
        sync_normalization(&mut play, &mut ctrl, &sink, 1);

        assert_eq!(
            ctrl.status(),
            NormalizationStatus::NoEffect,
            "l'ancienne mesure doit etre annulee et le menu remis a NoEffect"
        );
        assert_eq!(
            norm_events(&events).last().copied(),
            Some(NormalizationStatus::NoEffect),
            "le menu doit recevoir NoEffect quand la copie du descripteur externe echoue"
        );
        assert_eq!(play.normalization_gain_db, 0.0, "aucun gain de l'ancienne piste ne doit s'appliquer");
    }

    /// Defaut 2 : si la piste demandee pendant une relance est refusee et que la relance de l'ancienne echoue aussi,
    /// aucun son ne joue et le menu ne doit plus afficher le gain de la piste refusee.
    #[test]
    fn given_refused_switch_during_relaunch_when_fallback_relaunch_fails_then_menu_clears_gain() {
        let starts = Arc::new(Mutex::new(Vec::new()));
        let mut play = play_with_sound(&starts);
        let (sink, events) = test_sink();

        let runner = RecordedMeasureRunner::new(-24.0);
        runner.set_track_lufs(Some(2), -24.0); // piste 0 (id 2) -> +6 dB
        runner.set_track_lufs(Some(3), -14.0); // piste 1 (id 3) -> -4 dB
        let mut ctrl = NormalizationController::new(NormalizationSettings::default(), runner);
        let init = ctrl.start_source(&play._file, Some(2));
        play.set_normalization_gain_db(init.gain_db);
        wait_normalization_sync(&mut play, &mut ctrl, &sink, 1);
        assert_eq!(ctrl.status(), NormalizationStatus::Applied { gain_db: 6 });

        // Le son se coince et se relance (0 bloc recu).
        {
            let audio = play.audio.as_mut().unwrap();
            audio.stuck = true;
            audio.fail_poll = true;
        }
        play.poll_audio(&sink, 1);

        // Bascule sur la piste 1 (id 3) avant le 1er bloc -> mesure de la piste 1 (-4 dB).
        play.begin_switch(1);
        wait_normalization_sync(&mut play, &mut ctrl, &sink, 1);
        assert_eq!(ctrl.status(), NormalizationStatus::Applied { gain_db: -4 });

        // La relance de l'ancienne piste echouera aussi (`audio_retry` retire).
        play.audio_retry = None;
        play.audio_spawner = None;

        // La piste 1 demandee est refusee avant son premier bloc -> relance de l'ancienne echoue aussi.
        {
            let audio = play.audio.as_mut().unwrap();
            audio.blocks = 0;
            audio.fail_poll = true;
            audio.failure = Some(ErrorKind::UnsupportedAudio);
        }
        play.poll_audio(&sink, 1);
        sync_normalization(&mut play, &mut ctrl, &sink, 1);

        assert!(play.audio.is_none(), "aucun son ne joue apres double echec");
        assert_eq!(play.normalization_gain_db, 0.0, "gain remis a 0 dB");
        assert_eq!(
            ctrl.status(),
            NormalizationStatus::NoEffect,
            "le controleur ne doit plus garder le gain (-4 dB) de la piste refusee"
        );
        assert_eq!(
            norm_events(&events).last().copied(),
            Some(NormalizationStatus::NoEffect),
            "le menu ne doit plus afficher le gain de la piste refusee"
        );
    }
}
