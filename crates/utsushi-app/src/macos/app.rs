//! L'application sur macOS : la fenêtre du lecteur, ses menus et ses fenêtres filles, branchées sur le modèle de `utsushi-ui`
//! et sur le moteur. Le modèle décide, ce module exécute ses effets.
//!
//! Les sous-titres ne sont pas encore portés : l'interface n'en propose pas ([`Platform`]).

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSApplication, NSEventPhase, NSModalResponseCancel, NSWindow, NSWindowStyleMask};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use slint::winit_030::winit::event::{ElementState, MouseButton, WindowEvent};
use slint::winit_030::winit::event_loop::EventLoop;
use slint::winit_030::winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
use slint::winit_030::winit::window::WindowLevel;
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::{CloseRequestResponse, ComponentHandle, Timer, TimerMode};
use utsushi_ipc::ProbeInfo;
use utsushi_render::{LogicalRect, Matrix, VideoView, to_physical};
use utsushi_ui::actions::input_from_slint_on_macos;
use utsushi_ui::cmdline::{Command, checked_path};
use utsushi_ui::idle::{IDLE_DELAY, IdleTimer};
use utsushi_ui::osd::{OSD_DURATION, Osd, OsdMessage};
use utsushi_ui::power::SleepGuard;
use utsushi_ui::shortcuts::macos_entries;
use utsushi_ui::theme::{Theme, ThemeId};
use utsushi_ui::wheel::{WheelAccumulator, scroll_inputs};
use utsushi_ui::{
    ActionId, ActionTable, BarWindow, ContextState, Effect, ErrorKind, Gesture, Input, Language, MainWindow, Model,
    Modifiers, Platform, PropertiesWindow, Screen, ShortcutsWindow, Texts, UserError, apply_theme_to_bar,
    apply_theme_to_main, apply_theme_to_properties, apply_theme_to_shortcuts, format_time, sanitize_display_name,
    wire_seek_time_bar, wire_seek_time_main,
};

use super::documents;
use super::engine::{Command as EngineCommand, Engine, EngineConfig, Event, Started};
use super::menu::{Commands, ItemState, Menus};
use super::now_playing::{NowPlaying, SystemRequest};
use super::osd::Overlay;
use super::storage;
use super::storage::{Notice, Settings, Storage};
use super::system::{self, Activity, Pick};
use super::window::{self, ChildWindow, Watch, bottom_strip, centered};
use crate::data::{Data, ExclusionNote};
use crate::folder::{self, Direction};
use crate::media_controls::{MediaCommand, SystemControls, compute_snapshot, resolve_action};
use crate::panels;

/// Barre du plein écran, en points : sa hauteur et sa marge aux bords de l'écran (C37).
const BAR_HEIGHT: f64 = 72.0;
const BAR_MARGIN: f64 = 24.0;
const SHORTCUTS_SIZE: NSSize = NSSize::new(600.0, 520.0);
/// Au-delà, une transition de plein écran demandée n'arrivera plus (écran verrouillé).
const FULLSCREEN_LIMIT: Duration = Duration::from_secs(3);
/// Rythme du débit affiché (C74).
const BITRATE_POLL: Duration = Duration::from_secs(1);
/// Un volume qui ne bouge plus est écrit : pas une écriture par cran de molette.
const VOLUME_SAVE_DELAY: Duration = Duration::from_millis(500);
/// Pas de la vérification d'inactivité en plein écran.
const IDLE_POLL: Duration = Duration::from_millis(200);
/// Un second fichier déposé presque en même temps que le premier est ignoré.
const DROP_WINDOW: Duration = Duration::from_millis(400);

/// Pourquoi l'application n'a pas démarré. Sans chemin (C29).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartError {
    Theme(String),
    Window(String),
    Engine(String),
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StartError::Theme(why) => write!(f, "thème illisible : {why}"),
            StartError::Window(why) => write!(f, "fenêtre impossible à créer : {why}"),
            StartError::Engine(why) => write!(f, "moteur de lecture impossible à démarrer : {why}"),
        }
    }
}

impl std::error::Error for StartError {}

fn window_error(error: impl fmt::Display) -> StartError {
    StartError::Window(error.to_string())
}

type OnReady = Box<dyn FnOnce(&Rc<App>)>;

/// Comment lancer l'application.
pub struct Launch {
    pub command: Command,
    pub data: Data,
    /// Dossier des exécutables des processus fils.
    pub children: PathBuf,
    /// Sans icône dans le Dock et sans prendre le premier plan (tests).
    pub is_background: bool,
    pub on_ready: Option<OnReady>,
}

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
    /// Fichier remis par le système avant que la fenêtre ne soit prête.
    static EARLY_DOCUMENT: Cell<Option<PathBuf>> = const { Cell::new(None) };
}

fn with_app(run: impl FnOnce(&Rc<App>)) {
    // L'emprunt se termine avant l'appel, qui peut fermer l'application.
    let app = APP.with(|slot| slot.borrow().clone());
    if let Some(app) = app {
        run(&app);
    }
}

/// Lance le lecteur ; revient quand sa fenêtre se ferme.
pub fn run(command: Command) -> Result<(), StartError> {
    let exe = std::env::current_exe().map_err(|error| StartError::Engine(error.kind().to_string()))?;
    // Lancé par un lien symbolique, macOS donne le chemin du lien.
    let exe = exe.canonicalize().unwrap_or(exe);
    // Chaque lecteur réécrit ses fichiers en entier : un seul les tient, l'autre ne garde rien. Le verrou d'abord : un
    // lecteur qui se ferme écrit encore les siens.
    let only = system::only_reader();
    let data = Data::open_default(storage::now());
    system::forget_dialog_folder();
    let data = if only.is_some() { data } else { data.for_this_session() };
    launch(Launch { command, data, children: children_of(&exe), is_background: false, on_ready: None })
}

/// Où sont les fils du lecteur `exe` : à côté de lui, ou dans `Contents/Helpers` du paquet. Dans `Contents/MacOS`, macOS
/// prend un fils pour l'application entière et veut lire tout le paquet, ce que leur confinement refuse.
fn children_of(exe: &Path) -> PathBuf {
    let folder = exe.parent().unwrap_or(Path::new(""));
    match folder.parent() {
        Some(contents) if folder.ends_with("Contents/MacOS") => contents.join("Helpers"),
        _ => folder.to_owned(),
    }
}

pub fn launch(launch: Launch) -> Result<(), StartError> {
    let Launch { command, data, children, is_background, on_ready } = launch;
    let storage = Storage::new(data);
    let settings = storage.settings();
    let theme = Theme::builtin(settings.theme).map_err(|error| StartError::Theme(error.to_string()))?;
    let mut event_loop = EventLoop::with_user_event();
    // Notre barre des menus remplace celle de winit.
    event_loop.with_default_menu(false);
    if is_background {
        event_loop.with_activation_policy(ActivationPolicy::Accessory).with_activate_ignoring_other_apps(false);
    }
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .with_winit_event_loop_builder(event_loop)
        .select()
        .map_err(window_error)?;

    let main = MainWindow::new().map_err(window_error)?;
    settings.language.apply().map_err(window_error)?;
    let documents = MainThreadMarker::new().map(|mtm| documents::listen(mtm, open_document));
    announce_platform(&main.global::<Platform>());
    apply_theme_to_main(&main, &theme);
    wire_seek_time_main(&main);
    main.show().map_err(window_error)?;

    // La vue AppKit n'existe qu'après un tour de la boucle d'événements : la suite s'y fait.
    let failure: Rc<RefCell<Option<StartError>>> = Rc::default();
    let start = Start { main, theme, storage, command, children, on_ready };
    finish_when_ready(Rc::new(RefCell::new(Some(start))), failure.clone());
    let result = slint::run_event_loop().map_err(window_error);
    if let Some(app) = APP.with(|slot| slot.borrow_mut().take()) {
        app.shut_down();
    }
    drop(documents);
    failure.take().map_or(result, Err)
}

/// Le système demande d'ouvrir un fichier. Au lancement, il le fait avant que la fenêtre ne soit prête.
fn open_document(path: PathBuf) {
    let is_ready = APP.with(|slot| slot.borrow().is_some());
    if is_ready {
        with_app(|app| {
            app.show_window();
            app.open_path(path);
        });
    } else {
        EARLY_DOCUMENT.set(Some(path));
    }
}

/// Ce qui attend que la fenêtre existe.
struct Start {
    main: MainWindow,
    theme: Theme,
    storage: Storage,
    command: Command,
    children: PathBuf,
    on_ready: Option<OnReady>,
}

type Pending = Rc<RefCell<Option<Start>>>;

fn finish_when_ready(pending: Pending, failure: Rc<RefCell<Option<StartError>>>) {
    Timer::single_shot(Duration::from_millis(1), move || {
        let is_ready = pending
            .borrow()
            .as_ref()
            .is_some_and(|start| window::view_of(start.main.window()).and_then(|view| view.window()).is_some());
        if !is_ready {
            return finish_when_ready(pending, failure);
        }
        let Some(start) = pending.take() else { return };
        if let Err(error) = App::start(start) {
            *failure.borrow_mut() = Some(error);
            let _ = slint::quit_event_loop();
        }
    });
}

fn announce_platform(platform: &Platform<'_>) {
    platform.set_macos(true);
    platform.set_has_sound(true);
    platform.set_has_subtitles(false);
    platform.set_has_storage(true);
}

/// Le fichier ouvert ou en cours d'ouverture.
struct OpenFile {
    path: PathBuf,
    /// Les événements d'une demande plus ancienne ne le concernent pas.
    serial: u32,
    probe: Option<(Box<ProbeInfo>, Option<u64>)>,
    /// Une image a été montrée : le fichier est dans les récents et sa position compte.
    is_presented: bool,
    /// Vu en mode privé, ou ouvert quand l'utilisateur a effacé ses positions : la sienne ne sera pas gardée.
    is_untracked: bool,
    /// Dans un dossier exclu : le système n'en sait rien.
    is_excluded: bool,
    /// Reprise annoncée, pas encore faite : un panneau ouvert refuse les sauts.
    resume_at: Option<i64>,
}

/// Chemin complet, sans `..` : un même fichier n'a ainsi qu'une position gardée et qu'une ligne dans les récents. Un lien
/// symbolique garde son nom, sauf si le `..` qui le suit mène ailleurs que son écriture ne le dit.
fn resolved(path: PathBuf) -> PathBuf {
    let path = std::path::absolute(&path).unwrap_or(path);
    let mut plain = PathBuf::new();
    for part in path.components() {
        if part == Component::ParentDir {
            plain.pop();
        } else {
            plain.push(part);
        }
    }
    match path.canonicalize() {
        Ok(real) if plain.canonicalize().is_ok_and(|other| other == real) => plain,
        Ok(real) => real,
        Err(_) => path,
    }
}

pub struct App {
    weak: Weak<App>,
    main: MainWindow,
    window: Retained<NSWindow>,
    mtm: MainThreadMarker,
    model: RefCell<Model>,
    storage: Storage,
    capture_in_flight: crate::capture::CaptureInFlight,
    pending_capture: RefCell<Option<(utsushi_render::Capture, crate::capture::CaptureFlightGuard)>>,
    settings: Cell<Settings>,
    theme: RefCell<Theme>,
    /// Arrêté avant que la vue ne soit libérée.
    engine: RefCell<Option<Engine>>,
    events: Arc<Mutex<VecDeque<Event>>>,
    video: VideoView,
    video_rect: Cell<LogicalRect>,
    overlay: Overlay,
    osd: RefCell<Osd>,
    osd_timer: Timer,
    bitrate_timer: Timer,
    /// Court tant qu'un nouveau volume attend d'être écrit.
    volume_timer: Timer,
    now_playing: RefCell<SystemControls<NowPlaying>>,
    menus: RefCell<Option<Menus>>,
    bar: RefCell<Option<ChildWindow<BarWindow>>>,
    shortcuts: RefCell<Option<ChildWindow<ShortcutsWindow>>>,
    properties: RefCell<Option<ChildWindow<PropertiesWindow>>>,
    file: RefCell<Option<OpenFile>>,
    /// Les fichiers du dossier ouvert, dans l'ordre de la liste.
    playlist: RefCell<Vec<PathBuf>>,
    playlist_opening: Cell<Option<usize>>,
    playlist_auto_advance: Cell<bool>,
    guard: RefCell<SleepGuard<Activity>>,
    bar_idle: RefCell<IdleTimer>,
    chapter_rows_cache: RefCell<Option<(u64, slint::SharedString)>>,
    cursor_idle: RefCell<IdleTimer>,
    idle_timer: Timer,
    wheel: RefCell<[WheelAccumulator; 3]>,
    was_covered: Cell<bool>,
    is_control_held: Cell<bool>,
    is_control_click: Cell<bool>,
    last_drop: Cell<Option<Instant>>,
    wants_fullscreen: Cell<bool>,
    /// Dernier plein écran demandé ici, tant que macOS ne l'a pas atteint.
    asked_fullscreen: Cell<Option<bool>>,
    fullscreen_timer: Timer,
    watches: RefCell<Vec<Watch>>,
    origin: Instant,
}

impl App {
    fn start(start: Start) -> Result<(), StartError> {
        let Start { main, theme, storage, command, children, on_ready } = start;
        let missing = || StartError::Window("vue introuvable".into());
        let view = window::view_of(main.window()).ok_or_else(missing)?;
        let window = view.window().ok_or_else(missing)?;
        let mtm = MainThreadMarker::from(&*window);
        let table = ActionTable::macos().map_err(window_error)?;

        let settings = storage.settings();
        let volume = storage.volume();
        let mut model = Model::new(table);
        model.restore_volume(volume);
        if let Some(placement) = storage.window() {
            window::restore(&window, placement);
        }
        let video = VideoView::create(&view);
        video.set_visible(false);
        let overlay = Overlay::create(&view, &theme);
        let events: Arc<Mutex<VecDeque<Event>>> = Arc::default();
        let queue = events.clone();
        let size = main.window().size();
        let engine = Engine::start(
            EngineConfig {
                reaper_exe: children.join("utsushi-reaper"),
                analyze_exe: children.join("utsushi-analyze-child"),
                decode_exe: children.join("utsushi-decode"),
                audio_exe: children.join("utsushi-audio"),
                timeouts: utsushi_process::Timeouts::default(),
                color: settings.color,
                volume,
            },
            Some(video.target(size.width.max(1), size.height.max(1))),
            move |event| {
                if let Ok(mut queue) = queue.lock() {
                    queue.push_back(event);
                }
                let _ = slint::invoke_from_event_loop(|| with_app(|app| app.drain_events()));
            },
        )
        .map_err(|error| StartError::Engine(error.to_string()))?;

        let app = Rc::new_cyclic(|weak| App {
            weak: weak.clone(),
            main,
            window,
            mtm,
            model: RefCell::new(model),
            capture_in_flight: crate::capture::CaptureInFlight::new(),
            pending_capture: RefCell::new(None),
            settings: Cell::new(settings),
            theme: RefCell::new(theme),
            engine: RefCell::new(Some(engine)),
            events,
            video,
            video_rect: Cell::new(LogicalRect { x: 0.0, y: 0.0, width: 1.0, height: 1.0 }),
            overlay,
            osd: RefCell::new(Osd::new()),
            osd_timer: Timer::default(),
            bitrate_timer: Timer::default(),
            volume_timer: Timer::default(),
            menus: RefCell::default(),
            bar: RefCell::default(),
            shortcuts: RefCell::default(),
            properties: RefCell::default(),
            file: RefCell::default(),
            playlist: RefCell::default(),
            playlist_opening: Cell::default(),
            playlist_auto_advance: Cell::default(),
            guard: RefCell::new(SleepGuard::new(Activity::default())),
            now_playing: RefCell::new(SystemControls::from_backend(NowPlaying::new(|request| {
                let _ = slint::invoke_from_event_loop(move || with_app(|app| app.on_system_request(request)));
            }))),
            bar_idle: RefCell::new(IdleTimer::new(IDLE_DELAY, Duration::ZERO)),
            chapter_rows_cache: RefCell::new(None),
            cursor_idle: RefCell::new(IdleTimer::new(IDLE_DELAY, Duration::ZERO)),
            idle_timer: Timer::default(),
            wheel: RefCell::new([WheelAccumulator::new(), WheelAccumulator::new(), WheelAccumulator::new()]),
            was_covered: Cell::default(),
            is_control_held: Cell::default(),
            is_control_click: Cell::default(),
            last_drop: Cell::default(),
            wants_fullscreen: Cell::new(storage.starts_fullscreen(command.fullscreen)),
            storage,
            asked_fullscreen: Cell::default(),
            fullscreen_timer: Timer::default(),
            watches: RefCell::default(),
            origin: Instant::now(),
        });
        app.wire();
        let on_settled = app.callback(|app, is_full| app.on_fullscreen_settled(is_full));
        let on_end = app.callback(|app, ()| app.save_session());
        *app.watches.borrow_mut() =
            vec![Watch::fullscreen(&app.window, on_settled), Watch::termination(move || on_end(()))];
        let menus = Menus::install(mtm, app.model.borrow().table(), &app.menu_labels(), MenuCommands(app.weak.clone()));
        *app.menus.borrow_mut() = Some(menus);
        APP.with(|slot| *slot.borrow_mut() = Some(app.clone()));
        let main = &app.main;
        app.place_video(LogicalRect {
            x: main.get_vx(),
            y: main.get_vy(),
            width: main.get_vw(),
            height: main.get_vh(),
        });
        app.apply_window_level();
        app.storage.show(main);
        app.refresh();
        if let Some(path) = EARLY_DOCUMENT.take().or(command.open) {
            app.open_path(path);
        }
        if let Some(on_ready) = on_ready {
            on_ready(&app);
        }
        Ok(())
    }

    /// Un fichier ouvert depuis le Finder se montre, même si la fenêtre était dans le Dock.
    fn show_window(&self) {
        if self.window.isMiniaturized() {
            self.window.deminiaturize(None);
        }
        self.window.makeKeyAndOrderFront(None);
    }

    /// Un rappel qui ne garde pas l'application en vie.
    fn callback<A: 'static>(&self, run: impl Fn(&App, A) + 'static) -> impl Fn(A) + 'static {
        let weak = self.weak.clone();
        move |argument| {
            if let Some(app) = weak.upgrade() {
                run(&app, argument);
            }
        }
    }

    fn wire(&self) {
        let main = &self.main;
        let weak = self.weak.clone();
        main.on_key_event(move |text, command, option, shift, repeat| {
            let modifiers = Modifiers { ctrl: command, alt: option, shift };
            weak.upgrade().is_some_and(|app| app.on_key(&text, modifiers, repeat, false))
        });
        main.on_action(self.callback(|app, name: slint::SharedString| app.on_action_name(&name)));
        main.on_gesture(self.callback(|app, name: slint::SharedString| match name.as_str() {
            "click" => app.on_input(Input::gesture(Gesture::Click)),
            "double-click" => app.on_input(Input::gesture(Gesture::DoubleClick)),
            _ => {}
        }));
        let on_wheel = self.callback(|app, (x, y, shift)| app.on_wheel(x, y, shift));
        main.on_wheel(move |x, y, shift| on_wheel((x, y, shift)));
        main.on_seek_to(self.callback(|app, seconds| app.on_seek(seconds)));
        main.global::<utsushi_ui::view::SeekTime>().on_bubble_label({
            let weak = self.weak.clone();
            move |seconds| match weak.upgrade() {
                Some(app) => panels::chapter_bubble_label(
                    &app.main,
                    &app.model.borrow(),
                    app.main.get_pref_show_chapter_markers(),
                    seconds,
                ),
                None => utsushi_ui::temps::seek_time_label(seconds).into(),
            }
        });
        main.on_choose_rate(self.callback(|app, rate| app.change(|model| model.set_rate(rate))));
        main.on_goto_submit(
            self.callback(|app, text: slint::SharedString| app.change(|model| model.submit_goto(&text))),
        );
        main.on_end_choice_pick(self.callback(|app, index: i32| {
            app.change(|model| model.pick_end_choice(usize::try_from(index).unwrap_or(0)));
        }));
        main.on_playlist_pick(self.callback(|app, index: i32| {
            if let Ok(index) = usize::try_from(index) {
                app.change(|model| model.pick_playlist_index(index));
            }
        }));
        main.on_playlist_focus_changed(self.callback(|app, focused| {
            app.model.borrow_mut().set_playlist_focused(focused);
            app.refresh();
        }));
        main.on_chapter_pick(self.callback(|app, index: i32| {
            if let Ok(index) = usize::try_from(index) {
                app.change(|model| model.pick_chapter_index(index));
            }
        }));
        main.on_chapters_focus_changed(self.callback(|app, focused| {
            app.model.borrow_mut().set_chapters_focused(focused);
        }));
        let on_dismiss = self.callback(|app, ()| app.clear_folder_notice());
        main.on_dismiss_folder_notice(move || on_dismiss(()));
        let on_rect = self.callback(|app, rect| app.place_video(rect));
        main.on_video_rect(move |x, y, width, height| on_rect(LogicalRect { x, y, width, height }));
        let on_moved = self.callback(|app, ()| app.on_activity());
        main.on_pointer_moved(move || on_moved(()));
        let on_set = self.callback(|app, (name, value): (slint::SharedString, i32)| app.on_preference(&name, value));
        main.on_pref_set(move |name, value| on_set((name, value)));
        self.wire_storage();
        main.window().on_close_requested(|| {
            let _ = slint::quit_event_loop();
            CloseRequestResponse::HideWindow
        });
        let weak = self.weak.clone();
        main.window().on_winit_window_event(move |_, event| {
            weak.upgrade().map_or(EventResult::Propagate, |app| app.on_window_event(event))
        });
    }

    /// Les boutons de l'écran d'accueil et des préférences qui touchent aux données gardées.
    fn wire_storage(&self) {
        let main = &self.main;
        let button = |run: fn(&App)| {
            let run = self.callback(move |app, ()| {
                run(app);
                app.apply_settings();
            });
            move || run(())
        };
        main.on_clear_recents(button(|app| app.storage.erase(Data::clear_recents)));
        main.on_clear_resume(button(|app| app.erase_positions(Data::clear_resume)));
        main.on_erase_history(button(|app| app.erase_positions(Data::erase_history)));
        main.on_reset_confirmed(button(|app| app.storage.reset()));
        main.on_replace_faulty(button(|app| app.storage.replace_faulty_file()));
        main.on_acknowledge_first_use(button(|app| app.storage.dismiss(Notice::FirstUse)));
        main.on_dismiss_audio_notice(button(|app| app.main.set_audio_notice_id("".into())));
        main.on_dismiss_fault(button(|app| app.storage.dismiss(Notice::FaultyFile)));
        main.on_dismiss_storage_notice(button(|app| app.storage.dismiss(Notice::NoFolder)));
        main.on_add_excluded(button(App::exclude_folder));
        main.on_choose_capture_dir(button(App::choose_capture_dir));
        main.on_clear_capture_dir(button(|app| {
            let _ = app.storage.set_capture_dir(None);
            app.storage.show(&app.main);
        }));
        main.on_capture_prompt_choose(button(App::on_capture_prompt_choose));
        main.on_capture_prompt_cancel(button(App::on_capture_prompt_cancel));
        main.on_retry_excluded(button(|app| {
            app.storage.change_exclusions(|data| {
                data.reload_exclusions();
                ExclusionNote::None
            });
            app.on_exclusions_changed();
        }));
        main.on_open_data_folder(button(|app| {
            if let Some(folder) = app.storage.folder() {
                system::open_folder(&folder);
            }
        }));
        main.on_remove_excluded(self.callback(|app, index: i32| {
            app.storage.change_exclusions(|data| {
                usize::try_from(index).map_or(ExclusionNote::NotAFolder, |index| data.remove_exclusion(index))
            });
            app.on_exclusions_changed();
        }));
        main.on_open_recent(self.callback(|app, index| {
            if let Some(path) = app.storage.recent(index) {
                app.open_path(path);
            }
        }));
    }

    // --- Entrées ------------------------------------------------------------------------------------------------

    fn now(&self) -> Duration {
        self.origin.elapsed()
    }

    /// Ce que Slint ne transmet pas, ou transmet autrement que sur macOS.
    fn on_window_event(&self, event: &WindowEvent) -> EventResult {
        match event {
            WindowEvent::Focused(_) => self.keep_menus(),
            WindowEvent::DroppedFile(path) => self.on_drop(path.clone()),
            WindowEvent::ModifiersChanged(modifiers) => self.is_control_held.set(modifiers.state().control_key()),
            WindowEvent::MouseInput { state, button, .. } => {
                let is_press = *state == ElementState::Pressed;
                // ⌃ clic vaut un clic droit, décidé à l'appui : Slint ne voit ni l'appui ni son relâchement.
                if *button == MouseButton::Left {
                    if is_press {
                        self.is_control_click.set(self.is_control_held.get());
                    }
                    if self.is_control_click.get() {
                        if is_press {
                            self.on_input(Input::gesture(Gesture::RightClick));
                        }
                        return EventResult::PreventDefault;
                    }
                }
                if *button == MouseButton::Right && !is_press {
                    self.on_input(Input::gesture(Gesture::RightClick));
                }
            }
            // L'élan du pavé tactile, après le geste, ne règle rien.
            WindowEvent::MouseWheel { .. } if is_scroll_momentum(self.mtm) => return EventResult::PreventDefault,
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                // Slint n'a pas encore traité l'événement : la nouvelle échelle se lit au tour suivant.
                let weak = self.weak.clone();
                Timer::single_shot(Duration::ZERO, move || {
                    if let Some(app) = weak.upgrade() {
                        app.place_video(app.video_rect.get());
                        if app.is_bar_visible() {
                            app.show_bar();
                        }
                    }
                });
            }
            _ => {}
        }
        EventResult::Propagate
    }

    /// Slint pose sa barre des menus à tout changement de focus, même perdu, en traitant l'événement en cours : la nôtre revient juste après.
    fn keep_menus(&self) {
        let on_handled = self.callback(|app, ()| {
            if let Some(menus) = app.menus.borrow().as_ref() {
                menus.show();
            }
        });
        Timer::single_shot(Duration::ZERO, move || on_handled(()));
    }

    /// À brancher sur chaque fenêtre fille.
    fn keep_menus_over(&self, window: &slint::Window) {
        let on_focused = self.callback(|app, ()| app.keep_menus());
        window.on_winit_window_event(move |_, event| {
            if matches!(event, WindowEvent::Focused(_)) {
                on_focused(());
            }
            EventResult::Propagate
        });
    }

    fn on_key(&self, text: &str, modifiers: Modifiers, repeat: bool, from_bar: bool) -> bool {
        self.on_activity();
        // Slint ne dit rien de ⌃, qui appartient au système.
        if self.is_control_held.get() {
            return false;
        }
        let Some(input) = input_from_slint_on_macos(text, modifiers) else { return false };
        {
            let mut model = self.model.borrow_mut();
            model.set_bar_focused(from_bar);
            model.set_control_focused(!from_bar && self.main.get_arrows_owned_by_control());
        }
        let is_bound = self.model.borrow().is_bound(input);
        if is_bound {
            let now = self.now();
            self.change(|model| model.handle_key(input, repeat, now));
        }
        is_bound
    }

    fn on_input(&self, input: Input) {
        let now = self.now();
        self.change(|model| model.handle(input, now));
    }

    fn on_action_name(&self, name: &str) {
        if let Some(action) = ActionId::from_name(name) {
            self.change(|model| model.perform(action));
        }
    }

    /// Une ligne de menu ou sa touche. ⌘W ferme d'abord ce qui est devant : un panneau, puis le fichier, puis la fenêtre.
    fn on_menu(&self, action: ActionId) {
        self.on_activity();
        // Les raccourcis ⌘ ne passent pas par la table des touches : l'ecran de capture les arrete ici, sauf ⌘W.
        if self.model.borrow().is_capture_prompt_shown() && action != ActionId::CloseFile {
            return;
        }
        if action != ActionId::CloseFile {
            return self.change(|model| model.perform(action));
        }
        let key_window = NSApplication::sharedApplication(self.mtm).keyWindow();
        let is_key = |window: &NSWindow| key_window.as_ref().is_none_or(|key| std::ptr::eq(&**key, window));
        if let Some(sheet) = self.window.attachedSheet().filter(|sheet| is_key(sheet)) {
            return self.window.endSheet_returnCode(&sheet, NSModalResponseCancel);
        }
        if let Some(other) = key_window.as_ref().filter(|window| !self.owns(window)) {
            // « À propos », par exemple.
            return other.performClose(None);
        }
        let has_key_window = key_window.is_some();
        if self.properties.borrow().as_ref().is_some_and(|panel| panel.is_in_front(has_key_window)) {
            return self.close_properties();
        }
        if self.shortcuts.borrow().as_ref().is_some_and(|panel| panel.is_in_front(has_key_window)) {
            return self.change(|model| model.perform(ActionId::CloseShortcuts));
        }
        let closing = {
            let model = self.model.borrow();
            match model.screen() {
                _ if model.is_capture_prompt_shown() => Some(ActionId::CancelCapturePrompt),
                _ if model.preferences_open() => Some(ActionId::ClosePreferences),
                _ if model.error().is_some() => Some(ActionId::DismissError),
                Screen::Empty => None,
                _ => Some(ActionId::CloseFile),
            }
        };
        match closing {
            // Pas encore de vidéo : le modèle n'aurait rien à fermer.
            Some(ActionId::CloseFile) if !self.model.borrow().has_video() => self.close_file(),
            Some(action) => self.change(|model| model.perform(action)),
            None => self.quit(),
        }
    }

    /// La fenêtre du lecteur ou une de ses fenêtres filles.
    fn owns(&self, window: &NSWindow) -> bool {
        std::ptr::eq(window, &*self.window)
            || self.bar.borrow().as_ref().is_some_and(ChildWindow::is_key)
            || self.shortcuts.borrow().as_ref().is_some_and(ChildWindow::is_key)
            || self.properties.borrow().as_ref().is_some_and(ChildWindow::is_key)
    }

    fn on_wheel(&self, x: f32, y: f32, shift: bool) {
        let inputs = {
            let [vertical, with_shift, horizontal] = &mut *self.wheel.borrow_mut();
            // Deux doigts vers la droite avancent, que le défilement soit « naturel » ou non.
            // Vers le haut, ils montent le volume.
            let (x, y) = if is_scroll_natural(self.mtm) { (-x, -y) } else { (x, y) };
            scroll_inputs(vertical, with_shift, horizontal, x, y, shift)
        };
        inputs.into_iter().for_each(|input| self.on_input(input));
    }

    fn on_seek(&self, seconds: f32) {
        self.change(|model| model.seek_absolute((f64::from(seconds) * 1_000_000.0) as i64));
    }

    fn on_drop(&self, path: PathBuf) {
        let now = Instant::now();
        let is_second = self.last_drop.replace(Some(now)).is_some_and(|last| now - last < DROP_WINDOW);
        if !is_second {
            self.open_path(path);
        }
    }

    /// Souris ou touche : en plein écran, la barre et le pointeur réapparaissent.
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

    // --- Effets ---------------------------------------------------------------------------------------------------

    /// Seul passage par le modèle : ce qu'il répond est exécuté aussitôt.
    fn change(&self, run: impl FnOnce(&mut Model) -> Vec<Effect>) {
        let effects = run(&mut self.model.borrow_mut());
        self.apply(effects);
    }

    fn apply(&self, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::Rate(percent) => self.send(EngineCommand::Rate(percent)),
                Effect::Pause => self.send(EngineCommand::Pause),
                Effect::Resume => self.send(EngineCommand::Resume),
                Effect::StepFrame => self.send(EngineCommand::StepFrame),
                Effect::Seek { target_us, serial } => self.send(EngineCommand::Seek { target_us, serial }),
                Effect::OpenDialog => self.pick(Pick::File),
                Effect::OpenFolderDialog => self.pick(Pick::Folder),
                Effect::PlayPlaylistIndex(index) => self.open_playlist_index(index, false),
                Effect::FocusPlaylist => self.main.invoke_focus_playlist(),
                Effect::FocusChapters => {
                    if self.model.borrow().is_fullscreen() {
                        self.return_key_from_bar();
                        self.main.invoke_focus_window();
                    }
                    self.main.invoke_focus_chapters();
                }
                Effect::FocusWindow => {
                    if self.model.borrow().is_fullscreen() {
                        self.return_key_from_bar();
                    }
                    self.main.invoke_focus_window();
                }
                Effect::SetFullscreen(on) => self.set_fullscreen(on),
                Effect::FocusBar => self.focus_bar(),
                Effect::Osd(message) => self.show_osd(message),
                Effect::ToggleBitrate(on) => self.set_bitrate_polling(on),
                Effect::ToggleAlwaysOnTop => {
                    let is_on_top = self.settings.get().is_always_on_top;
                    self.on_preference("always-on-top", i32::from(!is_on_top));
                }
                Effect::OpenPreferences => {
                    self.cancel_pending_capture();
                    self.storage.open_panel(&self.main);
                }
                Effect::NextFile => self.open_neighbor(Direction::Next),
                Effect::PreviousFile => self.open_neighbor(Direction::Previous),
                Effect::OpenLocation => self.open_location(),
                Effect::CloseFile => self.close_file(),
                Effect::Quit => self.quit(),
                Effect::OpenContextMenu => {
                    if let Some(menus) = self.menus.borrow().as_ref() {
                        menus.pop_up_context();
                    }
                }
                Effect::SetShortcutsOpen(is_open) => self.set_shortcuts_open(is_open),
                // Fenêtre Égaliseur : Windows seul en 0.6, aucune touche ne l'ouvre ici.
                Effect::SetEqualizerOpen(_) => {}
                Effect::OpenProperties => self.open_properties(),
                Effect::Volume(percent) => {
                    self.send(EngineCommand::Volume(percent));
                    let save = self.callback(|app, ()| app.save_volume());
                    self.volume_timer.start(TimerMode::SingleShot, VOLUME_SAVE_DELAY, move || save(()));
                }
                Effect::NextAudioTrack => self.send(EngineCommand::NextAudioTrack),
                // Raccord macOS du decalage audio dans la PR 6 (feat/macos-son-0-5).
                Effect::AudioDelayMinus | Effect::AudioDelayPlus | Effect::AudioDelayReset => {}
                // Pas de sous-titres dans cette version, et aucune touche ni aucun menu n'y mène.
                Effect::OpenExternalAudioDialog
                | Effect::OpenSubtitleDialog
                | Effect::SelectSubtitleTrack(_)
                | Effect::NextSubtitleTrack => {}
                Effect::ScaleWindow(_) => {}
                Effect::SetIntro(_) => {}
                Effect::CaptureImage => self.capture_image_to_file(),
                Effect::CopyImage => self.copy_image_to_clipboard(),
                Effect::CancelCapturePrompt => self.cancel_pending_capture(),
                Effect::CycleCapturePromptFocus => self.main.invoke_cycle_capture_prompt_focus(),
            }
        }
        self.resume_playback();
        self.refresh();
    }

    fn send(&self, command: EngineCommand) {
        if let Some(engine) = self.engine.borrow().as_ref() {
            engine.send(command);
        }
    }

    // --- Fichiers -------------------------------------------------------------------------------------------------

    fn pick(&self, kind: Pick) {
        if self.window.attachedSheet().is_some() {
            return;
        }
        let prompt = self.main.global::<Texts>().get_open();
        system::pick(&self.window, kind, &prompt, self.callback(|app, path| app.open_path(path)));
    }

    /// Fichier ou dossier : ligne de commande, dialogue et glisser-déposer suivent ce seul chemin.
    pub fn open_path(&self, path: PathBuf) {
        let path = resolved(path);
        if path.is_dir() {
            return self.open_folder(&path);
        }
        self.clear_playlist();
        self.open_file(path);
    }

    fn open_folder(&self, dir: &Path) {
        match folder::list_folder(dir) {
            Ok(listing) => {
                self.clear_folder_notice();
                let name = |path: &PathBuf| path.file_name().map(|name| name.to_string_lossy().into_owned());
                let names = listing.files.iter().map(|path| name(path).unwrap_or_default()).collect();
                *self.playlist.borrow_mut() = listing.files;
                let mut model = self.model.borrow_mut();
                model.load_playlist(&listing.folder_name, names, listing.ignored, listing.truncated);
                drop(model);
                self.open_playlist_index(0, true);
            }
            Err(error) => {
                let ignored = i32::try_from(error.ignored_count()).unwrap_or(i32::MAX);
                if self.model.borrow().has_video() {
                    // La lecture en cours continue.
                    self.main.set_folder_notice_kind(error.kind().id().into());
                    self.main.set_folder_notice_ignored(ignored);
                } else {
                    self.main.set_error_ignored_count(ignored);
                    self.refuse(error.kind());
                }
            }
        }
    }

    fn open_playlist_index(&self, index: usize, is_automatic: bool) {
        let Some(path) = self.playlist.borrow().get(index).cloned() else { return };
        self.playlist_opening.set(Some(index));
        self.playlist_auto_advance.set(is_automatic);
        self.open_file(path);
    }

    fn open_file(&self, path: PathBuf) {
        self.cancel_pending_capture();
        self.clear_folder_notice();
        self.main.set_error_ignored_count(0);
        // Même contrôle que la ligne de commande (C42).
        let Ok(path) = checked_path(path.into_os_string()) else {
            return self.refuse(ErrorKind::OpenFailed);
        };
        self.leave_file();
        let effects = self.model.borrow_mut().opening();
        let serial = self.model.borrow().seek_serial();
        *self.file.borrow_mut() = Some(OpenFile {
            path: path.clone(),
            serial,
            probe: None,
            is_presented: false,
            is_untracked: false,
            is_excluded: self.storage.is_excluded(&path),
            resume_at: None,
        });
        self.show_matrix_notice(None);
        self.forget_sound();
        self.show_properties();
        self.send(EngineCommand::Open { path, serial });
        self.apply(effects);
    }

    fn open_neighbor(&self, direction: Direction) {
        if !self.playlist.borrow().is_empty() {
            let index = {
                let mut model = self.model.borrow_mut();
                let index = match direction {
                    Direction::Next => model.playlist().next_index(),
                    Direction::Previous => model.playlist().previous_index(),
                };
                if let Some(index) = index {
                    model.playlist_mut().set_current(index);
                }
                index
            };
            if let Some(index) = index {
                self.open_playlist_index(index, direction == Direction::Next);
            }
            return;
        }
        let Some(path) = self.shown_path() else { return };
        match folder::neighbor(&path, direction) {
            Ok(Some(neighbor)) => self.open_file(neighbor),
            Ok(None) => {}
            Err(error) => self.change(|model| model.report(UserError::new(error.kind()))),
        }
    }

    fn open_location(&self) {
        if self.shown_path().is_some_and(|path| !system::reveal(&path)) {
            self.change(|model| model.report(UserError::new(ErrorKind::LocationFailed)));
        }
    }

    fn shown_path(&self) -> Option<PathBuf> {
        self.file.borrow().as_ref().map(|file| file.path.clone())
    }

    /// On quitte le fichier, ou il est fini : sa position est gardée ou oubliée. Sans image montrée, rien ne change.
    fn leave_file(&self) {
        let model = self.model.borrow();
        let counts = |file: &&OpenFile| file.is_presented && !file.is_untracked && file.resume_at.is_none();
        if let Some(file) = self.file.borrow().as_ref().filter(counts).filter(|_| model.has_video()) {
            self.storage.on_leave(&file.path, model.position_us(), model.duration_us(), model.is_ended());
        }
    }

    fn close_file(&self) {
        self.cancel_pending_capture();
        self.leave_file();
        self.send(EngineCommand::Close);
        self.bitrate_timer.stop();
        self.forget_file();
        self.clear_playlist();
        self.clear_folder_notice();
        self.storage.show(&self.main);
        self.change(Model::closed);
    }

    fn forget_file(&self) {
        *self.file.borrow_mut() = None;
        self.forget_sound();
        self.show_matrix_notice(None);
        self.show_properties();
    }

    /// L'avis et la piste choisie ne valent que pour un fichier.
    fn forget_sound(&self) {
        self.main.set_audio_notice_id("".into());
        self.main.set_audio_track_index(0);
    }

    fn save_volume(&self) {
        self.volume_timer.stop();
        self.storage.remember_volume(self.model.borrow().volume());
    }

    fn clear_playlist(&self) {
        self.playlist.borrow_mut().clear();
        self.playlist_opening.set(None);
        self.playlist_auto_advance.set(false);
        self.model.borrow_mut().playlist_mut().clear();
    }

    fn clear_folder_notice(&self) {
        self.main.set_folder_notice_kind("".into());
        self.main.set_folder_notice_ignored(0);
    }

    // --- Moteur ---------------------------------------------------------------------------------------------------

    fn drain_events(&self) {
        loop {
            let event = self.events.lock().ok().and_then(|mut events| events.pop_front());
            let Some(event) = event else { return };
            self.on_engine_event(event);
        }
    }

    /// Vrai si l'événement vient du fichier ouvert, et non d'un précédent.
    fn is_current(&self, serial: u32) -> bool {
        self.file.borrow().as_ref().is_some_and(|file| serial >= file.serial)
    }

    fn on_engine_event(&self, event: Event) {
        match event {
            Event::Probed { info, file_size, serial } => {
                if self.is_current(serial) {
                    if let Some(file) = self.file.borrow_mut().as_mut() {
                        file.probe = Some((info, file_size));
                    }
                    self.show_properties();
                }
            }
            Event::Started(started) => {
                if self.is_current(started.serial) {
                    self.on_started(&started);
                }
            }
            Event::Position { us, serial } => {
                if self.is_current(serial) {
                    self.on_presented();
                }
                self.change(|model| model.position(us, serial));
            }
            Event::AudioNotice { kind, serial } => {
                if self.is_current(serial) {
                    self.main.set_audio_notice_id(kind.id().into());
                }
            }
            Event::AudioTrack { index, total, label, serial } => {
                if self.is_current(serial) {
                    self.main.set_audio_track_index(index.into());
                    self.main.set_audio_track_total(total.into());
                    self.main.set_audio_track_label(label.0.as_str().into());
                    self.show_osd(OsdMessage::AudioTrack { index, total, label: label.0 });
                }
            }
            Event::AudioTrackSingle { serial } => {
                if self.is_current(serial) {
                    self.show_osd(OsdMessage::SingleAudioTrack);
                }
            }
            // Après le retour « vitesse » du modèle, qu'il remplace : la vitesse y reste écrite.
            Event::SoundMuted { percent, serial } => {
                if self.is_current(serial) {
                    self.show_osd(OsdMessage::SoundOff { percent });
                }
            }
            Event::Limited { percent, requested } => self.change(|model| model.limited(percent, requested)),
            Event::Bitrate(value) => {
                let message = self.model.borrow().bitrate_message(value);
                if let Some(message) = message {
                    self.show_osd(message);
                }
            }
            // Un saut ou un autre fichier demandé entre-temps : ce n'est plus la fin.
            Event::Ended { serial } if serial < self.model.borrow().seek_serial() => {}
            Event::Ended { .. } => {
                self.change(Model::ended);
                // Une boucle ou le fichier suivant de la liste ne finissent pas la lecture.
                if self.model.borrow().is_ended() {
                    self.leave_file();
                }
            }
            Event::Failed { error, serial } => {
                if self.is_current(serial) {
                    self.on_failed(error);
                }
            }
        }
    }

    fn on_started(&self, started: &Started) {
        {
            let mut model = self.model.borrow_mut();
            model.started(started.duration_us);
            let chapter = |chapter: &utsushi_ipc::ChapterInfo| utsushi_ui::Chapter {
                start_us: i64::try_from(chapter.start_ms).unwrap_or(i64::MAX).saturating_mul(1_000),
                title: chapter.title.as_str().to_owned(),
            };
            model.set_chapters(started.chapters.iter().map(chapter).collect());
            if let Some(index) = self.playlist_opening.get() {
                model.playlist_mut().mark_started(index);
                self.playlist_auto_advance.set(false);
            }
        }
        self.show_matrix_notice(Some(started));
        let resume = self.shown_path().and_then(|path| self.storage.resume_target(&path, started.duration_us));
        if let Some(file) = self.file.borrow_mut().as_mut() {
            file.resume_at = resume;
        }
        self.resume_playback();
        self.refresh();
        let is_fullscreen = self.model.borrow().is_fullscreen();
        if self.wants_fullscreen.replace(false) && !is_fullscreen {
            self.change(|model| model.perform(ActionId::ToggleFullscreen));
        }
        self.follow_fullscreen(self.is_window_fullscreen());
    }

    /// Une demande refusée avant d'atteindre le moteur : le fichier qu'il ouvrait encore ne doit pas la recouvrir.
    fn refuse(&self, kind: ErrorKind) {
        self.send(EngineCommand::Close);
        self.forget_file();
        self.wants_fullscreen.set(false);
        self.change(|model| model.failed(UserError::new(kind)));
    }

    /// Reprend où l'utilisateur s'était arrêté, dès que plus rien ne s'y oppose.
    fn resume_playback(&self) {
        let Some(target) = self.file.borrow().as_ref().and_then(|file| file.resume_at) else { return };
        // La reprise a pu être coupée, ou le dossier exclu, pendant que les préférences la retardaient.
        let duration_us = self.model.borrow().duration_us();
        if self.shown_path().is_none_or(|path| self.storage.resume_target(&path, duration_us).is_none()) {
            return self.forget_resume();
        }
        let effects = self.model.borrow_mut().seek_absolute(target);
        if effects.is_empty() {
            return;
        }
        self.forget_resume();
        self.main.set_notice_resume(format_time(target).into());
        self.apply(effects);
    }

    fn forget_resume(&self) {
        if let Some(file) = self.file.borrow_mut().as_mut() {
            file.resume_at = None;
        }
    }

    /// Une image du fichier ouvert est à l'écran ; la première fois, il entre dans les récents.
    fn on_presented(&self) {
        let path = match self.file.borrow_mut().as_mut() {
            Some(file) if !file.is_presented => {
                file.is_presented = true;
                file.is_untracked |= self.storage.is_private();
                file.path.clone()
            }
            _ => return,
        };
        self.storage.note_presented(&path);
        self.storage.show(&self.main);
    }

    fn on_failed(&self, error: UserError) {
        self.cancel_pending_capture();
        if let Some(index) = self.playlist_opening.take()
            && !self.playlist.borrow().is_empty()
        {
            let is_automatic = self.playlist_auto_advance.replace(false);
            let next = self.model.borrow_mut().playlist_mut().mark_unreadable(index, is_automatic);
            if let Some(next) = next {
                return self.open_playlist_index(next, true);
            }
        }
        self.forget_file();
        self.wants_fullscreen.set(false);
        self.change(|model| model.failed(error));
    }

    /// Matrice de couleur devinée (C5) : jamais silencieuse.
    fn show_matrix_notice(&self, started: Option<&Started>) {
        let guessed = started.filter(|started| started.matrix_guessed);
        let name = guessed.map_or("", |started| match started.matrix {
            Matrix::Bt601 => "BT.601",
            Matrix::Bt709 => "BT.709",
        });
        self.main.set_notice_resume("".into());
        self.main.set_notice_matrix(name.into());
        self.main.set_notice_lines(guessed.map_or(0, |started| i32::try_from(started.height).unwrap_or(i32::MAX)));
    }

    // --- Affichage ------------------------------------------------------------------------------------------------

    /// Recopie le modèle dans les fenêtres, l'anti-veille et le titre.
    fn refresh(&self) {
        let model = self.model.borrow();
        panels::show_model(&self.main, &model);
        panels::sync_chapter_rows(&self.main, &model, &mut self.chapter_rows_cache.borrow_mut(), true);
        if let Some(bar) = self.bar.borrow().as_ref() {
            bar.component().set_show_chapter_markers(self.main.get_pref_show_chapter_markers());
            panels::show_model_in_bar(bar.component(), &model);
            self.main.set_fullscreen_bar_height(self.fullscreen_bar_reserved_height());
        } else {
            self.main.set_fullscreen_bar_height(0.0);
        }
        let is_covered = model.preferences_open() || model.notice_shown();
        let is_shown = model.has_video() && !is_covered;
        self.guard.borrow_mut().update(model.is_playing());
        let title = if model.has_video() { self.shown_name() } else { None };
        self.tell_system(&model);
        drop(model);
        self.window.setTitle(&NSString::from_str(title.as_deref().unwrap_or("Utsushi")));
        self.video.set_visible(is_shown);
        if !is_shown {
            self.clear_osd();
        }
        if self.was_covered.replace(is_covered) && !is_covered {
            self.main.invoke_focus_window();
        }
    }

    /// Le bloc « À l'écoute » : un titre général, jamais celui du fichier.
    fn tell_system(&self, model: &Model) {
        let is_excluded = self.file.borrow().as_ref().is_some_and(|file| file.is_excluded);
        let title = self.main.global::<Texts>().get_smtc_title();
        let (has_video, is_playing, is_ended) = (model.has_video(), model.is_playing(), model.is_ended());
        // Sans vidéo, les touches multimédia restent à un autre lecteur.
        let is_silent = self.storage.is_private() || !has_video;
        let snapshot = compute_snapshot(is_silent, is_excluded, has_video, is_playing, is_ended, &title);
        self.now_playing.borrow_mut().apply(&snapshot);
    }

    /// Une touche multimédia, d'un clavier, d'un casque ou du centre de contrôle. Refusée quand rien n'est publié.
    pub fn on_system_request(&self, request: SystemRequest) {
        if self.storage.is_private() || self.file.borrow().as_ref().is_none_or(|file| file.is_excluded) {
            return;
        }
        let action = {
            let model = self.model.borrow();
            let is_playing = model.is_playing();
            let command = match request {
                SystemRequest::Command(command) => command,
                SystemRequest::PlayPause if is_playing => MediaCommand::Pause,
                SystemRequest::PlayPause => MediaCommand::Play,
            };
            resolve_action(command, model.has_video(), is_playing, model.is_ended())
        };
        if let Some(action) = action {
            self.change(|model| model.perform(action));
        }
    }

    fn is_video_shown(&self) -> bool {
        let model = self.model.borrow();
        model.has_video() && !model.preferences_open() && !model.notice_shown()
    }

    fn shown_name(&self) -> Option<String> {
        let path = self.shown_path()?;
        Some(sanitize_display_name(&path.file_name()?.to_string_lossy()))
    }

    /// Place la vue de la vidéo sur la zone que l'interface lui réserve, et le dit au rendu (C7).
    fn place_video(&self, rect: LogicalRect) {
        self.video_rect.set(rect);
        let physical = to_physical(rect, self.main.window().scale_factor());
        self.video.place(physical);
        self.send(EngineCommand::Resize { width: physical.width, height: physical.height });
        if let Some(text) = self.overlay.text() {
            self.overlay.show(&text, self.video_frame());
        }
    }

    fn video_frame(&self) -> NSRect {
        let LogicalRect { x, y, width, height } = self.video_rect.get();
        NSRect::new(NSPoint::new(x.into(), y.into()), NSSize::new(width.into(), height.into()))
    }

    fn show_osd(&self, message: OsdMessage) {
        // Jamais par-dessus les préférences ou une erreur.
        if !self.is_video_shown() {
            return;
        }
        let texts = self.main.global::<Texts>();
        let text = match message.kind() {
            "limited" => texts.invoke_limited(message.amount(), message.requested()),
            "chapter" => texts.invoke_chapter(message.amount(), message.requested(), message.detail().into()),
            "audio-track" => texts.invoke_audio_track(message.detail().into(), message.amount(), message.requested()),
            "capture-saved" => texts.invoke_capture_saved(message.detail().into(), message.amount()),
            kind => texts.invoke_osd(kind.into(), message.amount()),
        };
        self.osd.borrow_mut().show(message, self.now());
        self.overlay.show(&text, self.video_frame());
        let on_expired = self.callback(|app, ()| {
            if app.osd.borrow_mut().expire(app.now()) {
                app.overlay.hide();
            }
        });
        self.osd_timer.start(TimerMode::SingleShot, OSD_DURATION, move || on_expired(()));
    }

    /// Démarre ou arrête le sondage du débit (C74) : arrêté, il ne coûte rien.
    fn set_bitrate_polling(&self, on: bool) {
        if on {
            self.send(EngineCommand::Stats);
            let on_poll = self.callback(|app, ()| app.send(EngineCommand::Stats));
            self.bitrate_timer.start(TimerMode::Repeated, BITRATE_POLL, move || on_poll(()));
        } else {
            self.bitrate_timer.stop();
            if self.osd.borrow_mut().clear_debit() {
                self.osd_timer.stop();
                self.overlay.hide();
            }
        }
    }

    fn clear_osd(&self) {
        if self.osd.borrow_mut().clear() {
            self.osd_timer.stop();
        }
        self.overlay.hide();
    }

    // --- Plein écran ----------------------------------------------------------------------------------------------

    /// Le plein écran de macOS : la fenêtre a son propre bureau.
    fn set_fullscreen(&self, on: bool) {
        if self.is_window_fullscreen() != on || self.asked_fullscreen.get().is_some() {
            self.asked_fullscreen.set(Some(on));
            // macOS n'annonce pas une transition qu'il refuse.
            let on_limit = self.callback(|app, ()| {
                if app.asked_fullscreen.take().is_some() {
                    app.on_fullscreen_settled(app.is_window_fullscreen());
                }
            });
            self.fullscreen_timer.start(TimerMode::SingleShot, FULLSCREEN_LIMIT, move || on_limit(()));
        }
        self.main.window().set_fullscreen(on);
        if on {
            let now = self.now();
            self.bar_idle.borrow_mut().reset(now);
            self.cursor_idle.borrow_mut().reset(now);
            let on_poll = self.callback(|app, ()| app.poll_idle());
            self.idle_timer.start(TimerMode::Repeated, IDLE_POLL, move || on_poll(()));
        } else {
            self.idle_timer.stop();
            self.hide_bar();
            self.main.set_cursor_hidden(false);
        }
    }

    /// Le bouton vert ou Mission Control ont pu changer l'état sans passer par le modèle. `is_full` : ce que macOS a
    /// atteint, sa transition finie. Pendant qu'elle dure, seule compte la dernière demande faite ici.
    fn follow_fullscreen(&self, is_full: bool) {
        if let Some(asked) = self.asked_fullscreen.get() {
            if asked == is_full {
                self.asked_fullscreen.set(None);
            }
            return;
        }
        let (is_known, has_video) = {
            let model = self.model.borrow();
            (model.is_fullscreen(), model.has_video())
        };
        if is_full && !is_known && has_video {
            self.change(|model| model.perform(ActionId::ToggleFullscreen));
        } else if !is_full && is_known {
            self.change(|model| model.perform(ActionId::ExitFullscreen));
        }
    }

    /// Fin d'une transition. winit a remis la fenêtre au niveau normal.
    fn on_fullscreen_settled(&self, is_full: bool) {
        self.follow_fullscreen(is_full);
        if !is_full {
            self.apply_window_level();
        }
    }

    fn is_window_fullscreen(&self) -> bool {
        self.window.styleMask().contains(NSWindowStyleMask::FullScreen)
    }

    /// La transition vers le plein écran dure environ une seconde : une fenêtre fille montrée avant resterait sur l'autre
    /// bureau.
    fn is_settled_in_fullscreen(&self) -> bool {
        self.model.borrow().is_fullscreen() && self.is_window_fullscreen()
    }

    fn poll_idle(&self) {
        let is_bar_visible = self.bar.borrow().as_ref().is_some_and(ChildWindow::is_visible);
        if !is_bar_visible && !self.bar_idle.borrow().is_hidden() && self.is_settled_in_fullscreen() {
            // Les 3 secondes se comptent depuis son apparition.
            self.bar_idle.borrow_mut().reset(self.now());
            self.show_bar();
        }
        let now = self.now();
        let is_bar_focused =
            self.bar.borrow().as_ref().is_some_and(|bar| bar.component().get_controls_focused() && bar.is_key())
                || self.model.borrow().chapters_open();
        if self.bar_idle.borrow_mut().poll(now, is_bar_focused) {
            self.hide_bar();
        }
        if self.cursor_idle.borrow_mut().poll(now, false) {
            self.main.set_cursor_hidden(true);
        }
    }

    /// Zone réservée sous `ChapterPanel` en plein écran : du haut de la barre au bord bas de la fenêtre.
    fn fullscreen_bar_reserved_height(&self) -> f32 {
        let win = self.window.frame();
        let bar = bottom_strip(win, BAR_HEIGHT, BAR_MARGIN);
        let bar_top = bar.origin.y + bar.size.height;
        (bar_top - win.origin.y).max(0.0) as f32
    }

    fn show_bar(&self) {
        if !self.is_settled_in_fullscreen() || self.main.get_capture_prompt() != 0 {
            return;
        }
        let frame = bottom_strip(self.window.frame(), BAR_HEIGHT, BAR_MARGIN);
        if let Some(bar) = self.bar.borrow().as_ref() {
            self.main.set_fullscreen_bar_height(self.fullscreen_bar_reserved_height());
            return bar.show(frame);
        }
        // Sans barre, le plein écran reste utilisable au clavier et par les menus.
        let Ok(bar) = ChildWindow::create(self.main.window(), frame, false, BarWindow::new) else { return };
        self.wire_bar(bar.component());
        panels::show_model_in_bar(bar.component(), &self.model.borrow());
        *self.bar.borrow_mut() = Some(bar);
    }

    fn wire_bar(&self, bar: &BarWindow) {
        self.keep_menus_over(bar.window());
        announce_platform(&bar.global::<Platform>());
        apply_theme_to_bar(bar, &self.theme.borrow());
        wire_seek_time_bar(bar);
        bar.set_show_chapter_markers(self.main.get_pref_show_chapter_markers());
        bar.global::<utsushi_ui::view::SeekTime>().on_bubble_label({
            let weak = self.weak.clone();
            move |seconds| match weak.upgrade() {
                Some(app) => panels::chapter_bubble_label(
                    &app.main,
                    &app.model.borrow(),
                    app.main.get_pref_show_chapter_markers(),
                    seconds,
                ),
                None => utsushi_ui::temps::seek_time_label(seconds).into(),
            }
        });
        let weak = self.weak.clone();
        bar.on_key_event(move |text, command, option, shift, repeat| {
            let modifiers = Modifiers { ctrl: command, alt: option, shift };
            weak.upgrade().is_some_and(|app| app.on_key(&text, modifiers, repeat, true))
        });
        bar.on_action(self.callback(|app, name: slint::SharedString| {
            app.on_activity();
            app.on_action_name(&name);
            app.restore_focus_after_bar_click();
        }));
        bar.on_seek_to(self.callback(|app, seconds| {
            app.on_seek(seconds);
            app.restore_focus_after_bar_click();
        }));
        let on_moved = self.callback(|app, ()| app.on_activity());
        bar.on_pointer_moved(move || on_moved(()));
    }

    /// Rend la clé clavier à `self.window` seulement si la barre plein écran l'avait (pas de vol de focus).
    fn return_key_from_bar(&self) {
        if self.bar.borrow().as_ref().is_some_and(|bar| bar.is_key()) {
            self.window.makeKeyAndOrderFront(None);
        }
    }

    fn hide_bar(&self) {
        if let Some(bar) = self.bar.borrow().as_ref() {
            bar.hide();
        }
    }

    /// Indique si la barre du plein ecran est actuellement la fenetre cle (a lire avant `hide_bar`).
    fn bar_has_foreground(&self) -> bool {
        self.bar.borrow().as_ref().is_some_and(ChildWindow::is_key)
    }

    /// Rend le premier plan a la fenetre du lecteur si la barre etait la fenetre cle avant d'etre masquee.
    fn return_foreground_from_bar(&self, bar_had_foreground: bool) {
        if bar_had_foreground {
            self.window.makeKeyAndOrderFront(None);
        }
    }

    /// Apres un clic ou un glissement souris sur la barre du plein ecran (sans focus clavier dans la barre),
    /// rend aussitot la fenetre cle au lecteur pour que les fleches agissent sans attendre `IDLE_DELAY` (3 s).
    fn restore_focus_after_bar_click(&self) {
        let controls_focused = self.bar.borrow().as_ref().is_some_and(|bar| bar.component().get_controls_focused());
        if panels::should_return_focus_after_bar_click(controls_focused, self.bar_has_foreground()) {
            self.return_foreground_from_bar(true);
            self.main.invoke_focus_window();
        }
    }

    fn focus_bar(&self) {
        if self.main.get_capture_prompt() != 0 {
            return;
        }
        self.on_activity();
        self.show_bar();
        if let Some(bar) = self.bar.borrow().as_ref() {
            bar.focus();
            bar.component().invoke_focus_first();
        }
    }

    // --- Panneaux -------------------------------------------------------------------------------------------------

    fn set_shortcuts_open(&self, is_open: bool) {
        if !is_open {
            if let Some(panel) = self.shortcuts.borrow().as_ref() {
                panel.hide();
            }
            return;
        }
        let frame = centered(self.window.frame(), SHORTCUTS_SIZE);
        if let Some(panel) = self.shortcuts.borrow().as_ref() {
            panel.show(frame);
            return panel.component().invoke_take_focus();
        }
        let Ok(panel) = ChildWindow::create(self.main.window(), frame, true, ShortcutsWindow::new) else {
            self.model.borrow_mut().close_shortcuts();
            return;
        };
        let window = panel.component();
        self.keep_menus_over(window.window());
        apply_theme_to_shortcuts(window, &self.theme.borrow());
        panels::show_shortcuts(window, macos_entries(self.model.borrow().table()));
        let on_close = self.callback(|app, ()| app.change(|model| model.perform(ActionId::CloseShortcuts)));
        window.on_close_requested(move || on_close(()));
        let state = ContextState { shortcuts_shown: true, ..ContextState::default() };
        window.on_key_event(self.panel_keys(state, ActionId::CloseShortcuts));
        window.invoke_take_focus();
        *self.shortcuts.borrow_mut() = Some(panel);
    }

    /// Dans un panneau, seule la touche qui le ferme agit.
    fn panel_keys(
        &self,
        state: ContextState,
        close: ActionId,
    ) -> impl Fn(slint::SharedString, bool, bool, bool) -> bool + 'static {
        let weak = self.weak.clone();
        move |text, command, option, shift| {
            let Some(app) = weak.upgrade() else { return false };
            let input = input_from_slint_on_macos(&text, Modifiers { ctrl: command, alt: option, shift });
            let action = input.and_then(|input| app.model.borrow().table().resolve(input, state));
            if action != Some(close) {
                return false;
            }
            if close == ActionId::CloseProperties {
                app.close_properties();
            } else {
                app.change(|model| model.perform(close));
            }
            true
        }
    }

    fn open_properties(&self) {
        if self.properties.borrow().is_none() {
            let size = NSSize::new(540.0, 450.0);
            let frame = centered(self.window.frame(), size);
            let Ok(panel) = ChildWindow::create(self.main.window(), frame, true, PropertiesWindow::new) else { return };
            let window = panel.component();
            self.keep_menus_over(window.window());
            apply_theme_to_properties(window, &self.theme.borrow());
            let on_close = self.callback(|app, ()| app.close_properties());
            window.on_close_requested(move || on_close(()));
            let on_copy = self.callback(|app, ()| app.copy_properties());
            window.on_copy_requested(move || on_copy(()));
            let state = ContextState { properties_shown: true, ..ContextState::default() };
            window.on_key_event(self.panel_keys(state, ActionId::CloseProperties));
            *self.properties.borrow_mut() = Some(panel);
        }
        self.show_properties();
        if let Some(panel) = self.properties.borrow().as_ref() {
            let window = panel.component();
            let size = NSSize::new(window.get_content_width().into(), window.get_content_height().into());
            panel.show(centered(self.window.frame(), size));
            window.invoke_take_focus();
        }
    }

    fn close_properties(&self) {
        if let Some(panel) = self.properties.borrow().as_ref() {
            panel.hide();
        }
    }

    /// Met à jour le panneau des propriétés, s'il existe.
    fn show_properties(&self) {
        if let Some(panel) = self.properties.borrow().as_ref() {
            panels::show_properties(panel.component(), self.file_properties().as_ref());
        }
    }

    fn file_properties(&self) -> Option<utsushi_ui::properties::FileProperties> {
        let file = self.file.borrow();
        let file = file.as_ref()?;
        let (info, size) = file.probe.as_ref()?;
        Some(panels::from_probe(Some(&file.path.to_string_lossy()), *size, info, self.language()))
    }

    fn copy_properties(&self) {
        let is_copied = self
            .file_properties()
            .is_some_and(|properties| system::copy(&properties.format_clipboard_text(self.language())));
        if let Some(panel) = self.properties.borrow().as_ref() {
            panel.component().set_copy_state(if is_copied { 1 } else { 2 });
        }
    }

    // --- Préférences ----------------------------------------------------------------------------------------------

    fn language(&self) -> Language {
        self.settings.get().language
    }

    fn on_preference(&self, name: &str, value: i32) {
        if self.storage.change(name, value) {
            if self.storage.is_private() {
                self.stop_tracking();
            }
            self.apply_settings();
        }
    }

    /// Effacer vaut aussi pour le fichier ouvert : le quitter ne doit rien réécrire.
    fn erase_positions(&self, erase: impl FnOnce(&mut Data) -> bool) {
        self.stop_tracking();
        self.storage.erase(erase);
    }

    fn stop_tracking(&self) {
        if let Some(file) = self.file.borrow_mut().as_mut() {
            file.is_untracked = true;
            file.resume_at = None;
        }
    }

    /// Les données ont changé : la fenêtre et le moteur suivent.
    fn apply_settings(&self) {
        let settings = self.storage.settings();
        let before = self.settings.replace(settings);
        if before.language != settings.language {
            self.apply_language();
        }
        if before.theme != settings.theme {
            self.apply_theme(settings.theme);
        }
        if before.color != settings.color {
            self.send(EngineCommand::SetColor(settings.color));
        }
        if before.is_always_on_top != settings.is_always_on_top {
            self.apply_window_level();
        }
        self.storage.show(&self.main);
        // Le mode privé et la langue valent aussi pour ce que macOS affiche.
        self.refresh();
    }

    fn apply_window_level(&self) {
        let is_on_top = self.settings.get().is_always_on_top;
        let level = if is_on_top { WindowLevel::AlwaysOnTop } else { WindowLevel::Normal };
        self.main.window().with_winit_window(|window| window.set_window_level(level));
    }

    fn on_exclusions_changed(&self) {
        if let Some(file) = self.file.borrow_mut().as_mut() {
            file.is_excluded = self.storage.is_excluded(&file.path);
        }
        self.storage.show(&self.main);
        self.refresh();
    }

    fn exclude_folder(&self) {
        let prompt = self.main.global::<Texts>().get_add_folder();
        let then = self.callback(|app, path: PathBuf| {
            app.storage.change_exclusions(|data| data.add_exclusion(&path));
            app.on_exclusions_changed();
        });
        system::pick(&self.window, Pick::Folder, &prompt, then);
    }

    fn choose_capture_dir(&self) {
        let prompt = self.main.global::<Texts>().get_dialog_capture_folder();
        let then = self.callback(|app, path: PathBuf| {
            let _ = app.storage.set_capture_dir(Some(path));
            app.storage.show(&app.main);
        });
        system::pick(&self.window, Pick::Folder, &prompt, then);
    }

    fn capture_image_to_file(&self) {
        let Some(flight_guard) = self.capture_in_flight.try_acquire() else { return };
        let (tx, rx) = std::sync::mpsc::channel();
        self.send(EngineCommand::Capture(tx));
        let _ = std::thread::Builder::new().name("utsushi-capture-wait".into()).spawn(move || {
            let Ok(result) = rx.recv() else { return };
            match result {
                Ok(capture) => {
                    let _ = slint::invoke_from_event_loop(move || {
                        with_app(move |app| app.on_capture_ready_for_file(capture, flight_guard));
                    });
                }
                Err(utsushi_render::RenderError::NothingToShow) => {}
                Err(_) => {
                    drop(flight_guard);
                    let _ = slint::invoke_from_event_loop(|| {
                        with_app(|app| {
                            app.show_osd(OsdMessage::CaptureError(utsushi_ui::osd::CaptureErrorKind::Failed))
                        });
                    });
                }
            }
        });
    }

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

    fn cancel_pending_capture(&self) {
        self.model.borrow_mut().set_capture_prompt_open(false);
        self.main.set_capture_prompt(0);
        *self.pending_capture.borrow_mut() = None;
    }

    fn on_capture_ready_for_file(
        &self,
        capture: utsushi_render::Capture,
        flight_guard: crate::capture::CaptureFlightGuard,
    ) {
        match self.storage.capture_dir() {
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
                with_app(move |app| match outcome {
                    crate::capture::CaptureSaveOutcome::Saved(msg) | crate::capture::CaptureSaveOutcome::Error(msg) => {
                        drop(flight_guard);
                        app.show_osd(msg);
                    }
                    crate::capture::CaptureSaveOutcome::FolderMissing(cap) => {
                        app.open_capture_prompt(2, None, cap, flight_guard);
                    }
                });
            });
        });
    }

    fn on_capture_prompt_choose(&self) {
        self.model.borrow_mut().set_capture_prompt_open(false);
        self.main.set_capture_prompt(0);
        if self.pending_capture.borrow().is_none() {
            return;
        }
        let prompt = self.main.global::<Texts>().get_dialog_capture_folder();
        let then = self.callback(|app, choice: Option<PathBuf>| {
            let Some((capture, flight_guard)) = app.pending_capture.borrow_mut().take() else { return };
            let Some(dir) = choice else {
                drop(flight_guard);
                return;
            };
            let saved = app.storage.set_capture_dir(Some(dir.clone()));
            app.storage.show(&app.main);
            let note = crate::capture::capture_dir_save_note(saved);
            app.save_captured_frame(capture, dir, note, flight_guard);
        });
        system::pick_optional(&self.window, Pick::Folder, &prompt, then);
    }

    fn on_capture_prompt_cancel(&self) {
        self.cancel_pending_capture();
    }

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
                        with_app(move |app| app.show_osd(msg));
                    });
                }),
                Err(utsushi_render::RenderError::NothingToShow) => {}
                Err(_) => {
                    drop(flight_guard);
                    let _ = slint::invoke_from_event_loop(|| {
                        with_app(|app| {
                            app.show_osd(OsdMessage::CaptureError(utsushi_ui::osd::CaptureErrorKind::Failed))
                        });
                    });
                }
            }
        });
    }

    fn menu_labels(&self) -> impl Fn(&str) -> String {
        let main = self.main.clone_strong();
        move |name| main.global::<Texts>().invoke_mac_menu(name.into()).into()
    }

    fn apply_language(&self) {
        // Les traductions sont dans le programme : la bascule n'échoue pas.
        let _ = self.language().apply();
        let label = self.menu_labels();
        if let Some(menus) = self.menus.borrow_mut().as_mut() {
            menus.set_language(self.mtm, self.model.borrow().table(), &label);
        }
        self.show_properties();
    }

    fn apply_theme(&self, id: ThemeId) {
        // Le thème reste celui d'avant si le nouveau est illisible.
        let Ok(theme) = Theme::builtin(id) else { return };
        apply_theme_to_main(&self.main, &theme);
        self.overlay.set_theme(&theme);
        if let Some(bar) = self.bar.borrow().as_ref() {
            apply_theme_to_bar(bar.component(), &theme);
        }
        if let Some(panel) = self.shortcuts.borrow().as_ref() {
            apply_theme_to_shortcuts(panel.component(), &theme);
        }
        if let Some(panel) = self.properties.borrow().as_ref() {
            apply_theme_to_properties(panel.component(), &theme);
        }
        *self.theme.borrow_mut() = theme;
    }

    // --- Menus ----------------------------------------------------------------------------------------------------

    fn menu_state(&self, action: ActionId) -> ItemState {
        let model = self.model.borrow();
        let has_file = model.has_video() && !model.preferences_open() && !model.notice_shown();
        let is_enabled = match action {
            ActionId::Open
            | ActionId::OpenFolder
            | ActionId::Preferences
            | ActionId::Shortcuts
            | ActionId::Properties
            | ActionId::CloseFile
            | ActionId::ToggleAlwaysOnTop => true,
            ActionId::CaptureImage | ActionId::CopyImage => model.has_video(),
            ActionId::TogglePlaylist => !model.playlist().is_empty(),
            ActionId::ToggleChapters => {
                model.video_interactive() && !model.is_minimal() && !model.chapters().is_empty()
            }
            ActionId::TogglePlaylistShuffle => has_file && !model.playlist().is_empty(),
            ActionId::GotoTime | ActionId::OpenEndChoice => has_file && !model.is_fullscreen(),
            ActionId::NextChapter | ActionId::PreviousChapter => has_file && !model.chapters().is_empty(),
            _ => has_file,
        };
        let is_checked = match action {
            ActionId::ToggleMute => model.is_muted(),
            ActionId::ToggleFileLoop => model.file_loop(),
            ActionId::ToggleFullscreen => model.is_fullscreen(),
            ActionId::ToggleMinimal => model.is_minimal(),
            ActionId::TogglePlaylist => model.playlist().is_open(),
            ActionId::ToggleChapters => model.chapters_open(),
            ActionId::TogglePlaylistShuffle => model.playlist().is_shuffled(),
            ActionId::ToggleRemaining => model.remaining(),
            ActionId::ToggleBitrate => model.is_bitrate_shown(),
            ActionId::ToggleAlwaysOnTop => self.settings.get().is_always_on_top,
            _ => false,
        };
        ItemState { is_enabled, is_checked }
    }

    // --- Fermeture ------------------------------------------------------------------------------------------------

    fn quit(&self) {
        let _ = slint::quit_event_loop();
    }

    /// Ce qu'on retrouvera à la prochaine ouverture : la position du fichier et la place de la fenêtre.
    fn save_session(&self) {
        self.leave_file();
        system::forget_dialog_folder();
        if self.volume_timer.running() {
            self.save_volume();
        }
        if let Some(placement) = window::placement_of(&self.window) {
            self.storage.remember_window(placement);
        }
    }

    /// Le moteur s'arrête avant que la vue ne disparaisse.
    fn shut_down(&self) {
        self.cancel_pending_capture();
        self.save_session();
        self.guard.borrow_mut().update(false);
        self.idle_timer.stop();
        self.fullscreen_timer.stop();
        self.osd_timer.stop();
        self.bitrate_timer.stop();
        drop(self.engine.take());
        self.watches.borrow_mut().clear();
        *self.bar.borrow_mut() = None;
        *self.shortcuts.borrow_mut() = None;
        *self.properties.borrow_mut() = None;
        let _ = self.main.hide();
    }

    // --- Observation (essais) --------------------------------------------------------------------------------------

    pub fn model(&self) -> std::cell::Ref<'_, Model> {
        self.model.borrow()
    }

    pub fn window(&self) -> &NSWindow {
        &self.window
    }

    pub fn main_window(&self) -> &MainWindow {
        &self.main
    }

    pub fn osd_text(&self) -> Option<String> {
        self.overlay.text()
    }

    pub fn is_always_on_top(&self) -> bool {
        self.settings.get().is_always_on_top
    }

    pub fn is_bar_visible(&self) -> bool {
        self.bar.borrow().as_ref().is_some_and(ChildWindow::is_visible)
    }

    pub fn is_properties_visible(&self) -> bool {
        self.properties.borrow().as_ref().is_some_and(ChildWindow::is_visible)
    }
}

struct MenuCommands(Weak<App>);

impl Commands for MenuCommands {
    fn perform(&self, action: ActionId) {
        if let Some(app) = self.0.upgrade() {
            app.on_menu(action);
        }
    }

    fn state(&self, action: ActionId) -> ItemState {
        self.0.upgrade().map(|app| app.menu_state(action)).unwrap_or_default()
    }

    fn is_typing(&self) -> bool {
        self.0.upgrade().is_some_and(|app| app.model.borrow().goto_open())
    }

    fn quit(&self) {
        if let Some(app) = self.0.upgrade() {
            app.quit();
        }
    }
}

fn is_scroll_momentum(mtm: MainThreadMarker) -> bool {
    let event = NSApplication::sharedApplication(mtm).currentEvent();
    event.is_some_and(|event| is_scroll(&event) && event.momentumPhase() != NSEventPhase::empty())
}

fn is_scroll_natural(mtm: MainThreadMarker) -> bool {
    let event = NSApplication::sharedApplication(mtm).currentEvent();
    event.is_some_and(|event| is_scroll(&event) && event.isDirectionInvertedFromDevice())
}

fn is_scroll(event: &objc2_app_kit::NSEvent) -> bool {
    event.r#type() == objc2_app_kit::NSEventType::ScrollWheel
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn un_fichier_garde_un_seul_chemin() {
        let root = std::env::temp_dir().join(format!("ZZ-TEST-chemin-{}", std::process::id()));
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::write(root.join("a/film.mov"), b"DEMO").unwrap();
        std::fs::write(root.join("film.mov"), b"DEMO").unwrap();
        std::os::unix::fs::symlink(root.join("a/b"), root.join("lien")).unwrap();
        let film = root.join("a/film.mov");
        assert_eq!(resolved(film.clone()), film);
        assert_eq!(resolved(root.join("a/b/../film.mov")), film);
        // Par le lien, `..` est le parent de sa cible : a/film.mov, pas film.mov.
        assert_eq!(resolved(root.join("lien/../film.mov")), film.canonicalize().unwrap());
        let missing = root.join("a/../absent.mov");
        assert_eq!(resolved(missing.clone()), missing);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn les_fils_sont_a_cote_du_lecteur_ou_dans_le_paquet() {
        assert_eq!(children_of(Path::new("/DEMO/debug/utsushi")), Path::new("/DEMO/debug"));
        let packaged = Path::new("/DEMO/Utsushi.app/Contents/MacOS/utsushi");
        assert_eq!(children_of(packaged), Path::new("/DEMO/Utsushi.app/Contents/Helpers"));
    }
}
