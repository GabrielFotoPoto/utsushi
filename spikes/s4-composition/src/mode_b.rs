//! Option b : Slint en femtovg (OpenGL) pour l'interface ; la video sur une surface wgpu dediee, dans une fenetre
//! fille native placee sur la zone video. Le peripherique wgpu de la video est a nous, sans Slint, et tourne dans
//! son propre fil (present Fifo), independamment du rendu de l'interface.
use crate::video::{new_instance, Gpu, Stats, Video};
use crate::{mem_mb, Play, PlayerWindow, Report, Res};
use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::WinitWindowAccessor;
use slint::ComponentHandle;
use std::cell::{Cell, RefCell};
use std::num::NonZeroIsize;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER, WINDOW_EX_STYLE, WS_CHILD, WS_VISIBLE,
};

type Done = (Stats, (f64, f64), (f64, f64));
type Outcome = Result<Done, String>;

thread_local! {
    /// Fenetre fille (HWND en entier), 0 tant qu'elle n'existe pas ; vit sur le fil de l'interface.
    static CHILD: Cell<isize> = const { Cell::new(0) };
    static SIZE_TX: RefCell<Option<mpsc::Sender<(u32, u32)>>> = const { RefCell::new(None) };
}

/// Place la fenetre fille sur la zone video (pixels logiques de Slint vers pixels physiques de la fenetre).
fn place(app: &PlayerWindow) {
    let child = CHILD.get();
    if child == 0 {
        return;
    }
    let s = app.window().scale_factor();
    let px = |v: f32| (v * s).round() as i32;
    let (x, y, w, h) = (px(app.get_vx()), px(app.get_vy()), px(app.get_vw()).max(1), px(app.get_vh()).max(1));
    // SAFETY : `child` est une fenetre fille creee par nous sur ce fil ; aucun pointeur n'est transmis.
    let placed = unsafe { SetWindowPos(HWND(child as *mut _), None, x, y, w, h, SWP_NOACTIVATE | SWP_NOZORDER) };
    if placed.is_ok() {
        SIZE_TX.with(|t| t.borrow().as_ref().map(|t| t.send((w as u32, h as u32))));
    }
}

fn parent_hwnd(app: &PlayerWindow) -> Option<isize> {
    app.window()
        .with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
            _ => None,
        })
        .flatten()
}

/// `STATIC` : classe systeme sans procedure de fenetre a ecrire, qui laisse passer la souris (HTTRANSPARENT).
fn create_child(parent: isize) -> Res<isize> {
    // SAFETY : `parent` est le HWND de la fenetre Slint, vivante pendant tout le spike ; classe systeme `STATIC`.
    let h = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            None,
            WS_CHILD | WS_VISIBLE,
            0,
            0,
            16,
            16,
            Some(HWND(parent as *mut _)),
            None,
            None,
            None,
        )?
    };
    Ok(h.0 as isize)
}

fn render_thread(
    child: isize,
    file: String,
    loops: u32,
    seconds: Duration,
    size_rx: mpsc::Receiver<(u32, u32)>,
) -> Res<Done> {
    use wgpu::rwh::{RawDisplayHandle, RawWindowHandle as Raw, Win32WindowHandle, WindowsDisplayHandle};
    let instance = new_instance();
    let handle = Win32WindowHandle::new(NonZeroIsize::new(child).ok_or("fenetre fille nulle")?);
    // SAFETY : la fenetre fille vit plus longtemps que la surface (elle n'est jamais detruite avant la fin du spike).
    let surface = unsafe {
        instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: Some(RawDisplayHandle::Windows(WindowsDisplayHandle::new())),
            raw_window_handle: Raw::Win32(handle),
        })?
    };
    let gpu = Gpu::new(instance)?;
    let (mut w, mut h) = size_rx.try_iter().last().unwrap_or((960, 540));
    let mut cfg = surface.get_default_config(&gpu.adapter, w, h).ok_or("surface incompatible")?;
    cfg.format = cfg.format.remove_srgb_suffix();
    cfg.view_formats.clear();
    cfg.present_mode = wgpu::PresentMode::Fifo;
    surface.configure(&gpu.device, &cfg);
    let mut video = Video::start(&gpu, &file, loops, cfg.format, false)?;
    loop {
        if let Some((nw, nh)) = size_rx.try_iter().last() {
            if (nw, nh) != (w, h) && nw > 0 && nh > 0 {
                (w, h) = (nw, nh);
                (cfg.width, cfg.height) = (w, h);
                surface.configure(&gpu.device, &cfg);
            }
        }
        video.pump(Duration::from_millis(4))?;
        if video.stats.first.is_some_and(|f| f.elapsed() >= seconds) || video.finished() {
            break;
        }
        if video.due()? {
            match surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => {
                    let view = t.texture.create_view(&Default::default());
                    video.render(Some(&view))?;
                    drop(view);
                    gpu.queue.present(t);
                }
                _ => std::thread::sleep(Duration::from_millis(2)),
            }
        }
    }
    // SAFETY : pseudo-handle du processus courant, toujours valide.
    let parent_mem = mem_mb(unsafe { GetCurrentProcess() });
    let child_mem = mem_mb(video.child_handle());
    Ok((video.finish()?, parent_mem, child_mem))
}

pub fn run(p: Play) -> Res<()> {
    slint::BackendSelector::new().backend_name("winit".into()).renderer_name("femtovg".into()).select()?;
    let app = PlayerWindow::new()?;
    app.set_native_video(true);
    let weak = app.as_weak();
    app.on_video_rect(move |_, _, _, _| {
        if let Some(app) = weak.upgrade() {
            place(&app);
        }
    });
    let window_first = Rc::new(Cell::new(None::<Instant>));
    let idle0 = Rc::new(Cell::new(None::<(Instant, f64)>));
    let worker: Rc<RefCell<Option<std::thread::JoinHandle<Outcome>>>> = Rc::new(RefCell::new(None));
    let failure = Rc::new(RefCell::new(None::<String>));
    let (wf, i0, wk, fail, weak) =
        (window_first.clone(), idle0.clone(), worker.clone(), failure.clone(), app.as_weak());
    let seconds = Duration::from_secs(p.seconds);
    let (file, loops) = (p.file.clone(), p.loops);
    app.window().set_rendering_notifier(move |state, _| {
        let Some(app) = weak.upgrade() else { return };
        match state {
            slint::RenderingState::AfterRendering if wf.get().is_none() => {
                wf.set(Some(Instant::now()));
                // Piege constate : la 1re image OpenGL reste blanche a l'ecran tant que rien ne redessine Slint.
                let redraw = app.as_weak();
                slint::Timer::single_shot(Duration::from_millis(300), move || {
                    if let Some(app) = redraw.upgrade() {
                        app.window().request_redraw();
                    }
                });
                // SAFETY : pseudo-handle du processus courant, toujours valide.
                i0.set(Some((Instant::now(), crate::sys::cpu_seconds(unsafe { GetCurrentProcess() }))));
                let Some(file) = file.clone() else {
                    slint::Timer::single_shot(seconds, || {
                        let _ = slint::quit_event_loop();
                    });
                    return;
                };
                let started = (|| -> Res<()> {
                    let parent = parent_hwnd(&app).ok_or("pas de fenetre Win32 parente")?;
                    CHILD.set(create_child(parent)?);
                    let (tx, rx) = mpsc::channel();
                    SIZE_TX.with(|t| *t.borrow_mut() = Some(tx));
                    place(&app);
                    let child = CHILD.get();
                    *wk.borrow_mut() = Some(std::thread::spawn(move || {
                        let out = render_thread(child, file, loops, seconds, rx).map_err(|e| e.to_string());
                        let _ = slint::invoke_from_event_loop(|| {
                            let _ = slint::quit_event_loop();
                        });
                        out
                    }));
                    Ok(())
                })();
                if let Err(e) = started {
                    *fail.borrow_mut() = Some(e.to_string());
                    let _ = slint::quit_event_loop();
                }
            }
            _ => {}
        }
    })?;
    app.run()?;
    if let Some(e) = failure.borrow().as_ref() {
        return Err(e.clone().into());
    }
    let (stats, parent_mem, child_mem, idle_cpu) = match worker.borrow_mut().take() {
        Some(t) => {
            let (s, pm, cm) = t.join().map_err(|_| "le fil de rendu a plante")??;
            (s, pm, cm, None)
        }
        None => {
            // SAFETY : pseudo-handle du processus courant, toujours valide.
            let own = unsafe { GetCurrentProcess() };
            let idle =
                idle0.get().map(|(t, c0)| (crate::sys::cpu_seconds(own) - c0) / t.elapsed().as_secs_f64() * 100.0);
            (Stats::default(), mem_mb(own), (0.0, 0.0), idle)
        }
    };
    Report {
        mode: "b",
        start: p.start,
        window_first: window_first.get(),
        stats,
        parent_mem,
        child_mem,
        idle_cpu_pct: idle_cpu,
    }
    .print();
    Ok(())
}
