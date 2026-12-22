//! Rendu sur macOS (sous-lot M.6 de `docs/LOT-MACOS.md`) : wgpu sur Metal dans une `NSView` fille, images reçues en
//! IOSurface et lues sans copie. Mêmes règles que sous Windows ; voir `docs/RENDU.md`, section « macOS ».

mod gpu;
mod renderer;
mod view;

pub use renderer::{Capture, OUTPUT_FORMAT, PoolReport, Presented, Release, Renderer, RendererConfig};
pub use view::{VideoView, WindowTarget};
