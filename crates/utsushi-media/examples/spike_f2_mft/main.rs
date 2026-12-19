//! Prototype isole du micro-spike F.2 (demultiplexage Rust, Annex B, MFT Media Foundation D3D11).
//!
//! Windows seulement : le code est dans `imp.rs`. Hors Windows, `main` ne fait rien (la construction de
//! l'espace de travail reste verte sur macOS, sous-lot M.0 de `docs/LOT-MACOS.md`).

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[cfg(windows)]
mod annexb;
#[cfg(windows)]
mod ebml;
#[cfg(windows)]
mod imp;
#[cfg(windows)]
mod isobmff;
#[cfg(windows)]
mod mft;

#[cfg(windows)]
fn main() -> Result<(), String> {
    imp::main()
}

#[cfg(not(windows))]
fn main() {}
