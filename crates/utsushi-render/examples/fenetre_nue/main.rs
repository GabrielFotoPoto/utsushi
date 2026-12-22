//! Fenêtre nue : affiche une vidéo de synthèse sur la surface wgpu d'une vue fille de la fenêtre du lecteur.
//!
//! Le code est dans `imp.rs` pour Windows et dans `imp_macos.rs` pour macOS (sous-lot M.6 de `docs/LOT-MACOS.md`).
//! Ailleurs, `main` ne fait rien.

#[cfg(windows)]
mod imp;
#[cfg(target_os = "macos")]
#[path = "imp_macos.rs"]
mod imp;

fn main() {
    #[cfg(any(windows, target_os = "macos"))]
    imp::main();
}
