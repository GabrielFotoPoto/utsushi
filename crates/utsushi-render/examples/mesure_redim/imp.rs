//! Mesure : durée pour atteindre la taille finale après une rafale de N redimensionnements, avec ou sans
//! fusion des tailles intermédiaires (surface wgpu en Fifo, fenêtre fille). Aucune touche n'est envoyée.
//!
//! `cargo run -p utsushi-render --release --example mesure_redim -- [--steps 30]`

use std::time::Instant;
use utsushi_render::{PhysicalRect, Renderer, RendererConfig, VideoWindow, WindowTarget};
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Window, WindowId};

struct App {
    steps: u32,
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        let window = el
            .create_window(
                Window::default_attributes()
                    .with_title("Utsushi - mesure")
                    .with_inner_size(PhysicalSize::new(1280, 720)),
            )
            .expect("fenêtre");
        let RawWindowHandle::Win32(handle) = window.window_handle().expect("handle").as_raw() else { panic!("Win32") };
        let child = VideoWindow::create(handle.hwnd.get()).expect("fille");
        child.place(PhysicalRect { x: 0, y: 0, width: 1280, height: 720 }).expect("place");
        // SAFETY : `child` vit plus longtemps que le rendu (déclaré avant, détruit après).
        let target = unsafe { WindowTarget::from_hwnd(child.hwnd(), 1280, 720) };
        let mut renderer = Renderer::new(RendererConfig::default(), Some(target)).expect("rendu");
        let sizes: Vec<(u32, u32)> = (0..self.steps).map(|i| (1280 - 10 * i, 720 - 6 * i)).collect();
        renderer.resize(1280, 720).expect("échauffement");
        let t = Instant::now();
        for &(w, h) in &sizes {
            renderer.resize(w, h).expect("resize");
        }
        println!("RESULT sans_fusion_ms={:.1} etapes={}", t.elapsed().as_secs_f64() * 1e3, self.steps);
        // Retour à la taille initiale : la seconde mesure inclut la reconfiguration de la surface.
        renderer.resize(1280, 720).expect("retour à la taille initiale");
        let t = Instant::now();
        let &(w, h) = sizes.last().expect("une taille");
        renderer.resize(w, h).expect("resize");
        println!("RESULT avec_fusion_ms={:.1} etapes=1", t.elapsed().as_secs_f64() * 1e3);
        drop(renderer);
        drop(child);
        el.exit();
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
}

pub(crate) fn main() {
    let args: Vec<String> = std::env::args().collect();
    let steps = args
        .iter()
        .position(|a| a == "--steps")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(30);
    EventLoop::new().expect("boucle").run_app(&mut App { steps }).expect("exécution");
}
