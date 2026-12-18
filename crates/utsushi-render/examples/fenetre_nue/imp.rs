//! Fenêtre nue : affiche une vidéo de synthèse à 60 i/s sur la surface wgpu d'une fenêtre fille (critère du
//! sous-lot 1.6). Un producteur de synthèse joue le fils de décodage dans ce processus ; tout le chemin du
//! rendu est réel (poignées NT dupliquées, fence, import wgpu, matrice, présentation cadencée).
//!
//! `cargo run -p utsushi-render --release --example fenetre_nue -- [--seconds 5] [--fps 60] [--size 1280x720]
//! [--verify]`. Avec `--verify`, chaque image affichée est relue (hors mesure de cadence) : couleurs de
//! référence et numéro d'image, comme `--verify` de S2. La ligne `RESULT` finale se lit par script ; le code
//! de sortie est 1 s'il y a une image fausse.
//!
//! Aucune touche n'est envoyée ni lue : la fenêtre se ferme seule.

#[path = "../../tests/support/mod.rs"]
mod support;

use std::time::{Duration, Instant};
use support::pattern::{bars_ok, mids_ok, read_number};
use support::{Producer, Spec};
use utsushi_render::{
    Decision, Pacer, PhysicalRect, Presented, Renderer, RendererConfig, SourceProcess, VideoWindow, WindowTarget,
};
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Window, WindowId};

struct Options {
    seconds: u64,
    fps: u32,
    size: (u32, u32),
    verify: bool,
}

fn parse() -> Options {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let size = value("--size")
        .and_then(|s| s.split_once('x').map(|(w, h)| (w.parse().unwrap_or(1280), h.parse().unwrap_or(720))))
        .unwrap_or((1280, 720));
    Options {
        seconds: value("--seconds").and_then(|s| s.parse().ok()).unwrap_or(5),
        fps: value("--fps").and_then(|s| s.parse().ok()).unwrap_or(60).clamp(1, 240),
        size,
        verify: args.iter().any(|a| a == "--verify"),
    }
}

struct Playback {
    // Ordre de destruction : le rendu avant la fenêtre fille, la fenêtre fille avant la fenêtre parente.
    renderer: Renderer,
    child: VideoWindow,
    _window: Window,
    producer: Producer,
    frames: FrameLoop,
    started: Instant,
    wrong: u32,
    verify_frames: u32,
    spec: Spec,
}

struct App {
    options: Options,
    playback: Option<Playback>,
    failure: Option<String>,
}

fn build(el: &ActiveEventLoop, options: &Options) -> Result<Playback, String> {
    let (w, h) = options.size;
    let window = el
        .create_window(
            Window::default_attributes()
                .with_title("Utsushi - essai du rendu")
                .with_inner_size(PhysicalSize::new(w, h)),
        )
        .map_err(|e| e.to_string())?;
    let size = window.inner_size();
    let parent = match window.window_handle().map_err(|e| e.to_string())?.as_raw() {
        RawWindowHandle::Win32(handle) => handle.hwnd.get(),
        _ => return Err("pas de fenêtre Win32".into()),
    };
    let child = VideoWindow::create(parent).map_err(|e| e.to_string())?;
    child.place(PhysicalRect { x: 0, y: 0, width: size.width, height: size.height }).map_err(|e| e.to_string())?;
    // SAFETY : `child` vit dans `Playback` jusqu'à la fin, après le rendu (ordre des champs).
    let target = unsafe { WindowTarget::from_hwnd(child.hwnd(), size.width, size.height) };
    let mut renderer = Renderer::new(RendererConfig::default(), Some(target)).map_err(|e| e.to_string())?;
    let spec = Spec { width: w & !1, height: h & !1, ..Spec::default() };
    let producer = Producer::new(renderer.luid(), spec.clone()).map_err(|e| e.to_string())?;
    let report = renderer
        .import_pool(&producer.pool_init(renderer.luid()), SourceProcess::Current)
        .map_err(|e| e.to_string())?;
    eprintln!(
        "GPU : {} ; pool {}x{} x{} ; matrice {:?} ({:?})",
        renderer.adapter_name(),
        report.width,
        report.height,
        report.slots,
        report.matrix.matrix,
        report.matrix.source
    );
    Ok(Playback {
        frames: FrameLoop {
            pacer: Pacer::default(),
            free: (0..report.slots).collect(),
            next_frame: 0,
            shown: 0,
            dropped: 0,
        },
        renderer,
        child,
        _window: window,
        producer,
        started: Instant::now(),
        wrong: 0,
        verify_frames: 0,
        spec,
    })
}

struct FrameLoop {
    pacer: Pacer,
    free: Vec<usize>,
    next_frame: u32,
    shown: u32,
    dropped: u32,
}

impl FrameLoop {
    fn step_frame(
        &mut self,
        fps: u32,
        now_us: u64,
        mut produce: impl FnMut(usize, u32) -> u64,
        mut show: impl FnMut(u32, u64) -> Result<Presented, String>,
        mut on_wait: impl FnMut(Duration),
    ) -> Result<Option<u32>, String> {
        let Some(slot) = self.free.pop() else { return Ok(None) };
        let pts_us = i64::from(self.next_frame) * 1_000_000 / i64::from(fps);
        match self.pacer.decide(pts_us, now_us) {
            Decision::Wait(wait) => {
                self.free.push(slot);
                on_wait(wait.min(Duration::from_millis(8)));
                return Ok(None);
            }
            Decision::Drop => {
                // Image trop en retard : jetée sans être montrée, l'emplacement revient tout de suite.
                self.free.push(slot);
                self.next_frame += 1;
                self.dropped += 1;
                return Ok(None);
            }
            Decision::Show => {}
        }
        let number = self.next_frame;
        let fence_val = produce(slot, number);
        if show(slot as u32, fence_val)? == Presented::Skipped {
            self.free.push(slot);
            on_wait(Duration::from_millis(8));
            return Ok(None);
        }
        self.next_frame += 1;
        self.shown += 1;
        Ok(Some(number))
    }
}

impl Playback {
    fn step(&mut self, options: &Options) -> Result<bool, String> {
        for release in self.renderer.take_releasable().map_err(|e| e.to_string())? {
            self.frames.free.push(release.slot as usize);
        }
        if self.started.elapsed() >= Duration::from_secs(options.seconds) {
            return Ok(false);
        }
        let now_us = u64::try_from(self.started.elapsed().as_micros()).unwrap_or(u64::MAX);
        let producer = &mut self.producer;
        let renderer = &mut self.renderer;
        let Some(number) = self.frames.step_frame(
            options.fps,
            now_us,
            |slot, n| producer.produce(slot, n),
            |slot, fence_val| renderer.show(slot, fence_val).map_err(|e| e.to_string()),
            std::thread::sleep,
        )?
        else {
            return Ok(true);
        };
        if options.verify {
            let capture = self.renderer.capture().map_err(|e| e.to_string())?;
            let (w, h) = (self.spec.width as usize, self.spec.height as usize);
            let pixel = |x: usize, y: usize| capture.rgb(x as u32, y as u32);
            self.verify_frames += 1;
            if !bars_ok(w, h, pixel) || !mids_ok(w, h, pixel) || read_number(w, h, pixel) != number {
                self.wrong += 1;
            }
        }
        Ok(true)
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.playback.is_some() {
            return;
        }
        el.set_control_flow(ControlFlow::Poll);
        match build(el, &self.options) {
            Ok(p) => self.playback = Some(p),
            Err(e) => {
                self.failure = Some(e);
                el.exit();
            }
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(p) = self.playback.as_mut() else { return };
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Resized(size) if size.width > 0 && size.height > 0 => {
                let moved = p.child.place(PhysicalRect { x: 0, y: 0, width: size.width, height: size.height });
                if let Err(e) = moved
                    .map_err(|e| e.to_string())
                    .and_then(|()| p.renderer.resize(size.width, size.height).map_err(|e| e.to_string()))
                {
                    self.failure = Some(e);
                    el.exit();
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        let Some(p) = self.playback.as_mut() else { return };
        match p.step(&self.options) {
            Ok(true) => {}
            Ok(false) => el.exit(),
            Err(e) => {
                self.failure = Some(e);
                el.exit();
            }
        }
    }
}

pub(crate) fn main() {
    let options = parse();
    let mut app = App { options, playback: None, failure: None };
    let outcome =
        EventLoop::new().map_err(|e| e.to_string()).and_then(|el| el.run_app(&mut app).map_err(|e| e.to_string()));
    if let Some(p) = app.playback.take() {
        let elapsed = p.started.elapsed().as_secs_f64();
        println!(
            "RESULT frames={} dropped={} fps={:.1} verified={} wrong={} seconds={elapsed:.1}",
            p.frames.shown,
            p.frames.dropped,
            f64::from(p.frames.shown) / elapsed.max(1e-9),
            p.verify_frames,
            p.wrong
        );
        if p.wrong > 0 {
            std::process::exit(1);
        }
    }
    if let Some(e) = outcome.err().or(app.failure.take()) {
        eprintln!("échec : {e}");
        std::process::exit(2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_skipped_shows_when_stepping_then_slots_return_to_free_list_and_pool_never_exhausts() {
        let mut frames = FrameLoop { pacer: Pacer::default(), free: vec![0, 1], next_frame: 0, shown: 0, dropped: 0 };

        // 10 présentations sautées d'affilée (plus que les 2 emplacements du pool) : aucun slot ne doit être perdu.
        for i in 0..10u64 {
            let shown = frames
                .step_frame(60, i * 1_000, |_, n| u64::from(n) + 1, |_, _| Ok(Presented::Skipped), |_| {})
                .expect("step");
            assert_eq!(shown, None, "aucune image ne doit être comptée ni vérifiée sur Skipped");
            assert_eq!(frames.free.len(), 2, "le slot doit revenir dans la liste libre après Skipped");
            assert_eq!(frames.shown, 0);
            assert_eq!(frames.next_frame, 0);
        }

        // Dès que la surface accepte la présentation, l'image est montrée et le slot est tenu par le rendu.
        let shown =
            frames.step_frame(60, 12_000, |_, n| u64::from(n) + 1, |_, _| Ok(Presented::Yes), |_| {}).expect("step");
        assert_eq!(shown, Some(0));
        assert_eq!(frames.shown, 1);
        assert_eq!(frames.next_frame, 1);
        assert_eq!(frames.free.len(), 1);
    }
}
