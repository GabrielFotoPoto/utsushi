//! La fenêtre du lecteur : relie le modèle d'interface (`utsushi-ui`), le moteur de lecture, les fenêtres Win32
//! (fenêtre fille de la vidéo, barre du plein écran) et le système (dialogue d'ouverture, anti-veille).
//!
//! Tout part du modèle : clavier, souris, boutons et événements du moteur produisent des [`Effect`] que
//! [`App::apply`] exécute. Ce fichier ne décide rien d'autre que le câblage et ne lit aucune touche (C39).
#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slint::winit_030::WinitWindowAccessor;
use slint::winit_030::winit::dpi::{PhysicalPosition, PhysicalSize};
use slint::winit_030::winit::event::WindowEvent;
use slint::winit_030::winit::platform::windows::WindowAttributesExtWindows;
use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::winit::window::WindowAttributes;
use slint::{CloseRequestResponse, ComponentHandle, Timer, TimerMode};
use utsushi_render::{ColorSetting, LogicalRect, VideoWindow, to_physical};
use utsushi_ui::actions::{ActionId, ActionTable, Gesture, Input, Modifiers, input_from_slint};
use utsushi_ui::cmdline::{Command, checked_path};
use utsushi_ui::idle::{IDLE_DELAY, IdleTimer};
use utsushi_ui::model::{Effect, Model, Screen};
use utsushi_ui::power::{SleepGuard, WindowsExecutionState};
use utsushi_ui::theme::{Theme, ThemeId};
use utsushi_ui::wheel::WheelAccumulator;
use utsushi_ui::{BarWindow, Language, MainWindow, Texts, apply_theme_to_bar, apply_theme_to_main, format_time};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Globalization::GetUserDefaultUILanguage;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowRect, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow,
    SetWindowPos, ShowWindow,
};

use crate::dialog::{self, FilterNames};
use crate::engine::{Command as EngineCommand, Engine, EngineConfig, Event, Started, VideoTarget};

/// Hauteur logique de la barre du plein écran et marge à son bord (C37).
const BAR_HEIGHT: f32 = 72.0;
const BAR_MARGIN: f32 = 24.0;
/// Pas de la vérification d'inactivité en plein écran (la barre se masque après 3 s).
const IDLE_POLL: Duration = Duration::from_millis(200);
/// Un second fichier déposé presque en même temps que le premier est ignoré (un seul fichier à la fois).
const DROP_WINDOW: Duration = Duration::from_millis(400);

/// Réglages que l'application lit au démarrage. **Point de branchement du sous-lot 1.9** (préférences) : ce lot
/// ne les stocke pas, il les reçoit ; 1.9 les remplira depuis `%LOCALAPPDATA%\Utsushi\` avant d'appeler [`run`].
#[derive(Debug, Clone, Copy, Default)]
pub struct Settings {
    pub theme: ThemeId,
    /// Matrice de couleur choisie (C31) ; `Auto` par défaut.
    pub color: ColorSetting,
    /// Langue choisie ; `None` : celle du système (C23, C31). Changer de langue ensuite : [`Language::apply`].
    pub language: Option<Language>,
}

/// Ce que 1.9 branchera : l'ouverture du panneau des préférences (l'action `preferences` de C39 l'appelle).
#[derive(Default)]
pub struct Hooks {
    pub open_preferences: Option<Box<dyn Fn()>>,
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

type Rect = (i32, i32, u32, u32);

thread_local! {
    /// Propriétaire de la prochaine fenêtre Slint créée (0 : fenêtre ordinaire) et son emplacement (C37).
    static NEXT_OWNER: Cell<isize> = const { Cell::new(0) };
    static NEXT_RECT: Cell<Rect> = const { Cell::new((0, 0, 100, 72)) };
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

/// Attributs winit de la barre : possédée par la fenêtre du lecteur, sans bordure ni entrée dans la barre des tâches,
/// **sans activation** (elle ne vole pas le focus clavier : essai C37). La fenêtre du lecteur reste ordinaire.
fn window_attributes(attributes: WindowAttributes) -> WindowAttributes {
    let owner = NEXT_OWNER.get();
    if owner == 0 {
        return attributes;
    }
    let (x, y, width, height) = NEXT_RECT.get();
    attributes
        .with_position(PhysicalPosition::new(x, y))
        .with_inner_size(PhysicalSize::new(width, height))
        .with_owner_window(owner)
        .with_active(false)
        .with_skip_taskbar(true)
        .with_decorations(false)
        .with_resizable(false)
}

fn hwnd_of(window: &slint::Window) -> Option<HWND> {
    window
        .with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as *mut _)),
            _ => None,
        })
        .flatten()
}

fn rect_of(hwnd: HWND) -> Rect {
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

/// Lance l'application : crée la fenêtre, le moteur, ouvre le fichier de la ligne de commande et rend la main à la
/// fermeture de la fenêtre.
pub fn run(command: Command, settings: Settings, hooks: Hooks) -> Result<(), StartError> {
    Theme::validate_builtin().map_err(|(id, error)| StartError::Theme(format!("{id:?} : {error}")))?;
    let theme = Theme::builtin(settings.theme).map_err(|e| StartError::Theme(e.to_string()))?;
    let table = ActionTable::standard().map_err(|e| StartError::Table(e.to_string()))?;
    let decode_exe = sibling_exe("utsushi-decode")?;
    let analyze_exe = sibling_exe("utsushi-analyze-child")?;

    // Moteur logiciel de Slint pour toute l'interface (D1, mesure C37).
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .with_winit_window_attributes_hook(window_attributes)
        .select()
        .map_err(|e| StartError::Window(e.to_string()))?;

    let main = MainWindow::new().map_err(|e| StartError::Window(e.to_string()))?;
    // La langue se choisit après la première fenêtre (exigence de Slint) : celle du réglage, sinon celle du système.
    Language::resolve(settings.language, system_language()).apply().map_err(|e| StartError::Language(e.to_string()))?;
    apply_theme_to_main(&main, &theme);
    main.show().map_err(|e| StartError::Window(e.to_string()))?;
    // La fenêtre système n'existe qu'après le premier tour de la boucle d'événements : la suite s'y fait.
    let pending =
        Rc::new(RefCell::new(Some(Setup { main, theme, table, decode_exe, analyze_exe, command, settings, hooks })));
    let failure: Rc<RefCell<Option<StartError>>> = Rc::default();
    finish_setup(pending, failure.clone(), 0);
    let result = slint::run_event_loop().map_err(|e| StartError::Window(e.to_string()));
    if let Some(app) = APP.with(|slot| slot.borrow_mut().take()) {
        app.shutdown();
    }
    match failure.borrow_mut().take() {
        Some(error) => Err(error),
        None => result,
    }
}

/// Tout ce qu'il faut pour créer l'application une fois la fenêtre système disponible.
struct Setup {
    main: MainWindow,
    theme: Theme,
    table: ActionTable,
    decode_exe: PathBuf,
    analyze_exe: PathBuf,
    command: Command,
    settings: Settings,
    hooks: Hooks,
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
    let Setup { main, theme, table, decode_exe, analyze_exe, command, settings, hooks } = setup;
    let main_hwnd =
        hwnd_of(main.window()).ok_or_else(|| StartError::Window("poignée de fenêtre indisponible".into()))?;
    let video = VideoWindow::create(main_hwnd.0 as isize).map_err(|e| StartError::Window(e.to_string()))?;
    // Cachée jusqu'à la première image : pendant l'ouverture, la zone montre l'interface.
    // SAFETY : fenêtre fille créée à l'instant sur ce fil.
    let _ = unsafe { ShowWindow(HWND(video.hwnd() as *mut _), SW_HIDE) };

    let size = main.window().size();
    let queue: Arc<Mutex<VecDeque<Event>>> = Arc::default();
    let sink_queue = queue.clone();
    let engine = Engine::start(
        EngineConfig {
            decode_exe,
            analyze_exe,
            timeouts: utsushi_process::Timeouts::default(),
            color: settings.color,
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

    let app = Rc::new(App {
        main,
        main_hwnd,
        bar: RefCell::new(None),
        model: RefCell::new(Model::new(table)),
        engine: RefCell::new(Some(engine)),
        video: RefCell::new(Some(video)),
        queue,
        theme,
        guard: RefCell::new(SleepGuard::new(WindowsExecutionState)),
        bar_idle: RefCell::new(IdleTimer::new(IDLE_DELAY, Duration::ZERO)),
        cursor_idle: RefCell::new(IdleTimer::new(IDLE_DELAY, Duration::ZERO)),
        wheel: RefCell::new(WheelAccumulator::new()),
        idle_timer: Timer::default(),
        origin: Instant::now(),
        last_video_rect: Cell::new(None),
        last_drop: Cell::new(None),
        fullscreen_on_start: Cell::new(command.fullscreen),
        hooks,
    });
    app.wire(Rc::downgrade(&app));
    // La zone vidéo est déjà posée : les rappels de position n'étaient pas encore branchés quand elle l'a été.
    let main = &app.main;
    app.place_video(LogicalRect { x: main.get_vx(), y: main.get_vy(), width: main.get_vw(), height: main.get_vh() });
    APP.with(|slot| *slot.borrow_mut() = Some(app.clone()));
    app.refresh();
    if let Some(path) = command.open {
        app.open_path(path);
    }
    Ok(())
}

struct App {
    main: MainWindow,
    main_hwnd: HWND,
    bar: RefCell<Option<BarWindow>>,
    model: RefCell<Model>,
    engine: RefCell<Option<Engine>>,
    video: RefCell<Option<VideoWindow>>,
    queue: Arc<Mutex<VecDeque<Event>>>,
    theme: Theme,
    guard: RefCell<SleepGuard<WindowsExecutionState>>,
    bar_idle: RefCell<IdleTimer>,
    cursor_idle: RefCell<IdleTimer>,
    wheel: RefCell<WheelAccumulator>,
    idle_timer: Timer,
    origin: Instant,
    last_video_rect: Cell<Option<(LogicalRect, f32)>>,
    last_drop: Cell<Option<Instant>>,
    fullscreen_on_start: Cell<bool>,
    hooks: Hooks,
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
            move |text, ctrl, alt, shift| with_app(&weak).is_some_and(|app| app.on_key(&text, ctrl, alt, shift, false))
        });
        self.main.on_action({
            let weak = weak.clone();
            move |name| {
                if let Some(app) = with_app(&weak) {
                    app.on_action(&name);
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
                    app.on_input(Input::Gesture(gesture));
                }
            }
        });
        self.main.on_wheel({
            let weak = weak.clone();
            move |delta| {
                if let Some(app) = with_app(&weak) {
                    let notches = app.wheel.borrow_mut().push(delta);
                    for gesture in notches {
                        app.on_input(Input::Gesture(gesture));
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
        self.main.window().on_close_requested({
            let weak = weak.clone();
            move || {
                if let Some(app) = with_app(&weak) {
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
                slint::winit_030::EventResult::Propagate
            }
        });
    }

    // --- Entrées ------------------------------------------------------------------------------------------------

    /// `from_bar` : la touche vient de la barre du plein écran. Tab y parcourt alors ses contrôles (le modèle ne le
    /// lie pas), au lieu de ramener au premier (C21).
    fn on_key(&self, text: &str, ctrl: bool, alt: bool, shift: bool, from_bar: bool) -> bool {
        self.on_activity();
        let Some(input) = input_from_slint(text, Modifiers { ctrl, alt, shift }) else { return false };
        self.model.borrow_mut().set_bar_focused(from_bar);
        let bound = self.model.borrow().is_bound(input);
        if bound {
            self.on_input(input);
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

    fn on_seek(&self, target_us: i64) {
        let effects = self.model.borrow_mut().seek_absolute(target_us);
        self.apply(effects);
    }

    fn on_drop(&self, path: PathBuf) {
        let recent = self.last_drop.replace(Some(Instant::now())).is_some_and(|at| at.elapsed() < DROP_WINDOW);
        if !recent {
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
                Effect::OpenDialog => self.open_dialog(),
                Effect::Pause => self.send(EngineCommand::Pause),
                Effect::Resume => self.send(EngineCommand::Resume),
                Effect::Seek { target_us, serial } => self.send(EngineCommand::Seek { target_us, serial }),
                Effect::SetFullscreen(on) => self.set_fullscreen(on),
                Effect::OpenPreferences => {
                    if let Some(open) = &self.hooks.open_preferences {
                        open();
                    }
                }
                Effect::FocusBar => self.focus_bar(),
            }
        }
        self.refresh();
    }

    fn send(&self, command: EngineCommand) {
        if let Some(engine) = self.engine.borrow().as_ref() {
            engine.send(command);
        }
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
            Err(_) => {
                let effects =
                    self.model.borrow_mut().failed(utsushi_ui::UserError::new(utsushi_ui::ErrorKind::Internal));
                self.apply(effects);
            }
        }
    }

    /// Ouvre un fichier : ligne de commande, dialogue ou glisser-déposer suivent ce seul chemin. Le chemin va au
    /// moteur, qui l'ouvre ; il ne figure dans aucun message ni journal (C29) et n'est jamais transmis aux fils (C14).
    fn open_path(&self, path: PathBuf) {
        // Même contrôle que la ligne de commande (C42) : chemin vide ou trop long refusé, sans l'afficher.
        let Ok(path) = checked_path(path.into_os_string()) else {
            let effects = self.model.borrow_mut().failed(utsushi_ui::UserError::new(utsushi_ui::ErrorKind::OpenFailed));
            self.apply(effects);
            return;
        };
        let (effects, serial) = {
            let mut model = self.model.borrow_mut();
            let effects = model.opening();
            (effects, model.seek_serial())
        };
        self.send(EngineCommand::Open { path, serial });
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
                self.model.borrow_mut().started(started.duration_us);
                self.set_notice(matrix_notice(&started));
                if self.fullscreen_on_start.replace(false) {
                    effects = self.model.borrow_mut().perform(ActionId::ToggleFullscreen);
                }
                // La zone vidéo devient visible et se redessine avec la première image.
                self.show_video(true);
                if let Some(engine) = self.engine.borrow().as_ref() {
                    let size = self.video_size();
                    engine.send(EngineCommand::Resize { width: size.0, height: size.1 });
                }
            }
            Event::Position { us, serial } => self.model.borrow_mut().position(us, serial),
            Event::Ended => self.model.borrow_mut().ended(),
            Event::Failed(error) => {
                effects = self.model.borrow_mut().failed(error);
                self.set_notice(None);
            }
        }
        self.apply(effects);
    }

    // --- Affichage ------------------------------------------------------------------------------------------------------

    /// Pousse l'état du modèle vers les fenêtres et l'anti-veille.
    fn refresh(&self) {
        let model = self.model.borrow();
        let (screen, error_kind) = match model.screen() {
            Screen::Empty => (0, ""),
            Screen::Opening => (1, ""),
            Screen::Video => (2, ""),
            Screen::Error(error) => (3, error.kind.id()),
        };
        let main = &self.main;
        main.set_screen(screen);
        // Les textes sont traduits par l'interface (`ui/texts.slint`) : le programme ne donne que des identifiants.
        main.set_error_kind(error_kind.into());
        main.set_playing(model.is_playing());
        main.set_fullscreen(model.is_fullscreen());
        let (position, duration) = (model.position_us(), model.duration_us());
        main.set_position_seconds(seconds(position));
        main.set_duration_seconds(seconds(duration));
        main.set_position_text(format_time(position).into());
        main.set_duration_text(format_time(duration).into());
        main.set_status(model.status().code());
        if let Some(bar) = self.bar.borrow().as_ref() {
            bar.set_playing(model.is_playing());
            bar.set_position_seconds(seconds(position));
            bar.set_duration_seconds(seconds(duration));
            bar.set_position_text(format_time(position).into());
            bar.set_duration_text(format_time(duration).into());
        }
        self.show_video(model.has_video());
        self.guard.borrow_mut().update(model.is_playing());
    }

    /// Note sur la matrice de couleur devinée (C5) : le nom de la matrice et le nombre de lignes, ou rien.
    fn set_notice(&self, notice: Option<(&'static str, i32)>) {
        let (matrix, lines) = notice.unwrap_or(("", 0));
        self.main.set_notice_matrix(matrix.into());
        self.main.set_notice_lines(lines);
    }

    fn show_video(&self, visible: bool) {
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
        self.send(EngineCommand::Resize { width: physical.width, height: physical.height });
    }

    fn video_size(&self) -> (u32, u32) {
        self.last_video_rect.get().map_or((1, 1), |(logical, scale)| {
            let physical = to_physical(logical, scale);
            (physical.width, physical.height)
        })
    }

    // --- Plein écran et barre (C37) ------------------------------------------------------------------------------------------

    fn set_fullscreen(&self, on: bool) {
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
            let bar_had_foreground = self.bar_hwnd().is_some_and(|hwnd| unsafe { GetForegroundWindow() } == hwnd);
            self.hide_bar();
            if bar_had_foreground {
                // SAFETY : fenêtre du lecteur, vivante ; l'utilisateur vient d'appuyer sur une touche dans ce processus.
                let _ = unsafe { SetForegroundWindow(self.main_hwnd) };
            }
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
        if self.bar.borrow().is_some() {
            self.place_bar(true);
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
        NEXT_RECT.set(self.bar_rect());
        NEXT_OWNER.set(self.main_hwnd.0 as isize);
        let created = BarWindow::new();
        NEXT_OWNER.set(0);
        let Ok(bar) = created else { return };
        apply_theme_to_bar(&bar, &self.theme);
        let weak = APP.with(|slot| slot.borrow().as_ref().map(Rc::downgrade));
        bar.on_key_event({
            let weak = weak.clone();
            move |text, ctrl, alt, shift| {
                weak.as_ref().and_then(Weak::upgrade).is_some_and(|app| app.on_key(&text, ctrl, alt, shift, true))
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
            return;
        }
        *self.bar.borrow_mut() = Some(bar);
        self.refresh();
    }

    fn bar_hwnd(&self) -> Option<HWND> {
        self.bar.borrow().as_ref().and_then(|bar| hwnd_of(bar.window()))
    }

    /// Pose la barre au bas de l'écran ; `visible` la montre sans activation (`SW_SHOWNOACTIVATE`) ou la cache.
    fn place_bar(&self, visible: bool) {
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

    /// Tab en plein écran : la barre reçoit le focus clavier (C37, atteignable au clavier).
    fn focus_bar(&self) {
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
        let bar_focused = self.bar.borrow().as_ref().is_some_and(BarWindow::get_controls_focused);
        if self.bar_idle.borrow_mut().poll(now, bar_focused) {
            // Si la barre avait le premier plan, il revient à la fenêtre du lecteur (sinon un autre programme le prendrait) ;
            // rien n'est activé si la barre ne l'avait pas : pas de vol de focus.
            let had_foreground = self.bar_hwnd().is_some_and(|hwnd| unsafe { GetForegroundWindow() } == hwnd);
            self.hide_bar();
            if had_foreground {
                // SAFETY : fenêtre du lecteur, vivante ; l'utilisateur interagissait avec ce processus.
                let _ = unsafe { SetForegroundWindow(self.main_hwnd) };
            }
            self.main.invoke_focus_window();
        }
        if self.cursor_idle.borrow_mut().poll(now, false) {
            self.main.set_cursor_hidden(true);
        }
    }

    // --- Fermeture --------------------------------------------------------------------------------------------------------------

    /// Arrête le moteur (fils tués, rendu libéré) **avant** de détruire la fenêtre fille de la vidéo.
    fn shutdown(&self) {
        self.idle_timer.stop();
        if let Some(engine) = self.engine.borrow_mut().take() {
            engine.shutdown();
        }
        self.guard.borrow_mut().update(false);
        if let Some(bar) = self.bar.borrow_mut().take() {
            let _ = bar.hide();
        }
        self.video.borrow_mut().take();
    }
}

fn seconds(us: i64) -> f32 {
    (us.max(0) as f64 / 1_000_000.0) as f32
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

#[cfg(test)]
mod tests {
    use super::*;
    use utsushi_render::Matrix;

    fn started(guessed: bool, matrix: Matrix) -> Started {
        Started { duration_us: 1, width: 1920, height: 1080, matrix, matrix_guessed: guessed }
    }

    #[test]
    fn given_a_guessed_matrix_when_started_then_the_user_is_told_and_otherwise_nothing_is_shown() {
        assert_eq!(matrix_notice(&started(true, Matrix::Bt709)), Some(("BT.709", 1080)));
        assert_eq!(matrix_notice(&started(true, Matrix::Bt601)), Some(("BT.601", 1080)));
        assert_eq!(matrix_notice(&started(false, Matrix::Bt709)), None);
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
}
