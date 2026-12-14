//! Spike C37 (jetable) : une seconde fenetre Slint, possedee par celle du lecteur et creee sans activation,
//! peut-elle servir de barre de commandes au-dessus de la video en plein ecran ?
//!
//! Le programme joue une chronologie sans aucune touche envoyee ni lue : fenetre du lecteur, video de synthese
//! sur une fenetre fille (utsushi-render), puis barre possedee, plein ecran, activation programmee de la barre.
//! A chaque jalon il ecrit `PHASE <nom>` puis des mesures `C37 cle=valeur` sur la sortie standard ; le script
//! `tools/essai.ps1` lit l'arbre UI Automation et prend des captures a ces jalons.
#![allow(unsafe_code)]

mod bench;
#[path = "../../../crates/utsushi-render/tests/support/mod.rs"]
mod support;

use bench::Stats;
use std::sync::atomic::Ordering::Relaxed;

use slint::winit_030::winit::platform::windows::WindowAttributesExtWindows;
use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::WinitWindowAccessor;
use slint::ComponentHandle;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use utsushi_render::{
    Decision, Pacer, PhysicalRect, Presented, Renderer, RendererConfig, SourceProcess, VideoWindow, WindowTarget,
};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindow, GetWindowLongPtrW, GetWindowRect, IsWindowVisible, SetForegroundWindow,
    SetWindowPos, GWL_EXSTYLE, GW_OWNER, SWP_NOACTIVATE, SWP_NOZORDER, WS_EX_NOACTIVATE,
};

slint::include_modules!();

type Res<T> = Result<T, Box<dyn std::error::Error>>;

thread_local! {
    /// HWND du proprietaire de la prochaine fenetre Slint creee (0 : fenetre ordinaire).
    static NEXT_OWNER: Cell<isize> = const { Cell::new(0) };
    /// Position et taille (pixels physiques, ecran) de la prochaine fenetre possedee.
    static NEXT_RECT: Cell<(i32, i32, u32, u32)> = const { Cell::new((0, 0, 100, 64)) };
}

fn phase(name: &str) {
    println!("PHASE {name}");
}

fn log(key: &str, value: impl std::fmt::Display) {
    println!("C37 {key}={value}");
}

fn hwnd_of(window: &slint::Window) -> Option<HWND> {
    window
        .with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut _)),
            _ => None,
        })
        .flatten()
}

fn rect_of(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    // SAFETY : fenetre vivante de ce processus ; `r` est locale.
    unsafe { GetWindowRect(hwnd, &mut r).ok() };
    r
}

/// Mesures de focus et de possession a un instant donne.
fn measure(label: &str, main: HWND, bar: Option<HWND>) {
    // SAFETY : lectures de l'etat de fenetres de ce processus ou du systeme, sans effet de bord.
    unsafe {
        let fg = GetForegroundWindow();
        log(&format!("{label}.foreground_is_main"), fg == main);
        if let Some(bar) = bar {
            log(&format!("{label}.foreground_is_bar"), fg == bar);
            log(&format!("{label}.bar_visible"), IsWindowVisible(bar).as_bool());
            log(&format!("{label}.bar_owner_is_main"), GetWindow(bar, GW_OWNER).is_ok_and(|o| o == main));
            let ex = GetWindowLongPtrW(bar, GWL_EXSTYLE) as u32;
            log(&format!("{label}.bar_ex_noactivate"), ex & WS_EX_NOACTIVATE.0 != 0);
            let r = rect_of(bar);
            log(
                &format!("{label}.bar_rect"),
                format!("{},{} {}x{}", r.left, r.top, r.right - r.left, r.bottom - r.top),
            );
        }
    }
}

/// Fil de rendu : la video de synthese a 60 i/s sur la fenetre fille, jusqu'a `stop`.
fn video_thread(
    child: isize,
    size: (u32, u32),
    resize: mpsc::Receiver<(u32, u32)>,
    stop: Arc<AtomicBool>,
    stats: Arc<Stats>,
) -> Result<String, String> {
    play(child, size, resize, stop, &stats).map_err(|e| e.to_string())
}

/// Taille de la video de synthese : 1280x720 par defaut, 1920x1080 en mode `C37_BENCH`.
fn source_size() -> (u32, u32) {
    if std::env::var("C37_BENCH").is_ok() {
        (1920, 1080)
    } else {
        (1280, 720)
    }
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

struct State {
    main: MainWindow,
    child: RefCell<Option<VideoWindow>>,
    resize_tx: RefCell<Option<mpsc::Sender<(u32, u32)>>>,
    stop: Arc<AtomicBool>,
    thread: RefCell<Option<std::thread::JoinHandle<Result<String, String>>>>,
    bar: RefCell<Option<BarWindow>>,
    bar_frames: RefCell<Option<Rc<Cell<u32>>>>,
    /// Mode mixte : la barre vit sur un autre fil, avec son propre moteur (logiciel), et recoit ses ordres ici.
    bar_tx: RefCell<Option<mpsc::Sender<BarCmd>>>,
    bar_thread: RefCell<Option<std::thread::JoinHandle<()>>>,
    stats: Arc<Stats>,
}

type Rect = (i32, i32, u32, u32);

/// Ordres a la barre du mode mixte (`C37_MIXED`).
enum BarCmd {
    Show(Rect),
    Hide,
    Move(Rect),
    Tick(f32),
    Quit,
}

/// Attributs winit de la barre : possedee, sans bordure ni entree dans la barre des taches, sans activation.
fn bar_attributes(
    attributes: slint::winit_030::winit::window::WindowAttributes,
) -> slint::winit_030::winit::window::WindowAttributes {
    let owner = NEXT_OWNER.get();
    if owner == 0 {
        // Mesures : la fenetre du lecteur reste au-dessus des autres applications, sans quoi le compositeur
        // peut ne pas la presenter et le CPU mesure ne serait pas celui d'une lecture visible.
        return if std::env::var("C37_BENCH").is_ok() || std::env::var("C37_GLTEST").is_ok() {
            attributes.with_window_level(slint::winit_030::winit::window::WindowLevel::AlwaysOnTop)
        } else {
            attributes
        };
    }
    let (x, y, w, h) = NEXT_RECT.get();
    attributes
        .with_position(slint::winit_030::winit::dpi::PhysicalPosition::new(x, y))
        .with_inner_size(slint::winit_030::winit::dpi::PhysicalSize::new(w, h))
        .with_owner_window(owner)
        .with_active(std::env::var("C37_ACTIVATE").is_ok())
        .with_skip_taskbar(true)
        .with_decorations(false)
        .with_resizable(false)
}

/// La barre du plein ecran : fenetre possedee par `owner`, posee en `rect`, pas encore montree.
fn new_bar(owner: isize, rect: Rect, on_exit_fullscreen: impl Fn() + 'static) -> BarWindow {
    NEXT_RECT.set(rect);
    NEXT_OWNER.set(owner);
    let bar = BarWindow::new().expect("fenetre de la barre");
    NEXT_OWNER.set(0);
    bar.on_toggle_play({
        let weak = bar.as_weak();
        move || {
            if let Some(b) = weak.upgrade() {
                b.set_playing(!b.get_playing());
                println!("EVENT toggle-play source=barre");
            }
        }
    });
    bar.on_seek({
        let weak = bar.as_weak();
        move |v| {
            if let Some(b) = weak.upgrade() {
                b.set_position(v);
                println!("EVENT seek source=barre valeur={v}");
            }
        }
    });
    bar.on_exit_fullscreen(on_exit_fullscreen);
    bar
}

fn place_bar(bar: &BarWindow, rect: Rect) {
    if let Some(hwnd) = hwnd_of(bar.window()) {
        // SAFETY : fenetre de ce processus, vivante (`bar`).
        unsafe {
            let _ = SetWindowPos(hwnd, None, rect.0, rect.1, rect.2 as i32, rect.3 as i32, SWP_NOACTIVATE | SWP_NOZORDER);
        }
    }
}

/// Piege constate en S4 : la 1re image OpenGL reste vide tant que rien ne redessine la fenetre. Redessins a 50 ms,
/// pendant 500 ms seulement en mode mesure (pour ne pas peser sur le CPU mesure).
fn redraw_for<T: ComponentHandle + 'static>(bar: &T, limit: Option<Duration>) {
    let redraw = bar.as_weak();
    let started = Instant::now();
    let repeater = slint::Timer::default();
    repeater.start(slint::TimerMode::Repeated, Duration::from_millis(50), move || {
        if limit.is_some_and(|l| started.elapsed() > l) {
            return;
        }
        if let Some(b) = redraw.upgrade() {
            b.window().request_redraw();
        }
    });
    std::mem::forget(repeater);
}

/// Fil de la barre du mode mixte : sa propre plate-forme Slint (moteur logiciel) sur ce fil, une fenetre possedee
/// par la fenetre du lecteur (dont le moteur est femtovg OpenGL sur l'autre fil).
fn bar_thread_main(owner: isize, rx: mpsc::Receiver<BarCmd>) {
    let selected = slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .with_winit_window_attributes_hook(bar_attributes)
        .select();
    if let Err(e) = selected {
        log("mixed.error", e);
        return;
    }
    let bar: Rc<RefCell<Option<BarWindow>>> = Rc::new(RefCell::new(None));
    let poll = slint::Timer::default();
    let slot = bar.clone();
    poll.start(slint::TimerMode::Repeated, Duration::from_millis(5), move || {
        for cmd in rx.try_iter() {
            let mut slot = slot.borrow_mut();
            match cmd {
                BarCmd::Show(rect) => {
                    if slot.is_none() {
                        *slot = Some(new_bar(owner, rect, || println!("EVENT exit-fullscreen source=barre (mixte)")));
                    }
                    if let Some(b) = slot.as_ref() {
                        let _ = b.show();
                    }
                }
                BarCmd::Hide => {
                    if let Some(b) = slot.as_ref() {
                        let _ = b.hide();
                    }
                }
                BarCmd::Move(rect) => {
                    if let Some(b) = slot.as_ref() {
                        place_bar(b, rect);
                    }
                }
                BarCmd::Tick(v) => {
                    if let Some(b) = slot.as_ref() {
                        b.set_position(v);
                    }
                }
                BarCmd::Quit => {
                    slot.take();
                    let _ = slint::quit_event_loop();
                }
            }
        }
    });
    let _ = slint::run_event_loop_until_quit();
}

/// Rectangle de la barre : sa hauteur est de 64 pixels LOGIQUES (le spike historique la donnait en pixels
/// physiques, ce qui coupe le contenu sur un ecran a 200 %), posee au-dessus de `bottom`.
fn bar_rect(st: &State, left: i32, bottom: i32, width: u32) -> Rect {
    let height = (64.0 * st.main.window().scale_factor()).round() as u32;
    (left, bottom - height as i32, width, height)
}

fn after(ms: u64, f: impl FnOnce() + 'static) {
    slint::Timer::single_shot(Duration::from_millis(ms), f);
}

fn main_hwnd(st: &State) -> HWND {
    hwnd_of(st.main.window()).expect("HWND de la fenetre du lecteur")
}

/// Montre la barre (premiere fois : la cree) et lance la mesure de son apparition a l'ecran.
fn bench_show_bar(st: &Rc<State>, rect: Rect, label: &'static str) {
    println!("BENCH bar_rect.{label}={},{} {}x{} scale={}", rect.0, rect.1, rect.2, rect.3, st.main.window().scale_factor());
    bench::watch_appearance(label, rect.0 + 40, rect.1 + 40);
    if let Some(tx) = st.bar_tx.borrow().as_ref() {
        let _ = tx.send(BarCmd::Show(rect));
        return;
    }
    let mut slot = st.bar.borrow_mut();
    if let Some(bar) = slot.as_ref() {
        let _ = bar.show();
        return;
    }
    let weak_main = st.main.as_weak();
    let bar = new_bar(main_hwnd(st).0 as isize, rect, move || {
        if let Some(m) = weak_main.upgrade() {
            m.window().set_fullscreen(false);
        }
    });
    bar.show().expect("affichage de la barre");
    redraw_for(&bar, Some(Duration::from_millis(500)));
    *slot = Some(bar);
}

fn bench_hide_bar(st: &State) {
    if let Some(tx) = st.bar_tx.borrow().as_ref() {
        let _ = tx.send(BarCmd::Hide);
    } else if let Some(bar) = st.bar.borrow().as_ref() {
        let _ = bar.hide();
    }
}

fn bench_move_bar(st: &State, rect: Rect) {
    if let Some(tx) = st.bar_tx.borrow().as_ref() {
        let _ = tx.send(BarCmd::Move(rect));
    } else if let Some(bar) = st.bar.borrow().as_ref() {
        place_bar(bar, rect);
    }
}

/// Mode `C37_BENCH` : la chronologie des mesures (1080p60 synthetique ; fenetre puis plein ecran ; barre montree,
/// masquee, remontree). Chaque phase mesure 5 s apres 2,5 a 3 s de stabilisation. Aucune touche, aucune souris.
fn run_bench(state: &Rc<State>) {
    println!("BENCH renderer={} mixed={}", std::env::var("C37_RENDERER").unwrap_or_else(|_| "femtovg".into()), std::env::var("C37_MIXED").is_ok());
    if std::env::var("C37_MIXED").is_ok() {
        let (tx, rx) = mpsc::channel();
        *state.bar_tx.borrow_mut() = Some(tx);
        // Le HWND de la fenetre du lecteur n'existe qu'apres le premier tour de la boucle d'evenements.
        let st = state.clone();
        after(500, move || {
            let owner = main_hwnd(&st).0 as isize;
            *st.bar_thread.borrow_mut() = Some(std::thread::spawn(move || bar_thread_main(owner, rx)));
        });
    }
    // Progression de la barre : 4 mises a jour par seconde, comme la position d'une lecture.
    let tick = Rc::new(Cell::new(0u32));
    let st = state.clone();
    let ticker = slint::Timer::default();
    ticker.start(slint::TimerMode::Repeated, Duration::from_millis(250), move || {
        tick.set(tick.get() + 1);
        let value = (tick.get() % 240) as f32;
        if let Some(tx) = st.bar_tx.borrow().as_ref() {
            let _ = tx.send(BarCmd::Tick(value));
        } else if let Some(bar) = st.bar.borrow().as_ref() {
            bar.set_position(value);
        }
    });
    std::mem::forget(ticker);

    let window = Rc::new(RefCell::new(None::<bench::Snap>));
    let begin = {
        let (st, window) = (state.clone(), window.clone());
        move || *window.borrow_mut() = Some(bench::snap(&st.stats))
    };
    let end = {
        let (st, window) = (state.clone(), window.clone());
        move |label: &'static str| {
            if let Some(a) = window.borrow_mut().take() {
                bench::report(label, &a, &st.stats);
            }
        }
    };
    let windowed_rect = |st: &State| -> Rect {
        let v = st.child.borrow().as_ref().map(|c| rect_of(HWND(c.hwnd() as *mut _))).unwrap_or_default();
        bar_rect(st, v.left + 40, v.bottom - 20, (v.right - v.left - 80).max(300) as u32)
    };

    // t = 1 s : la video (demarree par le minuteur commun). Fenetre, sans barre.
    let (b, e) = (begin.clone(), end.clone());
    after(3500, b);
    after(8500, move || e("windowed.no_bar"));
    // t = 9 s : premiere apparition de la barre (creation de la fenetre comprise).
    let st = state.clone();
    after(9000, move || {
        let rect = windowed_rect(&st);
        bench_show_bar(&st, rect, "first");
    });
    let b = begin.clone();
    after(12000, b);
    let e = end.clone();
    after(17000, move || e("windowed.bar_shown"));
    // t = 17,5 s : plein ecran ; la barre est replacee sur le bas de l'ecran.
    let st = state.clone();
    after(17500, move || st.main.window().set_fullscreen(true));
    let st = state.clone();
    after(19500, move || {
        let fs = rect_of(main_hwnd(&st));
        bench_move_bar(&st, bar_rect(&st, fs.left + 80, fs.bottom - 40, (fs.right - fs.left - 160) as u32));
        println!("BENCH fullscreen_rect={},{} {}x{}", fs.left, fs.top, fs.right - fs.left, fs.bottom - fs.top);
    });
    let b = begin.clone();
    after(21000, b);
    let e = end.clone();
    after(26000, move || e("fullscreen.bar_shown"));
    let st = state.clone();
    after(26500, move || bench_hide_bar(&st));
    let b = begin.clone();
    after(28000, b);
    let e = end.clone();
    after(33000, move || e("fullscreen.bar_hidden"));
    // t = 33,5 s : la barre revient (fenetre deja creee) : temps de reapparition.
    let st = state.clone();
    after(33500, move || {
        let fs = rect_of(main_hwnd(&st));
        let rect = bar_rect(&st, fs.left + 80, fs.bottom - 40, (fs.right - fs.left - 160) as u32);
        bench_show_bar(&st, rect, "reshow");
    });
    let st = state.clone();
    after(36500, move || {
        st.stop.store(true, Ordering::Release);
        let _ = slint::quit_event_loop();
    });
}

/// Essai de diagnostic du blanc en femtovg OpenGL (`C37_GLTEST`) : deux fenetres Slint ordinaires, sans video,
/// sans possession, sans activation refusee, chacune redessinee toutes les 50 ms. Affiche la couleur reelle de chaque
/// fenetre a l'ecran. Variantes : `C37_GL` (version d'OpenGL demandee), `C37_GLTEST=hide-first` (la premiere fenetre
/// est cachee avant la montree de la seconde), `C37_GLTEST=one` (une seule fenetre).
fn gltest(variant: &str) -> Res<()> {
    if variant.starts_with("mainwin") {
        // Reference : la fenetre du lecteur (MainWindow) seule. Variantes : `mainwin-redraw` (redessins de 50 ms),
        // `mainwin-resize` (taille changee d'un pixel a 500 ms), `mainwin-change` (contenu change toutes les 100 ms).
        let w = MainWindow::new()?;
        w.show()?;
        match variant {
            "mainwin-redraw" => redraw_for(&w, None),
            "mainwin-resize" => {
                let w2 = w.as_weak();
                after(500, move || {
                    if let Some(w) = w2.upgrade() {
                        let s = w.window().size();
                        w.window().set_size(slint::PhysicalSize::new(s.width + 1, s.height));
                    }
                });
            }
            "mainwin-notifier" => {
                // Contournement de S4 : un redessin 300 ms apres la premiere image rendue, demande depuis le notifier.
                let weak = w.as_weak();
                let done = Cell::new(false);
                let _ = w.window().set_rendering_notifier(move |state, _| {
                    if matches!(state, slint::RenderingState::AfterRendering) && !done.replace(true) {
                        let redraw = weak.clone();
                        slint::Timer::single_shot(Duration::from_millis(300), move || {
                            if let Some(w) = redraw.upgrade() {
                                w.window().request_redraw();
                            }
                        });
                    }
                });
            }
            "mainwin-info" => {
                // Identite du contexte OpenGL cree par Slint (GL_VENDOR, GL_RENDERER, GL_VERSION).
                let _ = w.window().set_rendering_notifier(move |state, api| {
                    if let (slint::RenderingState::RenderingSetup, slint::GraphicsAPI::NativeOpenGL { get_proc_address }) =
                        (state, api)
                    {
                        let name = std::ffi::CString::new("glGetString").unwrap();
                        let ptr = get_proc_address(&name);
                        if !ptr.is_null() {
                            // SAFETY : glGetString a la signature `const GLubyte* (GLenum)` ; le contexte est courant.
                            let gl_get_string: unsafe extern "system" fn(u32) -> *const std::ffi::c_char =
                                unsafe { std::mem::transmute(ptr) };
                            for (label, id) in [("vendor", 0x1F00u32), ("renderer", 0x1F01), ("version", 0x1F02)] {
                                // SAFETY : chaine C terminee, propriete du pilote, lue tout de suite.
                                let s = unsafe { std::ffi::CStr::from_ptr(gl_get_string(id)) }.to_string_lossy().into_owned();
                                println!("GLTEST gl_{label}={s}");
                            }
                        } else {
                            println!("GLTEST glGetString introuvable");
                        }
                    }
                });
            }
            "mainwin-spin" => {
                // Rendu continu : chaque image rendue demande la suivante (vsync de swap_buffers), pendant 2,5 s.
                let weak = w.as_weak();
                let started = Instant::now();
                let _ = w.window().set_rendering_notifier(move |state, _| {
                    if matches!(state, slint::RenderingState::AfterRendering) && started.elapsed() < Duration::from_millis(2500) {
                        if let Some(w) = weak.upgrade() {
                            w.window().request_redraw();
                        }
                    }
                });
            }
            "mainwin-child" => {
                // Comme S4 / le spike : une fenetre fille (la video) est creee et placee sur la zone video a 1 s.
                let w2 = w.as_weak();
                after(1000, move || {
                    let Some(w) = w2.upgrade() else { return };
                    if let Some(parent) = hwnd_of(w.window()) {
                        if let Ok(child) = VideoWindow::create(parent.0 as isize) {
                            let _ = child.place(PhysicalRect { x: 12, y: 80, width: 600, height: 300 });
                            std::mem::forget(child);
                        }
                    }
                });
            }
            "mainwin-change" => {
                let w2 = w.as_weak();
                let t = slint::Timer::default();
                t.start(slint::TimerMode::Repeated, Duration::from_millis(100), move || {
                    if let Some(w) = w2.upgrade() {
                        w.set_playing(!w.get_playing());
                    }
                });
                std::mem::forget(t);
            }
            _ => {}
        }
        let w2 = w.as_weak();
        let variant = variant.to_owned();
        after(3000, move || {
            if let Some(w) = w2.upgrade() {
                let (p, s) = (w.window().position(), w.window().size());
                let pixel = bench::screen_pixel(p.x + 500, p.y + 300);
                let (top, bottom) = (bench::screen_pixel(p.x + 900, p.y + 51), bench::screen_pixel(p.x + 500, p.y + 600));
                println!("GLTEST variant={variant} pos={},{} taille={}x{} milieu={pixel:06x} haut={top:06x} bas={bottom:06x}", p.x, p.y, s.width, s.height);
            }
            let _ = slint::quit_event_loop();
        });
        slint::run_event_loop()?;
        return Ok(());
    }
    let variant_framed = variant.starts_with("framed");
    let no_size = variant.contains("nosize");
    let make = move |x: i32, y: i32| -> BarWindow {
        let w = BarWindow::new().expect("fenetre d'essai");
        w.set_frameless(!variant_framed);
        w.show().expect("affichage");
        redraw_for(&w, None);
        let w2 = w.as_weak();
        let no_size = no_size;
        after(100, move || {
            if let (Some(w), false) = (w2.upgrade(), no_size) {
                w.window().set_position(slint::PhysicalPosition::new(x, y));
                let (sw, sh) = std::env::var("C37_GLSIZE").ok().and_then(|v| v.split_once('x').and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)))).unwrap_or((600, 100));
                w.window().set_size(slint::PhysicalSize::new(sw, sh));
            }
        });
        w
    };
    let first = Rc::new(make(300, 300));
    let second: Rc<RefCell<Option<BarWindow>>> = Rc::new(RefCell::new(None));
    let variant = variant.to_owned();
    let (f, s) = (first.clone(), second.clone());
    after(700, move || {
        if variant == "hide-first" {
            let _ = f.hide();
        }
        if !variant.contains("one") {
            *s.borrow_mut() = Some(make(300, 600));
        }
    });
    let (f, s, variant) = (first.clone(), second.clone(), std::env::var("C37_GLTEST").unwrap_or_default());
    after(3500, move || {
        let probe = |w: &BarWindow| {
            let (p, s) = (w.window().position(), w.window().size());
            format!(
                "pos={},{} taille={}x{} fond={:06x} bouton={:06x}",
                p.x,
                p.y,
                s.width,
                s.height,
                bench::screen_pixel(p.x + 300, p.y + 5),
                bench::screen_pixel(p.x + 40, p.y + 40)
            )
        };
        let (a, b) = (probe(&f), s.borrow().as_ref().map(probe));
        println!(
            "GLTEST variant={variant} gl={} fenetre1 {a} ; fenetre2 {}",
            std::env::var("C37_GL").unwrap_or_default(),
            b.unwrap_or_else(|| "-".into())
        );
        let _ = slint::quit_event_loop();
    });
    slint::run_event_loop()?;
    Ok(())
}

fn main() -> Res<()> {
    let mut selector = slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name(std::env::var("C37_RENDERER").unwrap_or_else(|_| "femtovg".into()));
    // `C37_NOHOOK` : aucun hook d'attributs (diagnostic du blanc : le hook change-t-il le rendu OpenGL ?).
    if std::env::var("C37_NOHOOK").is_err() {
        selector = selector.with_winit_window_attributes_hook(bar_attributes);
    }
    // Version d'OpenGL demandee a Slint (diagnostic du blanc, `C37_GL`).
    selector = match std::env::var("C37_GL").as_deref() {
        Ok("es") => selector.require_opengl_es(),
        Ok("es20") => selector.require_opengl_es_with_version(2, 0),
        Ok("gl") => selector.require_opengl(),
        Ok("gl21") => selector.require_opengl_with_version(2, 1),
        Ok("gl33") => selector.require_opengl_with_version(3, 3),
        _ => selector,
    };
    selector.select()?;
    if let Ok(variant) = std::env::var("C37_GLTEST") {
        return gltest(&variant);
    }

    let main = MainWindow::new()?;
    let state = Rc::new(State {
        main,
        child: RefCell::new(None),
        resize_tx: RefCell::new(None),
        stop: Arc::new(AtomicBool::new(false)),
        thread: RefCell::new(None),
        bar: RefCell::new(None),
        bar_frames: RefCell::new(None),
        bar_tx: RefCell::new(None),
        bar_thread: RefCell::new(None),
        stats: Arc::new(Stats::default()),
    });

    // Placement de la fenetre fille sur la zone video (pixels logiques de Slint vers pixels physiques).
    let weak = state.main.as_weak();
    let st = state.clone();
    state.main.on_video_rect(move |x, y, w, h| {
        let Some(main) = weak.upgrade() else { return };
        let s = main.window().scale_factor();
        let px = |v: f32| (v * s).round() as i32;
        if let Some(child) = st.child.borrow().as_ref() {
            let rect = PhysicalRect { x: px(x), y: px(y), width: px(w).max(1) as u32, height: px(h).max(1) as u32 };
            let _ = child.place(rect);
            if let Some(tx) = st.resize_tx.borrow().as_ref() {
                let _ = tx.send((rect.width, rect.height));
            }
        }
    });
    state.main.on_toggle_play({
        let weak = state.main.as_weak();
        move || {
            if let Some(m) = weak.upgrade() {
                m.set_playing(!m.get_playing());
                println!("EVENT toggle-play source=fenetre-principale");
            }
        }
    });

    state.main.show()?;
    let main_hwnd = |st: &State| hwnd_of(st.main.window()).expect("HWND de la fenetre du lecteur");

    // t = 1 s : la video de synthese sur la fenetre fille.
    let st = state.clone();
    slint::Timer::single_shot(Duration::from_millis(1000), move || {
        if std::env::var("C37_NOVIDEO").is_ok() {
            phase("video-started");
            return;
        }
        let parent = main_hwnd(&st).0 as isize;
        match VideoWindow::create(parent) {
            Ok(child) => {
                let s = st.main.window().scale_factor();
                let rect = PhysicalRect {
                    x: (st.main.get_vx() * s).round() as i32,
                    y: (st.main.get_vy() * s).round() as i32,
                    width: ((st.main.get_vw() * s).round() as u32).max(1),
                    height: ((st.main.get_vh() * s).round() as u32).max(1),
                };
                let _ = child.place(rect);
                let (tx, rx) = mpsc::channel();
                let (hwnd, stop, stats) = (child.hwnd(), st.stop.clone(), st.stats.clone());
                *st.thread.borrow_mut() =
                    Some(std::thread::spawn(move || video_thread(hwnd, (rect.width, rect.height), rx, stop, stats)));
                *st.resize_tx.borrow_mut() = Some(tx);
                *st.child.borrow_mut() = Some(child);
                phase("video-started");
            }
            Err(e) => log("error", e),
        }
    });

    if std::env::var("C37_BENCH").is_ok() {
        run_bench(&state);
    } else {
    // t = 4 s : mesure de reference, la fenetre du lecteur au premier plan.
    let st = state.clone();
    slint::Timer::single_shot(Duration::from_millis(4000), move || {
        let main = main_hwnd(&st);
        // SAFETY : fenetre de ce processus ; au pire Windows refuse l'activation.
        let asked = unsafe { SetForegroundWindow(main) };
        log("baseline.set_foreground_accepted", asked.as_bool());
        measure("baseline", main, None);
        phase("baseline");
    });

    // t = 7 s : la barre possedee, creee sans activation, posee sur le bas de la video.
    let st = state.clone();
    let bar_ms = std::env::var("C37_BAR_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(7000);
    slint::Timer::single_shot(Duration::from_millis(bar_ms), move || {
        let main = main_hwnd(&st);
        // SAFETY : lecture du premier plan.
        let before = unsafe { GetForegroundWindow() };
        // Posee sur le bas de la zone video des la creation : aucune fenetre a une position par defaut.
        let v = st.child.borrow().as_ref().map(|c| rect_of(HWND(c.hwnd() as *mut _))).unwrap_or_else(|| rect_of(main));
        // C37_PLACE=outside : la barre a droite de la fenetre du lecteur, hors de la video (essai de diagnostic).
        let outside = std::env::var("C37_PLACE").is_ok_and(|p| p == "outside");
        let (x, y) = if outside { (v.right + 60, v.bottom - 64 - 20) } else { (v.left + 40, v.bottom - 64 - 20) };
        let rect = (x, y, ((v.right - v.left - 80).max(300)) as u32, 64);
        // C37_PLAIN : fenetre ordinaire, ni possedee ni sans activation (essai de diagnostic).
        let owner = if std::env::var("C37_PLAIN").is_ok() { 0 } else { main.0 as isize };
        let weak_main = st.main.as_weak();
        let bar = new_bar(owner, rect, move || {
            if let Some(m) = weak_main.upgrade() {
                m.window().set_fullscreen(false);
                println!("EVENT exit-fullscreen source=barre");
            }
        });
        let frames = Rc::new(Cell::new(0u32));
        let counter = frames.clone();
        let notifier = std::env::var("C37_NO_NOTIFIER").is_err();
        let _ = notifier.then(|| {
            bar.window().set_rendering_notifier(move |state, _| {
                if matches!(state, slint::RenderingState::AfterRendering) {
                    counter.set(counter.get() + 1);
                }
            })
        });
        *st.bar_frames.borrow_mut() = Some(frames);
        let shown = Instant::now();
        bar.show().expect("affichage de la barre");
        // La fenetre winit n'existe qu'au tour suivant de la boucle d'evenements : le HWND se lit plus tard.
        log("bar.show_call_ms", shown.elapsed().as_millis());
        redraw_for(&bar, None);
        *st.bar.borrow_mut() = Some(bar);
        let st2 = st.clone();
        slint::Timer::single_shot(Duration::from_millis(700), move || {
            let bar = st2.bar.borrow().as_ref().and_then(|b| hwnd_of(b.window()));
            log("bar.hwnd_available", bar.is_some());
            log("bar.frames_rendered_by_slint", st2.bar_frames.borrow().as_ref().map_or(0, |f| f.get()));
            if let Some(b) = st2.bar.borrow().as_ref() {
                let (s, p) = (b.window().size(), b.window().position());
                log("bar.slint_size", format!("{}x{} a {},{}", s.width, s.height, p.x, p.y));
            }
            // SAFETY : lecture du premier plan.
            let after = unsafe { GetForegroundWindow() };
            log("bar.foreground_unchanged_by_show", before == after);
            measure("bar-windowed", main_hwnd(&st2), bar);
            phase("bar-windowed");
        });
    });

    // t = 11 s : plein ecran de la fenetre du lecteur ; la barre est replacee sur le bas de l'ecran.
    let st = state.clone();
    slint::Timer::single_shot(Duration::from_millis(11000), move || {
        st.main.window().set_fullscreen(true);
        let st2 = st.clone();
        slint::Timer::single_shot(Duration::from_millis(1200), move || {
            let main = main_hwnd(&st2);
            let (bar, fs) = (st2.bar.borrow().as_ref().and_then(|b| hwnd_of(b.window())), rect_of(main));
            if let Some(bar) = bar {
                // SAFETY : fenetre de ce processus.
                unsafe {
                    let _ = SetWindowPos(
                        bar,
                        None,
                        fs.left + 80,
                        fs.bottom - 64 - 40,
                        fs.right - fs.left - 160,
                        64,
                        SWP_NOACTIVATE | SWP_NOZORDER,
                    );
                }
            }
            log(
                "fullscreen.main_rect",
                format!("{},{} {}x{}", fs.left, fs.top, fs.right - fs.left, fs.bottom - fs.top),
            );
            measure("fullscreen", main, bar);
            phase("fullscreen");
        });
    });

    // t = 16 s : activation PROGRAMMEE de la barre (le cas du clavier : la fenetre du lecteur la prend au focus).
    let st = state.clone();
    slint::Timer::single_shot(Duration::from_millis(16000), move || {
        let bar = st.bar.borrow().as_ref().and_then(|b| hwnd_of(b.window()));
        if let Some(bar) = bar {
            // SAFETY : fenetre de ce processus.
            let accepted = unsafe { SetForegroundWindow(bar) };
            log("bar-focused.set_foreground_accepted", accepted.as_bool());
            if let Some(b) = st.bar.borrow().as_ref() {
                b.invoke_focus_first();
            }
        }
        let st2 = st.clone();
        slint::Timer::single_shot(Duration::from_millis(600), move || {
            let bar = st2.bar.borrow().as_ref().and_then(|b| hwnd_of(b.window()));
            measure("bar-focused", main_hwnd(&st2), bar);
            phase("bar-focused");
        });
    });

    // t = 22 s : retour a la fenetre du lecteur, puis fin.
    let st = state.clone();
    slint::Timer::single_shot(Duration::from_millis(22000), move || {
        let main = main_hwnd(&st);
        // SAFETY : fenetre de ce processus.
        let accepted = unsafe { SetForegroundWindow(main) };
        log("back.set_foreground_accepted", accepted.as_bool());
        let bar = st.bar.borrow().as_ref().and_then(|b| hwnd_of(b.window()));
        measure("back-to-main", main, bar);
        phase("back-to-main");
        let st2 = st.clone();
        slint::Timer::single_shot(Duration::from_millis(2500), move || {
            st2.stop.store(true, Ordering::Release);
            let _ = slint::quit_event_loop();
        });
    });

    }

    slint::run_event_loop()?;
    state.stop.store(true, Ordering::Release);
    if let Some(tx) = state.bar_tx.borrow_mut().take() {
        let _ = tx.send(BarCmd::Quit);
    }
    if let Some(t) = state.bar_thread.borrow_mut().take() {
        let _ = t.join();
    }
    if let Some(t) = state.thread.borrow_mut().take() {
        match t.join() {
            Ok(Ok(summary)) => log("video", summary),
            Ok(Err(e)) => log("video.error", e),
            Err(_) => log("video.error", "le fil de rendu a plante"),
        }
    }
    // La barre et la fenetre fille disparaissent avant la fenetre du lecteur (ordre de destruction).
    state.bar.borrow_mut().take();
    state.child.borrow_mut().take();
    Ok(())
}
