//! Rendu de la vidéo (sous-lot 1.6 du lot 1) : surface wgpu DX12 dédiée dans une fenêtre fille (D1, option b),
//! import des textures NV12 et de la fence du décodeur sans copie CPU, conversion en RGB avec la bonne matrice,
//! contrôle de tout ce que le décodeur annonce (C12, C13, C16). Voir `docs/RENDU.md`.
//!
//! Les calculs sans GPU (matrice, géométrie, cadence, validation) sont des modules à part, testés sans carte
//! graphique. Le code `unsafe` est confiné à `d3d`, `gpu`, `window` et à la création de la surface de
//! `renderer`, chaque bloc avec sa justification.
//!
//! `d3d`, `gpu`, `renderer` et `window` sont propres à DX12 et Win32 ; `macos` les remplace sur Metal (sous-lot M.6 de
//! `docs/LOT-MACOS.md`). Ailleurs, seuls les calculs sans GPU sont compilés.

#![deny(unsafe_code)]

#[cfg(windows)]
pub mod d3d;
pub mod error;
pub mod geometry;
#[cfg(windows)]
pub mod gpu;
#[cfg(target_os = "macos")]
mod macos;
pub mod matrix;
pub mod pacer;
#[cfg(windows)]
pub mod renderer;
pub mod validate;
#[cfg(windows)]
pub mod window;

#[cfg(windows)]
pub use d3d::SourceProcess;
pub use error::{RenderError, SharedObject};
pub use geometry::{
    LogicalRect, MAX_CAPTURE_BYTES, MAX_CAPTURE_DIM, PhysicalRect, Rect, capture_dimensions, display_aspect, fit_rect,
    to_physical,
};
#[cfg(windows)]
pub use gpu::AdapterChoice;
#[cfg(target_os = "macos")]
pub use macos::*;
pub use matrix::{ColorSetting, Matrix, MatrixSource, ResolvedMatrix};
pub use pacer::{Decision, Pacer};
#[cfg(windows)]
pub use renderer::{
    Capture, FENCE_TIMEOUT, OUTPUT_FORMAT, PoolReport, Presented, Release, Renderer, RendererConfig, WindowTarget,
};
#[cfg(windows)]
pub use window::VideoWindow;
