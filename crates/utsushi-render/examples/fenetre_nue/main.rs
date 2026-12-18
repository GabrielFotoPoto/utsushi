//! Fenêtre nue : affiche une vidéo de synthèse à 60 i/s sur la surface wgpu d'une fenêtre fille (critère du
//!
//! Windows seulement : le code est dans `imp.rs`. Hors Windows, `main` ne fait rien (la construction de
//! l'espace de travail reste verte sur macOS, sous-lot M.0 de `docs/LOT-MACOS.md`).

#[cfg(windows)]
mod imp;

fn main() {
    #[cfg(windows)]
    imp::main();
}
