//! Option a : le moteur wgpu de Slint porte aussi la video. Slint recoit notre peripherique (`Manual`), la video est
//! rendue (NV12 vers RGBA) dans une texture que Slint affiche comme une `Image` de sa scene.
use crate::video::{new_instance, Gpu, Stats, Video};
use crate::{mem_mb, Play, PlayerWindow, Report, Res};
use slint::wgpu_30::WGPUConfiguration;
use slint::ComponentHandle;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};
use windows::Win32::System::Threading::GetCurrentProcess;

pub fn run(p: Play) -> Res<()> {
    let gpu = Gpu::new(new_instance())?;
    slint::BackendSelector::new()
        .require_wgpu_30(WGPUConfiguration::Manual {
            instance: gpu.instance.clone(),
            adapter: gpu.adapter.clone(),
            device: gpu.device.clone(),
            queue: gpu.queue.clone(),
        })
        .select()?;
    let app = PlayerWindow::new()?;
    app.set_native_video(false);
    let video = match &p.file {
        Some(f) => Some(Video::start(&gpu, f, p.loops, wgpu::TextureFormat::Rgba8Unorm, true)?),
        None => None,
    };
    let video = Rc::new(RefCell::new(video));
    let window_first = Rc::new(Cell::new(None::<Instant>));
    let idle0 = Rc::new(Cell::new(None::<(Instant, f64)>));
    let image_set = Cell::new(false);
    let error = Rc::new(RefCell::new(None::<String>));
    let (v, wf, i0, err, weak) = (video.clone(), window_first.clone(), idle0.clone(), error.clone(), app.as_weak());
    let seconds = Duration::from_secs(p.seconds);
    app.window().set_rendering_notifier(move |state, _| {
        let Some(app) = weak.upgrade() else { return };
        match state {
            slint::RenderingState::BeforeRendering => {
                let mut guard = v.borrow_mut();
                let Some(video) = guard.as_mut() else {
                    // Sans video : interface seule, au repos (aucun redessin force), arret par minuterie.
                    return;
                };
                let step = (|| -> Res<()> {
                    video.pump(Duration::ZERO)?;
                    if !image_set.get() {
                        if let Some(t) = video.target.clone() {
                            app.set_video_frame(slint::Image::try_from(t)?);
                            image_set.set(true);
                        }
                    }
                    if video.due()? {
                        video.render(None)?;
                    }
                    Ok(())
                })();
                let done = video.stats.first.is_some_and(|f| f.elapsed() >= seconds) || video.finished();
                if let Err(e) = step {
                    *err.borrow_mut() = Some(e.to_string());
                }
                if done || err.borrow().is_some() {
                    let _ = slint::quit_event_loop();
                }
                app.window().request_redraw();
            }
            slint::RenderingState::AfterRendering if wf.get().is_none() => {
                wf.set(Some(Instant::now()));
                if v.borrow().is_none() {
                    slint::Timer::single_shot(seconds, || {
                        let _ = slint::quit_event_loop();
                    });
                }
                // SAFETY : pseudo-handle du processus courant, toujours valide.
                i0.set(Some((Instant::now(), crate::sys::cpu_seconds(unsafe { GetCurrentProcess() }))));
            }
            _ => {}
        }
    })?;
    app.run()?;
    if let Some(e) = error.borrow().as_ref() {
        eprintln!("ERREUR {e}");
    }
    // SAFETY : pseudo-handle du processus courant, toujours valide.
    let own = unsafe { GetCurrentProcess() };
    let idle_cpu = idle0.get().map(|(t, c0)| (crate::sys::cpu_seconds(own) - c0) / t.elapsed().as_secs_f64() * 100.0);
    let parent_mem = mem_mb(own);
    let taken = video.borrow_mut().take();
    let (stats, child_mem) = match taken {
        Some(v) => {
            let cm = mem_mb(v.child_handle());
            (v.finish()?, cm)
        }
        None => (Stats::default(), (0.0, 0.0)),
    };
    Report {
        mode: "a",
        start: p.start,
        window_first: window_first.get(),
        stats,
        parent_mem,
        child_mem,
        idle_cpu_pct: if p.file.is_none() { idle_cpu } else { None },
    }
    .print();
    Ok(())
}
