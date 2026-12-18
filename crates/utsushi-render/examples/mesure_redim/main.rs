//! Mesure : durée pour atteindre la taille finale après une rafale de N redimensionnements, avec ou sans
//!
//! Windows seulement : le code est dans `imp.rs`. Hors Windows, `main` ne fait rien (la construction de
//! l'espace de travail reste verte sur macOS, sous-lot M.0 de `docs/LOT-MACOS.md`).

#[cfg(windows)]
mod imp;

fn main() {
    #[cfg(windows)]
    imp::main();
}
