//! Spike S73 (jetable) : une fenetre Slint (moteur logiciel) possedee, a fond transparent, insensible a la souris et
//! sans activation, posee au-dessus de la fenetre fille wgpu DX12 de la video, peut-elle porter le texte superpose
//! (OSD, sous-titres) ? Voir `RAPPORT.md`.
//!
//! Le programme se pilote lui-meme (chronologie interne) : aucune touche, aucune souris envoyees, aucun
//! `SetForegroundWindow`, aucune capture du bureau (`PrintWindow` d'une seule fenetre a la fois seulement).
//! Modes (premier argument) : `probe`, `track`, `fail`, `bench`, `demo`. Voir `README.md`.
#![allow(unsafe_code)]

mod bench;
#[path = "../../../crates/utsushi-render/tests/support/mod.rs"]
mod support;
mod wgc;
mod win;

use bench::Stats;
use slint::winit_030::winit::dpi::{PhysicalPosition, PhysicalSize};
use slint::winit_030::winit::event::WindowEvent;
use slint::winit_030::winit::platform::windows::WindowAttributesExtWindows;
use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::winit::window::{WindowAttributes, WindowLevel};
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::ComponentHandle;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::{self, Relaxed};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use utsushi_render::{
    Decision, Pacer, PhysicalRect, Presented, Renderer, RendererConfig, SourceProcess, VideoWindow, WindowTarget,
};
use win::{hwnd, rect_of, rect_text};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::SetWindowSubclass;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindow, IsIconic, IsWindowVisible, SetLayeredWindowAttributes, SetWindowPos, ShowWindow, GW_OWNER, LWA_ALPHA,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_RESTORE, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};

slint::include_modules!();

type Res<T> = Result<T, Box<dyn std::error::Error>>;
type Rect = (i32, i32, u32, u32);

/// Facon de creer et de rendre la superposition transparente (voir `RAPPORT.md`).
#[derive(Clone, Copy, PartialEq, Debug)]
enum Variant {
    /// `with_transparent(true)` (DwmEnableBlurBehindWindow de winit) + `set_cursor_hittest(false)` (WS_EX_LAYERED | WS_EX_TRANSPARENT).
    Blur,
    /// `with_transparent(true)` seul : aucun style de clic traversant.
    BlurNoHit,
    /// `with_transparent(true)` + sous-classement qui repond HTTRANSPARENT a WM_NCHITTEST (pas de WS_EX_LAYERED).
    BlurHttransparent,
    /// Sans `with_transparent` : ce que donne Slint seul (reference).
    Opaque,
    /// Comme `Blur` puis `SetLayeredWindowAttributes(255, LWA_ALPHA)`.
    BlurLayeredAttr,
    /// WS_EX_LAYERED | WS_EX_TRANSPARENT, pixels pris par `take_snapshot` et poses par `UpdateLayeredWindow`.
    Ulw,
}

impl Variant {
    fn from_env() -> Variant {
        match std::env::var("S73_VARIANT").as_deref() {
            Ok("blur-nohit") => Variant::BlurNoHit,
            Ok("blur-httransparent") => Variant::BlurHttransparent,
            Ok("opaque") => Variant::Opaque,
            Ok("blur-layeredattr") => Variant::BlurLayeredAttr,
            Ok("ulw") => Variant::Ulw,
            _ => Variant::Blur,
        }
    }
    fn transparent_attribute(self) -> bool {
        !matches!(self, Variant::Opaque | Variant::Ulw)
    }
}

thread_local! {
    /// HWND du proprietaire de la prochaine fenetre Slint creee (0 : fenetre du lecteur).
    static NEXT_OWNER: Cell<isize> = const { Cell::new(0) };
    static NEXT_RECT: Cell<Rect> = const { Cell::new((0, 0, 100, 64)) };
    static NEXT_TRANSPARENT: Cell<bool> = const { Cell::new(true) };
}

fn log(key: &str, value: impl std::fmt::Display) {
    println!("S73 {key}={value}");
}

fn env_flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v != "0")
}

fn hwnd_of(window: &slint::Window) -> Option<HWND> {
    window
        .with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut _)),
            _ => None,
        })
        .flatten()
}

/// Attributs winit : le lecteur ne s'active jamais (le premier plan reste a l'utilisateur) ; la superposition est
/// possedee, sans bordure ni entree dans la barre des taches, sans activation.
fn window_attributes(attributes: WindowAttributes) -> WindowAttributes {
    let owner = NEXT_OWNER.get();
    if owner == 0 {
        let attributes = attributes.with_active(false);
        return if env_flag("S73_TOPMOST") { attributes.with_window_level(WindowLevel::AlwaysOnTop) } else { attributes };
    }
    let (x, y, w, h) = NEXT_RECT.get();
    attributes
        .with_position(PhysicalPosition::new(x, y))
        .with_inner_size(PhysicalSize::new(w, h))
        .with_owner_window(owner)
        .with_active(false)
        .with_skip_taskbar(true)
        .with_decorations(false)
        .with_resizable(false)
        .with_transparent(NEXT_TRANSPARENT.get())
}

// ---------------------------------------------------------------------------------------------------------------
// Video : le producteur de synthese de utsushi-render (tests/support) joue le fils de decodage, comme en C37.

fn source_size() -> (u32, u32) {
    if std::env::var("S73_SIZE").is_ok_and(|v| v == "720p") { (1280, 720) } else { (1920, 1080) }
}

fn play(
    child: isize,
    size: (u32, u32),
    resize: mpsc::Receiver<(u32, u32)>,
    stop: Arc<AtomicBool>,
    stats: &Stats,
) -> Res<String> {
    // SAFETY : la fenetre fille est detruite par le fil de l'interface apres la fin de ce fil (jointure).
    let target = unsafe { WindowTarget::from_hwnd(child, size.0, size.1) };
    let mut renderer = Renderer::new(RendererConfig::default(), Some(target))?;
    let (width, height) = source_size();
    let spec = support::Spec { width, height, ..Default::default() };
    let mut producer = support::Producer::new(renderer.luid(), spec)?;
    let report = renderer.import_pool(&producer.pool_init(renderer.luid()), SourceProcess::Current)?;
    let mut free: Vec<usize> = (0..report.slots).collect();
    let (mut pacer, started, mut frame, mut shown) = (Pacer::default(), Instant::now(), 0u32, 0u32);
    let mut last_shown: Option<Instant> = None;
    while !stop.load(Ordering::Acquire) {
        if let Some((w, h)) = resize.try_iter().last() {
            renderer.resize(w, h)?;
        }
        free.extend(renderer.take_releasable()?.into_iter().map(|r| r.slot as usize));
        let Some(slot) = free.pop() else {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        };
        let pts = i64::from(frame) * 1_000_000 / 60;
        let now = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        match pacer.decide(pts, now) {
            Decision::Wait(d) => {
                free.push(slot);
                std::thread::sleep(d.min(Duration::from_millis(8)));
            }
            Decision::Drop => {
                free.push(slot);
                frame += 1;
                stats.dropped.fetch_add(1, Relaxed);
            }
            Decision::Show => {
                let value = producer.produce(slot, frame);
                if renderer.show(slot as u32, value)? == Presented::Skipped {
                    free.push(slot);
                    std::thread::sleep(Duration::from_millis(8));
                    continue;
                }
                frame += 1;
                shown += 1;
                let now = Instant::now();
                if let Some(previous) = last_shown.replace(now) {
                    let gap = u64::try_from(now.duration_since(previous).as_micros()).unwrap_or(u64::MAX);
                    if gap > bench::SLOW_GAP_US {
                        stats.slow.fetch_add(1, Relaxed);
                    }
                    stats.max_gap_us.fetch_max(gap, Relaxed);
                }
                stats.shown.fetch_add(1, Relaxed);
            }
        }
    }
    Ok(format!("{shown} images en {:.1} s sur {}", started.elapsed().as_secs_f32(), renderer.adapter_name()))
}

// ---------------------------------------------------------------------------------------------------------------

struct App {
    main: MainWindow,
    child: RefCell<Option<VideoWindow>>,
    resize_tx: RefCell<Option<mpsc::Sender<(u32, u32)>>>,
    stop: Arc<AtomicBool>,
    thread: RefCell<Option<std::thread::JoinHandle<Result<String, String>>>>,
    stats: Arc<Stats>,
    overlay: RefCell<Option<OverlayWindow>>,
    text_timer: RefCell<Option<slint::Timer>>,
    variant: Variant,
    fg_start: Cell<isize>,
    fg_checks: Cell<u32>,
    /// Nombre de fois ou le premier plan appartenait a notre processus (doit rester 0 : rien ne s'active).
    fg_ours: Cell<u32>,
    /// Nombre de changements du premier plan depuis le debut (l'utilisateur travaille : bruit possible).
    fg_changed: Cell<u32>,
    syncs: Cell<u32>,
}

impl App {
    fn new(variant: Variant) -> Res<Rc<App>> {
        Ok(Rc::new(App {
            main: MainWindow::new()?,
            child: RefCell::new(None),
            resize_tx: RefCell::new(None),
            stop: Arc::new(AtomicBool::new(false)),
            thread: RefCell::new(None),
            stats: Arc::new(Stats::default()),
            overlay: RefCell::new(None),
            text_timer: RefCell::new(None),
            variant,
            fg_start: Cell::new(win::foreground()),
            fg_checks: Cell::new(0),
            fg_ours: Cell::new(0),
            fg_changed: Cell::new(0),
            syncs: Cell::new(0),
        }))
    }

    fn main_hwnd(&self) -> HWND {
        hwnd_of(self.main.window()).expect("HWND de la fenetre du lecteur")
    }

    fn child_hwnd(&self) -> Option<HWND> {
        self.child.borrow().as_ref().map(|c| hwnd(c.hwnd()))
    }

    fn overlay_hwnd(&self) -> Option<HWND> {
        self.overlay.borrow().as_ref().and_then(|o| hwnd_of(o.window()))
    }

    /// Le premier plan est-il reste a l'utilisateur ? Compte les cas ou il serait a nous.
    fn check_foreground(&self, label: &str) -> bool {
        let fg = win::foreground();
        self.fg_checks.set(self.fg_checks.get() + 1);
        let ours = win::process_of(fg) == std::process::id();
        if ours {
            self.fg_ours.set(self.fg_ours.get() + 1);
            log(&format!("fg.ours_at.{label}"), format!("{fg:#x}"));
        }
        if fg != self.fg_start.get() {
            self.fg_changed.set(self.fg_changed.get() + 1);
            self.fg_start.set(fg);
        }
        !ours
    }

    /// Rectangle d'ecran de la video (pixels physiques), tel que le systeme le donne.
    fn video_rect(&self) -> Option<Rect> {
        let r = rect_of(self.child_hwnd()?);
        Some((r.left, r.top, (r.right - r.left).max(1) as u32, (r.bottom - r.top).max(1) as u32))
    }

    /// Cree la superposition (une fois), possedee par la fenetre du lecteur, posee sur la video. `owner` force un
    /// proprietaire (essai d'echec). Les styles qui exigent le HWND s'appliquent apres un tour de boucle (`finish_overlay`).
    fn create_overlay(&self, owner: Option<isize>) -> Result<(), String> {
        let started = Instant::now();
        let rect = self.video_rect().ok_or("pas de fenetre video")?;
        NEXT_RECT.set(rect);
        NEXT_OWNER.set(owner.unwrap_or(self.main_hwnd().0 as isize));
        NEXT_TRANSPARENT.set(self.variant.transparent_attribute());
        let overlay = OverlayWindow::new();
        NEXT_OWNER.set(0);
        let overlay = overlay.map_err(|e| format!("composant : {e}"))?;
        overlay.set_shadow(!env_flag("S73_NOSHADOW"));
        let shown = overlay.show();
        log("overlay.show_call_ms", started.elapsed().as_millis());
        *self.overlay.borrow_mut() = Some(overlay);
        shown.map_err(|e| format!("show : {e}"))
    }

    /// Styles propres a la variante, a appliquer quand la fenetre systeme existe.
    fn finish_overlay(&self) {
        let Some(h) = self.overlay_hwnd() else {
            log("overlay.hwnd_available", false);
            return;
        };
        {
            let overlay = self.overlay.borrow();
            let Some(overlay) = overlay.as_ref() else { return };
            let hittest_off = || {
                let _ = overlay.window().with_winit_window(|w| w.set_cursor_hittest(false));
            };
            match self.variant {
                Variant::Blur | Variant::Opaque => hittest_off(),
                Variant::BlurNoHit => {}
                Variant::BlurHttransparent => {
                    // SAFETY : sous-classement d'une fenetre de ce processus, sur son fil ; la procedure ne dereference rien.
                    let ok = unsafe { SetWindowSubclass(h, Some(win::http_transparent), 73, 0) };
                    log("overlay.subclass", ok.as_bool());
                }
                Variant::BlurLayeredAttr => {
                    hittest_off();
                    // SAFETY : fenetre de ce processus.
                    let r = unsafe { SetLayeredWindowAttributes(h, windows::Win32::Foundation::COLORREF(0), 255, LWA_ALPHA) };
                    log("overlay.set_layered_attributes", r.is_ok());
                }
                Variant::Ulw => win::change_ex_style(h, (WS_EX_LAYERED | WS_EX_TRANSPARENT).0, 0),
            }
        }
        self.harden();
        self.refresh_layered();
    }

    /// Bits de style poses a la main (apres ceux que winit pose lui-meme : winit reecrit le style etendu en entier a
    /// chaque changement d'un de ses drapeaux, et au masquage puis a la remontree).
    fn harden(&self) {
        if let Some(h) = self.overlay_hwnd() {
            win::change_ex_style(h, (WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW).0, 0);
            if self.variant == Variant::Ulw {
                win::change_ex_style(h, (WS_EX_LAYERED | WS_EX_TRANSPARENT).0, 0);
            }
        }
    }

    /// Variante `Ulw` : pose les pixels du rendu logiciel de Slint par `UpdateLayeredWindow` ; renvoie la duree.
    fn refresh_layered(&self) -> Option<Duration> {
        if self.variant != Variant::Ulw {
            return None;
        }
        let h = self.overlay_hwnd()?;
        let overlay = self.overlay.borrow();
        let snapshot = overlay.as_ref()?.window().take_snapshot().ok()?;
        let r = rect_of(h);
        win::update_layered(h, snapshot.width(), snapshot.height(), snapshot.as_bytes(), (r.left, r.top))
    }

    /// Suivi de la video : la superposition prend la position et la taille de la fenetre fille (pixels physiques).
    fn sync_overlay(self: &Rc<Self>) {
        let (Some(o), Some(want)) = (self.overlay_hwnd(), self.video_rect()) else { return };
        let have = rect_of(o);
        let have = (have.left, have.top, (have.right - have.left) as u32, (have.bottom - have.top) as u32);
        if have == want {
            return;
        }
        // SAFETY : fenetre de ce processus ; ni activation ni changement d'ordre Z.
        unsafe {
            let _ = SetWindowPos(o, None, want.0, want.1, want.2 as i32, want.3 as i32, SWP_NOACTIVATE | SWP_NOZORDER);
        }
        self.syncs.set(self.syncs.get() + 1);
        if self.variant == Variant::Ulw && (have.2, have.3) != (want.2, want.3) {
            // Une fenetre en couches garde ses pixels : une taille nouvelle demande un nouveau rendu, apres le
            // redimensionnement de Slint.
            let weak = Rc::downgrade(self);
            slint::Timer::single_shot(Duration::from_millis(30), move || {
                if let Some(app) = weak.upgrade() {
                    app.refresh_layered();
                }
            });
        }
    }

    fn set_texts(&self, osd: &str, subtitle: &str) {
        if let Some(o) = self.overlay.borrow().as_ref() {
            o.set_osd(osd.into());
            o.set_subtitle(subtitle.into());
        }
        self.refresh_layered();
        self.check_foreground("text");
    }

    fn drop_overlay(&self) {
        self.text_timer.borrow_mut().take();
        if let Some(o) = self.overlay.borrow_mut().take() {
            let _ = o.hide();
        }
    }

    fn start_texts(self: &Rc<Self>, period: Duration) {
        let (weak, n) = (Rc::downgrade(self), Cell::new(0u32));
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, period, move || {
            let Some(app) = weak.upgrade() else { return };
            n.set(n.get() + 1);
            let k = n.get();
            app.set_texts(&format!("+{} s", k % 100), &format!("Image {k} : ça brille, ÀÉÎÕÜ, gjpqy"));
        });
        *self.text_timer.borrow_mut() = Some(timer);
    }

    fn stop_texts(&self) {
        self.text_timer.borrow_mut().take();
    }
}

fn after(ms: u64, f: impl FnOnce() + 'static) {
    slint::Timer::single_shot(Duration::from_millis(ms), f);
}

/// Chronologie : `step(dt, f)` lance `f` `dt` ms apres l'etape precedente.
struct Timeline(u64);
impl Timeline {
    fn step(&mut self, dt: u64, f: impl FnOnce() + 'static) -> &mut Self {
        self.0 += dt;
        after(self.0, f);
        self
    }
}

/// Place la video (fenetre fille) sur la zone video et fait suivre la superposition aux deplacements et tailles.
fn wire(app: &Rc<App>) {
    let weak = Rc::downgrade(app);
    app.main.on_video_rect(move |x, y, w, h| {
        let Some(app) = weak.upgrade() else { return };
        let s = app.main.window().scale_factor();
        let px = |v: f32| (v * s).round() as i32;
        if let Some(child) = app.child.borrow().as_ref() {
            let rect = PhysicalRect { x: px(x), y: px(y), width: px(w).max(1) as u32, height: px(h).max(1) as u32 };
            let _ = child.place(rect);
            if let Some(tx) = app.resize_tx.borrow().as_ref() {
                let _ = tx.send((rect.width, rect.height));
            }
        }
        app.sync_overlay();
    });
    let weak: Weak<App> = Rc::downgrade(app);
    app.main.window().on_winit_window_event(move |_, event| {
        let follows = matches!(
            event,
            WindowEvent::Moved(_) | WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } | WindowEvent::Occluded(_)
        );
        if let (true, Some(app)) = (follows, weak.upgrade()) {
            app.sync_overlay();
        }
        EventResult::Propagate
    });
}

/// Cree la fenetre fille et lance la video de synthese.
fn start_video(app: &Rc<App>) {
    let parent = app.main_hwnd().0 as isize;
    match VideoWindow::create(parent) {
        Ok(child) => {
            let s = app.main.window().scale_factor();
            let rect = PhysicalRect {
                x: (app.main.get_vx() * s).round() as i32,
                y: (app.main.get_vy() * s).round() as i32,
                width: ((app.main.get_vw() * s).round() as u32).max(1),
                height: ((app.main.get_vh() * s).round() as u32).max(1),
            };
            let _ = child.place(rect);
            let (tx, rx) = mpsc::channel();
            let (h, stop, stats) = (child.hwnd(), app.stop.clone(), app.stats.clone());
            *app.thread.borrow_mut() = Some(std::thread::spawn(move || {
                play(h, (rect.width, rect.height), rx, stop, &stats).map_err(|e| e.to_string())
            }));
            *app.resize_tx.borrow_mut() = Some(tx);
            *app.child.borrow_mut() = Some(child);
            log("video.started_rect", format!("{},{} {}x{}", rect.x, rect.y, rect.width, rect.height));
        }
        Err(e) => log("video.error", e),
    }
}

fn monitors_log() {
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, _: LPARAM) -> windows::core::BOOL {
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let (mut dx, mut dy) = (0u32, 0u32);
        // SAFETY : lecture de l'etat d'un ecran ; les structures sont locales.
        unsafe {
            let _ = GetMonitorInfoW(m, &mut info);
            let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        }
        log("monitor", format!("{} dpi={dx} ({}%) primary={}", rect_text(info.rcMonitor), dx * 100 / 96, info.dwFlags & 1 != 0));
        true.into()
    }
    // SAFETY : enumeration en lecture seule.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(0));
    }
}

/// Place la fenetre du lecteur (pixels physiques) : `S73_MAIN=x,y,largeur,hauteur`.
fn place_main(app: &App) {
    let spec = std::env::var("S73_MAIN").unwrap_or_else(|_| "100,100,1400,900".into());
    let v: Vec<i32> = spec.split(',').filter_map(|s| s.trim().parse().ok()).collect();
    if let [x, y, w, h] = v[..] {
        app.main.window().set_position(slint::PhysicalPosition::new(x, y));
        app.main.window().set_size(slint::PhysicalSize::new(w as u32, h as u32));
    }
}

fn main() -> Res<()> {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "probe".into());
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name(std::env::var("S73_RENDERER").unwrap_or_else(|_| "software".into()))
        .with_winit_window_attributes_hook(window_attributes)
        .select()?;
    let variant = Variant::from_env();
    log("mode", &mode);
    log("variant", format!("{variant:?}"));
    let app = App::new(variant)?;
    wire(&app);
    app.main.show()?;
    place_main(&app);

    let a = app.clone();
    after(300, move || {
        monitors_log();
        log("main.scale_factor", a.main.window().scale_factor());
        // SAFETY : lecture du DPI d'une fenetre de ce processus.
        log("main.dpi", unsafe { GetDpiForWindow(a.main_hwnd()) });
        log("main.rect", rect_text(rect_of(a.main_hwnd())));
        log("fg.start_is_ours", win::process_of(win::foreground()) == std::process::id());
    });
    let a = app.clone();
    after(1000, move || start_video(&a));

    match mode.as_str() {
        "probe" => probe(&app),
        "track" => track(&app),
        "fail" => fail(&app),
        "bench" => bench_mode(&app),
        "demo" => demo(&app),
        other => return Err(format!("mode inconnu : {other}").into()),
    }

    // La creation de la fenetre de superposition echoue DANS la boucle (`show()` rend Ok) : la boucle rend l'erreur.
    // Le mode `fail` la relance : c'est la reprise que le lecteur de production devra coder.
    let mut restarts = 0;
    loop {
        let looped = slint::run_event_loop();
        log("event_loop.result", format!("{looped:?}"));
        match looped {
            Err(_) if mode == "fail" && restarts < 3 => {
                restarts += 1;
                app.drop_overlay();
                // SAFETY : lecture d'etat.
                let alive = unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(app.main_hwnd())) }.as_bool();
                log("echec.apres_boucle.fenetre_lecteur_existe", alive);
            }
            other => {
                other?;
                break;
            }
        }
    }
    log("event_loop.relances", restarts);
    app.stop.store(true, Ordering::Release);
    if let Some(t) = app.thread.borrow_mut().take() {
        match t.join() {
            Ok(Ok(summary)) => log("video", summary),
            Ok(Err(e)) => log("video.error", e),
            Err(_) => log("video.error", "le fil de rendu a plante"),
        }
    }
    log("fg.checks", app.fg_checks.get());
    log("fg.ours_count", app.fg_ours.get());
    log("fg.changes_by_user_or_system", app.fg_changed.get());
    // La superposition et la fenetre fille disparaissent avant la fenetre du lecteur.
    app.drop_overlay();
    app.child.borrow_mut().take();
    Ok(())
}

fn quit_after(app: &Rc<App>, ms: u64) {
    let a = app.clone();
    after(ms, move || {
        a.stop.store(true, Ordering::Release);
        let _ = slint::quit_event_loop();
    });
}

// ---------------------------------------------------------------------------------------------------------------
// Mode probe : rendu, alpha, styles, clic, focus, masquage, reduction, plein ecran, sans touche ni souris.

fn describe_overlay(app: &App, label: &str) {
    let main = app.main_hwnd();
    let Some(o) = app.overlay_hwnd() else {
        log(&format!("{label}.overlay"), "absent");
        return;
    };
    let child = app.child_hwnd().unwrap_or_default();
    let ex = win::ex_style(o);
    log(&format!("{label}.overlay_hwnd"), format!("{:#x}", o.0 as isize));
    log(&format!("{label}.overlay_ex"), format!("{ex:#010x} {}", win::ex_style_names(ex)));
    // SAFETY : lectures d'etat de fenetres de ce processus.
    unsafe {
        log(&format!("{label}.overlay_visible"), IsWindowVisible(o).as_bool());
        log(&format!("{label}.owner_is_main"), GetWindow(o, GW_OWNER).is_ok_and(|w| w == main));
        log(&format!("{label}.dpi_main_overlay"), format!("{} {}", GetDpiForWindow(main), GetDpiForWindow(o)));
    }
    log(&format!("{label}.overlay_rect"), rect_text(rect_of(o)));
    log(&format!("{label}.child_rect"), rect_text(rect_of(child)));
    log(&format!("{label}.main_rect"), rect_text(rect_of(main)));
    log(&format!("{label}.overlay_above_main"), win::is_above(o, main));
    log(&format!("{label}.overlay_is_foreground"), win::foreground() == o.0 as isize);
    app.check_foreground(label);
}

fn hit_log(app: &App, label: &str) {
    let (Some(o), Some(c)) = (app.overlay_hwnd(), app.child_hwnd()) else { return };
    let r = rect_of(o);
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let s = app.main.window().scale_factor();
    let pts = [
        ("centre", POINT { x: r.left + w / 2, y: r.top + h / 2 }),
        ("osd", POINT { x: r.left + (60.0 * s) as i32, y: r.top + (45.0 * s) as i32 }),
        ("sous-titre", POINT { x: r.left + w / 2, y: r.bottom - (45.0 * s) as i32 }),
    ];
    for (name, p) in pts {
        let hits = win::hit_tests(app.main_hwnd(), c, o, p);
        let who = |v: isize| {
            if v == o.0 as isize {
                "SUPERPOSITION"
            } else if v == c.0 as isize {
                "fenetre-fille-video"
            } else if v == app.main_hwnd().0 as isize {
                "fenetre-lecteur"
            } else {
                "autre"
            }
        };
        log(
            &format!("{label}.hit.{name}"),
            format!(
                "WindowFromPoint={} nchit_overlay={} nchit_child={} child_skip_transparent={}",
                who(hits.window_from_point),
                hits.nchit_overlay,
                hits.nchit_child,
                who(hits.child_skip_transparent)
            ),
        );
    }
}

fn alpha_log(label: &str, img: &win::Img, scale: f32) {
    let (zero, full, partial) = img.alpha_histogram();
    log(&format!("{label}.size"), format!("{}x{}", img.w, img.h));
    log(&format!("{label}.alpha_hist"), format!("zero={zero} full={full} partiel={partial}"));
    log(&format!("{label}.alpha_centre"), img.alpha(img.w / 2, img.h / 2));
    let row = img.h - (48.0 * scale) as i32;
    let first = (0..img.w).find(|&x| img.alpha(x, row) != 0);
    log(
        &format!("{label}.sous_titre_ligne_y{row}"),
        first.map_or("aucun pixel non transparent".into(), |x| {
            format!("1er pixel non nul x={x} alpha={} bgra={:08x}", img.alpha(x + 6, row), img.at(x + 6, row))
        }),
    );
    let near_a0 = img.px.iter().filter(|p| ((**p >> 24) as i32 - 0xa0).abs() <= 2).count();
    log(&format!("{label}.pixels_alpha_a0"), near_a0);
}

fn capture(app: &App, dir: &std::path::Path, tag: &str) {
    let (Some(o), Some(c)) = (app.overlay_hwnd(), app.child_hwnd()) else { return };
    let s = app.main.window().scale_factor();
    let ov0 = win::print_window(o, 0);
    let ov1 = win::print_window(o, 0xffff_ffff);
    match (&ov0, &ov1) {
        (Some(a), Some(b)) => {
            alpha_log(&format!("{tag}.overlay_fill0"), a, s);
            log(&format!("{tag}.overlay_fill_independent"), a.px == b.px);
            alpha_log(&format!("{tag}.overlay_fillF"), b, s);
            a.save_raw(&dir.join(format!("{tag}-printwindow-superposition.bgra")));
        }
        _ => log(&format!("{tag}.overlay_printwindow"), "echec"),
    }
    let Some(video) = win::print_window(c, 0xff00_0000) else {
        log(&format!("{tag}.video_printwindow"), "echec");
        return;
    };
    log(&format!("{tag}.video_printwindow"), format!("{}x{} centre={:08x}", video.w, video.h, video.at(video.w / 2, video.h / 2)));
    video.save_raw(&dir.join(format!("{tag}-video.bgra")));
    // Ce que DWM a compose pour la superposition SEULE (Windows.Graphics.Capture d'une fenetre), alpha compris, puis
    // composition hors ligne sur la video : on ne capture jamais ce qui est derriere.
    let (h, dir, tag) = (o.0 as isize, dir.to_path_buf(), tag.to_owned());
    std::thread::spawn(move || match wgc::capture_window(h) {
        Ok(img) => {
            alpha_log(&format!("{tag}.wgc_superposition"), &img, s);
            img.save_raw(&dir.join(format!("{tag}-wgc-superposition.bgra")));
            if (img.w, img.h) == (video.w, video.h) {
                win::compose_over(&video, &img).save_raw(&dir.join(format!("{tag}-composee-hors-ligne.bgra")));
            } else {
                log(&format!("{tag}.wgc_taille_differente"), format!("{}x{} contre {}x{}", img.w, img.h, video.w, video.h));
            }
        }
        Err(e) => log(&format!("{tag}.wgc_superposition"), format!("echec : {e}")),
    });
}

fn probe(app: &Rc<App>) {
    let out = std::path::PathBuf::from(std::env::var("S73_OUT").unwrap_or_else(|_| "captures/probe".into()));
    let mut t = Timeline(1000);
    let a = app.clone();
    t.step(1500, move || {
        log("dwm.flush_period_ms", format!("{:.2}", win::dwm_flush_period_ms(60)));
        a.check_foreground("avant-superposition");
        let r = a.create_overlay(None);
        log("overlay.create", format!("{r:?}"));
        a.check_foreground("apres-show");
    });
    let a = app.clone();
    t.step(700, move || {
        a.finish_overlay();
        describe_overlay(&a, "t1.apres-creation");
        hit_log(&a, "t1");
    });
    let (a, o) = (app.clone(), out.clone());
    t.step(700, move || capture(&a, &o, "t2-initial"));
    // Changements de texte sans recreation : meme HWND, premier plan intact.
    let a = app.clone();
    t.step(300, move || {
        let before = a.overlay_hwnd();
        for k in 0..20 {
            a.set_texts(&format!("+{} s", 5 * (k + 1)), &format!("Sous-titre numero {k}"));
        }
        log("texte.hwnd_inchange_apres_20_changements", a.overlay_hwnd() == before);
    });
    let (a, o) = (app.clone(), out.clone());
    t.step(500, move || {
        a.set_texts("+5 s", "Sous-titre de test : ça brille, ÀÉÎÕÜ, gjpqy");
        capture(&a, &o, "t3-apres-texte");
    });
    // Masquer puis remontrer.
    let a = app.clone();
    t.step(500, move || {
        let before = a.overlay_hwnd();
        if let Some(o) = a.overlay.borrow().as_ref() {
            let _ = o.hide();
        }
        // SAFETY : lecture d'etat.
        log("masquage.visible_apres_hide", a.overlay_hwnd().is_some_and(|h| unsafe { IsWindowVisible(h) }.as_bool()));
        a.check_foreground("apres-hide");
        let started = Instant::now();
        if let Some(o) = a.overlay.borrow().as_ref() {
            let _ = o.show();
        }
        log("masquage.show_call_ms", started.elapsed().as_millis());
        log("masquage.hwnd_inchange", a.overlay_hwnd() == before);
        a.check_foreground("apres-reshow");
    });
    let a = app.clone();
    t.step(500, move || {
        describe_overlay(&a, "t4.apres-reshow");
        hit_log(&a, "t4");
        a.harden();
        log("t4.ex_apres_reapplication", a.overlay_hwnd().map_or("-".into(), |h| win::ex_style_names(win::ex_style(h))));
        // Masquage et remontree par Win32 (ce que fait la barre de 1.7) : winit ne reecrit pas les styles.
        if let Some(h) = a.overlay_hwnd() {
            // SAFETY : fenetre de ce processus ; SW_SHOWNOACTIVATE ne donne pas le premier plan.
            unsafe {
                let _ = ShowWindow(h, SW_HIDE);
                log("win32.visible_apres_SW_HIDE", IsWindowVisible(h).as_bool());
                let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                log("win32.visible_apres_SW_SHOWNOACTIVATE", IsWindowVisible(h).as_bool());
            }
            log("win32.ex_apres_hide_show", win::ex_style_names(win::ex_style(h)));
            let o = h.0 as isize;
            std::thread::spawn(move || match wgc::capture_window(o) {
                Ok(img) => println!(
                    "S73 win32.wgc_apres_hide_show: {}x{} alpha centre={} (attendu 0) alpha_hist={:?}",
                    img.w,
                    img.h,
                    img.alpha(img.w / 2, img.h / 2),
                    img.alpha_histogram()
                ),
                Err(e) => println!("S73 win32.wgc_apres_hide_show=echec : {e}"),
            });
        }
        a.check_foreground("apres-hide-show-win32");
        // Reduction de la fenetre du lecteur sans activation, puis retour.
        // SAFETY : fenetre de ce processus ; SW_SHOWMINNOACTIVE ne donne pas le premier plan a une autre fenetre.
        unsafe {
            let _ = ShowWindow(a.main_hwnd(), SW_SHOWMINNOACTIVE);
        }
        // SAFETY : lecture d'etat.
        log("reduction.main_iconic", unsafe { IsIconic(a.main_hwnd()) }.as_bool());
        a.check_foreground("apres-reduction");
    });
    let a = app.clone();
    t.step(600, move || {
        // SAFETY : lecture d'etat.
        log("reduction.overlay_visible", a.overlay_hwnd().is_some_and(|h| unsafe { IsWindowVisible(h) }.as_bool()));
        log("reduction.overlay_rect", a.overlay_hwnd().map_or("-".into(), |h| rect_text(rect_of(h))));
        // SAFETY : fenetre de ce processus. SW_RESTORE peut activer ; le premier plan est verifie ensuite.
        unsafe {
            let _ = ShowWindow(a.main_hwnd(), SW_RESTORE);
        }
    });
    let a = app.clone();
    t.step(800, move || {
        // SAFETY : lecture d'etat.
        log("restauration.main_iconic", unsafe { IsIconic(a.main_hwnd()) }.as_bool());
        describe_overlay(&a, "t5.apres-restauration");
        a.check_foreground("apres-restauration");
    });
    // Plein ecran sans bordure.
    let a = app.clone();
    t.step(300, move || a.main.window().set_fullscreen(true));
    let (a, o) = (app.clone(), out.clone());
    t.step(1800, move || {
        a.sync_overlay();
        describe_overlay(&a, "t6.plein-ecran");
        hit_log(&a, "t6");
        capture(&a, &o, "t6-plein-ecran");
        log("plein-ecran.main_ex", win::ex_style_names(win::ex_style(a.main_hwnd())));
        log("plein-ecran.main_style_popup", win::style(a.main_hwnd()) & 0x8000_0000 != 0);
    });
    let a = app.clone();
    t.step(500, move || a.main.window().set_fullscreen(false));
    let a = app.clone();
    t.step(1800, move || {
        describe_overlay(&a, "t7.sortie-plein-ecran");
        a.check_foreground("sortie-plein-ecran");
        log("overlay.syncs_total", a.syncs.get());
    });
    quit_after(app, t.0 + 400);
}

// ---------------------------------------------------------------------------------------------------------------
// Mode fail : la creation de la fenetre de superposition echoue (proprietaire invalide) ; le lecteur continue-t-il ?

fn fail(app: &Rc<App>) {
    let mut t = Timeline(2500);
    let a = app.clone();
    t.step(0, move || {
        let shown_before = a.stats.shown.load(Relaxed);
        a.check_foreground("avant-echec");
        // Un proprietaire qui n'existe pas : CreateWindowEx echoue dans winit.
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| a.create_overlay(Some(0x7ffe_0001))));
        match r {
            Ok(r) => log("echec.create_overlay", format!("{r:?}")),
            Err(_) => log("echec.create_overlay", "PANIQUE (a attraper en production)"),
        }
        log("echec.overlay_present", a.overlay.borrow().is_some());
        log("echec.overlay_hwnd", a.overlay_hwnd().map_or("aucun".into(), |h| format!("{:#x}", h.0 as isize)));
        a.check_foreground("apres-echec");
        log("echec.images_avant", shown_before);
    });
    let a = app.clone();
    t.step(1500, move || {
        a.set_texts("+5 s", "texte sans fenetre");
        log("echec.images_1500ms_apres", a.stats.shown.load(Relaxed));
        // L'interface du lecteur reagit-elle encore (relance de la boucle) ? On redimensionne la fenetre : la fenetre
        // fille de la video doit suivre.
        let before = a.child_hwnd().map(|h| rect_text(rect_of(h)));
        let r = rect_of(a.main_hwnd());
        // SAFETY : fenetre de ce processus.
        unsafe {
            let _ = SetWindowPos(a.main_hwnd(), None, 0, 0, r.right - r.left - 300, r.bottom - r.top - 200, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
        let b = a.clone();
        after(400, move || {
            let now = b.child_hwnd().map(|h| rect_text(rect_of(h)));
            log("echec.fenetre_fille_suit_apres_relance", format!("avant={before:?} apres={now:?} suivie={}", before != now));
        });
    });
    let a = app.clone();
    t.step(1500, move || {
        log("echec.images_3000ms_apres", a.stats.shown.load(Relaxed));
        // SAFETY : lecture d'etat.
        log("echec.fenetre_lecteur_vivante", unsafe { IsWindowVisible(a.main_hwnd()) }.as_bool());
        // Rien dans l'interface ne bloque : on peut redemander la creation (avec le bon proprietaire).
        a.drop_overlay();
        let r = a.create_overlay(None);
        log("echec.recreation_ok", format!("{r:?}"));
    });
    let a = app.clone();
    t.step(800, move || {
        a.finish_overlay();
        describe_overlay(&a, "echec.apres-recreation");
    });
    quit_after(app, t.0 + 800);
}

// ---------------------------------------------------------------------------------------------------------------
// Mode track : suivi de la video par la superposition pendant un deplacement et un redimensionnement de la
// fenetre du lecteur (SetWindowPos depuis un autre fil, comme un glisser a la souris, sans souris).

fn percentile(v: &[f64], p: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let mut v = v.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    v[((v.len() - 1) as f64 * p).round() as usize]
}

fn spin_until(t0: Instant, ms: f64) {
    while t0.elapsed().as_secs_f64() * 1000.0 < ms {
        std::hint::spin_loop();
    }
}

fn corners(r: RECT) -> (i32, i32, i32, i32) {
    (r.left, r.top, r.right, r.bottom)
}

/// Fil pilote : chaque pas deplace ou redimensionne la fenetre du lecteur, puis attend que la fenetre fille change
/// (`child`) et que la superposition la rejoigne (`overlay`).
fn drive(main: isize, child: isize, overlay: isize, kind: &'static str, steps: i32) {
    let base = rect_of(hwnd(main));
    let (mut child_lag, mut overlay_lag, mut late, mut timeouts) = (Vec::new(), Vec::new(), 0u32, 0u32);
    for i in 0..steps {
        let prev = corners(rect_of(hwnd(child)));
        let t0 = Instant::now();
        // SAFETY : SetWindowPos sur la fenetre du lecteur de ce processus, depuis un autre fil (envoi synchrone).
        unsafe {
            if kind == "deplacement" {
                let (dx, dy) = ((i * 7) % 240, (i * 5) % 140);
                let _ = SetWindowPos(hwnd(main), None, base.left + dx, base.top + dy, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            } else {
                let (dw, dh) = ((i * 11) % 500, (i * 7) % 300);
                let (w, h) = (base.right - base.left - 200 + dw, base.bottom - base.top - 120 + dh);
                let _ = SetWindowPos(hwnd(main), None, 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
        let (mut t_child, mut t_match) = (None, None);
        while t0.elapsed() < Duration::from_millis(250) {
            let (c, o) = (corners(rect_of(hwnd(child))), corners(rect_of(hwnd(overlay))));
            if t_child.is_none() && c != prev {
                t_child = Some(t0.elapsed());
            }
            if t_child.is_some() && c == o {
                t_match = Some(t0.elapsed());
                break;
            }
            std::hint::spin_loop();
        }
        match (t_child, t_match) {
            (Some(c), Some(m)) => {
                child_lag.push(c.as_secs_f64() * 1e6);
                let lag = m.saturating_sub(c).as_secs_f64() * 1e6;
                overlay_lag.push(lag);
                if lag > 16_700.0 {
                    late += 1;
                }
            }
            _ => timeouts += 1,
        }
        spin_until(t0, 12.0);
    }
    println!(
        "S73 track.{kind}: pas={steps} mesures={} timeouts={timeouts} fenetre_fille_apres_ms: mediane={:.2} p95={:.2} max={:.2} | superposition_apres_la_fille_us: mediane={:.0} p95={:.0} max={:.0} | plus_d_une_image_de_retard={late}",
        child_lag.len(),
        percentile(&child_lag, 0.5) / 1000.0,
        percentile(&child_lag, 0.95) / 1000.0,
        percentile(&child_lag, 1.0) / 1000.0,
        percentile(&overlay_lag, 0.5),
        percentile(&overlay_lag, 0.95),
        percentile(&overlay_lag, 1.0),
    );
}

fn track(app: &Rc<App>) {
    let mut t = Timeline(1000);
    let a = app.clone();
    t.step(1500, move || {
        let r = a.create_overlay(None);
        log("overlay.create", format!("{r:?}"));
        a.start_texts(Duration::from_millis(100));
    });
    let a = app.clone();
    t.step(700, move || a.finish_overlay());
    let a = app.clone();
    t.step(500, move || {
        let h = |v: Option<HWND>| v.map_or(0, |h| h.0 as isize);
        let (m, c, o) = (a.main_hwnd().0 as isize, h(a.child_hwnd()), h(a.overlay_hwnd()));
        // DWM compose-t-il la superposition seule sans fond ni bord pendant les mouvements ? (images de cette fenetre
        // uniquement, jamais ce qui est derriere).
        std::thread::spawn(move || match wgc::watch_window(o, Duration::from_millis(7500)) {
            Ok(w) => println!("S73 track.wgc_pendant_les_mouvements={w:?}"),
            Err(e) => println!("S73 track.wgc_pendant_les_mouvements=echec : {e}"),
        });
        std::thread::spawn(move || {
            for kind in ["deplacement", "redimensionnement"] {
                drive(m, c, o, kind, 150);
            }
        });
    });
    // 2 x 150 pas de 12 ms au moins, plus la marge.
    let a = app.clone();
    t.step(8000, move || {
        a.stop_texts();
        describe_overlay(&a, "fin-suivi");
        log("overlay.syncs_total", a.syncs.get());
    });
    quit_after(app, t.0 + 400);
}

// ---------------------------------------------------------------------------------------------------------------
// Mode bench : CPU et memoire, fenetre puis plein ecran, quatre etats de la superposition.

type Begin = Rc<dyn Fn()>;
type End = Rc<dyn Fn(&str)>;

fn bench_mode(app: &Rc<App>) {
    let control = env_flag("S73_BENCH_NOOVERLAY");
    println!("BENCH variant={:?} control_without_overlay={control} source={:?}", app.variant, source_size());
    let window = Rc::new(RefCell::new(None::<bench::Snap>));
    let (a, w) = (app.clone(), window.clone());
    let begin: Begin = Rc::new(move || *w.borrow_mut() = Some(bench::snap(&a.stats)));
    let (a, w) = (app.clone(), window);
    let end: End = Rc::new(move |label: &str| {
        if let Some(s) = w.borrow_mut().take() {
            let extra = format!("fg_ours={} overlay={}", a.fg_ours.get(), a.overlay.borrow().is_some());
            bench::report(label, &s, &a.stats, &extra);
        }
    });
    let mut t = Timeline(2500);
    for geometry in ["windowed", "fullscreen"] {
        if geometry == "fullscreen" {
            let a = app.clone();
            t.step(500, move || {
                a.drop_overlay();
                a.main.window().set_fullscreen(true);
            });
            t.step(2500, || {});
        }
        measure_phase(&mut t, &begin, &end, format!("{geometry}.none"), 2000, 4000, || {});
        // Creee puis masquee.
        let a = app.clone();
        t.step(500, move || {
            if !control {
                log("overlay.create", format!("{:?}", a.create_overlay(None)));
            }
        });
        let a = app.clone();
        t.step(700, move || {
            if !control {
                a.finish_overlay();
                a.sync_overlay();
                if let Some(o) = a.overlay.borrow().as_ref() {
                    let _ = o.hide();
                }
            }
        });
        measure_phase(&mut t, &begin, &end, format!("{geometry}.hidden"), 1500, 4000, || {});
        let a = app.clone();
        measure_phase(&mut t, &begin, &end, format!("{geometry}.static"), 1500, 4000, move || {
            if let Some(o) = a.overlay.borrow().as_ref() {
                let _ = o.show();
            }
        });
        let a = app.clone();
        measure_phase(&mut t, &begin, &end, format!("{geometry}.osd500ms"), 1500, 4000, move || {
            if !control {
                a.start_texts(Duration::from_millis(500));
            }
        });
        let a = app.clone();
        measure_phase(&mut t, &begin, &end, format!("{geometry}.every_frame"), 1500, 4000, move || {
            a.stop_texts();
            if !control {
                a.start_texts(Duration::from_micros(16_667));
            }
        });
        let a = app.clone();
        t.step(200, move || a.stop_texts());
    }
    quit_after(app, t.0 + 500);
}

/// Une phase : `setup` maintenant, puis `settle` ms de stabilisation, puis mesure de `len` ms.
fn measure_phase(t: &mut Timeline, begin: &Begin, end: &End, label: String, settle: u64, len: u64, setup: impl FnOnce() + 'static) {
    t.step(100, setup);
    let b = begin.clone();
    t.step(settle, move || b());
    let e = end.clone();
    t.step(len, move || e(&label));
}

// ---------------------------------------------------------------------------------------------------------------
// Mode demo : pour que l'utilisateur voie lui-meme le resultat (30 s), sans capture.

fn demo(app: &Rc<App>) {
    let mut t = Timeline(1000);
    let a = app.clone();
    t.step(1500, move || log("overlay.create", format!("{:?}", a.create_overlay(None))));
    let a = app.clone();
    t.step(700, move || {
        a.finish_overlay();
        a.start_texts(Duration::from_millis(1000));
    });
    let a = app.clone();
    t.step(11_000, move || a.main.window().set_fullscreen(true));
    let a = app.clone();
    t.step(9000, move || a.main.window().set_fullscreen(false));
    quit_after(app, t.0 + 7000);
}
