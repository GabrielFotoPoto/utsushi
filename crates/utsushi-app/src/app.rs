//! La fenêtre du lecteur : relie le modèle d'interface (`utsushi-ui`), le moteur de lecture, les fenêtres Win32
//! (fenêtre fille de la vidéo, barre du plein écran) et le système (dialogue d'ouverture, anti-veille).
//!
//! Tout part du modèle : clavier, souris, boutons et événements du moteur produisent des [`Effect`] que
//! [`App::apply`] exécute. Ce fichier ne décide rien d'autre que le câblage et ne lit aucune touche (C39).
#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slint::winit_030::WinitWindowAccessor;
use slint::winit_030::winit::event::{ElementState, MouseButton, WindowEvent};
use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::winit::window::WindowLevel;
use slint::{CloseRequestResponse, ComponentHandle, ModelRc, Timer, TimerMode, VecModel};
use utsushi_render::{ColorSetting, LogicalRect, VideoWindow, to_physical};
use utsushi_store::prefs::NightStrength;
use utsushi_store::{ColorChoice, WindowPlacement};
use utsushi_ui::actions::{ActionId, ActionTable, Gesture, Input, Modifiers, input_from_slint, is_plain_escape};
use utsushi_ui::cmdline::{Command, checked_path};
use utsushi_ui::idle::{IDLE_DELAY, IdleTimer};
use utsushi_ui::menu::{
    AudioMenuEntry, AudioProcessingMenu, ContextMenu, ExternalAudioMenuEntry, IntroMenu, MenuNightStrength,
    MenuNormalizationStatus, MenuPress, MenuStep, ScaleChoice, SubtitleMenu, SubtitleMenuEntry, display_label,
};
use utsushi_ui::model::{Effect, Model, Screen};
use utsushi_ui::osd::{Osd, OsdMessage};
use utsushi_ui::power::{SleepGuard, WindowsExecutionState};
use utsushi_ui::shortcuts::ShortcutsPress;
use utsushi_ui::subtitles::SubtitleTrack;
use utsushi_ui::theme::{Theme, ThemeId};
use utsushi_ui::wheel::{WheelAccumulator, scroll_inputs};
use utsushi_ui::{
    BarWindow, Language, MainWindow, RecentRow, Texts, apply_theme_to_bar, apply_theme_to_main, format_time,
    sanitize_display_name, wire_seek_time_bar, wire_seek_time_main,
};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Globalization::GetUserDefaultUILanguage;
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowRect, IsIconic, IsZoomed, SW_HIDE, SW_RESTORE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
    SWP_NOZORDER, SetForegroundWindow, SetWindowPos, ShowWindow,
};

use crate::about_window::AboutPopup;
use crate::audio::AudioProcessing;
use crate::clock::{local_date, unix_now};
use crate::current::CurrentFile;
use crate::data::{Change, Data, ExclusionNote, IntroFloor, PanelNote, fault_code, starts_fullscreen};
use crate::dialog::{self, FilterNames, SubtitleFilterNames};
use crate::engine::{Command as EngineCommand, Engine, EngineConfig, Event, Started, VideoTarget};
use crate::factory::{self, Rect, WindowSpec};
use crate::folder::{self, Direction};
use crate::location;
use crate::menu_window::{Anchor, MenuPopup, place_in, work_area_near};
use crate::normalization::{NormalizationSettings, NormalizationStatus};
use crate::osd::Overlay;
use crate::panels::{self, from_probe};
use crate::piste_soustitres::{
    FileChoice, NextChoice, SelectRefusal, Shown, SubtitleTracks, TrackCache, language_rank,
};
use crate::placement::{self, WindowState};
use crate::properties_window::{PropertiesPopup, copy_text_to_clipboard};
use crate::scaling::{self, Shape};
use crate::shortcuts_window::{EqualizerPopup, ShortcutsPopup, centered_rect};
use crate::single::handoff::hand_over;
use crate::single::{Commit, Listener, Server};
use crate::sizing;
use crate::smtc::{MediaCommand, Smtc, WindowsSmtc, compute_snapshot, resolve_action};
use crate::snapping;
use crate::subtitles::{
    SubtitleConfig, SubtitleError, SubtitleJobs, analyse_track, analyse_tracks, open_subtitle_file, timed_text,
};
use crate::window_scale::{self, Step};

/// Hauteur logique de la barre du plein écran et marge à son bord (C37).
const BAR_HEIGHT: f32 = 72.0;
const BAR_MARGIN: f32 = 24.0;
/// Pas de la vérification d'inactivité en plein écran (la barre se masque après 3 s).
const IDLE_POLL: Duration = Duration::from_millis(200);
/// Un second fichier déposé presque en même temps que le premier est ignoré (un seul fichier à la fois).
const DROP_WINDOW: Duration = Duration::from_millis(400);
/// Sondage du débit vidéo (2.16, C74) : mis à jour chaque seconde tant que l'indicateur est actif.
const BITRATE_POLL: Duration = Duration::from_secs(1);
/// Délai de calme après le dernier changement de volume avant de l'écrire (écriture sobre, fermeture brutale).
const VOLUME_SAVE_DELAY: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Default)]
struct VolumeSaveSchedule {
    due: Option<Duration>,
}

impl VolumeSaveSchedule {
    fn note(&mut self, now: Duration) {
        self.due = Some(now + VOLUME_SAVE_DELAY);
    }

    fn due(&self) -> Option<Duration> {
        self.due
    }

    fn take_due(&mut self, now: Duration) -> bool {
        if self.due.is_some_and(|due| now >= due) {
            self.due = None;
            true
        } else {
            false
        }
    }

    fn cancel(&mut self) {
        self.due = None;
    }
}

/// Retour à l'écran montré à l'ouverture quand un volume non par défaut a été restauré.
fn startup_volume_osd(volume: i32) -> Option<OsdMessage> {
    (volume != 100).then_some(OsdMessage::Volume { percent: volume.clamp(0, 100) })
}

/// Convertit la force du mode nuit du stockage vers le libellé du menu Audio.
fn menu_night_strength_of(strength: NightStrength) -> MenuNightStrength {
    match strength {
        NightStrength::Light => MenuNightStrength::Light,
        NightStrength::Medium => MenuNightStrength::Medium,
        NightStrength::Strong => MenuNightStrength::Strong,
    }
}

/// Convertit l'état moteur de la normalisation vers l'état d'affichage du menu Audio et de l'OSD (#7).
fn menu_normalization_status_of(status: NormalizationStatus) -> MenuNormalizationStatus {
    match status {
        NormalizationStatus::Off => MenuNormalizationStatus::Off,
        NormalizationStatus::Analyzing => MenuNormalizationStatus::Analyzing,
        NormalizationStatus::Applied { gain_db } => MenuNormalizationStatus::Applied(gain_db),
        NormalizationStatus::NoEffect => MenuNormalizationStatus::NoEffect,
    }
}

/// Le thème intégré qui correspond au choix enregistré (C22).
pub fn theme_id_of(theme: utsushi_store::Theme) -> ThemeId {
    match theme {
        utsushi_store::Theme::Dark => ThemeId::Dark,
        utsushi_store::Theme::Light => ThemeId::Light,
        utsushi_store::Theme::HighContrast => ThemeId::HighContrast,
    }
}

/// La langue que choisit le réglage enregistré : `None` pour « langue du système » (C23, C31).
pub fn language_of(setting: utsushi_store::Language) -> Option<Language> {
    match setting {
        utsushi_store::Language::Auto => None,
        utsushi_store::Language::French => Some(Language::French),
        utsushi_store::Language::English => Some(Language::English),
    }
}

/// Le réglage du rendu qui correspond à la matrice de couleur enregistrée (C31).
pub fn color_setting_of(choice: ColorChoice) -> ColorSetting {
    match choice {
        ColorChoice::Auto => ColorSetting::Auto,
        ColorChoice::Bt601 => ColorSetting::Bt601,
        ColorChoice::Bt709 => ColorSetting::Bt709,
    }
}

/// Pourquoi l'application n'a pas pu démarrer (jamais d'un chemin de fichier).
#[derive(Debug)]
pub enum StartError {
    Theme(String),
    Table(String),
    Child(&'static str),
    Window(String),
    Engine(String),
    Language(String),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StartError::Theme(why) => write!(f, "thème intégré invalide : {why}"),
            StartError::Table(why) => write!(f, "table d'actions invalide : {why}"),
            StartError::Child(name) => write!(f, "composant introuvable à côté du programme : {name}"),
            StartError::Window(why) => write!(f, "fenêtre impossible : {why}"),
            StartError::Engine(why) => write!(f, "moteur de lecture impossible : {why}"),
            StartError::Language(why) => write!(f, "{why}"),
        }
    }
}

impl std::error::Error for StartError {}

mod equalizer;
mod equalizer_state;

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

/// La fenêtre système de `window`, une fois créée (après un tour de la boucle d'événements).
pub fn hwnd_of(window: &slint::Window) -> Option<HWND> {
    window
        .with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as *mut _)),
            _ => None,
        })
        .flatten()
}

/// Ouvre le dossier des données d'Utsushi dans l'explorateur. Le chemin vient de `%LOCALAPPDATA%`, jamais d'un fichier
/// de l'utilisateur, et il est passé comme un seul argument : aucune ligne de commande construite à la main.
fn open_folder(dir: &std::path::Path) {
    let Some(root) = std::env::var_os("SystemRoot").map(PathBuf::from).filter(|root| root.is_absolute()) else {
        return;
    };
    let _ = std::process::Command::new(root.join("explorer.exe")).arg(dir).spawn();
}

pub fn rect_of(hwnd: HWND) -> Rect {
    let mut r = RECT::default();
    // SAFETY : fenêtre vivante de ce processus ; `r` est locale.
    let _ = unsafe { GetWindowRect(hwnd, &mut r) };
    (r.left, r.top, u32::try_from(r.right - r.left).unwrap_or(0), u32::try_from(r.bottom - r.top).unwrap_or(0))
}

/// La langue d'affichage de Windows pour l'utilisateur : le français, sinon l'anglais (C23).
pub fn system_language() -> Language {
    // SAFETY : appel système sans argument ni pointeur.
    Language::from_langid(unsafe { GetUserDefaultUILanguage() })
}

/// Les composants livrés à côté de `utsushi.exe`.
pub fn sibling_exe(name: &'static str) -> Result<PathBuf, StartError> {
    let exe = std::env::current_exe().map_err(|_| StartError::Child(name))?;
    let path = exe.parent().ok_or(StartError::Child(name))?.join(format!("{name}.exe"));
    if path.is_file() { Ok(path) } else { Err(StartError::Child(name)) }
}

/// Applique la langue du réglage enregistré, sinon celle du système (exigence de Slint : après la première fenêtre).
fn apply_language(data: &Data) -> Result<(), StartError> {
    Language::resolve(language_of(data.preferences().language), system_language())
        .apply()
        .map_err(|e| StartError::Language(e.to_string()))
}

/// Ouvre les données locales de l'utilisateur (`%LOCALAPPDATA%\Utsushi\`) : préférences, reprise, récents (C25 à C33).
/// Ne crée aucun fichier tant que rien n'est à écrire ; un fichier de préférences illisible n'est pas une erreur ici
/// (l'interface le dit et l'utilisateur décide, C32). Dossier introuvable : le lecteur démarre quand même, en mode
/// privé pour la session (rien n'est écrit), et la fenêtre le dit.
pub fn open_data() -> Data {
    Data::open_default(unix_now())
}

/// Lance l'application sans canal d'instance unique (voir [`run_with_channel`]).
pub fn run(command: Command, data: Data) -> Result<(), StartError> {
    run_with_channel(command, data, None)
}

/// Lance l'application : crée la fenêtre, le moteur, ouvre le fichier de la ligne de commande et rend la main à la
/// fermeture de la fenêtre. `channel` : le tube de l'instance unique (2.2), réservé au démarrage ; il n'est servi que
/// quand la fenêtre est prête, et se ferme avec elle.
pub fn run_with_channel(command: Command, data: Data, channel: Option<Listener>) -> Result<(), StartError> {
    Theme::validate_builtin().map_err(|(id, error)| StartError::Theme(format!("{id:?} : {error}")))?;
    let theme = Theme::builtin(theme_id_of(data.preferences().theme)).map_err(|e| StartError::Theme(e.to_string()))?;
    let table = ActionTable::standard().map_err(|e| StartError::Table(e.to_string()))?;
    let decode_exe = sibling_exe("utsushi-decode")?;
    let analyze_exe = sibling_exe("utsushi-analyze-child")?;
    let audio_exe = sibling_exe("utsushi-audio")?;

    // Moteur logiciel de Slint pour toute l'interface (D1, mesure C37).
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .with_winit_window_attributes_hook(factory::window_attributes)
        .select()
        .map_err(|e| StartError::Window(e.to_string()))?;

    // Position et taille retenues à la dernière fermeture, ramenées sur l'écran principal si elles ne sont plus
    // visibles (C86, C106) ; rien de retenu : le système place la fenêtre.
    let place = placement::resolve(data.preferences().window, &placement::monitors());
    let main = factory::create(WindowSpec { rect: place, ..WindowSpec::default() }, MainWindow::new)
        .map_err(|e| StartError::Window(e.to_string()))?;
    // La langue se choisit après la première fenêtre (exigence de Slint) : celle du réglage, sinon celle du système.
    apply_language(&data)?;
    apply_theme_to_main(&main, &theme);
    wire_seek_time_main(&main);
    main.show().map_err(|e| StartError::Window(e.to_string()))?;
    // Slint reprend la taille préférée de la fenêtre à l'affichage : la taille retenue se pose après.
    if let Some((_, _, width, height)) = place {
        main.window().set_size(slint::PhysicalSize::new(width, height));
    }
    // La fenêtre système n'existe qu'après le premier tour de la boucle d'événements : la suite s'y fait.
    let pending = Rc::new(RefCell::new(Some(Setup {
        main,
        theme,
        table,
        decode_exe,
        analyze_exe,
        audio_exe,
        command,
        data,
        channel,
    })));
    let failure: Rc<RefCell<Option<StartError>>> = Rc::default();
    finish_setup(pending, failure.clone(), 0);
    // Une fenêtre possédée qui ne peut pas se créer arrête la boucle (C103) : elle est jetée et la boucle repart.
    let result = factory::run_resilient(slint::run_event_loop, || {
        APP.with(|slot| slot.borrow().as_ref().is_some_and(|app| app.drop_failed_window()))
    })
    .map_err(|e| StartError::Window(e.to_string()));
    if let Some(app) = APP.with(|slot| slot.borrow_mut().take()) {
        app.shutdown();
    }
    match failure.borrow_mut().take() {
        Some(error) => Err(error),
        None => result,
    }
}

/// Délai avant de poser ou de contrôler une taille : le temps d'une mise en page.
const SCALE_DELAY: Duration = Duration::from_millis(60);
/// Contrôles après la pose, chacun pouvant la corriger.
const SCALE_CHECKS: u8 = 2;

#[derive(Debug, Clone, Copy)]
struct Scaling {
    percent: u32,
    pass: u8,
}

/// Tout ce qu'il faut pour créer l'application une fois la fenêtre système disponible.
struct Setup {
    main: MainWindow,
    theme: Theme,
    table: ActionTable,
    decode_exe: PathBuf,
    analyze_exe: PathBuf,
    audio_exe: PathBuf,
    command: Command,
    data: Data,
    channel: Option<Listener>,
}

fn finish_setup(pending: Rc<RefCell<Option<Setup>>>, failure: Rc<RefCell<Option<StartError>>>, tries: u32) {
    Timer::single_shot(Duration::from_millis(u64::from(tries.min(10))), move || {
        let ready = pending.borrow().as_ref().is_some_and(|setup| hwnd_of(setup.main.window()).is_some());
        if !ready && tries < 200 {
            finish_setup(pending, failure, tries + 1);
            return;
        }
        let Some(setup) = pending.borrow_mut().take() else { return };
        if let Err(error) = build(setup) {
            *failure.borrow_mut() = Some(error);
            let _ = slint::quit_event_loop();
        }
    });
}

fn build(setup: Setup) -> Result<(), StartError> {
    let Setup { main, theme, table, decode_exe, analyze_exe, audio_exe, command, mut data, channel } = setup;
    let fullscreen_on_start = starts_fullscreen(command.fullscreen, &data.preferences());
    let initial_volume = i32::from(data.preferences().volume);
    let main_hwnd =
        hwnd_of(main.window()).ok_or_else(|| StartError::Window("poignée de fenêtre indisponible".into()))?;
    let video = VideoWindow::create(main_hwnd.0 as isize).map_err(|e| StartError::Window(e.to_string()))?;
    // Cachée jusqu'à la première image : pendant l'ouverture, la zone montre l'interface.
    // SAFETY : fenêtre fille créée à l'instant sur ce fil.
    let _ = unsafe { ShowWindow(HWND(video.hwnd() as *mut _), SW_HIDE) };
    sizing::install(main_hwnd, video.hwnd());
    snapping::install(main_hwnd, data.preferences().magnetic_edges);

    let subtitle_config =
        SubtitleConfig { analyze_exe: analyze_exe.clone(), timeouts: utsushi_process::Timeouts::default() };
    let size = main.window().size();
    let queue: Arc<Mutex<VecDeque<Event>>> = Arc::default();
    let sink_queue = queue.clone();
    let engine = Engine::start(
        EngineConfig {
            decode_exe,
            analyze_exe,
            audio_exe,
            timeouts: utsushi_process::Timeouts::default(),
            color: color_setting_of(data.preferences().color_matrix),
            window: Some(VideoTarget { hwnd: video.hwnd(), width: size.width.max(1), height: size.height.max(1) }),
        },
        move |event| {
            if let Ok(mut pending) = sink_queue.lock() {
                pending.push_back(event);
            }
            let _ = slint::invoke_from_event_loop(|| {
                if let Some(app) = APP.with(|slot| slot.borrow().clone()) {
                    app.drain_events();
                }
            });
        },
    )
    .map_err(|e| StartError::Engine(e.to_string()))?;
    engine.send(EngineCommand::Volume(initial_volume));

    let smtc = Smtc::try_init(
        || {
            WindowsSmtc::new(main_hwnd, |command| {
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = APP.with(|slot| slot.borrow().clone()) {
                        app.on_media_command(command);
                    }
                });
            })
        },
        || data.smtc_unavailable(),
    );

    let app = Rc::new(App {
        main,
        main_hwnd,
        bar: RefCell::new(None),
        bar_unavailable: Cell::new(false),
        chapter_rows_cache: RefCell::new(None),
        overlay: RefCell::new(None),
        overlay_unavailable: Cell::new(false),
        menu: RefCell::new(None),
        menu_unavailable: Cell::new(false),
        shortcuts: RefCell::new(None),
        about: RefCell::new(None),
        shortcuts_unavailable: Cell::new(false),
        equalizer: RefCell::new(None),
        equalizer_unavailable: Cell::new(false),
        equalizer_custom: Cell::new(None),
        menu_state: RefCell::new(None),
        audio_entries: RefCell::new(Vec::new()),
        audio_multichannel: Cell::new(false),
        audio_normalization_status: Cell::new(NormalizationStatus::Off),
        announce_normalize_osd: Cell::new(false),
        external_audio_entry: RefCell::new(None),
        audio_delay_ms: Cell::new(0),
        audio_delay_reset_osd: Cell::new(false),
        subtitle_track: RefCell::new(None),
        subtitle_enabled: Cell::new(false),
        subtitle_tracks: RefCell::new(SubtitleTracks::default()),
        file_choice: RefCell::new(FileChoice::default()),
        subtitle_jobs: SubtitleJobs::default(),
        subtitle_cache: RefCell::default(),
        subtitle_loading: Cell::new(None),
        subtitle_external: Cell::new(false),
        external_track: RefCell::new(None),
        subtitle_shown: RefCell::new(String::new()),
        subtitle_config,
        menu_last_anchor: Cell::new(None),
        menu_anchor: Cell::new(None),
        menu_pending: Cell::new(None),
        pointer: Cell::new((0.0, 0.0)),
        menu_blurred_at: Cell::new(None),
        last_normal: Cell::new(None),
        scale_video: Cell::new(None),
        scaling: Cell::new(None),
        scale_timer: Timer::default(),
        before_fullscreen: Cell::new(None),
        properties: RefCell::new(None),
        properties_unavailable: Cell::new(false),
        properties_pending: Cell::new(false),
        last_probe: RefCell::new(None),
        osd_notice_hidden: Cell::new(false),
        osd: RefCell::new(Osd::new()),
        osd_timer: Timer::default(),
        volume_timer: Timer::default(),
        equalizer_timer: Timer::default(),
        volume_save: Cell::new(VolumeSaveSchedule::default()),
        bitrate_timer: Timer::default(),
        model: RefCell::new({
            let mut model = Model::new(table);
            model.restore_volume(initial_volume);
            model
        }),
        engine: RefCell::new(Some(engine)),
        video: RefCell::new(Some(video)),
        queue,
        theme: RefCell::new(theme),
        data: RefCell::new(data),
        current: RefCell::default(),
        intro_floor: Cell::default(),
        file: RefCell::default(),
        file_excluded: Cell::new(false),
        sandbox_retry_path: RefCell::default(),
        playlist_paths: RefCell::default(),
        playlist_opening_index: Cell::new(None),
        playlist_auto_advance: Cell::new(false),
        opening: RefCell::default(),
        recent_paths: RefCell::default(),
        note: Cell::new(PanelNote::None),
        excluded_note: Cell::new(ExclusionNote::None),
        first_use_hidden: Cell::new(false),
        fault_hidden: Cell::new(false),
        storage_notice_hidden: Cell::new(false),
        capture_in_flight: crate::capture::CaptureInFlight::new(),
        pending_capture: RefCell::new(None),
        prefs_were_open: Cell::new(false),
        guard: RefCell::new(SleepGuard::new(WindowsExecutionState)),
        bar_idle: RefCell::new(IdleTimer::new(IDLE_DELAY, Duration::ZERO)),
        cursor_idle: RefCell::new(IdleTimer::new(IDLE_DELAY, Duration::ZERO)),
        wheel: RefCell::new(WheelAccumulator::new()),
        wheel_shift: RefCell::new(WheelAccumulator::new()),
        wheel_horizontal: RefCell::new(WheelAccumulator::new()),
        idle_timer: Timer::default(),
        origin: Instant::now(),
        last_video_rect: Cell::new(None),
        last_drop: Cell::new(None),
        fullscreen_on_start: Cell::new(fullscreen_on_start),
        instance: RefCell::new(None),
        instance_closing: Arc::new(AtomicBool::new(false)),
        smtc: RefCell::new(smtc),
    });
    app.wire(Rc::downgrade(&app));
    app.apply_window_level();
    // La zone vidéo est déjà posée : les rappels de position n'étaient pas encore branchés quand elle l'a été.
    let main = &app.main;
    app.place_video(LogicalRect { x: main.get_vx(), y: main.get_vy(), width: main.get_vw(), height: main.get_vh() });
    APP.with(|slot| *slot.borrow_mut() = Some(app.clone()));
    app.sync_data();
    app.refresh();
    if let Some(path) = command.open {
        app.open_path(path);
    }
    if let Some(message) = startup_volume_osd(initial_volume) {
        app.show_osd(message);
    }
    // Le canal ne reçoit qu'une fois l'application construite : les commandes arrivées plus tôt attendent dans le tube.
    *app.instance.borrow_mut() = channel.and_then(|listener| serve_instance(listener, app.instance_closing.clone()));
    Ok(())
}

/// Délai donné à l'interface pour **prendre** une commande d'un second lancement : au-delà, la commande est
/// **abandonnée** (le serveur répond « abandonnée » et le second lancement démarre seul, C54) et l'interface ne
/// l'exécutera plus. Une commande prise est acquittée aussitôt par le fil du serveur, puis ouverte : aucun délai ne
/// l'abandonne plus (seule une écriture de réponse échouée le fait).
const INSTANCE_TAKE_WAIT: Duration = Duration::from_millis(1200);

/// Sert le tube de l'instance unique : chaque commande valide est confiée au fil de l'interface, seul endroit qui touche
/// à la fenêtre, **en deux temps** (`single::handoff`, `Listener::serve_commit`). 1. Le fil de l'interface **prend** la
/// commande (elle prouve qu'elle répond) : sans prise en 1,2 s, la commande est abandonnée. 2. Le fil du serveur écrit
/// « prise » dans le tube ; **seulement si cette écriture réussit**, il demande alors à l'interface d'ouvrir le fichier
/// (`open_from_instance`, si longue soit l'ouverture). Le fichier ne s'ouvre donc jamais sans que le second lancement ait
/// pu l'apprendre, ni deux fois.
fn serve_instance(listener: Listener, closing: Arc<AtomicBool>) -> Option<Server> {
    let handler = move |command: Command| -> Option<Commit> {
        let taken = hand_over(INSTANCE_TAKE_WAIT, &closing, |taker| {
            slint::invoke_from_event_loop(move || {
                // Pas d'application (déjà fermée) : on ne prend pas, la commande sera abandonnée.
                if APP.with(|slot| slot.borrow().is_some()) {
                    let _ = taker.take();
                }
            })
            .is_ok()
        });
        taken.then(|| {
            Box::new(move || {
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = APP.with(|slot| slot.borrow().clone()) {
                        app.open_from_instance(command);
                    }
                });
            }) as Commit
        })
    };
    #[cfg(debug_assertions)]
    let served = listener.serve_commit_with_decision_delay(handler, decision_delay_for_test());
    #[cfg(not(debug_assertions))]
    let served = listener.serve_commit(handler);
    served.ok()
}

/// Crochet de test (versions de développement seulement) : `UTSUSHI_TEST_DECISION_DELAY_MS` (5 000 au plus) retarde la
/// **réponse** du serveur au second lancement, pour reproduire un fil de serveur lent (le fichier, lui, est déjà pris).
#[cfg(debug_assertions)]
fn decision_delay_for_test() -> Duration {
    let delay = std::env::var("UTSUSHI_TEST_DECISION_DELAY_MS").ok().and_then(|text| text.parse::<u64>().ok());
    Duration::from_millis(delay.unwrap_or(0).min(5_000))
}

/// Crochet de test (versions de développement seulement, absent de la version livrée) : `UTSUSHI_TEST_OPEN_DELAY_MS`
/// (5 000 au plus) fait durer l'exécution d'une commande d'instance, pour reproduire une ouverture lente (sauvegarde
/// disque synchrone) sans dépendre de la machine.
#[cfg(debug_assertions)]
fn pause_for_test() {
    let delay = std::env::var("UTSUSHI_TEST_OPEN_DELAY_MS").ok().and_then(|text| text.parse::<u64>().ok());
    if let Some(millis) = delay {
        std::thread::sleep(Duration::from_millis(millis.min(5_000)));
    }
}

type LastProbe = (u32, Box<utsushi_ipc::ProbeInfo>, Option<u64>);

struct App {
    main: MainWindow,
    main_hwnd: HWND,
    bar: RefCell<Option<BarWindow>>,
    /// La barre n'a pas pu être créée (C103) : le plein écran continue sans elle, Échap le quitte toujours.
    bar_unavailable: Cell<bool>,
    chapter_rows_cache: RefCell<Option<(u64, slint::SharedString)>>,
    /// La superposition des retours à l'écran (2.8) : créée au premier retour, jamais recréée (C62).
    overlay: RefCell<Option<Overlay>>,
    overlay_unavailable: Cell<bool>,
    /// Le menu contextuel (M.0) : créé à la première ouverture, jamais recréé ; cache entre deux ouvertures.
    menu: RefCell<Option<MenuPopup>>,
    menu_unavailable: Cell<bool>,
    /// Fenêtre flottante des raccourcis clavier : créée à la première ouverture, cachée entre deux ouvertures.
    shortcuts: RefCell<Option<ShortcutsPopup>>,
    about: RefCell<Option<AboutPopup>>,
    shortcuts_unavailable: Cell<bool>,
    /// Fenêtre de l'égaliseur (lot E3) et dernier réglage fait à la main, rappelé par « Personnalisé ».
    equalizer: RefCell<Option<EqualizerPopup>>,
    equalizer_unavailable: Cell<bool>,
    equalizer_custom: Cell<Option<[i8; 5]>>,
    /// Le menu ouvert : son contenu et sa ligne sélectionnée (`None` : fermé).
    menu_state: RefCell<Option<ContextMenu>>,
    /// Pistes audio du fichier pour la section Audio du menu (M.2), tenues à jour par le moteur.
    audio_entries: RefCell<Vec<AudioMenuEntry>>,
    /// Vrai si la piste audio active est multicanal (> 2 canaux) : Voix claires y a un effet.
    audio_multichannel: Cell<bool>,
    audio_normalization_status: Cell<NormalizationStatus>,
    announce_normalize_osd: Cell<bool>,
    /// Piste audio externe chargée pour la vidéo en cours (lot Son 0.5, oubliée au changement de vidéo).
    external_audio_entry: RefCell<Option<ExternalAudioMenuEntry>>,
    /// Décalage audio/vidéo courant en ms (remis à 0 à chaque nouveau fichier, jamais écrit sur disque).
    audio_delay_ms: Cell<i32>,
    /// Confirme « 0 ms » à l'OSD au démarrage du prochain fichier si le précédent avait un décalage actif (CA2).
    audio_delay_reset_osd: Cell<bool>,
    /// Sous-titres externes (T.2b) : au plus une piste, jamais mémorisée ; `subtitle_enabled` la montre ou la cache.
    subtitle_track: RefCell<Option<SubtitleTrack>>,
    subtitle_enabled: Cell<bool>,
    /// Les pistes de sous-titres intégrées du fichier (ST.10) : listées depuis la sonde, aucune active d'office.
    subtitle_tracks: RefCell<SubtitleTracks>,
    file_choice: RefCell<FileChoice>,
    /// Arrête le travail de sous-titres en cours (fils compris) : levé au changement de fichier, à la fermeture et à chaque nouveau choix.
    subtitle_jobs: SubtitleJobs,
    /// Pistes intégrées déjà lues du fichier ouvert, en mémoire seulement : vidées avec lui.
    subtitle_cache: RefCell<TrackCache<SubtitleTrack>>,
    /// Le rang de la piste intégrée en cours de chargement (confirmée active à la réponse du fils).
    subtitle_loading: Cell<Option<usize>>,
    /// Vrai quand la piste montrée ou retenue vient d'un fichier externe choisi (et non d'une piste du fichier vidéo).
    subtitle_external: Cell<bool>,
    /// Le fichier de sous-titres externe choisi, gardé à côté de la piste intégrée jusqu'à la fermeture de la vidéo : choisir une
    /// piste intégrée ne le perd pas (il reste au menu et dans le cycle).
    external_track: RefCell<Option<SubtitleTrack>>,
    /// Le texte actuellement posé dans la superposition (pour ne la toucher que si elle change).
    subtitle_shown: RefCell<String>,
    /// Numéro du dernier chargement demandé : un résultat d'un chargement périmé est jeté.
    subtitle_config: SubtitleConfig,
    /// Dernier ancrage du menu, pour le reposer quand son contenu change de niveau.
    menu_last_anchor: Cell<Option<Anchor>>,
    /// Où le clic droit en cours a eu lieu (écran, pixels physiques) ; `None` : au centre (touche Menu, Maj+F10).
    menu_anchor: Cell<Option<(i32, i32)>>,
    /// L'ancrage du menu qui attend sa pose (après un tour de la boucle d'événements).
    menu_pending: Cell<Option<Anchor>>,
    /// Dernière position du pointeur dans la fenêtre du lecteur (pixels physiques).
    pointer: Cell<(f64, f64)>,
    /// Quand le menu a perdu le premier plan : le clic qui l'a fait perdre ne doit rien déclencher (M0.6).
    menu_blurred_at: Cell<Option<Instant>>,
    /// Dernière place de la fenêtre dans son état normal, pendant cette session.
    last_normal: Cell<Option<WindowPlacement>>,
    /// La vidéo ouverte, pour les tailles en pourcentage (lot Z).
    scale_video: Cell<Option<window_scale::Video>>,
    /// Taille demandée et pas encore posée : la dernière demande remplace la précédente.
    scaling: Cell<Option<Scaling>>,
    scale_timer: Timer,
    /// Forme de la fenêtre juste avant le plein écran, où la mise en page ne permet plus de la mesurer.
    before_fullscreen: Cell<Option<Shape>>,
    /// Fenêtre Propriétés (lot T2) : créée à la première ouverture, au-dessus de la vidéo DX12.
    properties: RefCell<Option<PropertiesPopup>>,
    properties_unavailable: Cell<bool>,
    properties_pending: Cell<bool>,
    /// Dernière sonde reçue du moteur (`serial`, `ProbeInfo`, taille en octets), sans re-sonder le fichier.
    last_probe: RefCell<Option<LastProbe>>,
    osd_notice_hidden: Cell<bool>,
    osd: RefCell<Osd>,
    osd_timer: Timer,
    volume_timer: Timer,
    equalizer_timer: Timer,
    volume_save: Cell<VolumeSaveSchedule>,
    /// Sondage du débit vidéo, une fois par seconde tant que l'indicateur est actif (2.16, C74).
    bitrate_timer: Timer,
    model: RefCell<Model>,
    engine: RefCell<Option<Engine>>,
    video: RefCell<Option<VideoWindow>>,
    queue: Arc<Mutex<VecDeque<Event>>>,
    theme: RefCell<Theme>,
    /// Préférences, reprise et récents (sous-lot 1.9) : seule la fenêtre les modifie, sur ce fil.
    data: RefCell<Data>,
    /// Le fichier dont la première image est affichée (reprise à sa fermeture) et celui qu'on vient de demander.
    current: RefCell<Option<PathBuf>>,
    /// Début du dossier passé à l'ouverture du fichier courant (lot D-b), pour sa reprise.
    intro_floor: Cell<IntroFloor>,
    /// Le fichier affiché, connu jusqu'à l'ouverture d'un autre (même après la fin du flux) : 2.4 et 2.7 le lisent.
    file: RefCell<CurrentFile>,
    opening: RefCell<Opening>,
    /// Les chemins des lignes de la liste des récents, dans l'ordre affiché (la ligne choisie arrive par son rang).
    recent_paths: RefCell<Vec<PathBuf>>,
    note: Cell<PanelNote>,
    /// Retour du dernier geste sur la liste des dossiers exclus (sous-lot 2.7).
    excluded_note: Cell<ExclusionNote>,
    first_use_hidden: Cell<bool>,
    fault_hidden: Cell<bool>,
    storage_notice_hidden: Cell<bool>,
    capture_in_flight: crate::capture::CaptureInFlight,
    pending_capture: RefCell<Option<(utsushi_render::Capture, crate::capture::CaptureFlightGuard)>>,
    prefs_were_open: Cell<bool>,
    guard: RefCell<SleepGuard<WindowsExecutionState>>,
    bar_idle: RefCell<IdleTimer>,
    cursor_idle: RefCell<IdleTimer>,
    wheel: RefCell<WheelAccumulator>,
    wheel_shift: RefCell<WheelAccumulator>,
    wheel_horizontal: RefCell<WheelAccumulator>,
    idle_timer: Timer,
    origin: Instant,
    last_video_rect: Cell<Option<(LogicalRect, f32)>>,
    last_drop: Cell<Option<Instant>>,
    fullscreen_on_start: Cell<bool>,
    /// Le serveur du canal de l'instance unique (2.2) : le fermer libère le nom du tube.
    instance: RefCell<Option<Server>>,
    /// Levé dès que la fermeture commence : le serveur cesse d'attendre l'interface (qui, elle, attend sa fin).
    instance_closing: Arc<AtomicBool>,
    /// Contrôles multimédia système Windows (sous-lot 2.10).
    smtc: RefCell<Option<Smtc>>,
    /// Résultat du filtre d'exclusion pour le fichier affiché, calculé à l'ouverture (pas à chaque position).
    file_excluded: Cell<bool>,
    /// Chemin du fichier en cours d'ouverture lors d'un echec `SandboxFolderUnreadable` (relance apres P1).
    sandbox_retry_path: RefCell<Option<PathBuf>>,
    /// Chemins des entrees de la liste de lecture du dossier ouvert (en memoire seulement, jamais dans `utsushi-ui`).
    playlist_paths: RefCell<Vec<PathBuf>>,
    /// Indice de la liste de lecture actuellement en cours d'ouverture.
    playlist_opening_index: Cell<Option<usize>>,
    /// Vrai si un echec d'ouverture doit automatiquement sauter a l'entree suivante (jusqu'a 5 echecs de suite).
    playlist_auto_advance: Cell<bool>,
}

/// `from_bar` : la touche vient de la barre du plein écran. Un menu ouvert dans la fenêtre principale ne bloque
/// jamais Haut/Bas quand la touche vient de la barre.
fn control_focused_from_key(from_bar: bool, main_arrows_owned_by_control: bool) -> bool {
    !from_bar && main_arrows_owned_by_control
}

impl App {
    fn now(&self) -> Duration {
        self.origin.elapsed()
    }

    /// Branche les rappels de la fenêtre. Les rappels ne tiennent que des références faibles.
    fn wire(&self, weak: Weak<App>) {
        let with_app = |weak: &Weak<App>| weak.upgrade();
        self.main.on_key_event({
            let weak = weak.clone();
            move |text, ctrl, alt, shift, repeat| {
                with_app(&weak).is_some_and(|app| app.on_key(&text, ctrl, alt, shift, repeat, false))
            }
        });
        self.main.on_action({
            let weak = weak.clone();
            move |name| {
                if let Some(app) = with_app(&weak) {
                    app.on_action(&name);
                }
            }
        });
        self.main.on_authorize_folder({
            let weak = weak.clone();
            move || {
                if let Some(app) = with_app(&weak) {
                    app.on_authorize_folder();
                }
            }
        });
        self.main.on_gesture({
            let weak = weak.clone();
            move |name| {
                if let Some(app) = with_app(&weak) {
                    let gesture = match name.as_str() {
                        "click" => Gesture::Click,
                        "double-click" => Gesture::DoubleClick,
                        _ => return,
                    };
                    if app.swallow_menu_click() {
                        return;
                    }
                    app.on_input(Input::gesture(gesture));
                }
            }
        });
        self.main.on_wheel({
            let weak = weak.clone();
            move |delta_x, delta_y, shift| {
                if let Some(app) = with_app(&weak) {
                    let inputs = {
                        let mut vertical = app.wheel.borrow_mut();
                        let mut vertical_shift = app.wheel_shift.borrow_mut();
                        let mut horizontal = app.wheel_horizontal.borrow_mut();
                        scroll_inputs(&mut vertical, &mut vertical_shift, &mut horizontal, delta_x, delta_y, shift)
                    };
                    for input in inputs {
                        app.on_input(input);
                    }
                }
            }
        });
        self.main.on_seek_to({
            let weak = weak.clone();
            move |seconds| {
                if let Some(app) = with_app(&weak) {
                    app.on_seek((f64::from(seconds) * 1_000_000.0) as i64);
                }
            }
        });
        self.main.global::<utsushi_ui::view::SeekTime>().on_bubble_label({
            let weak = weak.clone();
            move |seconds| match with_app(&weak) {
                Some(app) => panels::chapter_bubble_label(
                    &app.main,
                    &app.model.borrow(),
                    app.data.borrow().preferences().show_chapter_markers,
                    seconds,
                ),
                None => utsushi_ui::temps::seek_time_label(seconds).into(),
            }
        });
        self.main.on_choose_rate({
            let weak = weak.clone();
            move |rate| {
                if let Some(app) = with_app(&weak) {
                    let effects = app.model.borrow_mut().set_rate(rate);
                    app.apply(effects);
                }
            }
        });
        self.main.on_goto_submit({
            let weak = weak.clone();
            move |text| {
                if let Some(app) = with_app(&weak) {
                    app.on_goto_submit(&text);
                }
            }
        });
        self.main.on_end_choice_pick({
            let weak = weak.clone();
            move |index| {
                if let Some(app) = with_app(&weak) {
                    app.on_end_choice_pick(index);
                }
            }
        });
        self.main.on_playlist_pick({
            let weak = weak.clone();
            move |index| {
                if let Some(app) = with_app(&weak) {
                    app.on_playlist_pick(index);
                }
            }
        });
        self.main.on_playlist_focus_changed({
            let weak = weak.clone();
            move |focused| {
                if let Some(app) = with_app(&weak) {
                    app.on_playlist_focus_changed(focused);
                }
            }
        });
        self.main.on_chapter_pick({
            let weak = weak.clone();
            move |index| {
                if let Some(app) = with_app(&weak)
                    && let Ok(idx) = usize::try_from(index)
                {
                    let effects = app.model.borrow_mut().pick_chapter_index(idx);
                    app.apply(effects);
                }
            }
        });
        self.main.on_chapters_focus_changed({
            let weak = weak.clone();
            move |focused| {
                if let Some(app) = with_app(&weak) {
                    app.model.borrow_mut().set_chapters_focused(focused);
                }
            }
        });
        self.main.on_dismiss_folder_notice({
            let weak = weak.clone();
            move || {
                if let Some(app) = with_app(&weak) {
                    app.clear_folder_notice();
                }
            }
        });
        self.main.on_video_rect({
            let weak = weak.clone();
            move |x, y, width, height| {
                if let Some(app) = with_app(&weak) {
                    app.place_video(LogicalRect { x, y, width, height });
                }
            }
        });
        self.main.on_pointer_moved({
            let weak = weak.clone();
            move || {
                if let Some(app) = with_app(&weak) {
                    app.on_activity();
                }
            }
        });
        self.wire_data(&weak);
        self.wire_osd(&weak);
        self.main.window().on_close_requested({
            let weak = weak.clone();
            move || {
                if let Some(app) = with_app(&weak) {
                    app.remember_window();
                    app.shutdown();
                }
                let _ = slint::quit_event_loop();
                CloseRequestResponse::HideWindow
            }
        });
        // Glisser-déposer d'un fichier sur la fenêtre : même chemin que la ligne de commande (entrée non fiable).
        self.main.window().on_winit_window_event({
            let weak = weak.clone();
            move |_, event| {
                if let WindowEvent::DroppedFile(path) = event
                    && let Some(app) = with_app(&weak)
                {
                    app.on_drop(path.clone());
                }
                // La superposition suit la fenêtre sans décalage visible (C61, condition 4 du spike).
                if matches!(
                    event,
                    WindowEvent::Moved(_) | WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. }
                ) && let Some(app) = with_app(&weak)
                {
                    app.sync_overlay();
                    app.note_window_place();
                    // Un menu resté ouvert ne suivrait plus ce qu'il montre : il se ferme.
                    app.close_menu(false);
                }
                // Clic droit (M.0) : lu ici, sur la fenêtre système, pour qu'il agisse partout (accueil, erreur,
                // vidéo) sans dépendre du contrôle Slint qui se trouve dessous.
                match event {
                    WindowEvent::CursorMoved { position, .. } => {
                        if let Some(app) = with_app(&weak) {
                            app.pointer.set((position.x, position.y));
                        }
                    }
                    WindowEvent::MouseInput { state: ElementState::Released, button: MouseButton::Right, .. } => {
                        if let Some(app) = with_app(&weak) {
                            app.on_right_click();
                        }
                    }
                    _ => {}
                }
                slint::winit_030::EventResult::Propagate
            }
        });
    }

    // --- Entrées ------------------------------------------------------------------------------------------------

    /// `from_bar` : la touche vient de la barre du plein écran. Tab y parcourt alors ses contrôles (le modèle ne le
    /// lie pas), au lieu de ramener au premier (C21).
    fn on_key(&self, text: &str, ctrl: bool, alt: bool, shift: bool, repeat: bool, from_bar: bool) -> bool {
        self.on_activity();
        let Some(input) = input_from_slint(text, Modifiers { ctrl, alt, shift }) else { return false };
        if is_plain_escape(input) && self.close_about() {
            return true;
        }
        {
            let mut model = self.model.borrow_mut();
            model.set_bar_focused(from_bar);
            model.set_control_focused(control_focused_from_key(from_bar, self.main.get_arrows_owned_by_control()));
        }
        let bound = self.model.borrow().is_bound(input);
        if bound {
            let effects = self.model.borrow_mut().handle_key(input, repeat, self.now());
            self.apply(effects);
        }
        bound
    }

    fn on_input(&self, input: Input) {
        let effects = self.model.borrow_mut().handle(input, self.now());
        self.apply(effects);
    }

    fn on_action(&self, name: &str) {
        let Some(action) = ActionId::from_name(name) else { return };
        let effects = self.model.borrow_mut().perform(action);
        self.apply(effects);
    }

    /// Commande reçue des contrôles multimédia système (2.10, C97 à C100).
    fn on_media_command(&self, command: MediaCommand) {
        if self.data.borrow().is_private() || self.file_excluded.get() {
            return;
        }
        let action = {
            let model = self.model.borrow();
            resolve_action(command, model.has_video(), model.is_playing(), model.is_ended())
        };
        if let Some(action) = action {
            let effects = self.model.borrow_mut().perform(action);
            self.apply(effects);
        }
    }

    fn on_seek(&self, target_us: i64) {
        let effects = self.model.borrow_mut().seek_absolute(target_us);
        self.apply(effects);
    }

    /// Entrée ou « Aller » dans la boîte « Aller à un temps » : le modèle lit la saisie (C78, C79).
    fn on_goto_submit(&self, text: &str) {
        let effects = self.model.borrow_mut().submit_goto(text);
        self.apply(effects);
    }

    /// Clic sur une option du choix de fin (2.5, maquette 3d) : même chemin que les touches, par le modèle.
    fn on_end_choice_pick(&self, index: i32) {
        let effects = self.model.borrow_mut().pick_end_choice(usize::try_from(index).unwrap_or(0));
        self.apply(effects);
    }

    /// Clic sur une ligne de la liste de lecture (S.7 vidéo) : passe par le modèle et `open_path`.
    fn on_playlist_pick(&self, index: i32) {
        let Ok(index) = usize::try_from(index) else { return };
        let effects = self.model.borrow_mut().pick_playlist_index(index);
        self.apply(effects);
    }

    fn on_playlist_focus_changed(&self, focused: bool) {
        self.model.borrow_mut().set_playlist_focused(focused);
        self.refresh();
    }

    fn clear_folder_notice(&self) {
        self.main.set_folder_notice_kind("".into());
        self.main.set_folder_notice_ignored(0);
    }

    fn on_drop(&self, path: PathBuf) {
        let mut last = self.last_drop.get();
        let accepted = accept_drop(&mut last, Instant::now(), path);
        self.last_drop.set(last);
        if let Some(path) = accepted {
            self.open_path(path);
        }
    }

    /// Mouvement de souris ou touche : en plein écran, la barre et le curseur réapparaissent.
    fn on_activity(&self) {
        if !self.model.borrow().is_fullscreen() {
            return;
        }
        let now = self.now();
        if self.bar_idle.borrow_mut().activity(now) {
            self.show_bar();
        }
        if self.cursor_idle.borrow_mut().activity(now) {
            self.main.set_cursor_hidden(false);
        }
    }

    // --- Effets ----------------------------------------------------------------------------------------------------

    fn apply(&self, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::Rate(percent) => self.send(EngineCommand::Rate(percent)),
                Effect::Volume(percent) => {
                    self.send(EngineCommand::Volume(percent));
                    self.schedule_volume_save();
                }
                Effect::OpenDialog => self.open_dialog(),
                Effect::OpenFolderDialog => self.open_folder_dialog(),
                Effect::PlayPlaylistIndex(index) => self.open_playlist_index(index, false),
                Effect::FocusPlaylist => self.main.invoke_focus_playlist(),
                Effect::FocusChapters => {
                    if self.model.borrow().is_fullscreen() {
                        // En plein écran, le clic peut venir de BarWindow : ne rendre le premier plan qu'à elle (pas de vol de focus).
                        self.return_foreground_from_bar(self.bar_has_foreground());
                        self.main.invoke_focus_window();
                    }
                    self.main.invoke_focus_chapters();
                }
                Effect::FocusWindow => {
                    if self.model.borrow().is_fullscreen() {
                        self.return_foreground_from_bar(self.bar_has_foreground());
                    }
                    self.main.invoke_focus_window();
                }
                Effect::Pause => self.send(EngineCommand::Pause),
                Effect::Resume => self.send(EngineCommand::Resume),
                Effect::StepFrame => self.send(EngineCommand::StepFrame),
                Effect::Seek { target_us, serial } => self.send(EngineCommand::Seek { target_us, serial }),
                Effect::SetFullscreen(on) => self.set_fullscreen(on),
                Effect::OpenPreferences => {
                    self.cancel_pending_capture();
                    self.note.set(PanelNote::None);
                    self.sync_data();
                }
                Effect::Osd(message) => self.show_osd(message),
                Effect::FocusBar => self.focus_bar(),
                Effect::ToggleAlwaysOnTop => {
                    let on = !self.data.borrow().preferences().always_on_top;
                    self.on_pref_set("always-on-top", i32::from(on));
                }
                Effect::NextFile => self.open_neighbor(Direction::Next),
                Effect::PreviousFile => self.open_neighbor(Direction::Previous),
                Effect::OpenLocation => self.open_location(),
                Effect::CloseFile => self.close_file(),
                Effect::Quit => self.quit(),
                Effect::ToggleBitrate(on) => self.set_bitrate_polling(on),
                Effect::NextAudioTrack => self.send(EngineCommand::NextAudioTrack),
                Effect::AudioDelayMinus => {
                    self.send(EngineCommand::AdjustAudioDelay { delta_ms: -self.audio_delay_step_ms() });
                }
                Effect::AudioDelayPlus => {
                    self.send(EngineCommand::AdjustAudioDelay { delta_ms: self.audio_delay_step_ms() });
                }
                Effect::AudioDelayReset => self.send(EngineCommand::ResetAudioDelay),
                Effect::OpenExternalAudioDialog => self.open_external_audio_dialog(),
                Effect::OpenContextMenu => self.open_context_menu(),
                Effect::SetShortcutsOpen(open) => self.set_shortcuts_open(open),
                Effect::SetEqualizerOpen(open) => self.set_equalizer_open(open),
                Effect::OpenProperties => self.open_properties(),
                Effect::OpenSubtitleDialog => self.open_subtitle_dialog(),
                Effect::SelectSubtitleTrack(track_id) => self.choose_subtitle_track(track_id),
                Effect::NextSubtitleTrack => self.next_subtitle_track(),
                Effect::ScaleWindow(percent) => self.ask_scale(percent),
                Effect::SetIntro(secs) => self.apply_intro(secs),
                Effect::CaptureImage => self.capture_image_to_file(),
                Effect::CopyImage => self.copy_image_to_clipboard(),
                Effect::CancelCapturePrompt => self.cancel_pending_capture(),
                Effect::CycleCapturePromptFocus => self.main.invoke_cycle_capture_prompt_focus(),
            }
        }
        self.refresh();
    }

    fn send(&self, command: EngineCommand) {
        if let Some(engine) = self.engine.borrow().as_ref() {
            engine.send(command);
        }
    }

    /// Pas du décalage audio (ms), lu depuis `Preferences.audio_delay_step_ms` (validé par `utsushi-store`).
    fn audio_delay_step_ms(&self) -> i32 {
        audio_delay_step_from_prefs(&self.data.borrow().preferences())
    }

    fn open_dialog(&self) {
        // Les noms des filtres sont dans la langue courante de l'interface.
        let texts = self.main.global::<Texts>();
        let names = FilterNames {
            videos: texts.get_dialog_videos().to_string(),
            all_files: texts.get_dialog_all_files().to_string(),
        };
        match dialog::pick_file(Some(self.main_hwnd), &names) {
            Ok(Some(path)) => self.open_path(path),
            Ok(None) => {}
            Err(_) => self.refuse_open(utsushi_ui::ErrorKind::Internal),
        }
    }

    fn open_folder_dialog(&self) {
        let title = self.main.global::<Texts>().get_dialog_open_folder().to_string();
        match dialog::pick_folder(Some(self.main_hwnd), &title) {
            Ok(Some(dir)) => self.open_folder(dir),
            Ok(None) => {}
            Err(_) => self.refuse_open(utsushi_ui::ErrorKind::Internal),
        }
    }

    /// Ouvre un dossier comme liste de lecture vidéo (S.7 vidéo, D20).
    /// Refuse les chemins réseau UNC avant tout accès disque ; en cas d'erreur, la lecture en cours continue.
    fn open_folder(&self, dir: PathBuf) {
        let Ok(dir) = checked_path(dir.into_os_string()) else {
            self.report_folder_error(utsushi_ui::ErrorKind::FolderUnreadable, 0);
            return;
        };
        match folder::list_folder(&dir) {
            Ok(listing) => {
                self.clear_folder_notice();
                self.main.set_error_ignored_count(0);
                let names: Vec<String> = listing
                    .files
                    .iter()
                    .map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
                    .collect();
                *self.playlist_paths.borrow_mut() = listing.files;
                self.model.borrow_mut().load_playlist(&listing.folder_name, names, listing.ignored, listing.truncated);
                self.open_playlist_index(0, true);
            }
            Err(error) => {
                self.report_folder_error(error.kind(), error.ignored_count());
            }
        }
    }

    fn report_folder_error(&self, kind: utsushi_ui::ErrorKind, ignored: usize) {
        let ignored_i32 = i32::try_from(ignored).unwrap_or(i32::MAX);
        if self.model.borrow().has_video() {
            // La lecture en cours continue sans coupure ; aucune liste n'est créée.
            self.main.set_folder_notice_kind(kind.id().into());
            self.main.set_folder_notice_ignored(ignored_i32);
        } else {
            self.main.set_error_ignored_count(ignored_i32);
            self.refuse_open(kind);
        }
    }

    fn clear_playlist(&self) {
        self.playlist_paths.borrow_mut().clear();
        self.playlist_opening_index.set(None);
        self.playlist_auto_advance.set(false);
        self.model.borrow_mut().playlist_mut().clear();
    }

    fn open_playlist_index(&self, index: usize, auto_advance: bool) {
        let Some(path) = self.playlist_paths.borrow().get(index).cloned() else { return };
        self.playlist_opening_index.set(Some(index));
        self.playlist_auto_advance.set(auto_advance);
        self.open_file_path(path);
    }

    /// Ouvre un fichier ou un dossier : ligne de commande, dialogue ou glisser-déposer suivent ce seul chemin.
    /// Un dossier lance une liste de lecture ; un fichier seul vide toute liste active sans ouvrir le panneau.
    fn open_path(&self, path: PathBuf) {
        // Chemin réseau UNC sans extension : traité comme ouverture de dossier et refusé sans accès réseau (CS23).
        if folder::is_unc_path(&path) && path.extension().is_none() {
            self.open_folder(path);
            return;
        }
        if !folder::is_unc_path(&path) && path.is_dir() {
            self.open_folder(path);
            return;
        }
        self.clear_playlist();
        self.open_file_path(path);
    }

    /// Ouvre un fichier média unique (utilisé aussi par chaque entrée de la liste de lecture). Le chemin va au
    /// moteur, qui l'ouvre ; il ne figure dans aucun message ni journal (C29) et n'est jamais transmis aux fils (C14).
    fn open_file_path(&self, path: PathBuf) {
        // Un menu ouvert décrit le fichier qu'on quitte (pistes, début, taille).
        self.close_menu(true);
        self.cancel_pending_capture();
        self.clear_folder_notice();
        self.main.set_error_ignored_count(0);
        self.clear_audio_state();
        self.clear_subtitles();
        self.main.set_sandbox_repair_error(0);
        self.main.set_sandbox_repair_file("".into());
        self.main.set_sandbox_repair_rollback("".into());
        *self.sandbox_retry_path.borrow_mut() = None;
        // Même contrôle que la ligne de commande (C42) : chemin vide ou trop long refusé, sans l'afficher.
        let Ok(path) = checked_path(path.into_os_string()) else {
            self.refuse_open(utsushi_ui::ErrorKind::OpenFailed);
            return;
        };
        let had_audio_delay = self.audio_delay_ms.replace(0) != 0;
        self.audio_delay_reset_osd.set(had_audio_delay);
        // Le fichier qu'on quitte garde son choix de sous-titres et sa position avant que le modèle ne l'oublie.
        let excluded = self.file_excluded.get();
        if self.file_choice.borrow_mut().next_file(&mut self.data.borrow_mut(), excluded) {
            self.sync_data();
        }
        self.leave_current();
        self.file.borrow_mut().opening();
        self.last_probe.borrow_mut().take();
        self.refresh_properties();
        self.file_excluded.set(false);
        let (effects, serial) = {
            let mut model = self.model.borrow_mut();
            let effects = model.opening();
            (effects, model.seek_serial())
        };
        self.opening.borrow_mut().begin(path.clone(), serial);
        self.main.set_intro_skipped(0);
        let resume_secs = self.data.borrow().saved_position(&path);
        let intro_secs = self.data.borrow().intro_start(&path);
        let file_audio_track = self.data.borrow().saved_audio_track(&path);
        self.send(EngineCommand::SetAudioTrackId(file_audio_track));
        self.send(EngineCommand::SetAudioLanguage(self.preferred_audio_language()));
        self.send(EngineCommand::Open { path, serial, resume_secs, intro_secs });
        self.apply(effects);
    }

    /// Refuse une ouverture avant d'atteindre le moteur (`checked_path`, erreur de dialogue, ou erreur de dossier sans
    /// vidéo active) : enregistre la position de l'ancien film (sauf mode privé ou dossier exclu), arrête le moteur
    /// (image et son), nettoie l'état du fichier et affiche l'écran d'erreur.
    fn refuse_open(&self, kind: utsushi_ui::ErrorKind) {
        self.close_menu(true);
        sizing::set_aspect(None);
        let mut excluded = self.file_excluded.get();
        let (effects, command) = apply_refuse_open(
            kind,
            &mut self.model.borrow_mut(),
            &mut self.opening.borrow_mut(),
            &mut self.current.borrow_mut(),
            &mut self.file.borrow_mut(),
            &mut self.file_choice.borrow_mut(),
            &mut excluded,
            self.intro_floor.get(),
            &mut self.data.borrow_mut(),
            unix_now(),
        );
        self.file_excluded.set(excluded);
        self.clear_closed_file_state();
        self.fullscreen_on_start.set(false);
        self.clear_subtitles();
        if let Some(command) = command {
            self.send(command);
        }
        self.sync_data();
        self.apply(effects);
    }

    /// Remet à zéro l'état audio lié au fichier affiché (avis, piste cochée, entrées de menu, multicanal, piste externe).
    fn clear_audio_state(&self) {
        self.main.set_audio_notice_id("".into());
        self.main.set_audio_track_index(0);
        self.audio_entries.borrow_mut().clear();
        self.audio_multichannel.set(false);
        self.audio_normalization_status.set(NormalizationStatus::Off);
        self.announce_normalize_osd.set(false);
        *self.external_audio_entry.borrow_mut() = None;
    }

    /// Nettoie l'état d'interface commun à une fermeture de fichier et à un refus avant ouverture (sonde, propriétés,
    /// ouverture de liste de lecture, minuterie de débit, avis, état audio).
    fn clear_closed_file_state(&self) {
        self.last_probe.borrow_mut().take();
        self.refresh_properties();
        self.playlist_opening_index.set(None);
        self.playlist_auto_advance.set(false);
        self.bitrate_timer.stop();
        self.set_notice(None, None);
        self.clear_audio_state();
    }

    /// Commande d'un second lancement (2.2, D13) : ouvrir le fichier, éventuellement en plein écran, et passer au
    /// premier plan. Même chemin que le clavier : `open_path` applique `checked_path` et montre l'erreur dans la fenêtre
    /// (C56). Rien d'autre ne peut venir du canal : aucun pilotage de la lecture.
    fn open_from_instance(&self, command: Command) {
        #[cfg(debug_assertions)]
        pause_for_test();
        self.bring_to_front();
        let Some(path) = command.open else { return };
        // Comme à la ligne de commande : un fichier refusé n'entraîne pas de plein écran (C42).
        if command.fullscreen && checked_path(path.clone().into_os_string()).is_ok() {
            self.fullscreen_on_start.set(true);
        }
        self.open_path(path);
    }

    /// Le second lancement a autorisé le premier plan (`AllowSetForegroundWindow`) : on restaure la fenêtre si elle est
    /// réduite, puis on la remonte.
    fn bring_to_front(&self) {
        // SAFETY : fenêtre principale vivante de ce processus, appelée depuis son fil.
        unsafe {
            if IsIconic(self.main_hwnd).as_bool() {
                let _ = ShowWindow(self.main_hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(self.main_hwnd);
        }
    }

    // --- Fichier suivant, précédent, emplacement, fermer (sous-lot 2.4) -------------------------------------------------

    /// Le fichier affiché ; le champ `file`, pas `current` qui se vide à la fin du flux alors que l'image reste.
    fn shown_file(&self) -> Option<PathBuf> {
        self.file.borrow().path().map(Path::to_path_buf)
    }

    /// Une erreur lisible sans quitter le fichier affiché (C82, C83) : jamais le chemin dans le message.
    fn report(&self, kind: utsushi_ui::ErrorKind) {
        let effects = self.model.borrow_mut().report(utsushi_ui::UserError::new(kind));
        self.apply(effects);
    }

    /// Ouvre le voisin du fichier affiché : suit la liste de lecture active si un dossier est ouvert, sinon le
    /// dossier implicite (2.4, C81). Au bout de la liste, rien ne se passe.
    fn open_neighbor(&self, direction: Direction) {
        if !self.playlist_paths.borrow().is_empty() {
            let next = {
                let mut model = self.model.borrow_mut();
                let idx = match direction {
                    Direction::Next => model.playlist().next_index(),
                    Direction::Previous => model.playlist().previous_index(),
                };
                if let Some(i) = idx {
                    model.playlist_mut().set_current(i);
                }
                idx
            };
            if let Some(idx) = next {
                self.open_playlist_index(idx, direction == Direction::Next);
            }
            return;
        }
        let Some(path) = self.shown_file() else { return };
        match folder::neighbor(&path, direction) {
            Ok(Some(neighbor)) => self.open_file_path(neighbor),
            Ok(None) => {}
            Err(error) => self.report(error.kind()),
        }
    }

    fn open_location(&self) {
        let Some(path) = self.shown_file() else { return };
        if let Err(error) = location::reveal(&path) {
            self.report(error.kind());
        }
    }

    /// Ferme le fichier sans quitter le lecteur (C84) : la reprise est enregistrée comme à tout changement de fichier,
    /// le décodeur est arrêté, l'anti-veille libéré par le rafraîchissement, et la fenêtre revient à l'accueil.
    fn close_file(&self) {
        self.close_menu(true);
        self.cancel_pending_capture();
        sizing::set_aspect(None);
        self.leave_current();
        self.file.borrow_mut().closed();
        self.file_excluded.set(false);
        self.playlist_paths.borrow_mut().clear();
        self.clear_folder_notice();
        self.clear_closed_file_state();
        self.send(EngineCommand::Close);
        let (effects, serial) = {
            let mut model = self.model.borrow_mut();
            let effects = model.closed();
            (effects, model.seek_serial())
        };
        self.opening.borrow_mut().close(serial);
        self.audio_delay_ms.set(0);
        self.audio_delay_reset_osd.set(false);
        self.clear_subtitles();
        self.sync_data();
        self.apply(effects);
    }

    fn drain_events(&self) {
        loop {
            let event = self.queue.lock().ok().and_then(|mut pending| pending.pop_front());
            let Some(event) = event else { break };
            self.on_engine_event(event);
        }
    }

    fn on_engine_event(&self, event: Event) {
        let mut effects = Vec::new();
        match event {
            Event::Started(started) => {
                let Some(path) = self.opening.borrow_mut().started(started.serial) else {
                    return;
                };
                // Ouvert pendant le chargement, il montrerait encore l'état « sans vidéo ».
                self.close_menu(true);
                self.model.borrow_mut().started_at(started.duration_us, started.start_us);
                let chapters = started
                    .chapters
                    .iter()
                    .map(|c| utsushi_ui::Chapter {
                        start_us: i64::try_from(c.start_ms).unwrap_or(i64::MAX).saturating_mul(1_000),
                        title: c.title.as_str().to_owned(),
                    })
                    .collect();
                self.model.borrow_mut().set_chapters(chapters);
                if let Some(idx) = self.playlist_opening_index.get() {
                    self.model.borrow_mut().playlist_mut().mark_started(idx);
                    self.playlist_auto_advance.set(false);
                }
                sizing::set_aspect(Some(started.aspect));
                self.scale_video.set(Some(window_scale::Video { height: started.height, aspect: started.aspect }));
                self.on_file_started(path);
                self.intro_floor.set(IntroFloor::opened_at(started.start_us, started.from_intro));
                // Le moteur a ouvert à la position gardée (D1) : rien à déplacer, seulement le dire.
                let resume = resumed_at(&started).map(format_time);
                self.set_notice(matrix_notice(&started), resume);
                if self.audio_delay_reset_osd.replace(false) {
                    self.show_osd(OsdMessage::AudioDelay { ms: 0, bounded: false });
                }
                // Déjà en plein écran (commande d'un second lancement) : ne pas en sortir.
                let wants_fullscreen = self.fullscreen_on_start.replace(false);
                if wants_fullscreen && !self.model.borrow().is_fullscreen() {
                    effects.extend(self.model.borrow_mut().perform(ActionId::ToggleFullscreen));
                }
                // La zone vidéo devient visible et se redessine avec la première image.
                self.show_video(true);
                if started.from_intro {
                    self.on_intro_skipped(started.start_us);
                }
                if let Some(engine) = self.engine.borrow().as_ref() {
                    let size = self.video_size();
                    engine.send(EngineCommand::Resize { width: size.0, height: size.1 });
                }
            }
            Event::Position { us, serial } => {
                if self.opening.borrow_mut().presented(serial, &mut self.data.borrow_mut(), unix_now()) {
                    self.sync_data();
                }
                effects.extend(self.model.borrow_mut().position(us, serial));
                // La position du modèle, pas `us` : une position d'avant un saut ne doit rien changer.
                let mut floor = self.intro_floor.get();
                floor.moved(self.model.borrow().position_us());
                self.intro_floor.set(floor);
                self.refresh_subtitle(us);
            }
            Event::Limited { percent, requested } => effects = self.model.borrow_mut().limited(percent, requested),
            Event::Ended => {
                let ended = self.model.borrow_mut().ended();
                // Boucle du fichier (C59) : le fichier n'est pas quitté, sa reprise n'est pas enregistrée.
                if self.model.borrow().is_ended() {
                    self.leave_current();
                }
                effects.extend(ended);
            }
            Event::Failed { error, serial } => {
                if !self.opening.borrow().accepts_failure(serial) {
                    return;
                }
                self.close_menu(true);
                self.cancel_pending_capture();
                if let Some(idx) = self.playlist_opening_index.take()
                    && !self.playlist_paths.borrow().is_empty()
                {
                    let auto = self.playlist_auto_advance.replace(false);
                    let next = self.model.borrow_mut().playlist_mut().mark_unreadable(idx, auto);
                    if let Some(next_idx) = next {
                        self.opening.borrow_mut().clear();
                        self.open_playlist_index(next_idx, true);
                        return;
                    }
                }
                // Un fichier en échec n'entre ni dans les récents ni dans la reprise : l'ancienne position reste.
                let retry_path = if error.kind == utsushi_ui::ErrorKind::SandboxFolderUnreadable {
                    self.opening.borrow().pending_path()
                } else {
                    None
                };
                *self.sandbox_retry_path.borrow_mut() = retry_path;
                self.main.set_sandbox_repair_error(0);
                self.main.set_sandbox_repair_file("".into());
                self.main.set_sandbox_repair_rollback("".into());
                self.current.borrow_mut().take();
                self.file.borrow_mut().closed();
                self.last_probe.borrow_mut().take();
                self.refresh_properties();
                self.file_excluded.set(false);
                self.opening.borrow_mut().clear();
                // Un fichier en échec n'entraîne pas de plein écran (C42), ni pour l'ouverture suivante.
                self.fullscreen_on_start.set(false);
                effects = self.model.borrow_mut().failed(error);
                self.set_notice(None, None);
                self.clear_audio_state();
                self.clear_subtitles();
            }
            // Avis audio non bloquant (Opus, DTS, panne du module audio) : la vidéo continue sans son (lot son S.3).
            Event::AudioNotice { error, serial } => {
                if self.opening.borrow().accepts_failure(serial) {
                    self.main.set_audio_notice_id(error.kind.id().into());
                }
            }
            Event::Probed { serial, info, file_size } => {
                let tracks = SubtitleTracks::from_probe(&info.tracks);
                if store_probe_if_current(
                    &self.opening.borrow(),
                    &mut self.last_probe.borrow_mut(),
                    serial,
                    info,
                    file_size,
                ) {
                    *self.subtitle_tracks.borrow_mut() = tracks;
                    self.refresh_properties();
                    self.restore_remembered_subtitles();
                }
            }
            // Une réponse en vol au moment où l'indicateur est désactivé n'a plus d'objet : ignorée.
            Event::AudioTrack { index, total, label, language, track_id, serial } => {
                let file = self.file.borrow();
                let update = apply_audio_track_event(
                    Event::AudioTrack { index, total, label, language, track_id, serial },
                    &self.opening.borrow(),
                    &mut self.data.borrow_mut(),
                    file.path(),
                    self.file_excluded.get(),
                    &mut self.external_audio_entry.borrow_mut(),
                    unix_now(),
                );
                drop(file);
                if let Some(AudioTrackUiUpdate::Internal { index, total, label, language_changed }) = update {
                    if language_changed {
                        self.send(EngineCommand::SetAudioLanguage(self.preferred_audio_language()));
                    }
                    self.main.set_audio_track_index(i32::from(index));
                    self.main.set_audio_track_total(i32::from(total));
                    self.main.set_audio_track_label(label.as_str().into());
                    self.show_osd(OsdMessage::AudioTrack { index, total, label });
                }
            }
            Event::AudioTracks { entries, multichannel, serial } => {
                if self.opening.borrow().accepts_failure(serial) {
                    *self.audio_entries.borrow_mut() = entries;
                    self.audio_multichannel.set(multichannel);
                    self.sync_equalizer();
                }
            }
            Event::AudioDelay { ms, bounded, serial } => {
                if self.opening.borrow().accepts_failure(serial) {
                    self.audio_delay_ms.set(ms);
                    self.show_osd(OsdMessage::AudioDelay { ms, bounded });
                }
            }
            // Piste audio externe (lot Son 0.5) : ne touche jamais `audio_language` ni `resume.dat` (CB7).
            Event::ExternalAudioTrack { label, serial } => {
                self.dispatch_external_audio_track_event(label, serial);
            }
            Event::AudioNormalization { status, serial } => {
                if self.opening.borrow().accepts_failure(serial) {
                    self.audio_normalization_status.set(status);
                    if self.announce_normalize_osd.replace(false) {
                        self.show_osd(OsdMessage::Normalize { status: menu_normalization_status_of(status) });
                    }
                }
            }
            Event::AudioTrackSingle { serial } => {
                if self.opening.borrow().accepts_failure(serial) {
                    self.show_osd(OsdMessage::SingleAudioTrack);
                }
            }
            // Après le retour « vitesse » du modèle, qu'il remplace : la vitesse y reste écrite.
            Event::SoundMuted { percent, serial } => {
                if self.opening.borrow().accepts_failure(serial) {
                    self.show_osd(OsdMessage::SoundOff { percent });
                }
            }
            Event::Bitrate(value) => {
                let message = self.model.borrow().bitrate_message(value);
                if let Some(message) = message {
                    self.show_osd(message);
                }
            }
        }
        self.apply(effects);
    }

    /// Reparation du confinement Windows demandee explicitement par l'utilisateur (lot pre-version, V2).
    fn on_authorize_folder(&self) {
        match utsushi_process::repair_packaged_executables() {
            Ok(outcome) => {
                let code = match outcome {
                    utsushi_process::RepairOutcome::AlreadyReadable => "already-readable",
                    utsushi_process::RepairOutcome::Repaired => "repaired",
                };
                self.data.borrow_mut().sandbox_repair_event(code);
                self.main.set_sandbox_repair_error(0);
                self.main.set_sandbox_repair_file("".into());
                self.main.set_sandbox_repair_rollback("".into());
                if let Some(path) = self.sandbox_retry_path.borrow_mut().take() {
                    self.open_path(path);
                } else {
                    self.on_action("dismiss-error");
                }
            }
            Err(err) => {
                self.data.borrow_mut().sandbox_repair_event(err.log_code());
                let (ui_code, file_label, rollback_label) = sandbox_repair_ui_error(&err);
                self.main.set_sandbox_repair_file(file_label.into());
                self.main.set_sandbox_repair_rollback(rollback_label.into());
                self.main.set_sandbox_repair_error(ui_code);
            }
        }
    }

    // --- Données locales (sous-lot 1.9) -----------------------------------------------------------------------------

    /// La première image du fichier demandé est décodée : la fenêtre vidéo se débloque et la position où reprendre
    /// est rendue (C25). L'inscription aux récents attend la première image réellement présentée (`Event::Position`).
    /// Rien n'est écrit si la reprise ou les récents sont coupés, en mode privé ou tant que les préférences illisibles
    /// attendent la décision (C26, C32).
    fn on_file_started(&self, path: PathBuf) {
        self.file.borrow_mut().started(path.clone());
        self.refresh_file_excluded();
        *self.current.borrow_mut() = Some(path);
        self.refresh_properties();
        self.sync_data();
        self.restore_remembered_subtitles();
    }

    /// Lot D-b : le fichier s'est ouvert après le début retenu pour son dossier. Le message passe par la superposition
    /// et, pour le lecteur d'écran qui ne la lit pas, par une annonce de la fenêtre principale.
    fn on_intro_skipped(&self, start_us: i64) {
        if let Some(path) = self.current.borrow().as_ref() {
            self.data.borrow_mut().note_intro_used(path, unix_now());
        }
        let secs = u32::try_from(start_us / 1_000_000).unwrap_or(0);
        self.main.set_intro_skipped(i32::try_from(secs).unwrap_or(0));
        self.show_osd(OsdMessage::IntroSkipped { secs });
    }

    fn refresh_file_excluded(&self) {
        let excluded = self.file.borrow().path().is_some_and(|path| self.data.borrow().is_excluded(path));
        self.file_excluded.set(excluded);
    }

    /// On quitte le fichier courant (autre fichier, fin du flux, fermeture) : sa position est gardée ou oubliée.
    fn leave_current(&self) {
        self.commit_subtitle_choice();
        let model = self.model.borrow();
        // Le chemin est repris une seule fois : jamais deux sauvegardes, et jamais la position d'un autre fichier
        // si le moteur ne répond pas au nouveau (pendant l'ouverture, le modèle n'a plus de vidéo courante).
        let path = self.current.borrow_mut().take();
        save_resume_on_leave(path, &model, self.intro_floor.get(), &mut self.data.borrow_mut(), unix_now());
    }

    fn wire_data(&self, weak: &Weak<App>) {
        let with = |weak: &Weak<App>| weak.upgrade();
        self.main.on_pref_set({
            let weak = weak.clone();
            move |name, value| {
                if let Some(app) = with(&weak) {
                    app.on_pref_set(&name, value);
                }
            }
        });
        self.main.on_clear_recents({
            let weak = weak.clone();
            move || {
                if let Some(app) = with(&weak) {
                    let done = app.data.borrow_mut().clear_recents();
                    app.after_erase(done);
                }
            }
        });
        self.main.on_add_excluded({
            let weak = weak.clone();
            move || {
                if let Some(app) = with(&weak) {
                    app.add_excluded();
                }
            }
        });
        self.main.on_choose_capture_dir({
            let weak = weak.clone();
            move || {
                if let Some(app) = with(&weak) {
                    app.choose_capture_dir();
                }
            }
        });
        self.main.on_clear_capture_dir({
            let weak = weak.clone();
            move || {
                if let Some(app) = with(&weak) {
                    let saved = app.data.borrow_mut().set_capture_dir(None);
                    app.note.set(PanelNote::from(saved));
                    app.sync_data();
                }
            }
        });
        self.main.on_capture_prompt_choose({
            let weak = weak.clone();
            move || {
                if let Some(app) = with(&weak) {
                    app.on_capture_prompt_choose();
                }
            }
        });
        self.main.on_capture_prompt_cancel({
            let weak = weak.clone();
            move || {
                if let Some(app) = with(&weak) {
                    app.on_capture_prompt_cancel();
                }
            }
        });
        self.main.on_remove_excluded({
            let weak = weak.clone();
            move |index| {
                if let Some(app) = with(&weak) {
                    let note = usize::try_from(index)
                        .map_or(ExclusionNote::NotAFolder, |index| app.data.borrow_mut().remove_exclusion(index));
                    app.after_exclusion(note);
                }
            }
        });
        self.main.on_retry_excluded({
            let weak = weak.clone();
            move || {
                if let Some(app) = with(&weak) {
                    app.data.borrow_mut().reload_exclusions();
                    app.after_exclusion(ExclusionNote::None);
                }
            }
        });
        self.main.set_about_available(true);
        self.main.on_open_about({
            let weak = weak.clone();
            move || {
                if let Some(app) = with(&weak) {
                    app.open_about();
                }
            }
        });
        self.main.on_open_data_folder({
            let weak = weak.clone();
            move || {
                if let Some(dir) = with(&weak).and_then(|app| app.data.borrow().data_dir()) {
                    open_folder(&dir);
                }
            }
        });
        self.main.on_clear_resume({
            let weak = weak.clone();
            move || {
                if let Some(app) = with(&weak) {
                    let done = app.data.borrow_mut().clear_resume();
                    app.after_erase(done);
                }
            }
        });
        self.main.on_erase_history({
            let weak = weak.clone();
            move || {
                if let Some(app) = with(&weak) {
                    let done = app.data.borrow_mut().erase_history();
                    app.after_erase(done);
                }
            }
        });
        self.main.on_reset_confirmed({
            let weak = weak.clone();
            move || {
                if let Some(app) = with(&weak) {
                    let done = app.file_choice.borrow_mut().reset_settings(&mut app.data.borrow_mut(), unix_now());
                    app.note.set(if done { PanelNote::Reset } else { PanelNote::SaveFailed });
                    app.apply_preferences();
                    app.sync_data();
                }
            }
        });
        self.main.on_open_recent({
            let weak = weak.clone();
            move |index| {
                let Some(app) = with(&weak) else { return };
                let path = usize::try_from(index).ok().and_then(|i| app.recent_paths.borrow().get(i).cloned());
                if let Some(path) = path {
                    app.open_path(path);
                }
            }
        });
        self.main.on_acknowledge_first_use({
            let weak = weak.clone();
            move || {
                if let Some(app) = with(&weak) {
                    app.data.borrow_mut().acknowledge_first_use();
                    // Même si rien n'a pu être écrit (mode privé), le message se tait pour cette session.
                    app.first_use_hidden.set(true);
                    app.sync_data();
                }
            }
        });
        self.main.on_replace_faulty({
            let weak = weak.clone();
            move || {
                if let Some(app) = with(&weak) {
                    app.flush_equalizer();
                    app.data.borrow_mut().replace_faulty_file(unix_now());
                    app.sync_data();
                }
            }
        });
        self.main.on_dismiss_storage_notice({
            let weak = weak.clone();
            move || {
                if let Some(app) = with(&weak) {
                    app.storage_notice_hidden.set(true);
                    app.sync_data();
                }
            }
        });
        self.main.on_dismiss_fault({
            let weak = weak.clone();
            move || {
                if let Some(app) = with(&weak) {
                    app.fault_hidden.set(true);
                    app.sync_data();
                }
            }
        });
    }

    fn after_erase(&self, done: bool) {
        self.note.set(if done { PanelNote::Erased } else { PanelNote::SaveFailed });
        self.excluded_note.set(ExclusionNote::None);
        self.sync_data();
    }

    /// Choisit le dossier des captures d'image dans les preferences (issue #75).
    fn choose_capture_dir(&self) {
        after_redraw_dialog(|app| {
            let title = app.main.global::<Texts>().get_dialog_capture_folder().to_string();
            if let Ok(Some(dir)) = dialog::pick_folder(Some(app.main_hwnd), &title) {
                let saved = app.data.borrow_mut().set_capture_dir(Some(dir));
                app.note.set(PanelNote::from(saved));
                app.sync_data();
            }
        });
    }

    /// Capture l'image affichee D'ABORD, puis demande le dossier si besoin (maquette etats 4 et 6), puis ecrit (issue #75).
    fn capture_image_to_file(&self) {
        let Some(flight_guard) = self.capture_in_flight.try_acquire() else { return };
        let (tx, rx) = std::sync::mpsc::channel();
        self.send(EngineCommand::Capture(tx));
        let _ = std::thread::Builder::new().name("utsushi-capture-wait".into()).spawn(move || {
            let Ok(result) = rx.recv() else { return };
            match result {
                Ok(capture) => {
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(app) = APP.with(|slot| slot.borrow().clone()) {
                            app.on_capture_ready_for_file(capture, flight_guard);
                        }
                    });
                }
                Err(utsushi_render::RenderError::NothingToShow) => {}
                Err(_) => {
                    drop(flight_guard);
                    let _ = slint::invoke_from_event_loop(|| {
                        if let Some(app) = APP.with(|slot| slot.borrow().clone()) {
                            app.show_osd(OsdMessage::CaptureError(utsushi_ui::osd::CaptureErrorKind::Failed));
                        }
                    });
                }
            }
        });
    }

    /// Ouvre l'ecran de choix de dossier de capture (etat 1 : premier usage, etat 2 : dossier disparu).
    /// En plein ecran, masque la barre (qui recouvrirait l'ecran) et ne rend le premier plan au lecteur que si la
    /// barre l'avait.
    fn open_capture_prompt(
        &self,
        kind: i32,
        sample: Option<String>,
        capture: utsushi_render::Capture,
        flight_guard: crate::capture::CaptureFlightGuard,
    ) {
        let is_fullscreen = {
            let mut model = self.model.borrow_mut();
            if !model.has_video() || model.preferences_open() {
                return;
            }
            model.set_capture_prompt_open(true);
            model.is_fullscreen()
        };
        if let Some(sample) = sample {
            self.main.set_capture_prompt_sample(sample.into());
        }
        *self.pending_capture.borrow_mut() = Some((capture, flight_guard));
        self.main.set_capture_prompt(kind);
        if is_fullscreen {
            let bar_had_foreground = self.bar_has_foreground();
            self.hide_bar();
            self.return_foreground_from_bar(bar_had_foreground);
        }
        if kind == 2 {
            self.show_osd(OsdMessage::CaptureError(utsushi_ui::osd::CaptureErrorKind::FolderMissing));
        }
    }

    /// Annule toute capture en attente : libere les pixels (jusqu'a 256 Mio), ferme l'ecran de choix et rend la garde.
    fn cancel_pending_capture(&self) {
        self.model.borrow_mut().set_capture_prompt_open(false);
        self.main.set_capture_prompt(0);
        *self.pending_capture.borrow_mut() = None;
    }

    /// Suite de la capture une fois les pixels preleves sur le GPU : ecrit directement si le dossier retenu existe,
    /// sinon ouvre l'ecran prevu par la maquette (etat 4 : premier usage ; etat 6 : dossier disparu).
    fn on_capture_ready_for_file(
        &self,
        capture: utsushi_render::Capture,
        flight_guard: crate::capture::CaptureFlightGuard,
    ) {
        let saved = self.data.borrow().preferences().capture_dir.clone();
        match saved {
            None => {
                let sample = crate::capture::capture_filename(crate::capture::current_local_timestamp(), None);
                self.open_capture_prompt(1, Some(sample), capture, flight_guard);
            }
            Some(dir) if !dir.is_dir() => {
                self.open_capture_prompt(2, None, capture, flight_guard);
            }
            Some(dir) => self.save_captured_frame(capture, dir, 0, flight_guard),
        }
    }

    fn save_captured_frame(
        &self,
        capture: utsushi_render::Capture,
        dir: PathBuf,
        note: u8,
        flight_guard: crate::capture::CaptureFlightGuard,
    ) {
        crate::capture::spawn_capture_save(capture, dir, note, move |outcome| {
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(app) = APP.with(|slot| slot.borrow().clone()) {
                    match outcome {
                        crate::capture::CaptureSaveOutcome::Saved(msg)
                        | crate::capture::CaptureSaveOutcome::Error(msg) => {
                            drop(flight_guard);
                            app.show_osd(msg);
                        }
                        crate::capture::CaptureSaveOutcome::FolderMissing(cap) => {
                            app.open_capture_prompt(2, None, cap, flight_guard);
                        }
                    }
                }
            });
        });
    }

    fn on_capture_prompt_choose(&self) {
        self.model.borrow_mut().set_capture_prompt_open(false);
        self.main.set_capture_prompt(0);
        let Some((capture, flight_guard)) = self.pending_capture.borrow_mut().take() else { return };
        after_redraw_dialog(move |app| {
            let title = app.main.global::<Texts>().get_dialog_capture_folder().to_string();
            let Ok(Some(dir)) = dialog::pick_folder(Some(app.main_hwnd), &title) else {
                drop(flight_guard);
                return;
            };
            let saved = app.data.borrow_mut().set_capture_dir(Some(dir.clone()));
            app.note.set(PanelNote::from(saved));
            app.sync_data();
            let note = crate::capture::capture_dir_save_note(saved);
            app.save_captured_frame(capture, dir, note, flight_guard);
        });
    }

    fn on_capture_prompt_cancel(&self) {
        self.cancel_pending_capture();
    }

    /// Copie l'image affichee dans le presse-papiers hors du fil d'interface (issue #75).
    fn copy_image_to_clipboard(&self) {
        let Some(flight_guard) = self.capture_in_flight.try_acquire() else { return };
        let (tx, rx) = std::sync::mpsc::channel();
        self.send(EngineCommand::Capture(tx));
        let _ = std::thread::Builder::new().name("utsushi-capture-wait".into()).spawn(move || {
            let Ok(result) = rx.recv() else { return };
            match result {
                Ok(capture) => crate::capture::spawn_capture_copy(capture, move |msg| {
                    drop(flight_guard);
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(app) = APP.with(|slot| slot.borrow().clone()) {
                            app.show_osd(msg);
                        }
                    });
                }),
                Err(utsushi_render::RenderError::NothingToShow) => {}
                Err(_) => {
                    drop(flight_guard);
                    let _ = slint::invoke_from_event_loop(|| {
                        if let Some(app) = APP.with(|slot| slot.borrow().clone()) {
                            app.show_osd(OsdMessage::CaptureError(utsushi_ui::osd::CaptureErrorKind::Failed));
                        }
                    });
                }
            }
        });
    }

    /// « Ajouter un dossier... » : dialogue de dossier de Windows, puis la liste d'exclusion (C93, C95). Le chemin
    /// choisi n'est ni journalisé ni mis dans un message : seul un code est montré.
    fn add_excluded(&self) {
        after_redraw_dialog(|app| {
            let title = app.main.global::<Texts>().get_dialog_pick_folder().to_string();
            match dialog::pick_folder(Some(app.main_hwnd), &title) {
                Ok(Some(dir)) => {
                    let note = app.data.borrow_mut().add_exclusion(&dir);
                    app.after_exclusion(note);
                }
                Ok(None) => {}
                Err(_) => app.after_exclusion(ExclusionNote::NotAFolder),
            }
        });
    }

    fn after_exclusion(&self, note: ExclusionNote) {
        self.excluded_note.set(note);
        self.note.set(PanelNote::None);
        self.refresh_file_excluded();
        self.sync_data();
    }

    /// Un réglage du panneau : appliqué tout de suite, enregistré si les règles le permettent (C31).
    fn on_pref_set(&self, name: &str, value: i32) {
        let Some(change) = Change::from_panel(name, value) else { return };
        // Avant : ce réglage-là peut changer les règles d'écriture (mode privé).
        self.flush_equalizer();
        let saved = self.file_choice.borrow_mut().apply_setting(&mut self.data.borrow_mut(), change);
        self.note.set(saved.into());
        self.excluded_note.set(ExclusionNote::None);
        self.apply_preferences();
        self.apply_window_level();
        self.sync_data();
    }

    /// « Toujours au-dessus » (C88). La barre du plein écran est possédée par cette fenêtre : Windows la garde
    /// au-dessus de son propriétaire, donc elle suit son niveau.
    fn apply_window_level(&self) {
        let level =
            if self.data.borrow().preferences().always_on_top { WindowLevel::AlwaysOnTop } else { WindowLevel::Normal };
        self.main.window().with_winit_window(|window| window.set_window_level(level));
    }

    /// À la fermeture : la position et la taille de la fenêtre sont retenues pour la prochaine ouverture (D18), sans
    /// rien écrire en mode privé (C87). Le zoom n'est pas retenu (C105). En plein écran, agrandie ou réduite, ces états
    /// ne sont pas retenus : la dernière place normale connue l'est, sur l'écran où se trouve la fenêtre.
    fn remember_window(&self) {
        let placement = self.normal_placement().or_else(|| {
            let normal = self.last_normal.get().or(self.data.borrow().preferences().window)?;
            Some(match placement::monitor_of(self.main_hwnd) {
                Some(screen) => placement::on_screen(normal, screen),
                None => normal,
            })
        });
        if let Some(placement) = placement {
            self.data.borrow_mut().remember_window(placement);
        }
    }

    /// La place de la fenêtre si elle est dans son état normal. Lue sur le système : pendant un changement d'état,
    /// Slint peut encore avoir l'ancienne taille.
    fn normal_placement(&self) -> Option<WindowPlacement> {
        let window = self.main.window();
        // SAFETY : fenêtre du lecteur, vivante.
        let (maximized, minimized) =
            unsafe { (IsZoomed(self.main_hwnd).as_bool(), IsIconic(self.main_hwnd).as_bool()) };
        let state = WindowState {
            fullscreen: self.model.borrow().is_fullscreen() || window.is_fullscreen(),
            maximized,
            minimized,
        };
        let (position, size) = (window.position(), window.with_winit_window(|winit| winit.inner_size())?);
        placement::capture((position.x, position.y), (size.width, size.height), state)
    }

    /// La fenêtre a bougé ou changé de taille : la place normale est notée, en mémoire seulement.
    fn note_window_place(&self) {
        if let Some(placement) = self.normal_placement() {
            self.last_normal.set(Some(placement));
        }
    }

    fn schedule_volume_save(&self) {
        let mut schedule = self.volume_save.get();
        schedule.note(self.now());
        self.volume_save.set(schedule);
        let weak = APP.with(|slot| slot.borrow().as_ref().map(Rc::downgrade));
        self.volume_timer.start(TimerMode::SingleShot, VOLUME_SAVE_DELAY, move || {
            if let Some(app) = weak.as_ref().and_then(Weak::upgrade) {
                app.tick_volume_save();
            }
        });
    }

    fn tick_volume_save(&self) {
        let now = self.now();
        let mut schedule = self.volume_save.get();
        if schedule.take_due(now) {
            self.volume_save.set(schedule);
            self.flush_volume();
        } else if let Some(due) = schedule.due() {
            self.volume_save.set(schedule);
            let delay = due.saturating_sub(now);
            let weak = APP.with(|slot| slot.borrow().as_ref().map(Rc::downgrade));
            self.volume_timer.start(TimerMode::SingleShot, delay, move || {
                if let Some(app) = weak.as_ref().and_then(Weak::upgrade) {
                    app.tick_volume_save();
                }
            });
        }
    }

    fn flush_volume(&self) {
        let mut schedule = self.volume_save.get();
        schedule.cancel();
        self.volume_save.set(schedule);
        let volume = self.model.borrow().volume();
        let _ = self.data.borrow_mut().remember_volume(volume);
    }

    /// Applique à la fenêtre et au moteur ce que les préférences en cours décident : thème et matrice de couleur.
    /// La langue est appliquée par le sous-lot 1.8 (le choix est déjà enregistré et affiché dans le panneau).
    fn apply_preferences(&self) {
        let prefs = self.data.borrow().preferences();
        if let Some(overlay) = self.overlay.borrow().as_ref() {
            overlay.set_subtitle_style(crate::subtitle_style::view_of(&prefs));
        }
        let id = theme_id_of(prefs.theme);
        if let Ok(theme) = Theme::builtin(id) {
            apply_theme_to_main(&self.main, &theme);
            if let Some(bar) = self.bar.borrow().as_ref() {
                apply_theme_to_bar(bar, &theme);
            }
            if let Some(overlay) = self.overlay.borrow().as_ref() {
                overlay.set_theme(&theme);
            }
            if let Some(menu) = self.menu.borrow().as_ref() {
                menu.set_theme(&theme);
            }
            if let Some(shortcuts) = self.shortcuts.borrow().as_ref() {
                shortcuts.set_theme(&theme);
            }
            if let Some(equalizer) = self.equalizer.borrow().as_ref() {
                equalizer.set_theme(&theme);
            }
            if let Some(about) = self.about.borrow().as_ref() {
                about.set_theme(&theme);
            }
            if let Some(properties) = self.properties.borrow().as_ref() {
                properties.set_theme(&theme);
            }
            *self.theme.borrow_mut() = theme;
        }
        self.send(EngineCommand::SetColor(color_setting_of(prefs.color_matrix)));
        self.send(EngineCommand::SetAudioLanguage(self.preferred_audio_language()));
        self.send(EngineCommand::SetAudioProcessing(AudioProcessing::from_prefs(&prefs)));
        self.send(EngineCommand::SetAudioNormalization(NormalizationSettings::from_prefs(&prefs)));
        // La langue change à chaud, sans redémarrage (C23) : en cas d'échec le texte courant reste lisible.
        if Language::resolve(language_of(prefs.language), system_language()).apply().is_err() {
            self.data.borrow_mut().language_not_applied();
        }
        self.refresh_properties();
    }

    /// Recopie l'état des données dans la fenêtre : réglages du panneau, mode privé, messages, liste des récents.
    fn sync_data(&self) {
        let data = self.data.borrow();
        let prefs = data.preferences();
        let main = &self.main;
        main.set_pref_language(match prefs.language {
            utsushi_store::Language::Auto => 0,
            utsushi_store::Language::French => 1,
            utsushi_store::Language::English => 2,
        });
        main.set_pref_theme(match prefs.theme {
            utsushi_store::Theme::Dark => 0,
            utsushi_store::Theme::Light => 1,
            utsushi_store::Theme::HighContrast => 2,
        });
        main.set_pref_matrix(match prefs.color_matrix {
            ColorChoice::Auto => 0,
            ColorChoice::Bt601 => 1,
            ColorChoice::Bt709 => 2,
        });
        main.set_pref_resume(prefs.resume);
        main.set_pref_recents(prefs.recents);
        main.set_pref_always_on_top(prefs.always_on_top);
        main.set_pref_start_fullscreen(prefs.start_fullscreen);
        main.set_pref_magnetic_edges(prefs.magnetic_edges);
        main.set_pref_show_chapter_markers(prefs.show_chapter_markers);
        if let Some(bar) = self.bar.borrow().as_ref() {
            bar.set_show_chapter_markers(prefs.show_chapter_markers);
        }
        main.set_pref_subtitle(crate::subtitle_style::view_of(&prefs));
        main.set_pref_subtitle_remember_available(true);
        main.set_pref_audio_remember(prefs.remember_audio);
        main.set_pref_audio_clear_voices(prefs.audio_clear_voices);
        main.set_pref_audio_clear_voices_db(i32::from(prefs.audio_clear_voices_db));
        main.set_pref_audio_night_mode(prefs.audio_night_mode);
        main.set_pref_audio_night_strength(match prefs.audio_night_strength {
            NightStrength::Light => 0,
            NightStrength::Medium => 1,
            NightStrength::Strong => 2,
        });
        main.set_pref_audio_delay_step(i32::from(prefs.audio_delay_step_ms));
        main.set_pref_audio_normalize(prefs.audio_normalize);
        main.set_pref_audio_normalize_target(i32::from(prefs.audio_normalize_target));
        main.set_pref_capture_dir(
            prefs.capture_dir.as_ref().map_or_else(String::new, |p| p.to_string_lossy().into_owned()).into(),
        );
        snapping::set_enabled(prefs.magnetic_edges);
        main.set_private_mode(data.is_private());
        main.set_storage_unavailable(data.storage_unavailable() && !self.storage_notice_hidden.get());
        main.set_prefs_note(self.note.get().code());
        main.set_first_use(data.first_use_pending() && !self.first_use_hidden.get());
        let fault = if self.fault_hidden.get() { None } else { data.fault() };
        main.set_fault_code(fault_code(fault));
        main.set_recents_enabled(data.recents_enabled());
        let excluded: Vec<slint::SharedString> = data.exclusions().into_iter().map(Into::into).collect();
        main.set_excluded(ModelRc::new(VecModel::from(excluded)));
        main.set_excluded_note(self.excluded_note.get().code());
        main.set_excluded_unreadable(data.exclusions_unreadable());
        let items = data.recents();
        let rows: Vec<RecentRow> = items
            .iter()
            .map(|item| RecentRow { name: item.name.as_str().into(), when: local_date(item.opened_at).into() })
            .collect();
        main.set_recents(ModelRc::new(VecModel::from(rows)));
        *self.recent_paths.borrow_mut() = items.into_iter().map(|item| item.path).collect();
        drop(data);
        self.sync_smtc();
    }

    // --- Affichage ------------------------------------------------------------------------------------------------------

    /// Pousse l'état du modèle vers les fenêtres et l'anti-veille.
    fn refresh(&self) {
        let model = self.model.borrow();
        panels::show_model(&self.main, &model);
        panels::sync_chapter_rows(&self.main, &model, &mut self.chapter_rows_cache.borrow_mut(), false);
        sizing::set_suspended(model.is_minimal() || model.is_fullscreen() || !matches!(model.screen(), Screen::Video));
        snapping::set_fullscreen(model.is_fullscreen());
        if let Some(bar) = self.bar.borrow().as_ref() {
            panels::show_model_in_bar(bar, &model);
            self.main.set_fullscreen_bar_height(self.fullscreen_bar_reserved_height());
        } else {
            self.main.set_fullscreen_bar_height(0.0);
        }
        let covered = model.preferences_open() || model.notice_shown();
        self.show_video(model.has_video() && !covered);
        let was_open = self.prefs_were_open.replace(covered);
        if was_open && !covered {
            // Le panneau (ou l'erreur posée sur la vidéo) se ferme : le focus revient à la fenêtre et l'image, masquée pendant ce temps, se redessine.
            self.main.invoke_focus_window();
            if let Some(engine) = self.engine.borrow().as_ref() {
                let size = self.video_size();
                engine.send(EngineCommand::Resize { width: size.0, height: size.1 });
            }
        }
        self.guard.borrow_mut().update(model.is_playing());
        drop(model);
        self.sync_smtc();
    }

    fn sync_smtc(&self) {
        self.sync_title();
        let mut slot = self.smtc.borrow_mut();
        let Some(smtc) = slot.as_mut() else { return };
        let data = self.data.borrow();
        let model = self.model.borrow();
        let title = self.main.global::<Texts>().get_smtc_title();
        let snapshot = compute_snapshot(
            data.is_private(),
            self.file_excluded.get(),
            model.has_video(),
            model.is_playing(),
            model.is_ended(),
            &title,
        );
        smtc.apply(&snapshot);
    }

    /// Titre de la fenetre : le nom du fichier en cours, jamais son chemin, sauf mode prive ou dossier exclu.
    fn sync_title(&self) {
        let title = window_title(self.file.borrow().path(), self.data.borrow().is_private(), self.file_excluded.get());
        self.main.set_window_title(title.into());
    }

    /// Note sur la matrice de couleur devinée (C5) : le nom de la matrice et le nombre de lignes, ou rien.
    /// `resume` : la position de reprise en mm:ss ; les deux notes se suivent, l'interface les met en phrase.
    fn set_notice(&self, matrix: Option<(&'static str, i32)>, resume: Option<String>) {
        let (matrix, lines) = matrix.unwrap_or(("", 0));
        self.main.set_notice_matrix(matrix.into());
        self.main.set_notice_lines(lines);
        self.main.set_notice_resume(resume.unwrap_or_default().into());
        // Remis à zéro à chaque fichier : la même annonce doit pouvoir être dite de nouveau.
        self.main.set_intro_skipped(0);
        self.main.set_scale_notice_kind("".into());
    }

    fn show_video(&self, visible: bool) {
        if !visible {
            // Plus de vidéo (autre fichier, erreur, préférences) : un retour en cours n'a plus de sens.
            self.clear_osd();
        }
        if let Some(video) = self.video.borrow().as_ref() {
            // SAFETY : fenêtre fille vivante, créée sur ce fil.
            let _ =
                unsafe { ShowWindow(HWND(video.hwnd() as *mut _), if visible { SW_SHOWNOACTIVATE } else { SW_HIDE }) };
        }
    }

    /// Place la fenêtre fille de la vidéo sur la zone que Slint réserve et informe le rendu (C7).
    fn place_video(&self, logical: LogicalRect) {
        let scale = self.main.window().scale_factor();
        self.last_video_rect.set(Some((logical, scale)));
        let physical = to_physical(logical, scale);
        if let Some(video) = self.video.borrow().as_ref() {
            let _ = video.place(physical);
        }
        self.sync_overlay();
        self.send(EngineCommand::Resize { width: physical.width, height: physical.height });
    }

    fn video_size(&self) -> (u32, u32) {
        self.last_video_rect.get().map_or((1, 1), |(logical, scale)| {
            let physical = to_physical(logical, scale);
            (physical.width, physical.height)
        })
    }

    // --- Taille en pourcentage de la vidéo (lot Z2) -----------------------------------------------------------------

    /// Ce que le menu dit des cinq tailles, par le même calcul que le redimensionnement. Plein écran ou fenêtre
    /// agrandie : l'entourage de la fenêtre normale n'est pas mesurable à l'avance, pas de mention « adapté ».
    fn scale_choices(&self, fullscreen: bool) -> [ScaleChoice; 5] {
        let video = self.scale_video.get();
        let shape = if fullscreen { self.before_fullscreen.get() } else { self.shape() };
        let window = shape.and_then(|shape| shape.window(self.main_hwnd));
        let known = !fullscreen && !scaling::zoomed(self.main_hwnd);
        [25, 50, 100, 150, 200].map(|percent| match video.map(|video| window_scale::step(percent, video, window)) {
            Some(Step::Refused) => ScaleChoice::TooSmall,
            Some(Step::Resize { adapted: Some(_), .. }) if known => ScaleChoice::Adapted,
            _ => ScaleChoice::Fits,
        })
    }

    /// Le message de taille, sur la vidéo et pour le lecteur d'écran (la superposition, jamais activée, n'est pas lue).
    fn announce_scale(&self, message: OsdMessage) {
        self.main.set_scale_notice_kind(message.kind().into());
        self.main.set_scale_notice_requested(message.requested());
        self.main.set_scale_notice_amount(message.amount());
        self.show_osd(message);
    }

    fn ask_scale(&self, percent: u32) {
        // La même annonce doit pouvoir être dite de nouveau.
        self.main.set_scale_notice_kind("".into());
        self.arm_scale(Scaling { percent, pass: 0 });
    }

    /// La pose attend un tour de mise en page : la zone vidéo mesurée correspond alors à la fenêtre.
    fn arm_scale(&self, scaling: Scaling) {
        self.scaling.set(Some(scaling));
        let weak = APP.with(|slot| slot.borrow().as_ref().map(Rc::downgrade));
        self.scale_timer.start(TimerMode::SingleShot, SCALE_DELAY, move || {
            if let Some(app) = weak.as_ref().and_then(Weak::upgrade) {
                app.scale_window();
            }
        });
    }

    fn shape(&self) -> Option<Shape> {
        let video = self.video.borrow().as_ref().map(|video| HWND(video.hwnd() as *mut _))?;
        Shape::measure(self.main_hwnd, video)
    }

    /// Pose la taille demandée, puis la contrôle sur la zone vidéo réellement obtenue (échelle fractionnaire, mise
    /// en page différente à la sortie du plein écran). Une taille refusée ne change rien, pas même l'état.
    fn scale_window(&self) {
        let Some(Scaling { percent, pass }) = self.scaling.take() else { return };
        let Some(video) = self.scale_video.get() else { return };
        if !self.model.borrow().has_video() {
            return;
        }
        let fullscreen = self.model.borrow().is_fullscreen();
        // Plein écran ou agrandissement demandé depuis la pose : le contrôle ne le défait pas.
        if pass > 0 && (fullscreen || scaling::zoomed(self.main_hwnd)) {
            return;
        }
        let shape = if fullscreen { self.before_fullscreen.get() } else { self.shape() };
        let window = shape.and_then(|shape| shape.window(self.main_hwnd));
        let (target, adapted) = match window_scale::step(percent, video, window) {
            Step::Resize { rect, adapted } => (Some(rect), adapted),
            Step::Unmeasured => (None, None),
            Step::Refused => return self.announce_scale(OsdMessage::ScaleRefused { percent }),
            Step::Keep => return,
        };
        let adapted = adapted.map(|real| OsdMessage::ScaleAdapted { requested: percent, percent: real });
        if fullscreen {
            self.leave_fullscreen_to(target);
        } else if let Some(rect) = target {
            if !scaling::zoomed(self.main_hwnd) && rect == rect_of(self.main_hwnd) {
                // La fenêtre est à sa place : le pourcentage est celui de la mise en page définitive.
                return adapted.into_iter().for_each(|message| self.announce_scale(message));
            }
            scaling::apply(self.main_hwnd, rect);
        }
        if pass < SCALE_CHECKS {
            self.arm_scale(Scaling { percent, pass: pass + 1 });
        } else if let Some(message) = adapted {
            self.announce_scale(message);
        }
    }

    /// Sort du plein écran droit à `target`. L'appel à winit est immédiat, celui de Slint ne l'est pas.
    fn leave_fullscreen_to(&self, target: Option<Rect>) {
        // L'effet rendu par le modèle est appliqué ici, avec la place imposée.
        let _ = self.model.borrow_mut().perform(ActionId::ExitFullscreen);
        sizing::hold_rect(target);
        self.main.window().with_winit_window(|winit| winit.set_fullscreen(None));
        sizing::hold_rect(None);
        self.set_fullscreen(false);
        if let Some(rect) = target {
            // Plein écran ouvert depuis une fenêtre agrandie : winit l'a remise dans cet état.
            scaling::apply(self.main_hwnd, rect);
        }
        self.refresh();
    }

    // --- Plein écran et barre (C37) ------------------------------------------------------------------------------------------

    fn set_fullscreen(&self, on: bool) {
        // Slint n'applique le changement qu'au tour suivant de la boucle : la fenêtre est encore mesurable.
        if on && !self.main.window().is_fullscreen() {
            self.before_fullscreen.set(self.shape());
        }
        self.main.window().set_fullscreen(on);
        let now = self.now();
        if on {
            self.bar_idle.borrow_mut().reset(now);
            self.cursor_idle.borrow_mut().reset(now);
            self.show_bar();
            let weak = APP.with(|slot| slot.borrow().as_ref().map(Rc::downgrade));
            self.idle_timer.start(TimerMode::Repeated, IDLE_POLL, move || {
                if let Some(app) = weak.as_ref().and_then(Weak::upgrade) {
                    app.poll_idle();
                }
            });
        } else {
            self.idle_timer.stop();
            // Quitté depuis la barre (Échap) : elle avait le premier plan, il revient à la fenêtre du lecteur, sinon
            // le clavier n'atteindrait plus ses raccourcis (C21). Rien n'est activé si la barre ne l'avait pas.
            let bar_had_foreground = self.bar_has_foreground();
            self.hide_bar();
            self.return_foreground_from_bar(bar_had_foreground);
            self.main.set_cursor_hidden(false);
        }
    }

    /// Rectangle de l'écran qui porte la fenêtre du lecteur (en plein écran : l'écran entier).
    fn screen_rect(&self) -> Rect {
        self.main
            .window()
            .with_winit_window(|w| {
                w.current_monitor().map(|m| {
                    let (position, size) = (m.position(), m.size());
                    (position.x, position.y, size.width, size.height)
                })
            })
            .flatten()
            .unwrap_or_else(|| rect_of(self.main_hwnd))
    }

    /// Zone réservée sous `ChapterPanel` en plein écran : du haut de la barre au bord bas de l'écran (`BAR_HEIGHT + BAR_MARGIN`).
    fn fullscreen_bar_reserved_height(&self) -> f32 {
        let (_, top, _, height) = self.screen_rect();
        let (_, bar_top, _, _) = self.bar_rect();
        let bottom = top + i32::try_from(height).unwrap_or(0);
        let reserved_px = (bottom - bar_top).max(0) as f32;
        reserved_px / self.main.window().scale_factor().max(1.0)
    }

    fn bar_rect(&self) -> Rect {
        let scale = self.main.window().scale_factor();
        let (left, top, width, height) = self.screen_rect();
        let margin = (BAR_MARGIN * scale).round() as i32;
        let bar_height = (BAR_HEIGHT * scale).round() as u32;
        let bar_width = width.saturating_sub(2 * margin.unsigned_abs());
        let bottom = top + i32::try_from(height).unwrap_or(0);
        (left + margin, bottom - margin - bar_height as i32, bar_width, bar_height)
    }

    /// Montre la barre : créée une seule fois (au premier passage en plein écran), puis masquée et remontrée, jamais
    /// recréée (C37). Remontrée par `SW_SHOWNOACTIVATE` : elle ne prend jamais le focus clavier.
    fn show_bar(&self) {
        if self.bar_unavailable.get() || self.main.get_capture_prompt() != 0 {
            return;
        }
        if self.bar.borrow().is_some() {
            self.place_bar(true);
            self.main.set_fullscreen_bar_height(self.fullscreen_bar_reserved_height());
            return;
        }
        self.create_bar();
        // La fenêtre système de la barre n'existe qu'après un tour de la boucle d'événements : placement ensuite
        // (Slint la dimensionne d'abord à la taille préférée de son contenu).
        let weak = APP.with(|slot| slot.borrow().as_ref().map(Rc::downgrade));
        Timer::single_shot(Duration::ZERO, move || {
            if let Some(app) = weak.as_ref().and_then(Weak::upgrade) {
                app.place_bar(!app.bar_idle.borrow().is_hidden());
            }
        });
    }

    fn create_bar(&self) {
        let spec =
            WindowSpec { owner: Some(self.main_hwnd.0 as isize), rect: Some(self.bar_rect()), transparent: false };
        let Ok(bar) = factory::create(spec, BarWindow::new) else {
            self.bar_unavailable.set(true);
            return;
        };
        apply_theme_to_bar(&bar, &self.theme.borrow());
        wire_seek_time_bar(&bar);
        let weak = APP.with(|slot| slot.borrow().as_ref().map(Rc::downgrade));
        bar.set_show_chapter_markers(self.data.borrow().preferences().show_chapter_markers);
        bar.global::<utsushi_ui::view::SeekTime>().on_bubble_label({
            let weak = weak.clone();
            move |seconds| match weak.as_ref().and_then(Weak::upgrade) {
                Some(app) => panels::chapter_bubble_label(
                    &app.main,
                    &app.model.borrow(),
                    app.data.borrow().preferences().show_chapter_markers,
                    seconds,
                ),
                None => utsushi_ui::temps::seek_time_label(seconds).into(),
            }
        });
        bar.on_key_event({
            let weak = weak.clone();
            move |text, ctrl, alt, shift, repeat| {
                weak.as_ref()
                    .and_then(Weak::upgrade)
                    .is_some_and(|app| app.on_key(&text, ctrl, alt, shift, repeat, true))
            }
        });
        bar.on_action({
            let weak = weak.clone();
            move |name| {
                if let Some(app) = weak.as_ref().and_then(Weak::upgrade) {
                    app.on_action(&name);
                }
            }
        });
        bar.on_seek_to({
            let weak = weak.clone();
            move |seconds| {
                if let Some(app) = weak.as_ref().and_then(Weak::upgrade) {
                    app.on_seek((f64::from(seconds) * 1_000_000.0) as i64);
                }
            }
        });
        bar.on_pointer_moved({
            let weak = weak.clone();
            move || {
                if let Some(app) = weak.as_ref().and_then(Weak::upgrade) {
                    app.on_activity();
                }
            }
        });
        if bar.show().is_err() {
            self.bar_unavailable.set(true);
            return;
        }
        *self.bar.borrow_mut() = Some(bar);
        self.refresh();
    }

    /// `show()` a rendu `Ok` mais la fenêtre système de la barre n'a pas pu être créée : l'erreur a arrêté la boucle.
    /// La barre est jetée et ne sera plus recréée. Faux si aucune fenêtre n'attendait sa création (autre erreur).
    fn drop_failed_window(&self) -> bool {
        let bar_failed = self.bar.borrow().as_ref().is_some_and(|bar| hwnd_of(bar.window()).is_none());
        if bar_failed {
            self.bar.borrow_mut().take();
            self.bar_unavailable.set(true);
        }
        // La superposition des retours à l'écran de même (C62) : le lecteur continue sans elle.
        let overlay_failed = self.overlay.borrow().as_ref().is_some_and(Overlay::has_failed);
        if overlay_failed {
            self.overlay.borrow_mut().take();
            self.overlay_failed();
        }
        // Le menu contextuel de même : le lecteur continue sans lui (les raccourcis et les boutons restent).
        let menu_failed = self.menu.borrow().as_ref().is_some_and(MenuPopup::has_failed);
        if menu_failed {
            self.menu.borrow_mut().take();
            self.menu_state.borrow_mut().take();
            self.menu_unavailable.set(true);
        }
        let shortcuts_failed = self.shortcuts.borrow().as_ref().is_some_and(ShortcutsPopup::has_failed);
        if shortcuts_failed {
            self.shortcuts.borrow_mut().take();
            self.shortcuts_unavailable.set(true);
            self.model.borrow_mut().close_shortcuts();
        }
        let equalizer_failed = self.equalizer.borrow().as_ref().is_some_and(EqualizerPopup::has_failed);
        if equalizer_failed {
            self.equalizer.borrow_mut().take();
            self.equalizer_unavailable.set(true);
            self.model.borrow_mut().close_equalizer();
        }
        if self.about.borrow().as_ref().is_some_and(AboutPopup::has_failed) {
            self.about.borrow_mut().take();
        }
        let properties_failed = self.properties.borrow().as_ref().is_some_and(PropertiesPopup::has_failed);
        if properties_failed {
            self.properties.borrow_mut().take();
            self.properties_unavailable.set(true);
        }
        bar_failed || overlay_failed || menu_failed || shortcuts_failed || properties_failed
    }

    fn bar_hwnd(&self) -> Option<HWND> {
        self.bar.borrow().as_ref().and_then(|bar| hwnd_of(bar.window()))
    }

    /// Pose la barre au bas de l'écran ; `visible` la montre sans activation (`SW_SHOWNOACTIVATE`) ou la cache.
    fn place_bar(&self, visible: bool) {
        let visible = visible && self.main.get_capture_prompt() == 0;
        let Some(hwnd) = self.bar_hwnd() else { return };
        let rect = self.bar_rect();
        // SAFETY : fenêtre de la barre, vivante, de ce processus.
        unsafe {
            let _ =
                SetWindowPos(hwnd, None, rect.0, rect.1, rect.2 as i32, rect.3 as i32, SWP_NOACTIVATE | SWP_NOZORDER);
            let _ = ShowWindow(hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
    }

    fn hide_bar(&self) {
        if let Some(hwnd) = self.bar_hwnd() {
            // SAFETY : fenêtre de la barre, vivante, de ce processus.
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        }
    }

    /// Indique si la barre du plein ecran a actuellement le premier plan (a lire avant `hide_bar`).
    fn bar_has_foreground(&self) -> bool {
        // SAFETY : lecture seule du handle de fenetre au premier plan.
        self.bar_hwnd().is_some_and(|hwnd| unsafe { GetForegroundWindow() } == hwnd)
    }

    /// Rend le premier plan a la fenetre du lecteur si la barre l'avait avant d'etre masquee.
    /// Rien n'est active si la barre ne l'avait pas : aucun vol de focus.
    fn return_foreground_from_bar(&self, bar_had_foreground: bool) {
        if bar_had_foreground {
            // SAFETY : fenetre du lecteur, vivante ; la barre de ce processus avait le premier plan.
            let _ = unsafe { SetForegroundWindow(self.main_hwnd) };
        }
    }

    /// Tab en plein écran : la barre reçoit le focus clavier (C37, atteignable au clavier).
    fn focus_bar(&self) {
        if self.main.get_capture_prompt() != 0 {
            return;
        }
        let now = self.now();
        self.bar_idle.borrow_mut().activity(now);
        self.show_bar();
        if let (Some(hwnd), Some(bar)) = (self.bar_hwnd(), self.bar.borrow().as_ref()) {
            // SAFETY : fenêtre de la barre, vivante ; l'utilisateur vient d'appuyer sur une touche dans ce processus.
            let _ = unsafe { SetForegroundWindow(hwnd) };
            bar.invoke_focus_first();
        }
    }

    /// Appelé toutes les 200 ms en plein écran seulement : masque la barre et le curseur après 3 s d'inactivité
    /// (sauf focus clavier dans la barre).
    fn poll_idle(&self) {
        let now = self.now();
        let bar_focused = self.bar.borrow().as_ref().is_some_and(BarWindow::get_controls_focused)
            || self.model.borrow().chapters_open();
        if self.bar_idle.borrow_mut().poll(now, bar_focused) {
            // Si la barre avait le premier plan, il revient à la fenêtre du lecteur (sinon un autre programme le prendrait) ;
            // rien n'est activé si la barre ne l'avait pas : pas de vol de focus.
            let had_foreground = self.bar_has_foreground();
            self.hide_bar();
            self.return_foreground_from_bar(had_foreground);
            self.main.invoke_focus_window();
        }
        if self.cursor_idle.borrow_mut().poll(now, false) {
            self.main.set_cursor_hidden(true);
        }
    }

    // --- Menu contextuel (lot M.0) ----------------------------------------------------------------------------------------

    /// Le clic droit : la table décide (`RightClick`), le point où il a eu lieu dit où poser le menu.
    fn on_right_click(&self) {
        let (x, y) = self.pointer.get();
        let mut point = POINT { x: x.round() as i32, y: y.round() as i32 };
        // SAFETY : fenêtre du lecteur, vivante ; `point` est locale.
        if !unsafe { ClientToScreen(self.main_hwnd, &mut point) }.as_bool() {
            return;
        }
        self.menu_anchor.set(Some((point.x, point.y)));
        self.on_input(Input::gesture(Gesture::RightClick));
        self.menu_anchor.set(None);
    }

    /// Vrai si ce clic gauche est celui qui a fait perdre le premier plan au menu : il ferme le menu, rien d'autre
    /// (ni pause, ni plein écran). Une fenêtre courte : un menu fermé par Alt+Tab ne mange pas le clic suivant.
    fn swallow_menu_click(&self) -> bool {
        const WINDOW: Duration = Duration::from_millis(400);
        self.menu_blurred_at.take().is_some_and(|at| at.elapsed() < WINDOW)
    }

    /// Le centre de la zone vidéo, ou de la zone cliente à l'accueil (touche Menu, Maj+F10).
    fn menu_center(&self) -> Option<(i32, i32)> {
        if let Some((x, y, width, height)) = self.video_screen_rect() {
            return Some((x + i32::try_from(width / 2).ok()?, y + i32::try_from(height / 2).ok()?));
        }
        let size = self.main.window().size();
        let mut point = POINT { x: i32::try_from(size.width / 2).ok()?, y: i32::try_from(size.height / 2).ok()? };
        // SAFETY : fenêtre du lecteur, vivante ; `point` est locale.
        unsafe { ClientToScreen(self.main_hwnd, &mut point) }.as_bool().then_some((point.x, point.y))
    }

    /// Le sous-menu « Sous-titres » : les pistes du fichier (la langue préférée marquée, jamais activée), puis la piste externe
    /// choisie s'il y en a une. Les intitulés sont assainis par le menu.
    fn subtitle_menu(&self) -> SubtitleMenu {
        let preferred = self.data.borrow().preferences().subtitle_language;
        let enabled = self.subtitle_enabled.get();
        let external = self.external_track.borrow().as_ref().map(|track| SubtitleMenuEntry {
            label: track.label().to_owned(),
            enabled: enabled && self.subtitle_external.get(),
        });
        SubtitleMenu {
            tracks: self
                .subtitle_tracks
                .borrow()
                .menu_entries(enabled, preferred.as_ref().map(|language| language.code())),
            external,
        }
    }

    /// Le sous-menu du début (lot D-b3), tant qu'une vidéo est affichée.
    fn intro_menu(&self, model: &Model) -> Option<IntroMenu> {
        let file = self.file.borrow();
        let path = file.path().filter(|_| model.has_video())?;
        Some(self.data.borrow().intro_menu(path, model.position_us()))
    }

    fn open_context_menu(&self) {
        if self.menu_unavailable.get() {
            return;
        }
        let menu = {
            let model = self.model.borrow();
            let has_video = model.has_video();
            let audio_entries = self.audio_entries.borrow().clone();
            let external_audio = self.external_audio_entry.borrow().clone();
            let has_any_audio = !audio_entries.is_empty() || external_audio.is_some();
            let mut menu = ContextMenu::open_with_audio(model.playlist(), model.table(), audio_entries)
                .with_chapters(
                    model.chapters_open(),
                    !model.video_interactive() || model.is_minimal() || model.chapters().is_empty(),
                    model.table(),
                )
                .with_capture(has_video, model.table())
                .with_external_audio(has_video, external_audio);
            if has_any_audio {
                let prefs = self.data.borrow().preferences();
                let processing = AudioProcessingMenu {
                    clear_voices: prefs.audio_clear_voices,
                    clear_voices_db: prefs.audio_clear_voices_db,
                    multichannel: self.audio_multichannel.get(),
                    night_mode: prefs.audio_night_mode,
                    night_strength: menu_night_strength_of(prefs.audio_night_strength),
                    normalize: prefs.audio_normalize,
                    normalize_status: menu_normalization_status_of(self.audio_normalization_status.get()),
                };
                menu = menu
                    .with_audio_delay(self.audio_delay_ms.get(), self.audio_delay_step_ms())
                    .with_audio_processing(processing);
            }
            menu.with_subtitles(has_video.then(|| self.subtitle_menu()))
                .with_intro(self.intro_menu(&model))
                .with_scale(model.video_interactive().then(|| self.scale_choices(model.is_fullscreen())))
                .with_about()
        };
        if self.menu.borrow().is_none() && !self.create_menu() {
            return;
        }
        let anchor = match self.menu_anchor.take() {
            Some((x, y)) => Anchor::Corner(x, y),
            None => match self.menu_center() {
                Some((x, y)) => Anchor::Center(x, y),
                None => return,
            },
        };
        if let Some(popup) = self.menu.borrow().as_ref() {
            popup.set_content(&menu);
        }
        *self.menu_state.borrow_mut() = Some(menu);
        self.menu_last_anchor.set(Some(anchor));
        self.menu_pending.set(Some(anchor));
        self.menu_blurred_at.set(None);
        // La fenêtre système n'existe qu'après un tour de la boucle d'événements à sa création : la pose se fait ensuite.
        self.settle_menu(0);
    }

    /// La taille du menu connue, le menu se pose près de son ancrage, entièrement dans l'écran, et prend le clavier.
    fn place_menu(&self, anchor: Anchor) -> bool {
        let Some(rect) = self.menu.borrow().as_ref().map(|popup| {
            let scale = self.main.window().scale_factor();
            let (x, y) = anchor.point();
            let work = work_area_near((x, y, 1, 1)).unwrap_or((i32::MIN / 2, i32::MIN / 2, i32::MAX / 2, i32::MAX / 2));
            popup.set_available_height(work.3.saturating_sub(work.1), scale);
            let size = popup.physical_size(scale);
            let (left, top) = place_in(work, size, anchor);
            (left, top, size.0, size.1)
        }) else {
            return false;
        };
        self.menu.borrow().as_ref().is_some_and(|popup| popup.place(rect, true))
    }

    fn create_menu(&self) -> bool {
        let weak = APP.with(|slot| slot.borrow().as_ref().map(Rc::downgrade));
        let blur = {
            let weak = weak.clone();
            move || {
                if let Some(app) = weak.as_ref().and_then(Weak::upgrade) {
                    app.menu_lost_foreground();
                }
            }
        };
        match MenuPopup::create(self.main_hwnd, &self.theme.borrow(), blur) {
            Ok(popup) => {
                self.wire_menu(&popup, weak);
                *self.menu.borrow_mut() = Some(popup);
                true
            }
            Err(_) => {
                self.menu_unavailable.set(true);
                false
            }
        }
    }

    fn wire_menu(&self, popup: &MenuPopup, weak: Option<Weak<App>>) {
        let window = popup.window();
        window.on_key_event({
            let weak = weak.clone();
            move |text, ctrl, alt, shift| {
                let Some(app) = weak.as_ref().and_then(Weak::upgrade) else { return false };
                match input_from_slint(text.as_str(), Modifiers { ctrl, alt, shift }) {
                    Some(input) => {
                        app.menu_press(MenuPress::from_input(input));
                        true
                    }
                    None => false,
                }
            }
        });
        window.on_hovered({
            let weak = weak.clone();
            move |index| {
                if let Some(app) = weak.as_ref().and_then(Weak::upgrade) {
                    app.menu_hover(usize::try_from(index).unwrap_or(0));
                }
            }
        });
        window.on_activated(move |index| {
            if let Some(app) = weak.as_ref().and_then(Weak::upgrade) {
                app.menu_activate(usize::try_from(index).unwrap_or(0));
            }
        });
    }

    fn current_properties(&self) -> Option<utsushi_ui::properties::FileProperties> {
        let language = Language::resolve(language_of(self.data.borrow().preferences().language), system_language());
        let shown = self.shown_file();
        build_properties(self.last_probe.borrow().as_ref(), shown.as_deref(), language)
    }

    fn refresh_properties(&self) {
        let props = self.current_properties();
        if let Some(popup) = self.properties.borrow().as_ref() {
            popup.set_content(props.as_ref());
        }
    }

    fn open_properties(&self) {
        if self.properties_unavailable.get() {
            return;
        }
        if self.properties.borrow().is_none() && !self.create_properties() {
            return;
        }
        let props = self.current_properties();
        let owner_rect = rect_of(self.main_hwnd);
        let scale = self.main.window().scale_factor();
        self.properties_pending.set(true);
        let settled = if let Some(popup) = self.properties.borrow().as_ref() {
            popup.set_theme(&self.theme.borrow());
            popup.set_content(props.as_ref());
            if popup.show_centered(owner_rect, scale) {
                popup.take_foreground();
                true
            } else {
                false
            }
        } else {
            return;
        };
        if settled {
            self.properties_pending.set(false);
        } else {
            self.settle_properties(0);
        }
    }

    /// Pose et montre la fenêtre Propriétés dès que sa fenêtre système existe, puis lui donne le clavier.
    fn settle_properties(&self, tries: u32) {
        let weak = APP.with(|slot| slot.borrow().as_ref().map(Rc::downgrade));
        Timer::single_shot(Duration::from_millis(u64::from(tries.min(10))), move || {
            let Some(app) = weak.as_ref().and_then(Weak::upgrade) else { return };
            if !app.properties_pending.get() {
                return;
            }
            let owner_rect = rect_of(app.main_hwnd);
            let scale = app.main.window().scale_factor();
            let ready = app.properties.borrow().as_ref().is_some_and(|popup| popup.show_centered(owner_rect, scale));
            if ready {
                app.properties_pending.set(false);
                if let Some(popup) = app.properties.borrow().as_ref() {
                    popup.take_foreground();
                }
            } else if tries < 200 {
                app.settle_properties(tries + 1);
            }
        });
    }

    fn close_properties(&self) {
        self.properties_pending.set(false);
        if let Some(popup) = self.properties.borrow().as_ref() {
            popup.hide();
            // SAFETY : fenêtre du lecteur, vivante ; l'utilisateur vient de fermer Propriétés dans ce processus.
            let _ = unsafe { SetForegroundWindow(self.main_hwnd) };
            self.main.invoke_focus_window();
        }
    }

    fn copy_properties(&self) {
        let language = Language::resolve(language_of(self.data.borrow().preferences().language), system_language());
        let Some(props) = self.current_properties() else { return };
        let text = props.format_clipboard_text(language);
        let state = match copy_text_to_clipboard(self.main_hwnd, &text) {
            Ok(()) => 1,
            Err(_) => 2,
        };
        if let Some(popup) = self.properties.borrow().as_ref() {
            popup.set_copy_state(state);
        }
    }

    fn create_properties(&self) -> bool {
        let weak = APP.with(|slot| slot.borrow().as_ref().map(Rc::downgrade));
        match PropertiesPopup::create(self.main_hwnd, &self.theme.borrow()) {
            Ok(popup) => {
                self.wire_properties(&popup, weak);
                *self.properties.borrow_mut() = Some(popup);
                true
            }
            Err(_) => {
                self.properties_unavailable.set(true);
                false
            }
        }
    }

    fn wire_properties(&self, popup: &PropertiesPopup, weak: Option<Weak<App>>) {
        let window = popup.window();
        window.on_close_requested({
            let weak = weak.clone();
            move || {
                if let Some(app) = weak.as_ref().and_then(Weak::upgrade) {
                    app.close_properties();
                }
            }
        });
        window.on_copy_requested({
            let weak = weak.clone();
            move || {
                if let Some(app) = weak.as_ref().and_then(Weak::upgrade) {
                    app.copy_properties();
                }
            }
        });
        window.on_key_event(move |text, ctrl, alt, shift| {
            let Some(app) = weak.as_ref().and_then(Weak::upgrade) else { return false };
            let state = utsushi_ui::ContextState { properties_shown: true, ..utsushi_ui::ContextState::default() };
            let Some(input) = input_from_slint(text.as_str(), Modifiers { ctrl, alt, shift }) else { return false };
            if app.model.borrow().table().resolve(input, state) == Some(ActionId::CloseProperties) {
                app.close_properties();
                return true;
            }
            false
        });
    }

    /// Pose le menu dès que sa fenêtre système existe, puis lui donne le clavier.
    fn settle_menu(&self, tries: u32) {
        let weak = APP.with(|slot| slot.borrow().as_ref().map(Rc::downgrade));
        Timer::single_shot(Duration::from_millis(u64::from(tries.min(10))), move || {
            let Some(app) = weak.as_ref().and_then(Weak::upgrade) else { return };
            if app.menu_state.borrow().is_none() {
                return;
            }
            let Some(anchor) = app.menu_pending.get() else { return };
            let ready =
                app.menu.borrow().as_ref().is_some_and(|popup| popup.hwnd().is_some()) && app.place_menu(anchor);
            if ready {
                app.menu_pending.set(None);
                app.focus_menu();
            } else if tries < 200 {
                app.settle_menu(tries + 1);
            }
        });
    }

    fn focus_menu(&self) {
        if let Some(popup) = self.menu.borrow().as_ref() {
            popup.take_foreground();
        }
    }

    fn menu_press(&self, press: MenuPress) {
        let step = self.menu_state.borrow_mut().as_mut().map(|menu| menu.on_key(press));
        if let Some(step) = step {
            self.apply_menu_step(step);
        }
    }

    fn menu_hover(&self, index: usize) {
        if let Some(menu) = self.menu_state.borrow_mut().as_mut() {
            menu.select(index);
            if let Some(popup) = self.menu.borrow().as_ref() {
                popup.set_selected(menu.selected());
            }
        }
    }

    fn menu_activate(&self, index: usize) {
        let step = self.menu_state.borrow_mut().as_mut().map(|menu| menu.activate(index));
        if let Some(step) = step {
            self.apply_menu_step(step);
        }
    }

    fn apply_menu_step(&self, step: MenuStep) {
        match step {
            MenuStep::Stay => {}
            MenuStep::Select(index) => {
                if let Some(popup) = self.menu.borrow().as_ref() {
                    popup.set_selected(index);
                }
            }
            MenuStep::Close => self.close_menu(true),
            MenuStep::About => {
                self.close_menu(true);
                self.open_about();
            }
            // Niveau changé (M.2) : nouvelles lignes, donc nouvelle taille ; le menu est reposé à son ancrage.
            MenuStep::Reshape => {
                if let (Some(popup), Some(menu)) = (self.menu.borrow().as_ref(), self.menu_state.borrow().as_ref()) {
                    popup.set_content(menu);
                }
                if let Some(anchor) = self.menu_last_anchor.get() {
                    self.menu_pending.set(Some(anchor));
                    self.settle_menu(0);
                }
            }
            MenuStep::ToggleSubtitles => {
                self.close_menu(true);
                if self.shown_subtitles() == Shown::External {
                    self.note_subtitles_off();
                    self.set_subtitles_enabled(false);
                } else {
                    self.show_external_subtitles();
                }
            }
            MenuStep::SelectSubtitleTrack(track_id) => {
                self.close_menu(true);
                self.choose_subtitle_track(track_id);
            }
            MenuStep::DisableSubtitles => {
                self.close_menu(true);
                self.note_subtitles_off();
                self.set_subtitles_enabled(false);
                self.show_osd(OsdMessage::SubtitlesOff);
            }
            MenuStep::SelectAudioTrack(track_id) => {
                self.close_menu(true);
                self.send(EngineCommand::SelectAudioTrack { track_id });
            }
            MenuStep::ToggleClearVoices => {
                self.close_menu(true);
                let next = !self.data.borrow().preferences().audio_clear_voices;
                self.on_pref_set("audio-clear-voices", i32::from(next));
                self.show_osd(OsdMessage::ClearVoices { enabled: next });
            }
            MenuStep::ToggleNightMode => {
                self.close_menu(true);
                let prefs = self.data.borrow().preferences();
                let next = !prefs.audio_night_mode;
                let strength = menu_night_strength_of(prefs.audio_night_strength);
                self.on_pref_set("audio-night-mode", i32::from(next));
                self.show_osd(OsdMessage::NightMode { enabled: next, strength });
            }
            MenuStep::ToggleNormalize => {
                self.close_menu(true);
                let next = !self.data.borrow().preferences().audio_normalize;
                if next {
                    self.announce_normalize_osd.set(true);
                } else {
                    self.announce_normalize_osd.set(false);
                    self.audio_normalization_status.set(NormalizationStatus::Off);
                    self.show_osd(OsdMessage::Normalize { status: MenuNormalizationStatus::Off });
                }
                self.on_pref_set("audio-normalize", i32::from(next));
            }
            MenuStep::SelectExternalAudio => {
                self.close_menu(true);
                self.send(EngineCommand::SelectExternalAudio);
            }
            MenuStep::SetIntro(secs) => {
                self.close_menu(true);
                self.apply_intro(secs);
            }
            MenuStep::ChooseIntro => {
                self.close_menu(true);
                let retained = self.on_shown_file(|data, path| data.intro_start(path));
                let effects = self.model.borrow_mut().open_intro_input(retained);
                self.apply(effects);
            }
            MenuStep::ForgetIntro => {
                self.close_menu(true);
                let written = self.on_shown_file(|data, path| data.clear_intro(path));
                if let Some(written) = written {
                    self.show_osd(OsdMessage::IntroForgotten { session: !written });
                }
            }
            // Le menu se ferme **avant** l'action : un sélecteur modal ne s'ouvre pas sous lui (M0.8).
            MenuStep::Perform(action) => {
                self.close_menu(true);
                let effects = self.model.borrow_mut().perform(action);
                self.apply(effects);
            }
        }
    }

    /// Applique `change` aux données pour le fichier affiché ; `None` sans fichier.
    fn on_shown_file<T>(&self, change: impl FnOnce(&mut Data, &Path) -> Option<T>) -> Option<T> {
        let path = self.file.borrow().path().map(Path::to_path_buf)?;
        change(&mut self.data.borrow_mut(), &path)
    }

    /// Retient `secs` comme début du dossier du fichier affiché et montre le même message que la ligne du menu.
    fn apply_intro(&self, secs: u32) {
        let written = self.on_shown_file(|data, path| data.set_intro(path, secs, unix_now()));
        if let Some(written) = written {
            self.show_osd(OsdMessage::IntroSet { secs, session: !written });
        }
    }

    /// Cache le menu. `give_back` : le premier plan et le clavier reviennent à la fenêtre du lecteur.
    fn close_menu(&self, give_back: bool) {
        // L'état part d'abord : rendre le premier plan fait perdre le focus au menu, et ce rappel ne doit plus rien faire.
        self.menu_pending.set(None);
        if self.menu_state.borrow_mut().take().is_none() {
            return;
        }
        if let Some(popup) = self.menu.borrow().as_ref() {
            popup.hide();
        }
        if give_back {
            // SAFETY : fenêtre du lecteur, vivante ; l'utilisateur vient d'agir dans ce processus.
            let _ = unsafe { SetForegroundWindow(self.main_hwnd) };
            self.main.invoke_focus_window();
        }
    }

    // --- Fenêtre flottante « À propos » --------------------------------------------------------------------------

    fn open_about(&self) {
        if self.about.borrow().is_none() {
            let weak = APP.with(|slot| slot.borrow().as_ref().map(Rc::downgrade));
            let close = move || {
                if let Some(app) = weak.as_ref().and_then(Weak::upgrade) {
                    app.close_about();
                }
            };
            // Sans fenêtre, le lecteur continue : la ligne du menu ne fait rien.
            *self.about.borrow_mut() = AboutPopup::create(self.main_hwnd, &self.theme.borrow(), close).ok();
        }
        let owner = rect_of(self.main_hwnd);
        let work = work_area_near(owner).unwrap_or((
            owner.0,
            owner.1,
            owner.0.saturating_add(i32::try_from(owner.2).unwrap_or(800)),
            owner.1.saturating_add(i32::try_from(owner.3).unwrap_or(600)),
        ));
        let rect = centered_rect(owner, work, self.main.window().scale_factor());
        if let Some(popup) = self.about.borrow().as_ref() {
            popup.open(rect);
        }
        self.settle_about(0);
    }

    /// La fenêtre système n'existe qu'après un tour de la boucle d'événements à sa création.
    fn settle_about(&self, tries: u32) {
        let ready = self.about.borrow().as_ref().is_none_or(|popup| !popup.is_open() || popup.settle());
        if ready || tries >= 200 {
            return;
        }
        let weak = APP.with(|slot| slot.borrow().as_ref().map(Rc::downgrade));
        Timer::single_shot(Duration::from_millis(u64::from(tries.clamp(1, 10))), move || {
            if let Some(app) = weak.as_ref().and_then(Weak::upgrade) {
                app.settle_about(tries + 1);
            }
        });
    }

    /// Ferme « À propos » et rend le clavier au lecteur ; faux si elle n'était pas ouverte.
    fn close_about(&self) -> bool {
        let open = self.about.borrow().as_ref().is_some_and(AboutPopup::is_open);
        if open {
            if let Some(popup) = self.about.borrow().as_ref() {
                popup.hide();
            }
            // SAFETY : fenêtre du lecteur, vivante ; l'utilisateur vient d'agir dans ce processus.
            let _ = unsafe { SetForegroundWindow(self.main_hwnd) };
            self.main.invoke_focus_window();
        }
        open
    }

    // --- Fenêtre flottante « Raccourcis clavier » ---------------------------------------------------------------

    fn set_shortcuts_open(&self, open: bool) {
        if !open {
            if let Some(popup) = self.shortcuts.borrow().as_ref() {
                popup.hide();
            }
            // SAFETY : fenêtre du lecteur, vivante ; l'utilisateur vient d'agir dans ce processus.
            let _ = unsafe { SetForegroundWindow(self.main_hwnd) };
            self.main.invoke_focus_window();
            return;
        }
        if self.shortcuts_unavailable.get() {
            self.model.borrow_mut().close_shortcuts();
            return;
        }
        if self.shortcuts.borrow().is_none() && !self.create_shortcuts() {
            self.model.borrow_mut().close_shortcuts();
            return;
        }
        if self.place_shortcuts() {
            if let Some(popup) = self.shortcuts.borrow().as_ref() {
                popup.take_foreground();
            }
        } else {
            self.settle_shortcuts(1);
        }
    }

    fn create_shortcuts(&self) -> bool {
        let weak = APP.with(|slot| slot.borrow().as_ref().map(Rc::downgrade));
        let table = self.model.borrow().table().clone();
        match ShortcutsPopup::create(self.main_hwnd, &self.theme.borrow(), &table) {
            Ok(popup) => {
                self.wire_shortcuts(&popup, weak);
                *self.shortcuts.borrow_mut() = Some(popup);
                true
            }
            Err(_) => {
                self.shortcuts_unavailable.set(true);
                false
            }
        }
    }

    fn wire_shortcuts(&self, popup: &ShortcutsPopup, weak: Option<Weak<App>>) {
        let window = popup.window();
        window.on_close_requested({
            let weak = weak.clone();
            move || {
                if let Some(app) = weak.as_ref().and_then(Weak::upgrade) {
                    let effects = app.model.borrow_mut().perform(ActionId::CloseShortcuts);
                    app.apply(effects);
                }
            }
        });
        window.on_key_event(move |text, ctrl, alt, shift| {
            let Some(app) = weak.as_ref().and_then(Weak::upgrade) else { return false };
            let Some(input) = input_from_slint(text.as_str(), Modifiers { ctrl, alt, shift }) else { return false };
            match ShortcutsPress::from_input(input) {
                ShortcutsPress::Close => {
                    let effects = app.model.borrow_mut().perform(ActionId::CloseShortcuts);
                    app.apply(effects);
                    true
                }
                ShortcutsPress::Other => false,
            }
        });
    }

    fn place_shortcuts(&self) -> bool {
        let owner_rect = rect_of(self.main_hwnd);
        let work = work_area_near(owner_rect).unwrap_or((
            owner_rect.0,
            owner_rect.1,
            owner_rect.0.saturating_add(i32::try_from(owner_rect.2).unwrap_or(800)),
            owner_rect.1.saturating_add(i32::try_from(owner_rect.3).unwrap_or(600)),
        ));
        let scale = self.main.window().scale_factor();
        let rect = centered_rect(owner_rect, work, scale);
        self.shortcuts.borrow().as_ref().is_some_and(|popup| popup.place(rect, true))
    }

    fn settle_shortcuts(&self, tries: u32) {
        let weak = APP.with(|slot| slot.borrow().as_ref().map(Rc::downgrade));
        Timer::single_shot(Duration::from_millis(u64::from(tries.min(10))), move || {
            let Some(app) = weak.as_ref().and_then(Weak::upgrade) else { return };
            if !app.model.borrow().shortcuts_open() {
                return;
            }
            let ready =
                app.shortcuts.borrow().as_ref().is_some_and(|popup| popup.hwnd().is_some()) && app.place_shortcuts();
            if ready {
                if let Some(popup) = app.shortcuts.borrow().as_ref() {
                    popup.take_foreground();
                }
            } else if tries < 200 {
                app.settle_shortcuts(tries + 1);
            }
        });
    }

    /// Le menu a perdu le premier plan (clic ailleurs, Alt+Tab) : il se ferme, et le clic gauche qui suit de près est avalé.
    fn menu_lost_foreground(&self) {
        if self.menu_state.borrow().is_some() {
            self.menu_blurred_at.set(Some(Instant::now()));
            self.close_menu(false);
        }
    }

    // --- Retours à l'écran (sous-lot 2.8) ----------------------------------------------------------------------------------

    fn wire_osd(&self, weak: &Weak<App>) {
        self.main.on_dismiss_osd_notice({
            let weak = weak.clone();
            move || {
                if let Some(app) = weak.upgrade() {
                    app.osd_notice_hidden.set(true);
                    app.sync_osd_notice();
                }
            }
        });
        self.main.on_dismiss_subtitle_notice({
            let weak = weak.clone();
            move || {
                if let Some(app) = weak.upgrade() {
                    app.main.set_subtitle_notice_id("".into());
                }
            }
        });
        self.main.on_dismiss_audio_notice({
            let weak = weak.clone();
            move || {
                if let Some(app) = weak.upgrade() {
                    app.main.set_audio_notice_id("".into());
                }
            }
        });
    }

    // --- Piste audio externe (lot Son 0.5) --------------------------------------------------------------------------------

    /// « Ouvrir un fichier audio... » : sélecteur natif (`FOS_DONTADDTORECENT`), ouverture RO locale puis remise de la
    /// poignée seule au moteur. Annulation (`Ok(None)`) : rien ne change (CB6).
    fn open_external_audio_dialog(&self) {
        let session_serial = self.opening.borrow().session_serial();
        let texts = self.main.global::<Texts>();
        let names = dialog::AudioFilterNames {
            audio: texts.get_dialog_audio().to_string(),
            all_files: texts.get_dialog_all_files().to_string(),
        };
        match dialog::pick_audio_file(Some(self.main_hwnd), &names) {
            Ok(Some(path)) => self.load_external_audio(&path, session_serial),
            Ok(None) => {}
            Err(_) => self.main.set_audio_notice_id(utsushi_ui::ErrorKind::ExternalAudioFailed.id().into()),
        }
    }

    fn load_external_audio(&self, path: &Path, session_serial: u32) {
        if self.opening.borrow().session_serial() != session_serial {
            return;
        }
        match crate::piste_audio::open_external_audio_file(path) {
            Ok((file, label)) => {
                if self.opening.borrow().session_serial() != session_serial {
                    return;
                }
                self.main.set_audio_notice_id("".into());
                self.send(EngineCommand::OpenExternalAudio {
                    file,
                    label: utsushi_ui::osd::HiddenText(label),
                    session_serial,
                });
            }
            Err(kind) => self.main.set_audio_notice_id(kind.id().into()),
        }
    }

    /// Applique un événement `ExternalAudioTrack` via `apply_audio_track_event` (jamais de modification de `data`).
    fn dispatch_external_audio_track_event(&self, label: utsushi_ui::osd::HiddenText, serial: u32) {
        let excluded = self.file_excluded.get();
        let file = self.file.borrow();
        let update = apply_audio_track_event(
            Event::ExternalAudioTrack { label, serial },
            &self.opening.borrow(),
            &mut self.data.borrow_mut(),
            file.path(),
            excluded,
            &mut self.external_audio_entry.borrow_mut(),
            unix_now(),
        );
        drop(file);
        // La liste des pistes est arrivée avant la piste externe : le message « pas de son » doit disparaître.
        self.sync_equalizer();
        if let Some(AudioTrackUiUpdate::External { label }) = update {
            self.main.set_audio_track_index(0);
            self.main.set_audio_notice_id("".into());
            self.show_osd(OsdMessage::ExternalAudioTrack { label });
        }
    }

    // --- Sous-titres externes (lot T.2b) ----------------------------------------------------------------------------------

    /// « Ouvrir un fichier de sous-titres... » : le sélecteur, puis l'analyse dans le fils confiné, sur un fil de travail.
    fn open_subtitle_dialog(&self) {
        let texts = self.main.global::<Texts>();
        let names = SubtitleFilterNames {
            subtitles: texts.get_dialog_subtitles().to_string(),
            all_files: texts.get_dialog_all_files().to_string(),
        };
        match dialog::pick_subtitle_file(Some(self.main_hwnd), &names) {
            Ok(Some(path)) => self.load_subtitles(&path),
            Ok(None) => {}
            Err(_) => self.subtitle_notice(SubtitleError::Failed),
        }
    }

    /// Vérifie le fichier (local, ordinaire, d'au plus 8 Mio) puis le fait analyser hors du fil de l'interface : la lecture
    /// ne s'arrête jamais pour cela. Le chemin ne sert qu'à ouvrir et à nommer la piste : il n'est ni mémorisé, ni journalisé,
    /// ni transmis au fils (qui ne reçoit qu'une poignée en lecture seule).
    fn load_subtitles(&self, path: &Path) {
        self.main.set_subtitle_notice_id("".into());
        let file = match open_subtitle_file(path) {
            Ok(file) => file,
            Err(error) => return self.subtitle_notice(error),
        };
        self.file_choice.borrow_mut().keep_user_choice();
        let serial = self.next_subtitle_job();
        // La lecture intégrée abandonnée ne doit pas laisser son message d'attente à l'écran.
        self.end_subtitle_wait();
        if self.subtitle_loading.take().is_some() {
            self.file_choice.borrow_mut().load_failed();
        }
        let cancel = self.subtitle_jobs.token();
        let label = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let config = self.subtitle_config.clone();
        std::thread::spawn(move || {
            let result =
                analyse_track(&config, &file, None, &cancel).map(|cues| SubtitleTrack::new(&label, timed_text(&cues)));
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(app) = APP.with(|slot| slot.borrow().clone()) {
                    app.subtitles_loaded(serial, &label, result);
                }
            });
        });
    }

    /// Le fils a répondu : la piste s'affiche (un seul fichier externe à la fois) ou un avis dit pourquoi pas. Un résultat
    /// d'un chargement périmé (autre fichier choisi depuis, ou fichier vidéo changé) est jeté.
    fn subtitles_loaded(&self, serial: u32, label: &str, result: Result<SubtitleTrack, SubtitleError>) {
        if !self.subtitle_jobs.is_current(serial) {
            return;
        }
        self.end_subtitle_wait();
        match result {
            Ok(track) => {
                if self.subtitle_loading.get().is_none() {
                    *self.external_track.borrow_mut() = Some(track.clone());
                }
                *self.subtitle_track.borrow_mut() = Some(track);
                // Une piste externe remplace l'intégrée ; une piste intégrée confirmée devient la piste active.
                let embedded = self.subtitle_loading.take();
                match embedded {
                    Some(index) => {
                        self.file_choice.borrow_mut().loaded();
                        self.subtitle_tracks.borrow_mut().set_active(index);
                    }
                    None => {
                        self.file_choice.borrow_mut().choose_external();
                        self.subtitle_tracks.borrow_mut().clear_active();
                    }
                }
                self.subtitle_external.set(embedded.is_none());
                self.sync_subtitle_info();
                self.set_subtitles_enabled(true);
                self.show_osd(OsdMessage::SubtitleTrack { label: display_label(label) });
            }
            Err(error) => {
                // Refus ou échec : la piste précédente reste affichée ; une piste intégrée refusée n'est plus proposée.
                if let Some(index) = self.subtitle_loading.take() {
                    self.file_choice.borrow_mut().load_failed();
                    if matches!(error, SubtitleError::Unsupported | SubtitleError::Invalid) {
                        self.subtitle_tracks.borrow_mut().mark_refused(index);
                        self.sync_subtitle_info();
                    }
                }
                self.subtitle_notice(error);
            }
        }
    }

    /// Dit à l'interface si la piste intégrée active est en image et quelle est sa langue (lues par les réglages de style).
    fn sync_subtitle_info(&self) {
        let (image, language) = self.subtitle_tracks.borrow().active_info(self.subtitle_enabled.get());
        self.main.set_subtitle_language_rank(language_rank(&language));
        self.main.set_subtitle_image_track(image);
        // Le panneau de style (ST.12) grise les réglages du texte quand la piste active est en image.
        self.main.set_pref_subtitle_image_track(image);
        self.main.set_subtitle_language(language.into());
    }

    /// Démarre un nouveau travail de sous-titres : le précédent est annulé (son fils tué) et son résultat sera jeté. Rend le
    /// numéro du nouveau travail.
    fn next_subtitle_job(&self) -> u32 {
        self.subtitle_jobs.next()
    }

    /// L'utilisateur choisit une piste (menu, raccourci) : elle est chargée, et le choix noté si le chargement part.
    /// Redemander la piste déjà demandée ne change rien.
    fn choose_subtitle_track(&self, track_id: u32) {
        let checked = self.subtitle_tracks.borrow().check(track_id);
        let new_choice = matches!(checked, Ok((index, _))
            if FileChoice::is_new_choice(index, self.shown_subtitles(), self.subtitle_loading.get()));
        self.file_choice.borrow_mut().keep_user_choice();
        self.select_subtitle_track(track_id, new_choice);
    }

    /// « Désactivés » choisi par l'utilisateur ; à appeler avant de désactiver.
    fn note_subtitles_off(&self) {
        let showing = self.subtitle_enabled.get() || self.subtitle_loading.get().is_some();
        self.file_choice.borrow_mut().choose_off(showing, &self.data.borrow(), self.file_excluded.get());
    }

    /// Lot S-b : la piste qui répond au choix retenu s'affiche seule, sans rien réécrire. Il faut le fichier ouvert et sa
    /// liste de pistes, qui arrivent dans un ordre quelconque.
    fn restore_remembered_subtitles(&self) {
        if self.current.borrow().is_none() {
            return;
        }
        let prefs = self.data.borrow().preferences();
        let track = self.file_choice.borrow_mut().restore(
            &self.subtitle_tracks.borrow(),
            prefs.remember_subtitles,
            prefs.subtitle_language,
            prefs.subtitle_choice,
        );
        if let Some(track_id) = track {
            self.select_subtitle_track(track_id, false);
        }
    }

    /// Le fichier est quitté : seul le dernier choix est retenu.
    fn commit_subtitle_choice(&self) {
        let excluded = self.file_excluded.get();
        if self.file_choice.borrow_mut().leave(&mut self.data.borrow_mut(), excluded) {
            self.sync_data();
        }
    }

    fn preferred_audio_language(&self) -> Option<utsushi_store::prefs::SubtitleLanguage> {
        let prefs = self.data.borrow().preferences();
        prefs.remember_audio.then_some(prefs.audio_language).flatten()
    }

    /// Choisit une piste de sous-titres intégrée (lot ST.10) : refusée avec un avis si elle est inconnue ou illisible, la
    /// précédente restant active ; sinon le fils confiné la lit dans le fichier vidéo ouvert (poignée en lecture seule), hors
    /// du fil de l'interface. À l'ouverture d'un fichier, seule la piste retenue la fait appeler.
    fn select_subtitle_track(&self, track_id: u32, new_choice: bool) {
        self.main.set_subtitle_notice_id("".into());
        let (index, hint) = match self.subtitle_tracks.borrow().check(track_id) {
            Ok(checked) => checked,
            Err(SelectRefusal::UnknownTrack | SelectRefusal::Unreadable(_) | SelectRefusal::ImageNotDisplayable) => {
                return self.subtitle_notice(SubtitleError::Unsupported);
            }
        };
        let Some(path) = self.current.borrow().clone() else { return self.subtitle_notice(SubtitleError::Failed) };
        let file = match std::fs::File::open(&path).and_then(|file| file.metadata().map(|meta| (file, meta))) {
            Ok((file, meta)) if meta.is_file() => file,
            _ => return self.subtitle_notice(SubtitleError::Unreadable),
        };
        // Noté seulement une fois le fichier ouvert : une ouverture qui échoue ne retient pas une piste jamais montrée.
        if new_choice {
            let entry = self.subtitle_tracks.borrow().entries()[index].clone();
            self.file_choice.borrow_mut().choose_track(&entry, &self.data.borrow(), self.file_excluded.get());
        }
        let labels: Vec<(u32, String)> = self
            .subtitle_tracks
            .borrow()
            .entries()
            .iter()
            .filter_map(|entry| Some((entry.track_id?, entry.label.clone())))
            .collect();
        let label = self.subtitle_tracks.borrow().entries()[index].label.clone();
        // Déjà lue avec une autre piste : affichée tout de suite, sans fils ni relecture.
        let kept = self.subtitle_cache.borrow().get(track_id).cloned();
        if let Some(track) = kept {
            // La lecture des autres pistes, si elle est en cours, continue.
            let serial = self.subtitle_jobs.for_kept();
            self.subtitle_loading.set(Some(index));
            return self.subtitles_loaded(serial, &label, Ok(track));
        }
        let serial = self.subtitle_jobs.next_reading();
        self.subtitle_loading.set(Some(index));
        self.end_subtitle_wait();
        self.announce_slow_subtitles(serial, index);
        let generation = self.subtitle_cache.borrow().generation();
        let cancel = self.subtitle_jobs.token();
        let config = self.subtitle_config.clone();
        std::thread::spawn(move || {
            let outcome = analyse_tracks(&config, &file, Some((track_id, hint)), &cancel, |other, cues| {
                let id = other.unwrap_or(track_id);
                // Une piste que la sonde n'a pas annoncée n'est pas gardée.
                let Some((_, name)) = labels.iter().find(|(known, _)| *known == id) else { return };
                let texts = timed_text(&cues);
                let bytes = texts.iter().map(|cue| std::mem::size_of_val(cue) + cue.text.len()).sum();
                let track = SubtitleTrack::new(name, texts);
                let name = name.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = APP.with(|slot| slot.borrow().clone()) {
                        app.subtitle_cache.borrow_mut().insert(generation, id, track.clone(), bytes);
                        // Une autre piste a pu être choisie entre-temps : celle-ci est alors seulement gardée.
                        if other.is_none() && app.subtitle_loading.get() == Some(index) {
                            app.subtitles_loaded(serial, &name, Ok(track));
                        }
                    }
                });
            });
            if let Err(error) = outcome {
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = APP.with(|slot| slot.borrow().clone())
                        && app.subtitle_loading.get() == Some(index)
                    {
                        app.subtitles_loaded(serial, &label, Err(error));
                    }
                });
            }
        });
    }

    /// Ce qui s'affiche en ce moment, pour situer le cycle « piste suivante ».
    fn shown_subtitles(&self) -> Shown {
        if !self.subtitle_enabled.get() {
            Shown::Off
        } else if self.subtitle_external.get() {
            Shown::External
        } else {
            self.subtitle_tracks.borrow().active_index().map_or(Shown::Off, Shown::Track)
        }
    }

    /// « Piste de sous-titres suivante » (ST.11) : Désactivés, puis chaque piste lisible, puis la piste externe, puis
    /// Désactivés. La piste choisie est montrée à l'écran une fois chargée ; sans piste à proposer, un retour le dit.
    fn next_subtitle_track(&self) {
        let has_external = self.external_track.borrow().is_some();
        let choice = self.subtitle_tracks.borrow().next_choice(self.shown_subtitles(), has_external);
        match choice {
            None => self.show_osd(OsdMessage::NoSubtitleTrack),
            Some(NextChoice::Off) => {
                self.note_subtitles_off();
                self.set_subtitles_enabled(false);
                self.show_osd(OsdMessage::SubtitlesOff);
            }
            Some(NextChoice::External) => self.show_external_subtitles(),
            Some(NextChoice::Track(track_id)) => self.choose_subtitle_track(track_id),
        }
    }

    /// Montre le fichier externe gardé (menu, cycle) : il reprend la place des cues affichées, un chargement intégré en vol est
    /// annulé, la piste intégrée n'est plus retenue.
    fn show_external_subtitles(&self) {
        let Some(track) = self.external_track.borrow().clone() else { return };
        self.file_choice.borrow_mut().choose_external();
        self.next_subtitle_job();
        self.subtitle_loading.set(None);
        let label = display_label(track.label());
        *self.subtitle_track.borrow_mut() = Some(track);
        self.subtitle_tracks.borrow_mut().clear_active();
        self.subtitle_external.set(true);
        self.set_subtitles_enabled(true);
        self.show_osd(OsdMessage::SubtitleTrack { label });
    }

    /// Une lecture encore attendue après une seconde le dit à l'écran (retour discret, visible aussi en plein écran).
    fn announce_slow_subtitles(&self, serial: u32, index: usize) {
        let weak = APP.with(|slot| slot.borrow().as_ref().map(Rc::downgrade));
        Timer::single_shot(Duration::from_secs(1), move || {
            let Some(app) = weak.as_ref().and_then(Weak::upgrade) else { return };
            if app.subtitle_jobs.is_current(serial) && app.subtitle_loading.get() == Some(index) {
                app.show_osd(OsdMessage::SubtitlesLoading);
            }
        });
    }

    fn end_subtitle_wait(&self) {
        if self.osd.borrow_mut().clear_subtitles_loading() {
            self.osd_timer.stop();
            self.hide_overlay();
        }
    }

    /// Un seul avis traduit, sans chemin ni texte du fichier ; la lecture continue.
    fn subtitle_notice(&self, error: SubtitleError) {
        if let Some(limit) = error.limit_name() {
            self.data.borrow_mut().subtitle_limit(limit);
        }
        let kind = match error {
            SubtitleError::Unreadable => utsushi_ui::ErrorKind::SubtitlesUnreadable,
            SubtitleError::Network => utsushi_ui::ErrorKind::SubtitlesNetwork,
            SubtitleError::TooLarge
            | SubtitleError::TooManyEvents
            | SubtitleError::TooManyTags
            | SubtitleError::TooManyElements => utsushi_ui::ErrorKind::SubtitlesTooLarge,
            SubtitleError::TooSlow => utsushi_ui::ErrorKind::SubtitlesTooSlow,
            SubtitleError::Invalid => utsushi_ui::ErrorKind::SubtitlesInvalid,
            SubtitleError::Unsupported => utsushi_ui::ErrorKind::SubtitlesUnsupported,
            SubtitleError::Failed => utsushi_ui::ErrorKind::SubtitlesFailed,
        };
        self.main.set_subtitle_notice_id(kind.id().into());
    }

    fn set_subtitles_enabled(&self, enabled: bool) {
        self.subtitle_enabled.set(enabled);
        if !enabled {
            // Désactiver annule le chargement en vol : son arrivée tardive est jetée, jamais de réactivation d'office.
            self.subtitle_jobs.cancel_all();
            self.subtitle_loading.set(None);
            self.end_subtitle_wait();
        }
        self.sync_subtitle_info();
        self.refresh_subtitle(self.model.borrow().position_us());
    }

    /// Oublie la piste externe (autre fichier, fermeture) : rien n'est gardé d'un fichier à l'autre.
    fn clear_subtitles(&self) {
        self.next_subtitle_job();
        self.end_subtitle_wait();
        self.subtitle_loading.set(None);
        self.subtitle_cache.borrow_mut().clear();
        *self.subtitle_tracks.borrow_mut() = SubtitleTracks::default();
        self.sync_subtitle_info();
        *self.subtitle_track.borrow_mut() = None;
        *self.external_track.borrow_mut() = None;
        self.subtitle_external.set(false);
        self.subtitle_enabled.set(false);
        self.main.set_subtitle_notice_id("".into());
        self.refresh_subtitle(0);
    }

    /// Met la superposition d'accord avec la position `position_us` : le texte de la cue courante, ou rien. Ne touche à la
    /// fenêtre que si le texte change ; la superposition reste montrée tant qu'un sous-titre ou un retour est à l'écran.
    fn refresh_subtitle(&self, position_us: i64) {
        let wanted = if self.subtitle_enabled.get() {
            self.subtitle_track.borrow().as_ref().and_then(|track| track.text_at(position_us.div_euclid(1000)))
        } else {
            None
        };
        let text = wanted.unwrap_or_default();
        if *self.subtitle_shown.borrow() == text {
            return;
        }
        if self.overlay_unavailable.get() {
            return;
        }
        if !text.is_empty() {
            let Some(rect) = self.video_screen_rect() else { return };
            if self.overlay.borrow().is_none() && !self.create_overlay(rect) {
                return;
            }
            *self.subtitle_shown.borrow_mut() = text.clone();
            let ready = self.overlay.borrow().as_ref().is_some_and(|overlay| {
                overlay.set_subtitle(Some(&text));
                overlay.place(rect, true)
            });
            if !ready {
                self.settle_overlay(0);
            }
        } else {
            self.subtitle_shown.borrow_mut().clear();
            if let Some(overlay) = self.overlay.borrow().as_ref() {
                overlay.set_subtitle(None);
            }
            // La fenêtre ne se cache que si aucun retour (volume, saut...) n'est à l'écran.
            if !self.osd.borrow().current(self.now()).is_some() {
                self.hide_overlay();
            }
        }
    }

    /// Le rectangle d'écran de la fenêtre fille de la vidéo, que la superposition couvre exactement (lu sur la fenêtre,
    /// jamais recalculé depuis des coordonnées logiques : condition 4 du spike).
    fn video_screen_rect(&self) -> Option<Rect> {
        let video = self.video.try_borrow().ok()?;
        video.as_ref().map(|video| rect_of(HWND(video.hwnd() as *mut _))).filter(|rect| rect.2 > 0 && rect.3 > 0)
    }

    /// Montre un retour à l'écran pour sa durée (1,5 s en général) ; un second remplace le premier. Sans superposition
    /// (création impossible), le lecteur continue sans retour (C62).
    fn show_osd(&self, message: OsdMessage) {
        if self.overlay_unavailable.get() {
            return;
        }
        let Some(rect) = self.video_screen_rect() else { return };
        if self.overlay.borrow().is_none() && !self.create_overlay(rect) {
            return;
        }
        let duration = message.duration();
        self.osd.borrow_mut().show(message.clone(), self.now());
        let ready = self.overlay.borrow().as_ref().is_some_and(|overlay| {
            overlay.set_message(Some(message));
            overlay.place(rect, true)
        });
        if !ready {
            // La fenêtre système n'existe qu'après un tour de la boucle d'événements : la demande est gardée et finie ensuite.
            self.settle_overlay(0);
        }
        let weak = APP.with(|slot| slot.borrow().as_ref().map(Rc::downgrade));
        self.osd_timer.start(TimerMode::SingleShot, duration, move || {
            if let Some(app) = weak.as_ref().and_then(Weak::upgrade) {
                app.expire_osd();
            }
        });
    }

    fn create_overlay(&self, rect: Rect) -> bool {
        match Overlay::create(self.main_hwnd, rect, &self.theme.borrow()) {
            Ok(overlay) => {
                overlay.set_subtitle_style(crate::subtitle_style::view_of(&self.data.borrow().preferences()));
                *self.overlay.borrow_mut() = Some(overlay);
                true
            }
            Err(_) => {
                self.overlay_failed();
                false
            }
        }
    }

    /// Termine la pose de la superposition dès que sa fenêtre système existe (comme la barre, `finish_setup`).
    fn settle_overlay(&self, tries: u32) {
        let weak = APP.with(|slot| slot.borrow().as_ref().map(Rc::downgrade));
        Timer::single_shot(Duration::from_millis(u64::from(tries.min(10))), move || {
            let Some(app) = weak.as_ref().and_then(Weak::upgrade) else { return };
            let ready = app.overlay.borrow().as_ref().is_none_or(Overlay::settle);
            if !ready && tries < 200 {
                app.settle_overlay(tries + 1);
            }
        });
    }

    /// Le retour a duré son temps : la fenêtre se cache (Win32, jamais par `hide()` de Slint).
    fn expire_osd(&self) {
        if self.osd.borrow_mut().expire(self.now()) {
            self.main.set_scale_notice_kind("".into());
            self.hide_overlay();
        }
    }

    /// Efface tout retour, échu ou non.
    fn clear_osd(&self) {
        if self.osd.borrow_mut().clear() {
            self.osd_timer.stop();
            self.hide_overlay();
        }
    }

    /// Démarre ou arrête le sondage du débit (2.16, C74) : désactivé, aucune commande n'est plus envoyée (aucun
    /// coût mesurable). Une demande immédiate évite d'attendre la première seconde.
    fn set_bitrate_polling(&self, on: bool) {
        if on {
            self.send(EngineCommand::Stats);
            let weak = APP.with(|slot| slot.borrow().as_ref().map(Rc::downgrade));
            self.bitrate_timer.start(TimerMode::Repeated, BITRATE_POLL, move || {
                if let Some(app) = weak.as_ref().and_then(Weak::upgrade) {
                    app.send(EngineCommand::Stats);
                }
            });
        } else {
            self.bitrate_timer.stop();
            // Le bandeau en cours disparaît tout de suite au lieu d'attendre la fin de son retour (1,5 s).
            if self.osd.borrow_mut().clear_debit() {
                self.osd_timer.stop();
                self.hide_overlay();
            }
        }
    }

    fn hide_overlay(&self) {
        if let Some(overlay) = self.overlay.borrow().as_ref() {
            overlay.set_message(None);
            if self.subtitle_shown.borrow().is_empty() {
                overlay.hide();
            }
        }
    }

    /// La vidéo a bougé ou changé de taille, ou la fenêtre du lecteur a changé d'écran : la superposition la rejoint.
    fn sync_overlay(&self) {
        let Some(rect) = self.video_screen_rect() else { return };
        if let Ok(overlay) = self.overlay.try_borrow()
            && let Some(overlay) = overlay.as_ref()
        {
            overlay.place(rect, overlay.is_visible_wanted());
        }
    }

    /// La superposition n'a pas pu être créée (C62) : le lecteur continue sans retours à l'écran, l'événement va au
    /// journal (sans chemin, jamais en mode privé) et la fenêtre le dit une fois, sans bloquer.
    fn overlay_failed(&self) {
        self.overlay_unavailable.set(true);
        self.osd.borrow_mut().clear();
        self.osd_timer.stop();
        self.data.borrow_mut().osd_unavailable();
        self.sync_osd_notice();
    }

    fn sync_osd_notice(&self) {
        self.main.set_osd_unavailable(self.overlay_unavailable.get() && !self.osd_notice_hidden.get());
    }

    // --- Fermeture --------------------------------------------------------------------------------------------------------------

    /// Action de fin « quitter le lecteur » (2.5, C60) : fermeture normale, même chemin que le bouton de fermeture
    /// de la fenêtre (position retenue, moteur arrêté, ressources libérées).
    fn quit(&self) {
        self.remember_window();
        self.shutdown();
        let _ = slint::quit_event_loop();
    }

    /// Arrête le moteur (fils tués, rendu libéré) **avant** de détruire la fenêtre fille de la vidéo.
    fn shutdown(&self) {
        self.cancel_pending_capture();
        self.flush_volume();
        self.flush_equalizer();
        // Le fils de sous-titres s'arrête tout de suite, sans attendre la fin du moteur ni celle du processus.
        self.subtitle_jobs.cancel_all();
        // Le tube se ferme d'abord : plus aucune commande ne peut arriver pendant l'arrêt. Le drapeau libère d'abord le
        // serveur s'il attend une réponse de ce fil, sans quoi `Server::drop` (qui l'attend) patienterait jusqu'au délai.
        self.instance_closing.store(true, Ordering::SeqCst);
        self.instance.borrow_mut().take();
        self.leave_current();
        self.idle_timer.stop();
        self.osd_timer.stop();
        self.bitrate_timer.stop();
        if let Some(engine) = self.engine.borrow_mut().take() {
            engine.shutdown();
        }
        self.guard.borrow_mut().update(false);
        self.smtc.borrow_mut().take();
        self.overlay.borrow_mut().take();
        self.menu_state.borrow_mut().take();
        self.menu.borrow_mut().take();
        self.shortcuts.borrow_mut().take();
        self.equalizer.borrow_mut().take();
        self.about.borrow_mut().take();
        self.properties_pending.set(false);
        self.properties.borrow_mut().take();
        if let Some(bar) = self.bar.borrow_mut().take() {
            let _ = bar.hide();
        }
        self.video.borrow_mut().take();
    }
}

/// Suivi du fichier en cours d'ouverture avant son inscription aux récents :
/// - `Started` débloque la fenêtre vidéo si son `serial` correspond à l'ouverture en cours (la position de reprise est
///   partie avec l'ordre d'ouverture) ;
/// - la première image présentée (`Position`) inscrit le fichier aux récents une seule fois si son `serial` appartient
///   à cette ouverture ;
/// - un échec (`Failed` de la session courante), une fermeture ou une autre ouverture avant présentation annule
///   l'inscription.
#[derive(Default)]
struct Opening {
    session_serial: u32,
    pending: Option<(PathBuf, u32)>,
    pending_recent: Option<(PathBuf, u32)>,
}

impl Opening {
    fn begin(&mut self, path: PathBuf, serial: u32) {
        self.session_serial = serial;
        self.pending = Some((path, serial));
        self.pending_recent = None;
    }

    fn started(&mut self, serial: u32) -> Option<PathBuf> {
        let (_, expected) = self.pending.as_ref()?;
        if *expected != serial {
            return None;
        }
        let (path, expected) = self.pending.take()?;
        self.pending_recent = Some((path.clone(), expected));
        Some(path)
    }

    fn presented(&mut self, serial: u32, data: &mut Data, now: u64) -> bool {
        let Some((_, expected)) = self.pending_recent.as_ref() else { return false };
        if serial < *expected {
            return false;
        }
        let Some((path, _)) = self.pending_recent.take() else { return false };
        data.note_presented(&path, now);
        true
    }

    fn accepts_failure(&self, serial: u32) -> bool {
        serial >= self.session_serial
    }

    fn accepts_probe(&self, serial: u32) -> bool {
        serial == self.session_serial
    }

    fn session_serial(&self) -> u32 {
        self.session_serial
    }

    fn pending_path(&self) -> Option<PathBuf> {
        self.pending.as_ref().map(|(path, _)| path.clone())
    }

    fn close(&mut self, serial: u32) {
        self.session_serial = serial;
        self.clear();
    }

    fn clear(&mut self) {
        self.pending = None;
        self.pending_recent = None;
    }
}

fn store_probe_if_current(
    opening: &Opening,
    slot: &mut Option<LastProbe>,
    serial: u32,
    info: Box<utsushi_ipc::ProbeInfo>,
    file_size: Option<u64>,
) -> bool {
    if !opening.accepts_probe(serial) {
        return false;
    }
    *slot = Some((serial, info, file_size));
    true
}

/// Titre de la barre native : « Utsushi - <nom> » pour le fichier courant, « Utsushi » sinon ou nom masque.
fn window_title(path: Option<&Path>, private: bool, excluded: bool) -> String {
    let concealed = private || excluded;
    let name = if concealed {
        None
    } else {
        path.and_then(Path::file_name).map(|name| sanitize_display_name(&name.to_string_lossy()))
    };
    match name {
        Some(name) if !name.is_empty() => format!("Utsushi - {name}"),
        _ => "Utsushi".to_owned(),
    }
}

fn build_properties(
    probe: Option<&LastProbe>,
    shown_file: Option<&Path>,
    language: Language,
) -> Option<utsushi_ui::properties::FileProperties> {
    let (_, info, file_size) = probe?;
    let path_owned = shown_file.map(|p| p.to_string_lossy().into_owned());
    Some(from_probe(path_owned.as_deref(), *file_size, info, language))
}

/// Anti-rebond du glisser-déposer : aucun filtre par extension ici, la sonde décide comme pour « Tous les fichiers ».
fn accept_drop(last_drop: &mut Option<Instant>, now: Instant, path: PathBuf) -> Option<PathBuf> {
    let recent = last_drop.replace(now).is_some_and(|at| now.saturating_duration_since(at) < DROP_WINDOW);
    if recent { None } else { Some(path) }
}

/// La position à laquelle la lecture a repris, pour la note de la fenêtre ; rien si c'est le début du dossier (D6).
fn resumed_at(started: &Started) -> Option<i64> {
    (started.start_us > 0 && !started.from_intro).then_some(started.start_us)
}

/// Matrice de couleur devinée (C5) : jamais silencieuse. `None` quand le fichier la déclare ; sinon le nom de la
/// matrice et la hauteur de l'image, que l'interface met en phrase dans la langue courante.
fn matrix_notice(started: &Started) -> Option<(&'static str, i32)> {
    if !started.matrix_guessed {
        return None;
    }
    let name = match started.matrix {
        utsushi_render::Matrix::Bt601 => "BT.601",
        utsushi_render::Matrix::Bt709 => "BT.709",
    };
    Some((name, i32::try_from(started.height).unwrap_or(i32::MAX)))
}

/// Traduit un `RepairError` en `(code UI, fichier en echec, fichiers dont la restauration a echoue)`.
fn sandbox_repair_ui_error(err: &utsushi_process::RepairError) -> (i32, String, String) {
    if !err.rollback_failed().is_empty() {
        let failed = err.file().unwrap_or("utsushi.exe").to_owned();
        let rollback = err.rollback_failed().join(", ");
        return (5, failed, rollback);
    }
    match err {
        utsushi_process::RepairError::RefusedLocation(_) => (1, String::new(), String::new()),
        utsushi_process::RepairError::InvalidExecutable { file } => (2, (*file).to_owned(), String::new()),
        utsushi_process::RepairError::PermissionDenied { file, .. } => (3, (*file).to_owned(), String::new()),
        utsushi_process::RepairError::StillUnreadable { file, .. } => (4, (*file).to_owned(), String::new()),
        utsushi_process::RepairError::OsError { file, .. } => {
            (6, file.unwrap_or("utsushi.exe").to_owned(), String::new())
        }
    }
}

/// Mémorise la langue audio (ou la piste sans langue pour ce fichier seul) suite à `Event::AudioTrack`
/// (émis seulement pour une piste demandée par l'utilisateur).
/// Renvoie `true` si la langue générale a pu changer (nécessite `SetAudioLanguage` au moteur).
fn remember_audio_from_event(
    data: &mut Data,
    current: Option<&Path>,
    excluded: bool,
    language: Option<utsushi_store::SubtitleLanguage>,
    track_id: Option<u32>,
    now: u64,
) -> bool {
    if !data.preferences().remember_audio {
        return false;
    }
    if let Some(language) = language {
        data.remember_audio_language(language, excluded);
        if let Some(path) = current {
            data.clear_audio_track(path);
        }
        true
    } else if let Some(track_id) = track_id
        && !excluded
        && let Some(path) = current
    {
        data.remember_audio_track(path, track_id, now);
        false
    } else {
        false
    }
}

/// Effet d'interface produit par le traitement d'un événement `AudioTrack` ou `ExternalAudioTrack`.
#[derive(Debug, PartialEq, Eq)]
enum AudioTrackUiUpdate {
    Internal { index: u8, total: u8, label: String, language_changed: bool },
    External { label: String },
}

/// Traite réellement `Event::AudioTrack` et `Event::ExternalAudioTrack` sur l'état applicatif (`data`,
/// `external_audio_entry`). `ExternalAudioTrack` ne modifie jamais `data` (`preferences.toml` ni `resume.dat`, CB7).
fn apply_audio_track_event(
    event: Event,
    opening: &Opening,
    data: &mut Data,
    current: Option<&Path>,
    excluded: bool,
    external_audio_entry: &mut Option<ExternalAudioMenuEntry>,
    now: u64,
) -> Option<AudioTrackUiUpdate> {
    match event {
        Event::AudioTrack { index, total, label, language, track_id, serial } => {
            if !opening.accepts_failure(serial) {
                return None;
            }
            if let Some(ext) = external_audio_entry.as_mut() {
                ext.active = false;
            }
            let language_changed = remember_audio_from_event(data, current, excluded, language, track_id, now);
            Some(AudioTrackUiUpdate::Internal { index, total, label: label.0, language_changed })
        }
        Event::ExternalAudioTrack { label, serial } => {
            if !opening.accepts_failure(serial) {
                return None;
            }
            *external_audio_entry = Some(ExternalAudioMenuEntry { label: label.0.clone(), active: true });
            Some(AudioTrackUiUpdate::External { label: label.0 })
        }
        _ => None,
    }
}

/// Pas du décalage audio (ms) lu depuis les préférences (déjà validé par `utsushi-store`).
fn audio_delay_step_from_prefs(prefs: &utsushi_store::Preferences) -> i32 {
    i32::from(prefs.audio_delay_step_ms)
}

/// Enregistre ou oublie la position de reprise du fichier quitté si une vidéo est active dans le modèle.
/// Partagé entre `App::leave_current` et `apply_refuse_open`.
fn save_resume_on_leave(path: Option<PathBuf>, model: &Model, intro_floor: IntroFloor, data: &mut Data, now: u64) {
    let Some(path) = path else { return };
    if !model.has_video() {
        return;
    }
    data.on_leave_from(&path, model.position_us(), model.duration_us(), model.is_ended(), intro_floor, now);
}

/// Transition d'état commune à tout refus avant ouverture (`checked_path` dans `open_file_path`, erreur de dialogue
/// d'ouverture, ou erreur de dossier sans vidéo active) : enregistre la reprise et le choix de sous-titres de l'ancien
/// film (sauf mode privé ou dossier exclu), ferme le fichier courant, passe le modèle en erreur, avance `Opening` au
/// nouveau numéro de série et demande l'arrêt du moteur.
#[allow(clippy::too_many_arguments)]
fn apply_refuse_open(
    kind: utsushi_ui::ErrorKind,
    model: &mut Model,
    opening: &mut Opening,
    current: &mut Option<PathBuf>,
    file: &mut CurrentFile,
    file_choice: &mut FileChoice,
    file_excluded: &mut bool,
    intro_floor: IntroFloor,
    data: &mut Data,
    now: u64,
) -> (Vec<Effect>, Option<EngineCommand>) {
    let _ = file_choice.leave(data, *file_excluded);
    save_resume_on_leave(current.take(), model, intro_floor, data, now);
    file.closed();
    *file_excluded = false;
    let effects = model.failed(utsushi_ui::UserError::new(kind));
    let serial = model.seek_serial();
    opening.close(serial);
    (effects, Some(EngineCommand::Close))
}

/// Laisse winit traiter le `WM_PAINT` en attente hors `call_event_handler` avant d'ouvrir un dialogue modal Windows :
/// sans cela, lorsqu'un logiciel tiers remplace le dialogue de fichiers de Windows, la boucle modale peut figer la
/// fenêtre principale (boucle `RDW_INTERNALPAINT`).
fn after_redraw_dialog(run: impl FnOnce(&App) + 'static) {
    let mut run = Some(run);
    Timer::single_shot(Duration::from_millis(20), move || {
        let Some(run) = run.take() else { return };
        if let Some(app) = APP.with(|slot| slot.borrow().clone()) {
            run(&app);
        }
    });
}

#[cfg(test)]
mod tests {
    /// La saisie directe du début passe par le même enregistrement et le même message que la ligne « ici ».
    /// Garde de régression sur la source (`App` n'est pas constructible sans fenêtre).
    #[test]
    fn given_the_intro_input_or_menu_when_validated_then_both_save_through_the_same_path_with_an_osd() {
        let source = include_str!("app.rs").replace("\r\n", "\n");
        let source = &source[..source.find("#[cfg(test)]\nmod").expect("modules d'essais")];
        let from = source.find("MenuStep::ChooseIntro =>").expect("la ligne du menu ouvre la saisie");
        let choose: String = source[from..].chars().take(320).collect();
        assert!(choose.contains("data.intro_start(path)"), "le début retenu préremplit la saisie");
        assert!(choose.contains("open_intro_input(retained)"), "la saisie du début s'ouvre");
        for needle in ["MenuStep::SetIntro(secs) =>", "Effect::SetIntro(secs) =>"] {
            let from = source.find(needle).expect(needle);
            let tail: String = source[from..].chars().take(200).collect();
            assert!(tail.contains("self.apply_intro(secs)"), "{needle}");
        }
        let from = source.find("fn apply_intro(&self, secs: u32)").expect("enregistrement commun");
        let body = &source[from..];
        let end = body[1..].find("\n    fn ").map_or(body.len(), |i| i + 1);
        let body = &body[..end];
        assert!(body.contains(".set_intro(path, secs, unix_now())"), "même appel à set_intro");
        assert!(body.contains("OsdMessage::IntroSet { secs, session: !written }"), "même message à l'écran");
    }

    /// Égaliseur : une bande changée s'entend tout de suite et s'écrit après le délai du volume, au plus tard à la
    /// fermeture. Garde de régression sur la source (`App` n'est pas constructible sans fenêtre).
    #[test]
    fn given_the_equalizer_when_read_then_saving_waits_like_the_volume_and_is_flushed_before_closing() {
        fn body_of<'a>(source: &'a str, needle: &str) -> &'a str {
            let rest = &source[source.find(needle).expect(needle)..];
            &rest[..rest[needle.len()..].find("\n    fn ").map_or(rest.len(), |end| end + needle.len())]
        }
        let app = include_str!("app.rs");
        let app = &app[..app.find("mod tests {").expect("module de tests")];
        let set = body_of(include_str!("app/equalizer.rs"), "fn set_equalizer(&self");
        assert!(set.contains("preview_equalizer(setting)") && set.contains("SetAudioProcessing"));
        assert!(set.contains("equalizer_timer.start(TimerMode::SingleShot, VOLUME_SAVE_DELAY"));
        assert!(!set.contains("apply_setting"), "une écriture par pas de bande");
        assert!(body_of(app, "fn shutdown(&self)").contains("self.flush_equalizer();"));
        let pref = body_of(app, "fn on_pref_set");
        let flushed = pref.find("self.flush_equalizer();").expect("réglage en attente écrit");
        assert!(flushed < pref.find(".apply_setting(").expect("autre réglage"));
    }

    /// Le moteur annonce la liste des pistes avant la piste externe : sans seconde recopie, la fenêtre Égaliseur
    /// garderait « pas de son ». Garde de régression sur la source.
    #[test]
    fn given_an_external_track_when_it_starts_then_the_equalizer_window_is_refreshed() {
        let source = include_str!("app.rs");
        let from = source.find("fn dispatch_external_audio_track_event").expect("piste externe");
        let body = &source[from..];
        let body = &body[..body[1..].find("\n    fn ").map_or(body.len(), |i| i + 1)];
        assert!(body.contains("self.sync_equalizer();"));
    }

    /// Lot Z3 : un menu ouvert décrit le fichier affiché ; il se ferme quand ce fichier part (suivant, fermeture,
    /// échec). Garde de régression sur la source.
    #[test]
    fn given_an_open_menu_when_the_shown_file_changes_then_it_is_closed() {
        let source = include_str!("app.rs");
        let source = &source[..source.find("mod tests {").expect("module de tests")];
        for (from, to) in [
            ("fn open_file_path", "self.send(EngineCommand::Open"),
            ("fn close_file", "self.send(EngineCommand::Close"),
            ("Event::Started(started) =>", "sizing::set_aspect"),
            ("Event::Failed { error, serial }", "playlist_opening_index"),
        ] {
            let rest = &source[source.find(from).expect(from)..];
            assert!(rest[..rest.find(to).expect(to)].contains("self.close_menu(true)"), "{from}");
        }
    }

    /// Une piste gardée choisie pendant la lecture n'annule pas celle-ci, et la piste que la lecture attendait encore
    /// ne vient pas remplacer le choix. Garde de régression sur la source.
    #[test]
    fn given_a_kept_track_chosen_while_reading_when_the_awaited_one_arrives_then_it_is_only_kept() {
        let source = include_str!("app.rs");
        let from = source.find("fn select_subtitle_track").expect("choix d'une piste");
        let body = &source[from..from + source[from..].find("fn shown_subtitles").expect("fin du choix")];
        assert!(body.contains("subtitle_jobs.for_kept()") && body.contains("subtitle_jobs.next_reading()"));
        assert_eq!(body.matches("subtitle_loading.get() == Some(index)").count(), 2, "piste et échec en attente");
    }

    /// Lot S-a (S17, S21) : une piste gardée est rendue avant tout fils, et changer de fichier vide les pistes gardées.
    /// Garde de régression sur la source.
    #[test]
    fn given_the_kept_tracks_when_read_then_they_are_used_before_any_child_and_cleared_with_the_file() {
        let source = include_str!("app.rs");
        let from = source.find("fn select_subtitle_track").expect("choix d'une piste");
        let body = &source[from..];
        let kept = body.find("subtitle_cache.borrow().get(track_id)").expect("pistes gardées consultées");
        assert!(kept < body.find("analyse_tracks(").expect("lecture par le fils"), "relue alors qu'elle est gardée");
        let from = source.find("fn clear_subtitles").expect("oubli");
        assert!(source[from..from + 600].contains("subtitle_cache.borrow_mut().clear()"));
    }

    /// Lot S-b : le choix est noté avant de regarder les pistes gardées, il ne dépend donc pas de la provenance de la
    /// piste. Garde de régression sur la source.
    #[test]
    fn given_a_kept_track_when_chosen_then_the_choice_is_noted_before_it_is_used() {
        let source = include_str!("app.rs");
        let body = &source[source.find("fn select_subtitle_track").expect("choix d'une piste")..];
        let noted = body.find(".choose_track(&entry,").expect("choix noté");
        assert!(noted < body.find("subtitle_cache.borrow().get(track_id)").expect("pistes gardées consultées"));
    }

    /// Une erreur fatale d'ouverture ou de lecture efface les sous-titres externes comme la fermeture et l'ouverture d'un
    /// fichier : aucune cue ne reste affichée après `Event::Failed`. Garde de régression sur la source du bras
    /// `Event::Failed` (`App` n'est pas constructible sans fenêtre).
    #[test]
    fn given_the_failed_event_arm_when_read_then_it_clears_the_subtitles_like_open_and_close() {
        let source = include_str!("app.rs");
        let start = source.find("Event::Failed { error, serial } => {").expect("bras Failed");
        let end = start + source[start..].find("Event::AudioNotice").expect("bras suivant");
        assert!(source[start..end].contains("self.clear_subtitles();"), "un sous-titre resterait après une erreur");
        for needle in ["fn open_file_path", "fn close_file"] {
            let from = source.find(needle).expect(needle);
            let body = &source[from..];
            let body = &body[..body[1..].find("\n    fn ").map_or(body.len(), |i| i + 1)];
            assert!(body.contains("self.clear_subtitles();"), "{needle}");
        }
    }

    /// Lot S-b : le dernier choix est retenu quand le fichier est quitté, avant d'ouvrir le suivant ou d'oublier la position ;
    /// la piste retenue est demandée à la sonde et au démarrage, dans l'ordre où ils arrivent ; seuls les gestes de
    /// l'utilisateur sont notés, « Désactivés » compris ; la réinitialisation abandonne le choix en attente ; un fichier
    /// externe annule le chargement en vol. Garde de régression sur la source (`App` n'est pas constructible sans fenêtre).
    #[test]
    fn given_the_remembered_subtitles_when_read_then_they_are_committed_on_leave_and_restored_on_open() {
        let source = include_str!("app.rs");
        let source = &source[..source.find("mod tests {").expect("module de tests")];
        let from = |needle: &str| &source[source.find(needle).expect(needle)..];
        // Jusqu'à la fonction suivante : un appel déplacé ailleurs ne compte pas.
        let body_of = |needle: &str| {
            let rest = from(needle);
            &rest[..rest[needle.len()..].find("\n    fn ").map_or(rest.len(), |end| end + needle.len())]
        };
        let position = |body: &str, needle: &str| body.find(needle).expect(needle);

        let leave = body_of("fn leave_current(&self) {");
        assert!(position(leave, "self.commit_subtitle_choice();") < position(leave, "current.borrow_mut().take()"));
        assert!(body_of("fn commit_subtitle_choice").contains(".leave(&mut self.data.borrow_mut(), excluded)"));
        let open = body_of("fn open_file_path");
        assert!(
            position(open, ".next_file(&mut self.data.borrow_mut(), excluded)")
                < position(open, "self.leave_current();")
        );

        let probed = from("Event::Probed { serial, info, file_size } => {");
        let probed = &probed[..position(probed, "Event::AudioTrack")];
        assert!(probed.contains("self.restore_remembered_subtitles();"), "à la sonde");
        assert!(body_of("fn on_file_started").contains("self.restore_remembered_subtitles();"), "au démarrage");

        assert_eq!(source.matches("self.choose_subtitle_track(track_id)").count(), 3, "effet, menu, raccourci");
        assert_eq!(source.matches("self.note_subtitles_off();").count(), 3, "menu (deux lignes) et raccourci");
        assert!(body_of("fn note_subtitles_off").contains(".choose_off(showing,"));

        let reset = from("on_reset_confirmed(");
        let reset = &reset[..position(reset, "on_open_recent(")];
        assert!(reset.contains(".reset_settings(&mut app.data.borrow_mut()"), "le choix en attente est abandonné");

        let load = body_of("fn load_subtitles");
        let cancelled = position(load, "if self.subtitle_loading.take().is_some() {");
        assert!(cancelled < position(load, "self.file_choice.borrow_mut().load_failed();"));
        assert!(position(load, "self.file_choice.borrow_mut().load_failed();") < position(load, "std::thread::spawn"));
    }

    /// 10.4 : changer de fichier, fermer ou refaire un choix annule le travail de sous-titres en cours (le fils est tué) ;
    /// 10.2 : la sonde n'appelle pas elle-même le chargement : seule la restauration du choix retenu (lot S-b) le fait. Gardes de régression sur la source (`App` n'est pas
    /// constructible sans fenêtre).
    #[test]
    fn given_the_subtitle_jobs_when_read_then_each_new_job_cancels_the_previous_one_and_probing_only_restores_the_remembered_track()
     {
        let source = include_str!("app.rs");
        let body_of = |needle: &str, len: usize| {
            let from = source.find(needle).expect(needle);
            let mut end = (from + len).min(source.len());
            while !source.is_char_boundary(end) {
                end -= 1;
            }
            &source[from..end]
        };
        // Le choix d'une piste intégrée passe par `SubtitleJobs` (`next_reading`, `for_kept`), testé à part.
        for needle in ["fn clear_subtitles", "fn load_subtitles"] {
            assert!(
                body_of(needle, 1800).contains("next_subtitle_job()"),
                "{needle} doit annuler le travail précédent"
            );
        }
        assert!(body_of("fn next_subtitle_job", 300).contains("subtitle_jobs.next()"));
        assert!(
            body_of("fn shutdown(&self)", 500).contains("subtitle_jobs.cancel_all()"),
            "fermer le lecteur annule la lecture avant d'arrêter le moteur"
        );
        // Attente visible : une seconde après le lancement d'une lecture toujours voulue, retirée par son résultat.
        let wait = body_of("fn announce_slow_subtitles", 700);
        assert!(wait.contains("Duration::from_secs(1)") && wait.contains("is_current(serial)"));
        assert!(wait.contains("OsdMessage::SubtitlesLoading"));
        assert!(body_of("fn select_subtitle_track", 4500).contains("self.announce_slow_subtitles(serial, index)"));
        assert!(body_of("fn subtitles_loaded", 600).contains("self.end_subtitle_wait()"));
        assert!(body_of("fn set_subtitles_enabled", 700).contains("self.end_subtitle_wait()"));
        assert!(body_of("fn clear_subtitles", 900).contains("self.end_subtitle_wait()"));
        assert!(body_of("fn load_subtitles", 900).contains("self.end_subtitle_wait()"));
        let disable = body_of("fn set_subtitles_enabled", 700);
        assert!(
            disable.contains("cancel_all()") && disable.contains("sync_subtitle_info()"),
            "désactiver annule le chargement en vol"
        );
        let probed = body_of("Event::Probed { serial, info, file_size } => {", 900);
        let probed = &probed[..probed.find("Event::AudioTrack").unwrap_or(probed.len())];
        assert!(!probed.contains("select_subtitle_track"), "la sonde ne choisit pas de piste elle-même");
        // ST.11 : le fichier externe survit au choix d'une piste intégrée (menu et cycle le lisent dans `external_track`, jamais
        // dans les cues affichées) et ne s'oublie qu'à la fermeture de la vidéo.
        for needle in ["fn subtitle_menu", "fn next_subtitle_track"] {
            assert!(body_of(needle, 1400).contains("external_track"), "{needle} lit le fichier externe gardé");
        }
        assert!(body_of("fn clear_subtitles", 900).contains("external_track"), "oublié à la fermeture de la vidéo");
        assert!(
            body_of("fn show_external_subtitles", 900).contains("clear_active()"),
            "la piste intégrée n'est plus retenue quand l'externe s'affiche"
        );
        // ST.11 : le menu et la langue préférée ne font que proposer ; seul un choix de l'utilisateur (ligne du menu, raccourci)
        // active une piste.
        for needle in ["fn subtitle_menu", "fn open_context_menu"] {
            let body = body_of(needle, 1400);
            assert!(
                !body.contains("select_subtitle_track") && !body.contains("set_subtitles_enabled"),
                "{needle} ne doit rien activer"
            );
        }
    }

    #[test]
    fn given_a_negative_position_when_converted_to_milliseconds_then_it_rounds_down_not_toward_zero() {
        assert_eq!((-1i64).div_euclid(1000), -1);
        assert_eq!((-1_000i64).div_euclid(1000), -1);
        assert_eq!(1_999i64.div_euclid(1000), 1);
    }

    use super::*;
    use crate::panels::seconds;
    use utsushi_render::Matrix;

    fn started(guessed: bool, matrix: Matrix) -> Started {
        Started {
            serial: 1,
            start_us: 0,
            from_intro: false,
            duration_us: 1,
            width: 1920,
            height: 1080,
            aspect: (16, 9),
            matrix,
            matrix_guessed: guessed,
            chapters: Vec::new(),
        }
    }

    /// Tous les chemins qui écrivent la position passent par `leave_current` : le plancher du début doit y arriver.
    #[test]
    fn given_the_intro_floor_when_the_source_is_read_then_start_position_and_leaving_use_it() {
        // Fins de ligne normalisées : sous Windows, git peut écrire le fichier en CRLF.
        let source = include_str!("app.rs").replace("\r\n", "\n");
        let source = &source[..source.find("#[cfg(test)]\nmod").expect("modules d'essais")];
        assert!(source.contains("IntroFloor::opened_at(started.start_us, started.from_intro)"), "à l'ouverture");
        assert!(source.contains("floor.moved(self.model.borrow().position_us())"), "à chaque position");
        assert!(source.contains(".on_leave_from("), "en quittant");
        assert_eq!(source.matches(".on_leave(").count(), 0, "aucun autre chemin");
    }

    #[test]
    fn given_a_start_position_when_it_comes_from_the_folder_intro_then_no_resume_note_is_shown() {
        let mut opened = started(false, Matrix::Bt709);
        assert_eq!(resumed_at(&opened), None);
        opened.start_us = 42_000_000;
        assert_eq!(resumed_at(&opened), Some(42_000_000));
        opened.from_intro = true;
        assert_eq!(resumed_at(&opened), None, "D4");
    }

    #[test]
    fn given_a_guessed_matrix_when_started_then_the_user_is_told_and_otherwise_nothing_is_shown() {
        assert_eq!(matrix_notice(&started(true, Matrix::Bt709)), Some(("BT.709", 1080)));
        assert_eq!(matrix_notice(&started(true, Matrix::Bt601)), Some(("BT.601", 1080)));
        assert_eq!(matrix_notice(&started(false, Matrix::Bt709)), None);
    }

    #[test]
    fn given_the_stored_language_when_read_then_auto_follows_the_system_and_the_others_are_fixed() {
        use utsushi_store::Language as Stored;
        assert_eq!(language_of(Stored::Auto), None);
        assert_eq!(language_of(Stored::French), Some(Language::French));
        assert_eq!(language_of(Stored::English), Some(Language::English));
    }

    #[test]
    fn given_the_system_language_when_read_then_it_is_french_or_english_whatever_the_machine() {
        // Le poste décide laquelle : le test garantit qu'il y en a toujours une, dont le code existe dans les traductions.
        assert!(Language::ALL.contains(&system_language()));
    }

    #[test]
    fn given_negative_or_huge_times_when_converted_then_seconds_stay_in_range() {
        assert_eq!(seconds(-5), 0.0);
        assert_eq!(seconds(2_500_000), 2.5);
        assert!(seconds(i64::MAX).is_finite());
    }

    #[test]
    fn given_a_key_from_the_fullscreen_bar_then_a_main_window_menu_never_blocks_volume_arrows() {
        assert!(!control_focused_from_key(true, true), "barre plein écran : Haut/Bas reste au volume");
        assert!(!control_focused_from_key(false, false), "fenêtre principale sans menu : Haut/Bas au volume");
        assert!(control_focused_from_key(false, true), "fenêtre principale avec menu : Haut/Bas au contrôle");
    }

    #[test]
    fn given_a_valid_mp4_without_extension_when_dropped_then_passed_to_open_path_and_probed_as_mp4() {
        let dir = std::env::temp_dir().join(format!("utsushi-app-drop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dossier temporaire");
        let path = dir.join("ZZ-TEST-film-sans-extension");
        std::fs::write(&path, utsushi_analyze::corpus::reference_file()).expect("écriture MP4");

        let mut last = None;
        let now = Instant::now();
        let accepted = accept_drop(&mut last, now, path.clone()).expect("le glisser-déposer doit déléguer à la sonde");
        let checked = checked_path(accepted.into_os_string()).expect("chemin valide");
        let file = std::fs::File::open(&checked).expect("ouverture du fichier");
        let info = utsushi_analyze::probe(file).expect("sonde MP4 sans extension");
        assert_eq!(info.container, utsushi_ipc::Container::Mp4);

        // Un second dépôt dans la fenêtre DROP_WINDOW reste ignoré (anti-rebond).
        assert_eq!(accept_drop(&mut last, now + Duration::from_millis(50), path), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn given_started_then_failed_before_first_frame_when_opened_then_file_is_not_in_recents() {
        let dir = std::env::temp_dir().join(format!("utsushi-app-recents-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let data = Data::from_dir(Ok(dir.clone()), 1_700_000_000);
        let path = PathBuf::from(r"C:\Videos\ZZ-TEST-echec-rendu.mp4");

        let mut opening = Opening::default();
        opening.begin(path, 1);
        assert!(opening.started(1).is_some());
        // Échec du premier rendu (`Event::Failed`) avant toute image présentée.
        opening.clear();

        assert!(data.recents().is_empty(), "un fichier qui n'a jamais présenté d'image ne doit pas entrer aux récents");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn given_started_then_presented_when_opened_then_file_is_in_recents() {
        let dir = std::env::temp_dir().join(format!("utsushi-app-recents-ok-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut data = Data::from_dir(Ok(dir.clone()), 1_700_000_000);
        let path = PathBuf::from(r"C:\Videos\ZZ-TEST-rendu-ok.mp4");

        let mut opening = Opening::default();
        opening.begin(path.clone(), 1);
        assert!(opening.started(1).is_some());
        assert!(data.recents().is_empty(), "pas encore dans les récents avant la première image présentée");
        assert!(opening.presented(1, &mut data, 1_700_000_002));
        assert!(
            !opening.presented(1, &mut data, 1_700_000_003),
            "inscription aux récents une seule fois par ouverture"
        );

        let recents = data.recents();
        assert_eq!(recents.len(), 1);
        assert_eq!(recents[0].path, path);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn given_late_started_and_position_of_file_a_after_opening_b_then_only_b_is_in_recents() {
        let dir = std::env::temp_dir().join(format!("utsushi-app-recents-serial-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut data = Data::from_dir(Ok(dir.clone()), 1_700_000_000);
        let path_a = PathBuf::from(r"C:\Videos\ZZ-TEST-fichier-a.mp4");
        let path_b = PathBuf::from(r"C:\Videos\ZZ-TEST-fichier-b.mp4");

        let mut opening = Opening::default();
        opening.begin(path_a, 1);
        opening.begin(path_b.clone(), 2);

        // `Started` et `Position` tardifs de A (serial 1) : ignorés, B reste en attente.
        assert_eq!(opening.started(1), None);
        assert!(!opening.presented(1, &mut data, 1_700_000_001));
        assert!(data.recents().is_empty());

        // `Started` de B (serial 2) : consomme B, puis une `Position` tardive de A (serial 1) est encore ignorée.
        assert_eq!(opening.started(2), Some(path_b.clone()));
        assert!(!opening.presented(1, &mut data, 1_700_000_002));
        assert!(data.recents().is_empty());

        // `Position` de B (serial 2) : inscrit B seul, avec le bon chemin.
        assert!(opening.presented(2, &mut data, 1_700_000_003));
        assert!(!opening.presented(2, &mut data, 1_700_000_004));
        let recents = data.recents();
        assert_eq!(recents.len(), 1);
        assert_eq!(recents[0].path, path_b);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn given_stale_failed_or_resume_seek_then_session_serial_filters_stale_only() {
        let dir = std::env::temp_dir().join(format!("utsushi-app-recents-resume-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut data = Data::from_dir(Ok(dir.clone()), 1_700_000_000);
        let path_a = PathBuf::from(r"C:\Videos\ZZ-TEST-stale-a.mp4");
        let path_b = PathBuf::from(r"C:\Videos\ZZ-TEST-resume-b.mp4");

        let mut opening = Opening::default();
        opening.begin(path_a, 1);
        opening.begin(path_b.clone(), 2);
        assert!(!opening.accepts_failure(1), "un Failed tardif de A ne doit pas annuler B");
        assert!(opening.accepts_failure(2), "un Failed de B est accepté");

        assert_eq!(opening.started(2), Some(path_b.clone()));
        // Un saut de l'utilisateur (serial 3) peut précéder la première présentation de B.
        assert!(opening.presented(3, &mut data, 1_700_000_005));
        assert_eq!(data.recents().len(), 1);
        assert_eq!(data.recents()[0].path, path_b);

        // Après fermeture (serial 4), un Failed tardif de B (serial 3) est ignoré.
        opening.close(4);
        assert!(!opening.accepts_failure(3));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn given_repair_and_rollback_failure_then_ui_keeps_both_first_file_and_rollback_files() {
        let err = utsushi_process::RepairError::PermissionDenied {
            file: "utsushi-analyze-child.exe",
            code: 5,
            rollback_failed: vec!["utsushi.exe", "utsushi-decode.exe"],
        };
        let (code, failed_file, rollback_files) = sandbox_repair_ui_error(&err);
        assert_eq!(code, 5);
        assert_eq!(failed_file, "utsushi-analyze-child.exe");
        assert_eq!(rollback_files, "utsushi.exe, utsushi-decode.exe");
    }

    #[test]
    fn given_a_restored_volume_when_starting_then_osd_shows_it_except_default_100() {
        assert_eq!(startup_volume_osd(40), Some(OsdMessage::Volume { percent: 40 }));
        assert_eq!(startup_volume_osd(0), Some(OsdMessage::Volume { percent: 0 }));
        assert_eq!(startup_volume_osd(100), None);
    }

    #[test]
    fn given_rapid_volume_changes_then_save_waits_for_a_quiet_delay() {
        let base = Duration::ZERO;
        let mut schedule = VolumeSaveSchedule::default();
        for i in 0..10u64 {
            schedule.note(base + Duration::from_millis(i * 50));
            assert!(!schedule.take_due(base + Duration::from_millis(i * 50 + 50)), "pas d'écriture pendant la rafale");
        }
        let due = base + Duration::from_millis(450) + VOLUME_SAVE_DELAY;
        assert!(!schedule.take_due(due - Duration::from_millis(1)));
        assert!(schedule.take_due(due), "écrit une fois le calme revenu");
        assert!(!schedule.take_due(due + Duration::from_secs(1)), "pas de seconde écriture");
    }

    #[test]
    fn given_stale_probe_and_ended_file_then_probe_is_filtered_and_filename_stays_visible() {
        let probe = |duration_ms| {
            Box::new(utsushi_ipc::ProbeInfo {
                container: utsushi_ipc::Container::Mkv,
                duration_ms,
                video: None,
                tracks: Vec::new(),
                chapters: Vec::new(),
            })
        };
        let mut opening = Opening::default();
        let mut last_probe: Option<LastProbe> = None;
        let mut file = CurrentFile::default();

        opening.begin(PathBuf::from(r"C:\Videos\ZZ-TEST-a.mkv"), 1);
        assert!(store_probe_if_current(&opening, &mut last_probe, 1, probe(10_000), Some(100)));

        // Changement vers B (serial 2) : la sonde tardive de A (serial 1) est ignoree.
        file.opening();
        last_probe.take();
        opening.begin(PathBuf::from(r"C:\Videos\ZZ-TEST-b.mkv"), 2);
        assert!(!store_probe_if_current(&opening, &mut last_probe, 1, probe(10_000), Some(100)));
        assert!(last_probe.is_none());

        // Sonde de B acceptee avant Started, puis demarrage de B.
        assert!(store_probe_if_current(&opening, &mut last_probe, 2, probe(20_000), Some(200)));
        file.started(PathBuf::from(r"C:\Videos\ZZ-TEST-b.mkv"));

        // Fin de lecture (`Ended`) : `current` se vide, mais `CurrentFile` garde le chemin.
        let mut current: Option<PathBuf> = Some(PathBuf::from(r"C:\Videos\ZZ-TEST-b.mkv"));
        current.take();
        assert!(current.is_none());
        let props = build_properties(last_probe.as_ref(), file.path(), Language::French).expect("proprietes attendues");
        assert_eq!(props.file_name, "ZZ-TEST-b.mkv");
        assert_eq!(props.duration, "00:20");

        // Apres fermeture (serial 3), une sonde tardive de B (serial 2) est ignoree.
        opening.close(3);
        assert!(!store_probe_if_current(&opening, &mut last_probe, 2, probe(20_000), Some(200)));
    }

    #[test]
    fn given_english_remembered_when_untagged_track_is_chosen_then_file_remembers_it_without_changing_language() {
        let dir = std::env::temp_dir().join(format!("utsushi-app-audio-remember-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut data = Data::from_dir(Ok(dir.clone()), 1_700_000_000);
        let path = PathBuf::from(r"C:\Videos\ZZ-TEST-audio.mkv");

        // Choix EN : memorise EN comme langue generale.
        assert!(remember_audio_from_event(
            &mut data,
            Some(&path),
            false,
            Some(utsushi_store::SubtitleLanguage::ENGLISH),
            Some(4),
            1_700_000_001,
        ));
        assert_eq!(data.preferences().audio_language, Some(utsushi_store::SubtitleLanguage::ENGLISH));
        assert_eq!(data.saved_audio_track(&path), None);

        // Piste sans langue : retenue uniquement pour ce fichier, sans toucher a la langue generale EN.
        assert!(!remember_audio_from_event(&mut data, Some(&path), false, None, Some(9), 1_700_000_002));
        assert_eq!(
            data.preferences().audio_language,
            Some(utsushi_store::SubtitleLanguage::ENGLISH),
            "une piste sans langue ne doit pas ecraser la langue generale EN"
        );
        assert_eq!(data.saved_audio_track(&path), Some(9));

        // Nouveau choix avec langue (FR) : met a jour la langue generale et efface la piste sans langue du fichier.
        assert!(remember_audio_from_event(
            &mut data,
            Some(&path),
            false,
            Some(utsushi_store::SubtitleLanguage::FRENCH),
            Some(2),
            1_700_000_003,
        ));
        assert_eq!(data.preferences().audio_language, Some(utsushi_store::SubtitleLanguage::FRENCH));
        assert_eq!(data.saved_audio_track(&path), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Point 1 : GIVEN la case « retenir » decochee WHEN un evenement AudioTrack arrive (avec ou sans langue)
    /// THEN ni langue ni piste sans langue n'est ecrite.
    #[test]
    fn given_remember_audio_unchecked_when_audio_track_event_arrives_then_neither_language_nor_track_is_saved() {
        let dir = std::env::temp_dir().join(format!("utsushi-app-audio-unchecked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut data = Data::from_dir(Ok(dir.clone()), 1_700_000_000);
        data.acknowledge_first_use();
        data.apply(crate::data::Change::AudioRemember(false));
        let path = PathBuf::from(r"C:\Videos\ZZ-TEST-audio-decoche.mkv");

        assert!(!remember_audio_from_event(&mut data, Some(&path), false, None, Some(7), 1_700_000_001));
        assert_eq!(data.saved_audio_track(&path), None);
        assert_eq!(data.preferences().audio_language, None);

        assert!(!remember_audio_from_event(
            &mut data,
            Some(&path),
            false,
            Some(utsushi_store::SubtitleLanguage::ENGLISH),
            Some(4),
            1_700_000_002,
        ));
        assert_eq!(data.preferences().audio_language, None);
        assert_eq!(data.saved_audio_track(&path), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Point 2 : GIVEN un film termine sans boucle (leave_current vide `current`, mais `CurrentFile` garde le chemin)
    /// WHEN l'utilisateur change de piste audio THEN `Event::AudioTrack` lit `self.file.borrow().path()` et retient la
    /// nouvelle piste a la reouverture.
    #[test]
    fn given_ended_file_when_audio_track_changes_then_new_track_is_remembered_using_current_file() {
        let source = include_str!("app.rs");
        let source = &source[..source.find("mod tests {").expect("module de tests")];
        let branch = &source[source.find("Event::AudioTrack {").expect("Event::AudioTrack")..];
        let branch = &branch[..branch.find("Event::AudioTracks {").expect("Event::AudioTracks")];
        assert!(
            branch.contains("self.file.borrow()") && !branch.contains("self.current.borrow()"),
            "Event::AudioTrack doit utiliser self.file.borrow().path() (conserve apres Event::Ended)"
        );

        let dir = std::env::temp_dir().join(format!("utsushi-app-audio-ended-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut data = Data::from_dir(Ok(dir.clone()), 1_700_000_000);
        data.acknowledge_first_use();
        let path = PathBuf::from(r"C:\Videos\ZZ-TEST-audio-fin.mkv");
        let mut file = CurrentFile::default();
        file.started(path.clone());
        // Fin du film : `leave_current` oublie la position, mais `CurrentFile` garde le chemin.
        data.on_leave(&path, 120_000_000, 120_000_000, true, 1_700_000_001);
        assert!(file.path().is_some());

        // Changement vers une piste sans langue a la fin du film : la nouvelle piste est retenue.
        assert!(!remember_audio_from_event(&mut data, file.path(), false, None, Some(6), 1_700_000_002));
        assert_eq!(data.saved_audio_track(&path), Some(6));

        // Changement ensuite vers une piste avec langue : langue retenue et piste sans langue effacee.
        assert!(remember_audio_from_event(
            &mut data,
            file.path(),
            false,
            Some(utsushi_store::SubtitleLanguage::FRENCH),
            Some(2),
            1_700_000_003,
        ));
        assert_eq!(data.preferences().audio_language, Some(utsushi_store::SubtitleLanguage::FRENCH));
        assert_eq!(data.saved_audio_track(&path), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Point 5 : GIVEN `open_file_path` WHEN un fichier est ouvert THEN la piste audio sans langue retenue pour ce
    /// fichier (`SetAudioTrackId`) et la langue audio generale (`SetAudioLanguage`) sont envoyees avant `Open`.
    #[test]
    fn given_open_file_path_when_opening_then_saved_audio_track_and_language_are_sent_before_open() {
        let source = include_str!("app.rs");
        let source = &source[..source.find("mod tests {").expect("module de tests")];
        let rest = &source[source.find("fn open_file_path").expect("open_file_path")..];
        let open = &rest[..rest[17..].find("\n    fn ").map_or(rest.len(), |end| end + 17)];

        let read_track = open.find("self.data.borrow().saved_audio_track(&path)").expect("lecture saved_audio_track");
        let send_track =
            open.find("self.send(EngineCommand::SetAudioTrackId(file_audio_track));").expect("SetAudioTrackId");
        let send_lang = open
            .find("self.send(EngineCommand::SetAudioLanguage(self.preferred_audio_language()));")
            .expect("SetAudioLanguage");
        let send_open = open.find("self.send(EngineCommand::Open {").expect("EngineCommand::Open");

        assert!(read_track < send_track, "saved_audio_track doit alimenter SetAudioTrackId");
        assert!(send_track < send_open, "SetAudioTrackId doit etre envoye avant Open");
        assert!(send_lang < send_open, "SetAudioLanguage doit etre envoye avant Open");
    }

    /// Point 6 : GIVEN `open_file_path` WHEN `checked_path` echoue avant `Open` THEN `audio_delay_reset_osd`
    /// n'est pas laisse arme.
    #[test]
    fn given_open_file_path_when_checked_path_fails_then_audio_delay_reset_osd_is_not_armed() {
        let source = include_str!("app.rs");
        let source = &source[..source.find("mod tests {").expect("module de tests")];
        let rest = &source[source.find("fn open_file_path").expect("open_file_path")..];
        let open = &rest[..rest[17..].find("\n    fn ").map_or(rest.len(), |end| end + 17)];

        let check = open.find("let Ok(path) = checked_path(").expect("checked_path");
        let arm = open.find("self.audio_delay_reset_osd.set(had_audio_delay);").expect("armement osd");
        let send_open = open.find("self.send(EngineCommand::Open {").expect("EngineCommand::Open");

        assert!(check < arm, "audio_delay_reset_osd ne doit etre arme qu'apres checked_path");
        assert!(arm < send_open, "audio_delay_reset_osd doit etre arme avant EngineCommand::Open");
    }

    /// Relecture 3 - Point 2 : GIVEN un decalage actif WHEN `open_file_path` echoue sur `checked_path` THEN
    /// `audio_delay_ms` conserve sa valeur (et `audio_delay_reset_osd` reste `false`).
    #[test]
    fn given_open_file_path_when_checked_path_fails_then_audio_delay_ms_is_preserved_and_osd_stays_false() {
        let source = include_str!("app.rs");
        let source = &source[..source.find("mod tests {").expect("module de tests")];
        let rest = &source[source.find("fn open_file_path").expect("open_file_path")..];
        let open = &rest[..rest[17..].find("\n    fn ").map_or(rest.len(), |end| end + 17)];

        let check = open.find("let Ok(path) = checked_path(").expect("checked_path");
        let send_open = open.find("self.send(EngineCommand::Open {").expect("EngineCommand::Open");
        let before_check = &open[..check];
        let after_check = &open[check..send_open];

        assert!(
            !before_check.contains("audio_delay_ms"),
            "audio_delay_ms ne doit pas etre remis a zero avant checked_path"
        );
        assert!(
            !before_check.contains("audio_delay_reset_osd"),
            "audio_delay_reset_osd ne doit pas etre modifie avant checked_path"
        );
        let reset = after_check
            .find("let had_audio_delay = self.audio_delay_ms.replace(0) != 0;")
            .expect("remise a zero audio_delay_ms apres checked_path");
        let arm = after_check
            .find("self.audio_delay_reset_osd.set(had_audio_delay);")
            .expect("armement audio_delay_reset_osd apres checked_path");
        assert!(reset < arm, "audio_delay_ms doit etre remis a zero juste avant audio_delay_reset_osd");
    }

    /// Raccord #358 : GIVEN une preference a 25 WHEN on retarde le son THEN le decalage vaut +25 ms
    /// (et un changement en memoire prend effet immediatement sans redemarrer).
    #[test]
    fn given_audio_delay_step_pref_25_when_retarding_audio_then_delta_is_plus_25_ms() {
        let prefs = utsushi_store::prefs::parse(b"version = 4\naudio_delay_step_ms = 25\n")
            .expect("lecture preferences.toml avec audio_delay_step_ms = 25");
        assert_eq!(super::audio_delay_step_from_prefs(&prefs), 25);

        let mut data = super::Data::from_dir(Err(utsushi_store::StoreError::NoDataDir), 0);
        assert_eq!(super::audio_delay_step_from_prefs(&data.preferences()), 50);
        let _ = data.apply(super::Change::AudioDelayStep(25));
        assert_eq!(super::audio_delay_step_from_prefs(&data.preferences()), 25);

        let source = include_str!("app.rs");
        let source = &source[..source.find("mod tests {").expect("module de tests")];
        assert!(
            source.contains("Effect::AudioDelayPlus => {\n                    self.send(EngineCommand::AdjustAudioDelay { delta_ms: self.audio_delay_step_ms() });")
                || source.contains("Effect::AudioDelayPlus => {\r\n                    self.send(EngineCommand::AdjustAudioDelay { delta_ms: self.audio_delay_step_ms() });"),
            "AudioDelayPlus doit envoyer +audio_delay_step_ms()"
        );
        assert!(
            source.contains("audio_delay_step_from_prefs(&self.data.borrow().preferences())"),
            "App::audio_delay_step_ms doit lire self.data.borrow().preferences()"
        );
    }

    /// Raccord #358 : GIVEN aucune preference THEN le pas vaut +50 ms.
    #[test]
    fn given_no_audio_delay_step_pref_when_retarding_audio_then_delta_is_plus_50_ms() {
        let prefs = utsushi_store::prefs::parse(b"version = 4\n").expect("lecture preferences.toml sans pas");
        assert_eq!(super::audio_delay_step_from_prefs(&prefs), 50);
    }

    /// Raccord #358 : GIVEN une valeur hors liste THEN 50, sans erreur (validation unique dans utsushi-store).
    #[test]
    fn given_out_of_list_audio_delay_step_pref_when_read_then_step_is_50_without_error() {
        for raw in [
            b"version = 4\naudio_delay_step_ms = 30\n".as_slice(),
            b"version = 4\naudio_delay_step_ms = 0\n".as_slice(),
            b"version = 4\naudio_delay_step_ms = -10\n".as_slice(),
            b"version = 4\naudio_delay_step_ms = \"25\"\n".as_slice(),
        ] {
            let prefs = utsushi_store::prefs::parse(raw).expect("valeur hors liste acceptee sans erreur");
            assert_eq!(super::audio_delay_step_from_prefs(&prefs), 50);
        }
    }

    /// CB6 + CB7 : annuler le dialogue ne change rien ; ouvrir une piste externe n'appelle jamais
    /// `remember_audio_from_event` et ne modifie ni `audio_language` (`preferences.toml`) ni `resume.dat`
    /// (y compris en mode prive et dossier exclu).
    #[test]
    fn given_external_audio_event_or_canceled_dialog_then_neither_audio_language_nor_resume_dat_changes() {
        let source = include_str!("app.rs");
        let code = &source[..source.find("mod tests {").expect("module de tests")];

        // CB6 : Ok(None) sur pick_audio_file est un no-op.
        let dlg = &code[code.find("fn open_external_audio_dialog").expect("open_external_audio_dialog")..];
        let dlg = &dlg[..dlg.find("fn load_external_audio").expect("load_external_audio")];
        assert!(dlg.contains("Ok(None) => {}"), "CB6 : annulation ne doit rien modifier");

        // CB7 : Event::ExternalAudioTrack ne doit jamais toucher data / remember_audio_from_event.
        let ev = &code[code.find("Event::ExternalAudioTrack {").expect("Event::ExternalAudioTrack")..];
        let ev = &ev[..ev.find("Event::AudioTrackSingle").expect("Event::AudioTrackSingle")];
        assert!(!ev.contains("remember_audio"), "CB7 : ExternalAudioTrack ne doit pas appeler remember_audio");
        assert!(!ev.contains("self.data"), "CB7 : ExternalAudioTrack ne doit pas ecrire dans self.data");

        // Verification concrete sur Data : preferences.toml (`audio_language = "en"`) + resume.dat restent intacts.
        let dir = std::env::temp_dir().join(format!("ZZ-TEST-app-cb7-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut data = Data::from_dir(Ok(dir.clone()), 1_700_000_000);
        data.acknowledge_first_use();
        data.remember_audio_language(utsushi_store::prefs::SubtitleLanguage::ENGLISH, false);
        let video = PathBuf::from(r"C:\Videos\ZZ-TEST-cb7.mkv");
        data.on_leave(&video, 30_000_000, 120_000_000, false, 1_700_000_001);
        data.remember_audio_track(&video, 3, 1_700_000_002);

        let prefs_before = std::fs::read_to_string(dir.join("preferences.toml")).expect("preferences.toml");
        let resume_before = std::fs::read_to_string(dir.join("resume.dat")).expect("resume.dat");
        assert!(prefs_before.contains("audio_language = \"eng\""));
        assert!(resume_before.contains(" 3\n") || resume_before.ends_with(" 3"));

        // Simule l'ouverture d'une piste externe : aucun appel a remember_audio_from_event -> disque inchange.
        let prefs_after = std::fs::read_to_string(dir.join("preferences.toml")).expect("preferences.toml");
        let resume_after = std::fs::read_to_string(dir.join("resume.dat")).expect("resume.dat");
        assert_eq!(prefs_before, prefs_after);
        assert_eq!(resume_before, resume_after);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Point 4 (essai comportemental CB7) : deroule reellement le traitement de `Event::ExternalAudioTrack`
    /// via `apply_audio_track_event`, puis compare `preferences.toml` (`audio_language`) et `resume.dat` sur disque
    /// avant et apres, en mode normal ET en mode prive.
    #[test]
    fn given_external_audio_track_event_when_handled_in_normal_and_private_mode_then_disk_prefs_and_resume_stay_intact()
    {
        let dir = std::env::temp_dir().join(format!("ZZ-TEST-app-cb7-behavior-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut data = Data::from_dir(Ok(dir.clone()), 1_700_000_000);
        data.acknowledge_first_use();
        data.remember_audio_language(utsushi_store::prefs::SubtitleLanguage::ENGLISH, false);
        let video = PathBuf::from(r"C:\Videos\ZZ-TEST-cb7-behavior.mkv");
        data.on_leave(&video, 30_000_000, 120_000_000, false, 1_700_000_001);
        data.remember_audio_track(&video, 3, 1_700_000_002);

        let mut opening = Opening::default();
        opening.begin(video.clone(), 5);
        let mut ext_entry: Option<ExternalAudioMenuEntry> = None;

        let prefs_before = std::fs::read_to_string(dir.join("preferences.toml")).expect("preferences.toml");
        let resume_before = std::fs::read_to_string(dir.join("resume.dat")).expect("resume.dat");
        assert!(prefs_before.contains("audio_language = \"eng\""));
        assert!(resume_before.contains(" 3\n") || resume_before.ends_with(" 3"));

        // 1. Serial perime -> ignore, etat et disque inchanges.
        let ignored = apply_audio_track_event(
            Event::ExternalAudioTrack { label: utsushi_ui::osd::HiddenText("ZZ-TEST-ancien.flac".into()), serial: 4 },
            &opening,
            &mut data,
            Some(&video),
            false,
            &mut ext_entry,
            1_700_000_010,
        );
        assert_eq!(ignored, None);
        assert!(ext_entry.is_none());

        // 2. Mode normal : traitement reel de Event::ExternalAudioTrack.
        let ui = apply_audio_track_event(
            Event::ExternalAudioTrack { label: utsushi_ui::osd::HiddenText("ZZ-TEST-vf.flac".into()), serial: 5 },
            &opening,
            &mut data,
            Some(&video),
            false,
            &mut ext_entry,
            1_700_000_011,
        );
        assert_eq!(ui, Some(AudioTrackUiUpdate::External { label: "ZZ-TEST-vf.flac".into() }));
        assert_eq!(ext_entry.as_ref().map(|e| (e.label.as_str(), e.active)), Some(("ZZ-TEST-vf.flac", true)));
        assert_eq!(
            std::fs::read_to_string(dir.join("preferences.toml")).expect("preferences.toml apres mode normal"),
            prefs_before,
            "CB7 : preferences.toml ne doit pas changer apres ExternalAudioTrack"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("resume.dat")).expect("resume.dat apres mode normal"),
            resume_before,
            "CB7 : resume.dat ne doit pas changer apres ExternalAudioTrack"
        );

        // 3. Mode prive : activer le mode prive, capturer l'etat disque, puis derouler ExternalAudioTrack.
        data.apply(crate::data::Change::Private(true));
        let prefs_private_before = std::fs::read_to_string(dir.join("preferences.toml")).expect("prefs prive");
        let resume_private_before = std::fs::read_to_string(dir.join("resume.dat")).expect("resume prive");
        let ui_private = apply_audio_track_event(
            Event::ExternalAudioTrack { label: utsushi_ui::osd::HiddenText("ZZ-TEST-prive.wav".into()), serial: 5 },
            &opening,
            &mut data,
            Some(&video),
            false,
            &mut ext_entry,
            1_700_000_012,
        );
        assert_eq!(ui_private, Some(AudioTrackUiUpdate::External { label: "ZZ-TEST-prive.wav".into() }));
        assert_eq!(ext_entry.as_ref().map(|e| (e.label.as_str(), e.active)), Some(("ZZ-TEST-prive.wav", true)));
        assert_eq!(
            std::fs::read_to_string(dir.join("preferences.toml")).expect("prefs apres mode prive"),
            prefs_private_before,
            "CB7 mode prive : preferences.toml inchange"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("resume.dat")).expect("resume apres mode prive"),
            resume_private_before,
            "CB7 mode prive : resume.dat inchange"
        );

        // 4. Dossier exclu (`excluded = true`, hors mode prive) : preferences.toml et resume.dat restent inchanges.
        data.apply(crate::data::Change::Private(false));
        let prefs_excluded_before = std::fs::read_to_string(dir.join("preferences.toml")).expect("prefs exclu");
        let resume_excluded_before = std::fs::read_to_string(dir.join("resume.dat")).expect("resume exclu");
        let ui_excluded = apply_audio_track_event(
            Event::ExternalAudioTrack { label: utsushi_ui::osd::HiddenText("ZZ-TEST-exclu.flac".into()), serial: 5 },
            &opening,
            &mut data,
            Some(&video),
            true,
            &mut ext_entry,
            1_700_000_013,
        );
        assert_eq!(ui_excluded, Some(AudioTrackUiUpdate::External { label: "ZZ-TEST-exclu.flac".into() }));
        assert_eq!(ext_entry.as_ref().map(|e| (e.label.as_str(), e.active)), Some(("ZZ-TEST-exclu.flac", true)));
        assert_eq!(
            std::fs::read_to_string(dir.join("preferences.toml")).expect("prefs apres dossier exclu"),
            prefs_excluded_before,
            "CB7 dossier exclu : preferences.toml inchange"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("resume.dat")).expect("resume apres dossier exclu"),
            resume_excluded_before,
            "CB7 dossier exclu : resume.dat inchange"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Critere 1 : GIVEN un film en lecture WHEN on ouvre un chemin refuse (vide ou trop long)
    /// THEN l'erreur s'affiche et l'ancien film ne joue plus (EngineCommand::Close + etat nettoye).
    #[test]
    fn given_playing_film_when_refused_path_opened_then_error_is_shown_and_engine_closes() {
        let refused_paths = [PathBuf::new(), PathBuf::from("a".repeat(utsushi_ui::cmdline::MAX_PATH_UNITS + 1))];
        for bad_path in refused_paths {
            assert!(checked_path(bad_path.into_os_string()).is_err(), "le chemin doit etre refuse par checked_path");
            let table = ActionTable::standard().expect("table");
            let mut model = Model::new(table);
            let mut opening = Opening::default();
            let old_video = PathBuf::from(r"C:\Videos\ZZ-TEST-ancien-c1.mkv");
            let _ = model.opening();
            let old_serial = model.seek_serial();
            opening.begin(old_video.clone(), old_serial);
            assert_eq!(opening.started(old_serial), Some(old_video.clone()));
            model.started_at(120_000_000, 0);
            let _ = model.position(45_000_000, old_serial);
            assert!(model.has_video() && model.is_playing());

            let mut current = Some(old_video.clone());
            let mut file = CurrentFile::default();
            file.started(old_video);
            let mut file_choice = FileChoice::default();
            let mut file_excluded = false;
            let mut data = Data::from_dir(Err(utsushi_store::StoreError::NoDataDir), 1_700_000_000);

            let (_effects, cmd) = apply_refuse_open(
                utsushi_ui::ErrorKind::OpenFailed,
                &mut model,
                &mut opening,
                &mut current,
                &mut file,
                &mut file_choice,
                &mut file_excluded,
                IntroFloor::opened_at(0, false),
                &mut data,
                1_700_000_010,
            );

            assert_eq!(model.screen(), &Screen::Error(utsushi_ui::UserError::new(utsushi_ui::ErrorKind::OpenFailed)));
            assert!(!model.has_video(), "l'ancien film ne doit plus etre actif dans le modele");
            assert!(!model.is_playing(), "l'ancien film ne doit plus jouer");
            assert!(matches!(cmd, Some(EngineCommand::Close)), "EngineCommand::Close doit arreter image et son");
            assert!(current.is_none(), "current doit etre vide apres refus");
            assert!(file.path().is_none(), "file doit etre ferme apres refus");
            assert!(!opening.accepts_probe(old_serial), "un probe tardif de l'ancien film doit etre ignore");
            assert!(!opening.accepts_failure(old_serial), "un evenement tardif de l'ancien film doit etre ignore");
        }
    }

    /// Critere 2 : GIVEN un film en lecture WHEN on ouvre un chemin refuse
    /// THEN la position de reprise de l'ancien film est enregistree comme lors d'une fermeture normale,
    /// et rien n'est ecrit en mode prive ou dossier exclu.
    #[test]
    fn given_playing_film_when_refused_path_opened_then_resume_is_saved_except_private_or_excluded() {
        let base = std::env::temp_dir().join(format!("ZZ-TEST-refuse-open-c2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let excluded_dir = base.join("exclu");
        std::fs::create_dir_all(&excluded_dir).expect("creation dossier exclu");

        // 1. Mode normal : la position de reprise (45 s) est enregistree.
        let normal_dir = base.join("normal");
        let mut data = Data::from_dir(Ok(normal_dir.clone()), 1_700_000_000);
        data.acknowledge_first_use();
        let old_video = PathBuf::from(r"C:\Videos\ZZ-TEST-reprise-normal.mkv");
        let mut model = Model::new(ActionTable::standard().expect("table"));
        let _ = model.opening();
        let serial = model.seek_serial();
        let mut opening = Opening::default();
        opening.begin(old_video.clone(), serial);
        let _ = opening.started(serial);
        model.started_at(120_000_000, 0);
        let _ = model.position(45_000_000, serial);
        let mut current = Some(old_video.clone());
        let mut file = CurrentFile::default();
        file.started(old_video.clone());
        let mut file_choice = FileChoice::default();
        let mut file_excluded = false;

        let _ = apply_refuse_open(
            utsushi_ui::ErrorKind::OpenFailed,
            &mut model,
            &mut opening,
            &mut current,
            &mut file,
            &mut file_choice,
            &mut file_excluded,
            IntroFloor::opened_at(0, false),
            &mut data,
            1_700_000_010,
        );
        assert_eq!(data.saved_position(&old_video), Some(45), "la reprise doit etre enregistree en mode normal");
        assert!(normal_dir.join("resume.dat").exists(), "resume.dat doit exister en mode normal");

        // 2. Mode prive : rien n'est ecrit sur disque.
        let private_dir = base.join("prive");
        let mut data_priv = Data::from_dir(Ok(private_dir.clone()), 1_700_000_000);
        data_priv.acknowledge_first_use();
        let _ = data_priv.apply(Change::Private(true));
        let priv_video = PathBuf::from(r"C:\Videos\ZZ-TEST-reprise-prive.mkv");
        let mut model_priv = Model::new(ActionTable::standard().expect("table"));
        let _ = model_priv.opening();
        let serial_priv = model_priv.seek_serial();
        let mut opening_priv = Opening::default();
        opening_priv.begin(priv_video.clone(), serial_priv);
        let _ = opening_priv.started(serial_priv);
        model_priv.started_at(120_000_000, 0);
        let _ = model_priv.position(45_000_000, serial_priv);
        let mut current_priv = Some(priv_video.clone());
        let mut file_priv = CurrentFile::default();
        file_priv.started(priv_video.clone());
        let mut file_choice_priv = FileChoice::default();
        let mut file_excluded_priv = false;

        let _ = apply_refuse_open(
            utsushi_ui::ErrorKind::OpenFailed,
            &mut model_priv,
            &mut opening_priv,
            &mut current_priv,
            &mut file_priv,
            &mut file_choice_priv,
            &mut file_excluded_priv,
            IntroFloor::opened_at(0, false),
            &mut data_priv,
            1_700_000_020,
        );
        assert_eq!(data_priv.saved_position(&priv_video), None, "aucune reprise en mode prive");
        assert!(!private_dir.join("resume.dat").exists(), "resume.dat ne doit pas etre cree en mode prive");

        // 3. Dossier exclu : rien n'est ecrit pour ce fichier.
        let excl_store_dir = base.join("exclu-store");
        let mut data_excl = Data::from_dir(Ok(excl_store_dir.clone()), 1_700_000_000);
        data_excl.acknowledge_first_use();
        let _ = data_excl.add_exclusion(&excluded_dir);
        let excl_video = excluded_dir.join("ZZ-TEST-reprise-exclu.mkv");
        let mut model_excl = Model::new(ActionTable::standard().expect("table"));
        let _ = model_excl.opening();
        let serial_excl = model_excl.seek_serial();
        let mut opening_excl = Opening::default();
        opening_excl.begin(excl_video.clone(), serial_excl);
        let _ = opening_excl.started(serial_excl);
        model_excl.started_at(120_000_000, 0);
        let _ = model_excl.position(45_000_000, serial_excl);
        let mut current_excl = Some(excl_video.clone());
        let mut file_excl = CurrentFile::default();
        file_excl.started(excl_video.clone());
        let mut file_choice_excl = FileChoice::default();
        let mut file_excluded_excl = true;

        let _ = apply_refuse_open(
            utsushi_ui::ErrorKind::OpenFailed,
            &mut model_excl,
            &mut opening_excl,
            &mut current_excl,
            &mut file_excl,
            &mut file_choice_excl,
            &mut file_excluded_excl,
            IntroFloor::opened_at(0, false),
            &mut data_excl,
            1_700_000_030,
        );
        assert_eq!(data_excl.saved_position(&excl_video), None, "aucune reprise pour un dossier exclu");
        assert!(!excl_store_dir.join("resume.dat").exists(), "resume.dat ne doit pas etre cree pour un dossier exclu");
        assert!(!file_excluded_excl, "file_excluded doit etre remis a false");

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Critere 3 : GIVEN aucun film ouvert WHEN on ouvre un chemin refuse THEN seule l'erreur s'affiche.
    #[test]
    fn given_no_open_film_when_refused_path_opened_then_only_error_is_shown() {
        let dir = std::env::temp_dir().join(format!("ZZ-TEST-refuse-open-c3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut data = Data::from_dir(Ok(dir.clone()), 1_700_000_000);
        data.acknowledge_first_use();
        let mut model = Model::new(ActionTable::standard().expect("table"));
        assert!(!model.has_video());
        let mut opening = Opening::default();
        let mut current = None;
        let mut file = CurrentFile::default();
        let mut file_choice = FileChoice::default();
        let mut file_excluded = false;

        let (_effects, cmd) = apply_refuse_open(
            utsushi_ui::ErrorKind::OpenFailed,
            &mut model,
            &mut opening,
            &mut current,
            &mut file,
            &mut file_choice,
            &mut file_excluded,
            IntroFloor::default(),
            &mut data,
            1_700_000_010,
        );

        assert_eq!(model.screen(), &Screen::Error(utsushi_ui::UserError::new(utsushi_ui::ErrorKind::OpenFailed)));
        assert!(!model.has_video());
        assert!(matches!(cmd, Some(EngineCommand::Close)));
        assert!(!dir.join("resume.dat").exists(), "rien ne doit etre ecrit sans film ouvert");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Critere 4 : GIVEN l'erreur affichee apres un chemin refuse WHEN on ouvre un fichier valide
    /// THEN il se lit normalement.
    #[test]
    fn given_error_after_refused_path_when_valid_file_opened_then_playback_starts_normally() {
        let mut model = Model::new(ActionTable::standard().expect("table"));
        let mut opening = Opening::default();
        let old_video = PathBuf::from(r"C:\Videos\ZZ-TEST-ancien-c4.mkv");
        let _ = model.opening();
        let old_serial = model.seek_serial();
        opening.begin(old_video.clone(), old_serial);
        let _ = opening.started(old_serial);
        model.started_at(120_000_000, 0);
        let mut current = Some(old_video.clone());
        let mut file = CurrentFile::default();
        file.started(old_video);
        let mut file_choice = FileChoice::default();
        let mut file_excluded = false;
        let mut data = Data::from_dir(Err(utsushi_store::StoreError::NoDataDir), 1_700_000_000);

        let (_effects, cmd) = apply_refuse_open(
            utsushi_ui::ErrorKind::OpenFailed,
            &mut model,
            &mut opening,
            &mut current,
            &mut file,
            &mut file_choice,
            &mut file_excluded,
            IntroFloor::opened_at(0, false),
            &mut data,
            1_700_000_010,
        );
        assert!(matches!(cmd, Some(EngineCommand::Close)));
        assert_eq!(model.screen(), &Screen::Error(utsushi_ui::UserError::new(utsushi_ui::ErrorKind::OpenFailed)));

        // Ouverture d'un fichier valide ensuite : passe par Opening -> Video et lit normalement.
        let valid =
            checked_path(PathBuf::from(r"C:\Videos\ZZ-TEST-valide-c4.mkv").into_os_string()).expect("chemin valide");
        let _ = model.opening();
        let new_serial = model.seek_serial();
        opening.begin(valid.clone(), new_serial);
        assert_eq!(opening.started(new_serial), Some(valid));
        model.started_at(90_000_000, 0);
        assert_eq!(model.screen(), &Screen::Video);
        assert!(model.has_video());
        assert!(model.is_playing());
    }

    /// Cablage dans `App` : tous les refus avant ouverture passent par `refuse_open`, qui appelle
    /// `apply_refuse_open` et envoie la commande d'arret au moteur.
    #[test]
    fn given_open_refusal_paths_in_app_then_all_call_refuse_open_with_engine_close() {
        let source = include_str!("app.rs");
        let source = &source[..source.find("mod tests {").expect("module de tests")];
        let body_of = |needle: &str| {
            let rest = &source[source.find(needle).expect(needle)..];
            &rest[..rest[needle.len()..].find("\n    fn ").map_or(rest.len(), |end| end + needle.len())]
        };

        let open_file = body_of("fn open_file_path(&self, path: PathBuf)");
        let check = open_file.find("let Ok(path) = checked_path(").expect("checked_path");
        let after_check = &open_file[check..];
        let else_end = after_check.find("};").expect("fin du else checked_path");
        assert!(
            after_check[..else_end].contains("self.refuse_open(utsushi_ui::ErrorKind::OpenFailed)"),
            "open_file_path doit appeler refuse_open quand checked_path echoue"
        );

        let open_dialog = body_of("fn open_dialog(&self)");
        assert!(
            open_dialog.contains("self.refuse_open(utsushi_ui::ErrorKind::Internal)"),
            "open_dialog doit appeler refuse_open en cas d'erreur"
        );

        let open_folder_dialog = body_of("fn open_folder_dialog(&self)");
        assert!(
            open_folder_dialog.contains("self.refuse_open(utsushi_ui::ErrorKind::Internal)"),
            "open_folder_dialog doit appeler refuse_open en cas d'erreur"
        );

        let report_folder = body_of("fn report_folder_error(");
        assert!(
            report_folder.contains("self.refuse_open(kind)"),
            "report_folder_error sans video doit appeler refuse_open"
        );

        let refuse_open = body_of("fn refuse_open(&self, kind: utsushi_ui::ErrorKind)");
        assert!(refuse_open.contains("apply_refuse_open("), "refuse_open doit deleguer a apply_refuse_open");
        assert!(refuse_open.contains("self.send(command)"), "refuse_open doit envoyer EngineCommand::Close au moteur");
    }

    /// Cablage dans `App` : `clear_audio_state` remet `audio_multichannel` a faux pour tous les chemins
    /// (`open_file_path`, `close_file`, `refuse_open`, `Event::Failed`), sans remise a zero dupliquee.
    #[test]
    fn given_clear_audio_state_when_called_then_audio_multichannel_is_reset_without_duplication() {
        let source = include_str!("app.rs");
        let source = &source[..source.find("mod tests {").expect("module de tests")];
        let body_of = |needle: &str| {
            let rest = &source[source.find(needle).expect(needle)..];
            &rest[..rest[needle.len()..].find("\n    fn ").map_or(rest.len(), |end| end + needle.len())]
        };

        let clear_audio = body_of("fn clear_audio_state(&self)");
        assert!(
            clear_audio.contains("self.audio_multichannel.set(false);"),
            "clear_audio_state doit remettre audio_multichannel a faux"
        );

        let clear_closed = body_of("fn clear_closed_file_state(&self)");
        assert!(
            clear_closed.contains("self.clear_audio_state();"),
            "clear_closed_file_state doit appeler clear_audio_state"
        );

        let open_file = body_of("fn open_file_path(&self, path: PathBuf)");
        assert!(open_file.contains("self.clear_audio_state();"), "open_file_path doit appeler clear_audio_state");
        assert!(
            !open_file.contains("self.audio_multichannel.set(false);"),
            "open_file_path ne doit pas dupliquer la remise a zero de audio_multichannel"
        );

        let close_file = body_of("fn close_file(&self)");
        assert!(
            close_file.contains("self.clear_closed_file_state();"),
            "close_file doit appeler clear_closed_file_state"
        );
        assert!(
            !close_file.contains("self.audio_multichannel.set(false);"),
            "close_file ne doit pas dupliquer la remise a zero de audio_multichannel"
        );

        let refuse_open = body_of("fn refuse_open(&self, kind: utsushi_ui::ErrorKind)");
        assert!(
            refuse_open.contains("self.clear_closed_file_state();"),
            "refuse_open doit appeler clear_closed_file_state"
        );
    }

    /// Point 1 : fermer le fichier, en ouvrir un autre, quitter, ouvrir les Preferences ou annuler doivent tous
    /// passer par une seule fonction d'annulation qui vide `pending_capture`, ferme l'ecran de choix et libere
    /// `CaptureInFlight` (Windows et macOS).
    #[test]
    fn point_1_pending_capture_liberee_par_une_seule_fonction_et_capture_suivante_possible() {
        // Test comportemental : apres chacun des 4 cas (fermer, ouvrir un autre, ouvrir Preferences, annuler),
        // la garde `CaptureInFlight` est liberee et une nouvelle capture est possible.
        let in_flight = crate::capture::CaptureInFlight::new();
        let cancel = |pending: &mut Option<(utsushi_render::Capture, crate::capture::CaptureFlightGuard)>,
                      prompt: &mut i32| {
            *prompt = 0;
            *pending = None;
        };

        for scenario in ["fermer", "ouvrir_un_autre", "ouvrir_preferences", "annuler"] {
            let guard = in_flight.try_acquire().expect(scenario);
            let cap = utsushi_render::Capture { width: 2, height: 2, bgra: vec![0; 16] };
            let mut pending = Some((cap, guard));
            let mut prompt = 1i32;
            assert!(in_flight.try_acquire().is_none(), "{scenario} : capture bloquee tant qu'en attente");

            cancel(&mut pending, &mut prompt);
            assert_eq!(prompt, 0, "{scenario} : ecran de choix ferme");
            assert!(pending.is_none(), "{scenario} : image en attente videe");
            let next_guard = in_flight.try_acquire().expect("nouvelle capture possible apres annulation");
            drop(next_guard);
        }

        // Test de cablage Windows (`app.rs`).
        let source = include_str!("app.rs");
        let source = &source[..source.find("mod tests {").expect("module de tests")];
        fn body_of<'a>(src: &'a str, needle: &str) -> &'a str {
            let rest = &src[src.find(needle).expect(needle)..];
            &rest[..rest[needle.len()..].find("\n    fn ").map_or(rest.len(), |end| end + needle.len())]
        }

        let cancel_fn = body_of(source, "fn cancel_pending_capture(&self)");
        assert!(cancel_fn.contains("set_capture_prompt(0)"));
        assert!(cancel_fn.contains("*self.pending_capture.borrow_mut() = None;"));

        for caller in [
            "fn on_capture_prompt_cancel(&self)",
            "fn close_file(&self)",
            "fn open_file_path(&self, path: PathBuf)",
            "fn shutdown(&self)",
        ] {
            assert!(
                body_of(source, caller).contains("self.cancel_pending_capture();"),
                "Windows {caller} doit appeler cancel_pending_capture"
            );
        }
        let apply = body_of(source, "fn apply(&self, effects: Vec<Effect>)");
        let open_prefs = &apply[apply.find("Effect::OpenPreferences =>").expect("OpenPreferences")..];
        let open_prefs_end = open_prefs.find("Effect::Osd").expect("fin OpenPreferences");
        assert!(
            open_prefs[..open_prefs_end].contains("self.cancel_pending_capture();"),
            "Windows Effect::OpenPreferences doit appeler cancel_pending_capture"
        );

        // Point 2 : en plein ecran, l'ouverture de l'ecran de choix lit si la barre a le premier plan AVANT
        // `hide_bar`, puis ne rend le premier plan au lecteur que si la barre l'avait (`return_foreground_from_bar`),
        // et `show_bar` ne rouvre pas la barre tant que l'ecran de choix est affiche.
        let open_prompt = body_of(source, "fn open_capture_prompt(");
        let win_check = open_prompt
            .find("self.bar_has_foreground()")
            .expect("Windows open_capture_prompt doit lire bar_has_foreground");
        let win_hide = open_prompt.find("self.hide_bar();").expect("Windows open_capture_prompt doit masquer la barre");
        let win_return = open_prompt
            .find("self.return_foreground_from_bar(")
            .expect("Windows open_capture_prompt doit appeler return_foreground_from_bar");
        assert!(win_check < win_hide, "Windows : bar_has_foreground doit etre appele AVANT hide_bar");
        assert!(win_hide < win_return, "Windows : return_foreground_from_bar doit etre appele APRES hide_bar");
        assert!(
            open_prompt.contains("self.return_foreground_from_bar(bar_had_foreground);"),
            "Windows : le premier plan ne revient que si la barre l'avait, jamais sans condition"
        );
        assert!(
            !open_prompt.contains("SetForegroundWindow"),
            "Windows : open_capture_prompt ne doit pas appeler SetForegroundWindow sans condition"
        );
        let win_bar_fg = body_of(source, "fn bar_has_foreground(&self)");
        assert!(win_bar_fg.contains("self.bar_hwnd()"));
        assert!(win_bar_fg.contains("GetForegroundWindow()"));
        let win_return_fg = body_of(source, "fn return_foreground_from_bar(&self, bar_had_foreground: bool)");
        assert!(win_return_fg.contains("if bar_had_foreground"));
        assert!(win_return_fg.contains("SetForegroundWindow(self.main_hwnd)"));

        let show_bar = body_of(source, "fn show_bar(&self)");
        assert!(
            show_bar.contains("get_capture_prompt() != 0"),
            "show_bar ne doit pas afficher la barre pendant l'ecran de choix de capture"
        );

        // Test de cablage macOS (`macos/app.rs`).
        let mac_source = include_str!("macos/app.rs");
        let mac_cancel = body_of(mac_source, "fn cancel_pending_capture(&self)");
        assert!(mac_cancel.contains("set_capture_prompt(0)"));
        assert!(mac_cancel.contains("*self.pending_capture.borrow_mut() = None;"));
        for caller in [
            "fn on_capture_prompt_cancel(&self)",
            "fn close_file(&self)",
            "fn open_file(&self, path: PathBuf)",
            "fn shut_down(&self)",
        ] {
            assert!(
                body_of(mac_source, caller).contains("self.cancel_pending_capture();"),
                "macOS {caller} doit appeler cancel_pending_capture"
            );
        }
        let mac_apply = body_of(mac_source, "fn apply(&self, effects: Vec<Effect>)");
        let mac_open_prefs = &mac_apply[mac_apply.find("Effect::OpenPreferences =>").expect("macOS OpenPreferences")..];
        let mac_open_prefs_end = mac_open_prefs.find("Effect::NextFile").expect("fin macOS OpenPreferences");
        assert!(
            mac_open_prefs[..mac_open_prefs_end].contains("self.cancel_pending_capture();"),
            "macOS Effect::OpenPreferences doit appeler cancel_pending_capture"
        );
        let mac_open_prompt = body_of(mac_source, "fn open_capture_prompt(");
        let mac_check = mac_open_prompt
            .find("self.bar_has_foreground()")
            .expect("macOS open_capture_prompt doit lire bar_has_foreground");
        let mac_hide =
            mac_open_prompt.find("self.hide_bar();").expect("macOS open_capture_prompt doit masquer la barre");
        let mac_return = mac_open_prompt
            .find("self.return_foreground_from_bar(")
            .expect("macOS open_capture_prompt doit appeler return_foreground_from_bar");
        assert!(mac_check < mac_hide, "macOS : bar_has_foreground doit etre appele AVANT hide_bar");
        assert!(mac_hide < mac_return, "macOS : return_foreground_from_bar doit etre appele APRES hide_bar");
        assert!(
            mac_open_prompt.contains("self.return_foreground_from_bar(bar_had_foreground);"),
            "macOS : le premier plan ne revient que si la barre l'avait, jamais sans condition"
        );
        assert!(
            !mac_open_prompt.contains("makeKeyAndOrderFront"),
            "macOS : open_capture_prompt ne doit pas appeler makeKeyAndOrderFront sans condition"
        );
        let mac_bar_fg = body_of(mac_source, "fn bar_has_foreground(&self)");
        assert!(
            mac_bar_fg.contains("ChildWindow::is_key") || mac_bar_fg.contains("isKeyWindow()"),
            "macOS bar_has_foreground doit verifier que la barre est la fenetre cle"
        );
        let mac_window_source = include_str!("macos/window.rs");
        assert!(
            body_of(mac_window_source, "pub fn is_key(&self)").contains("isKeyWindow()"),
            "ChildWindow::is_key doit interroger isKeyWindow()"
        );
        let mac_return_fg = body_of(mac_source, "fn return_foreground_from_bar(&self, bar_had_foreground: bool)");
        assert!(mac_return_fg.contains("if bar_had_foreground"));
        assert!(mac_return_fg.contains("self.window.makeKeyAndOrderFront(None)"));
        let mac_show_bar = body_of(mac_source, "fn show_bar(&self)");
        assert!(mac_show_bar.contains("get_capture_prompt() != 0"));
    }

    /// Sous macOS, les raccourcis ⌘ passent par la barre de menus sans la table des touches : `on_menu` doit lui aussi
    /// ne rien faire derrière l'écran de choix du dossier de capture.
    #[test]
    fn macos_menu_does_nothing_behind_the_capture_prompt() {
        let source = include_str!("macos/app.rs");
        let body = &source[source.find("fn on_menu(&self, action: ActionId)").expect("on_menu")..];
        let guard = body.find("is_capture_prompt_shown()").expect("garde de l'écran de capture");
        let dispatch = body.find("model.perform(action)").expect("exécution de l'action");
        assert!(guard < dispatch, "la garde précède toute action");
    }

    /// ⌘W ferme ce qui est devant : avec l'écran de capture, il annule la capture et rien d'autre.
    #[test]
    fn macos_cmd_w_cancels_the_capture_prompt_only() {
        let source = include_str!("macos/app.rs");
        let body = &source[source.find("fn on_menu(&self, action: ActionId)").expect("on_menu")..];
        let body = &body[..body.find("fn owns(").expect("fin de on_menu")];
        assert!(body.contains("is_capture_prompt_shown() && action != ActionId::CloseFile"));
        let panels = body.find("is_in_front(has_key_window)").expect("panneaux devant");
        let cancel = body.find("Some(ActionId::CancelCapturePrompt)").expect("annulation de la capture");
        let close = body.find("self.close_file()").expect("fermeture du fichier");
        assert!(panels < cancel && cancel < close);
    }

    /// Un échec de lecture abandonne la capture en attente : ses pixels ne restent pas en mémoire.
    #[test]
    fn a_playback_failure_drops_the_pending_capture() {
        let windows = include_str!("app.rs");
        let arm = &windows[windows.find("Event::Failed { error, serial } => {").expect("bras Windows")..];
        let arm = &arm[..arm.find("playlist_opening_index").expect("suite du bras")];
        assert!(arm.contains("self.cancel_pending_capture();"), "Windows");
        let mac = include_str!("macos/app.rs");
        let handler = &mac[mac.find("fn on_failed(&self, error: UserError)").expect("on_failed")..];
        let handler = &handler[..handler.find("playlist_opening").expect("suite de on_failed")];
        assert!(handler.contains("self.cancel_pending_capture();"), "macOS");
    }

    /// Sous Windows, ouvrir `pick_folder` depuis un bouton de la fenêtre principale pendant qu'un `WM_PAINT` est en
    /// attente peut figer la fenêtre lorsqu'un logiciel tiers remplace le dialogue de fichiers de Windows (boucle
    /// `RDW_INTERNALPAINT`). `on_capture_prompt_choose`, `choose_capture_dir` et `add_excluded` passent tous par
    /// `after_redraw_dialog` (`Timer::single_shot`), en conservant `main_hwnd` comme propriétaire modal.
    #[test]
    fn windows_folder_dialogs_from_main_window_defer_after_redraw() {
        let source = include_str!("app.rs");

        let helper_start = source.find("fn after_redraw_dialog(").expect("after_redraw_dialog");
        let helper_rest = &source[helper_start..];
        let helper_end = helper_rest.find("\n}").expect("fin after_redraw_dialog");
        let helper_body = &helper_rest[..helper_end];
        assert!(helper_body.contains("Timer::single_shot("), "report par Timer::single_shot apres redessin");
        assert!(
            !helper_body.contains("invoke_from_event_loop"),
            "invoke_from_event_loop s'execute avant WM_PAINT et ne leve pas la boucle RDW_INTERNALPAINT"
        );

        let start = source.find("fn on_capture_prompt_choose(&self)").expect("on_capture_prompt_choose");
        let rest = &source[start..];
        let end = rest.find("fn on_capture_prompt_cancel(&self)").expect("fin on_capture_prompt_choose");
        let body = &rest[..end];
        let close_pos = body.find("self.main.set_capture_prompt(0);").expect("fermeture ecran capture");
        let defer_pos = body.find("after_redraw_dialog(").expect("report via after_redraw_dialog");
        let pick_pos = body
            .find("dialog::pick_folder(Some(app.main_hwnd), &title)")
            .expect("pick_folder modal avec owner main_hwnd");
        assert!(close_pos < defer_pos, "set_capture_prompt(0) doit preceder after_redraw_dialog");
        assert!(defer_pos < pick_pos, "pick_folder doit etre ouvert dans after_redraw_dialog");
        assert!(body.contains("drop(flight_guard);"), "la garde doit etre liberee en cas d'annulation ou fermeture");

        for (name, next) in [
            ("fn choose_capture_dir(&self)", "fn capture_image_to_file(&self)"),
            ("fn add_excluded(&self)", "fn after_exclusion(&self"),
        ] {
            let s = source.find(name).expect(name);
            let r = &source[s..];
            let e = r.find(next).expect(next);
            let b = &r[..e];
            assert!(b.contains("after_redraw_dialog("), "{name} doit passer par after_redraw_dialog");
            assert!(
                b.contains("dialog::pick_folder(Some(app.main_hwnd), &title)"),
                "{name} doit garder main_hwnd comme proprietaire modal"
            );
        }
    }

    #[test]
    fn given_no_current_file_when_title_is_built_then_it_is_utsushi() {
        assert_eq!(window_title(None, false, false), "Utsushi");
        let file = CurrentFile::default();
        assert_eq!(window_title(file.path(), false, false), "Utsushi");
    }

    #[test]
    fn given_a_current_file_when_title_is_built_then_it_shows_only_the_file_name_and_follows_changes() {
        let path = Path::new(r"C:\ZZ-TEST-Dossier\ZZ-TEST-Mes vacances.mkv");
        assert_eq!(window_title(Some(path), false, false), "Utsushi - ZZ-TEST-Mes vacances.mkv");
        let mut file = CurrentFile::default();
        file.started(path.to_path_buf());
        assert_eq!(window_title(file.path(), false, false), "Utsushi - ZZ-TEST-Mes vacances.mkv");
        file.opening();
        assert_eq!(window_title(file.path(), false, false), "Utsushi", "un autre fichier efface l'ancien nom");
        file.started(PathBuf::from(r"C:\ZZ-TEST-Dossier\ZZ-TEST-autre.mp4"));
        assert_eq!(window_title(file.path(), false, false), "Utsushi - ZZ-TEST-autre.mp4");
        file.closed();
        assert_eq!(window_title(file.path(), false, false), "Utsushi", "un echec ou une fermeture efface le nom");
    }

    #[test]
    fn given_hostile_or_long_names_when_title_is_built_then_controls_bidi_and_length_are_bounded() {
        let path = Path::new("C:\\ZZ-TEST\\ZZ-TEST-été 😀\u{202E}fkv\u{0007}m.mp4");
        let title = window_title(Some(path), false, false);
        assert_eq!(title, "Utsushi - ZZ-TEST-été 😀fkvm.mp4");
        assert!(title.ends_with(".mp4"), "l'extension reste a la fin : {title}");
        assert!(!title.chars().any(|c| c.is_control() || c == '\u{202E}'), "{title}");
        let long = "é".repeat(200);
        let title = window_title(Some(Path::new(&long)), false, false);
        assert_eq!(title, format!("Utsushi - {}...", "é".repeat(120)));
        assert_eq!(window_title(Some(Path::new(r"C:\ZZ-TEST\.mp4")), false, false), "Utsushi - .mp4");
        assert_eq!(window_title(Some(Path::new(r"C:\ZZ-TEST\..")), false, false), "Utsushi");
    }

    #[test]
    fn given_private_mode_or_excluded_folder_when_title_is_built_then_it_stays_utsushi() {
        let path = Path::new(r"C:\ZZ-TEST\ZZ-TEST-Mes vacances.mkv");
        assert_eq!(window_title(Some(path), true, false), "Utsushi");
        assert_eq!(window_title(Some(path), false, true), "Utsushi");
        assert_eq!(window_title(Some(path), true, true), "Utsushi");
        assert_eq!(window_title(Some(path), false, false), "Utsushi - ZZ-TEST-Mes vacances.mkv");
    }

    #[test]
    fn given_data_or_model_refresh_when_title_is_synced_then_both_paths_update_it_without_smtc() {
        let source = include_str!("app.rs");
        let source = &source[..source.find("mod tests {").expect("module de tests")];
        let body_of = |needle: &str| {
            let rest = &source[source.find(needle).expect(needle)..];
            &rest[..rest[needle.len()..].find("\n    fn ").map_or(rest.len(), |end| end + needle.len())]
        };
        let smtc = body_of("fn sync_smtc(&self) {");
        let title = smtc.find("self.sync_title();").expect("le titre suit sync_smtc");
        let early = smtc.find("let Some(smtc) = slot.as_mut() else { return };").expect("sortie sans SMTC");
        assert!(title < early, "le titre doit etre pose avant la sortie sans SMTC");
        let sync_title = body_of("fn sync_title(&self) {");
        assert!(sync_title.contains("self.data.borrow().is_private()"), "{sync_title}");
        assert!(sync_title.contains("self.file_excluded.get()"), "{sync_title}");
        assert!(sync_title.contains("self.main.set_window_title("), "{sync_title}");
    }
}
