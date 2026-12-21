//! Fenêtre nue sur macOS : le rendu tourne sur son propre fil d'exécution, comme dans le lecteur, pendant que le fil
//! principal redimensionne la fenêtre.
//!
//! `cargo run -p utsushi-render --release --example fenetre_nue -- [secondes]` (5 par défaut). La ligne `RESULT` finale
//! se lit par script ; code de sortie 1 si une image est fausse, si rien n'a été montré ou si le rendu a échoué.
//! Aucune touche n'est lue : la fenêtre se ferme seule.
#![allow(unsafe_code)]

#[path = "../../tests/support/macos.rs"]
mod macos;
#[path = "../../tests/support/pattern.rs"]
mod pattern;

use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use macos::{image, pool};
use objc2_app_kit::NSView;
use pattern::{bars_ok, mids_ok, read_number};
use utsushi_ipc::PixelFormat;
use utsushi_process::Image;
use utsushi_render::{
    Decision, Matrix, Pacer, PhysicalRect, Presented, RenderError, Renderer, RendererConfig, VideoView, WindowTarget,
};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalSize};
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Window, WindowId};

const FPS: u32 = 60;

#[derive(Debug, Default)]
struct Report {
    shown: u32,
    skipped: u32,
    dropped: u32,
    wrong: u32,
    resized: u32,
}

/// Joue des images de synthèse jusqu'à `end`, en suivant les tailles reçues.
fn play(target: WindowTarget, sizes: &Receiver<(u32, u32)>, end: Instant) -> Result<Report, RenderError> {
    let pool = pool(1280, 720, PixelFormat::Nv12);
    let mut renderer = Renderer::new(RendererConfig::default(), Some(target))?;
    renderer.import_pool(&pool)?;
    // Prêtes d'avance, numérotées par emplacement : seule la cadence du rendu est mesurée.
    let images: Vec<Image> = (0..pool.handles.len() as u32).map(|slot| image(&pool, Matrix::Bt709, slot)).collect();
    let mut free: Vec<u32> = (0..images.len() as u32).collect();
    let (mut pacer, start, mut number) = (Pacer::default(), Instant::now(), 0_u32);
    let mut report = Report::default();
    while Instant::now() < end {
        if let Some((width, height)) = sizes.try_iter().last() {
            renderer.resize(width, height)?;
            report.resized += 1;
        }
        free.extend(renderer.take_releasable()?.iter().map(|release| release.slot));
        let pts_us = i64::from(number) * 1_000_000 / i64::from(FPS);
        match pacer.decide(pts_us, start.elapsed().as_micros() as u64) {
            Decision::Wait(wait) => thread::sleep(wait.min(Duration::from_millis(4))),
            Decision::Drop => {
                report.dropped += 1;
                number += 1;
            }
            Decision::Show => {
                let Some(slot) = free.pop() else {
                    thread::sleep(Duration::from_millis(1));
                    continue;
                };
                let image = &images[slot as usize];
                if renderer.show(slot, u64::from(number) + 1, image)? == Presented::Skipped {
                    free.push(slot);
                    report.skipped += 1;
                    thread::sleep(Duration::from_millis(8));
                    continue;
                }
                report.shown += 1;
                if number % FPS == 0 {
                    let capture = renderer.capture()?;
                    let pixel = |x: usize, y: usize| capture.rgb(x as u32, y as u32);
                    let is_right =
                        bars_ok(1280, 720, pixel) && mids_ok(1280, 720, pixel) && read_number(1280, 720, pixel) == slot;
                    report.wrong += u32::from(!is_right);
                }
                number += 1;
            }
        }
    }
    Ok(report)
}

/// La vidéo occupe la fenêtre, sauf une bande en bas : l'interface du lecteur.
fn video_rect(size: PhysicalSize<u32>) -> PhysicalRect {
    PhysicalRect { x: 0, y: 0, width: size.width, height: size.height * 9 / 10 }
}

struct Playback {
    renderer: JoinHandle<Result<Report, RenderError>>,
    sizes: Sender<(u32, u32)>,
    view: VideoView,
    window: Window,
    end: Instant,
    next_resize: Instant,
    is_large: bool,
}

struct App {
    duration: Duration,
    playback: Option<Playback>,
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.playback.is_some() {
            return;
        }
        let attributes = Window::default_attributes()
            .with_title("Utsushi - essai du rendu")
            .with_active(false)
            .with_inner_size(LogicalSize::new(640, 400));
        let window = el.create_window(attributes).expect("fenêtre");
        let RawWindowHandle::AppKit(handle) = window.window_handle().expect("fenêtre").as_raw() else {
            panic!("fenêtre AppKit attendue")
        };
        // SAFETY : la vue de winit, sur le fil principal, vivante tant que `window` l'est.
        let view = VideoView::create(unsafe { handle.ns_view.cast::<NSView>().as_ref() });
        let rect = video_rect(window.inner_size());
        view.place(rect);
        let target = view.target(rect.width, rect.height);
        let (sizes, resized) = channel();
        let end = Instant::now() + self.duration;
        let renderer = thread::spawn(move || play(target, &resized, end));
        let next_resize = Instant::now() + Duration::from_secs(1);
        self.playback = Some(Playback { renderer, sizes, view, window, end, next_resize, is_large: false });
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(playback) = &self.playback else { return };
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Resized(size) => {
                let rect = video_rect(size);
                playback.view.place(rect);
                // Le rendu a pu s'arrêter sur une erreur : elle se lit à la fin.
                let _ = playback.sizes.send((rect.width, rect.height));
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        let Some(playback) = &mut self.playback else { return };
        let now = Instant::now();
        if now >= playback.end || playback.renderer.is_finished() {
            return el.exit();
        }
        if now >= playback.next_resize {
            playback.is_large = !playback.is_large;
            playback.next_resize = now + Duration::from_secs(1);
            let size = if playback.is_large { LogicalSize::new(800, 500) } else { LogicalSize::new(640, 400) };
            let _ = playback.window.request_inner_size(size);
        }
        el.set_control_flow(ControlFlow::WaitUntil(now + Duration::from_millis(50)));
    }
}

pub(crate) fn main() {
    let seconds = std::env::args().nth(1).and_then(|seconds| seconds.parse().ok()).unwrap_or(5);
    let mut app = App { duration: Duration::from_secs(seconds), playback: None };
    EventLoop::new().and_then(|events| events.run_app(&mut app)).expect("boucle d'événements");
    let playback = app.playback.expect("fenêtre jamais ouverte");
    let report = playback.renderer.join().expect("fil de rendu");
    println!("RESULT {report:?}");
    if !report.is_ok_and(|report| report.shown > 0 && report.wrong == 0) {
        std::process::exit(1);
    }
}
