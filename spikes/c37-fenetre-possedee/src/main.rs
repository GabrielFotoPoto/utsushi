//! Spike C37 (jetable) : une seconde fenetre Slint, possedee par celle du lecteur et creee sans activation,
//! peut-elle servir de barre de commandes au-dessus de la video en plein ecran ?
//!
//! Le programme joue une chronologie sans aucune touche envoyee ni lue : fenetre du lecteur, video de synthese
//! sur une fenetre fille (utsushi-render), puis barre possedee, plein ecran, activation programmee de la barre.
//! A chaque jalon il ecrit `PHASE <nom>` puis des mesures `C37 cle=valeur` sur la sortie standard ; le script
//! `tools/essai.ps1` lit l'arbre UI Automation et prend des captures a ces jalons.
#![allow(unsafe_code)]

#[path = "../../../crates/utsushi-render/tests/support/mod.rs"]
mod support;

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
    Decision, Pacer, PhysicalRect, Renderer, RendererConfig, SourceProcess, VideoWindow, WindowTarget,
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
) -> Result<String, String> {
    play(child, size, resize, stop).map_err(|e| e.to_string())
}

fn play(child: isize, size: (u32, u32), resize: mpsc::Receiver<(u32, u32)>, stop: Arc<AtomicBool>) -> Res<String> {
    // SAFETY : la fenetre fille est detruite par le fil de l'interface apres la fin de ce fil (jointure).
    let target = unsafe { WindowTarget::from_hwnd(child, size.0, size.1) };
    let mut renderer = Renderer::new(RendererConfig::default(), Some(target))?;
    let spec = support::Spec { width: 1280, height: 720, ..Default::default() };
    let mut producer = support::Producer::new(renderer.luid(), spec)?;
    let report = renderer.import_pool(&producer.pool_init(renderer.luid()), SourceProcess::Current)?;
    let mut free: Vec<usize> = (0..report.slots).collect();
    let (mut pacer, started, mut frame, mut shown) = (Pacer::default(), Instant::now(), 0u32, 0u32);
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
            }
            Decision::Show => {
                let value = producer.produce(slot, frame);
                renderer.show(slot as u32, value)?;
                frame += 1;
                shown += 1;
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
}

fn main() -> Res<()> {
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name(std::env::var("C37_RENDERER").unwrap_or_else(|_| "femtovg".into()))
        .with_winit_window_attributes_hook(|attributes| {
            let owner = NEXT_OWNER.get();
            if owner == 0 {
                return attributes;
            }
            // Fenetre possedee, sans bordure ni entree dans la barre des taches, montree sans activation.
            let (x, y, w, h) = NEXT_RECT.get();
            attributes
                .with_position(slint::winit_030::winit::dpi::PhysicalPosition::new(x, y))
                .with_inner_size(slint::winit_030::winit::dpi::PhysicalSize::new(w, h))
                .with_owner_window(owner)
                .with_active(std::env::var("C37_ACTIVATE").is_ok())
                .with_skip_taskbar(true)
                .with_decorations(false)
                .with_resizable(false)
        })
        .select()?;

    let main = MainWindow::new()?;
    let state = Rc::new(State {
        main,
        child: RefCell::new(None),
        resize_tx: RefCell::new(None),
        stop: Arc::new(AtomicBool::new(false)),
        thread: RefCell::new(None),
        bar: RefCell::new(None),
        bar_frames: RefCell::new(None),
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
                let (hwnd, stop) = (child.hwnd(), st.stop.clone());
                *st.thread.borrow_mut() =
                    Some(std::thread::spawn(move || video_thread(hwnd, (rect.width, rect.height), rx, stop)));
                *st.resize_tx.borrow_mut() = Some(tx);
                *st.child.borrow_mut() = Some(child);
                phase("video-started");
            }
            Err(e) => log("error", e),
        }
    });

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
        NEXT_RECT.set((x, y, ((v.right - v.left - 80).max(300)) as u32, 64));
        // C37_PLAIN : fenetre ordinaire, ni possedee ni sans activation (essai de diagnostic).
        NEXT_OWNER.set(if std::env::var("C37_PLAIN").is_ok() { 0 } else { main.0 as isize });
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
        let weak_main = st.main.as_weak();
        bar.on_exit_fullscreen(move || {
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
        // Piege constate en S4 : la 1re image OpenGL reste vide tant que rien ne redessine la fenetre.
        let redraw = bar.as_weak();
        let repeater = slint::Timer::default();
        repeater.start(slint::TimerMode::Repeated, Duration::from_millis(50), move || {
            if let Some(b) = redraw.upgrade() {
                b.window().request_redraw();
            }
        });
        std::mem::forget(repeater);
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

    slint::run_event_loop()?;
    state.stop.store(true, Ordering::Release);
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
