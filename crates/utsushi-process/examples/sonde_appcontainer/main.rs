//! Sonde AppContainer pour les tests d'integration de `utsushi-process` (lot D10.1 : CD1 a CD6, CD10, CD13, CD14).
//!
//! Windows seulement : le code est dans `imp.rs`. Hors Windows, `main` ne fait rien (la construction de
//! l'espace de travail reste verte sur macOS, sous-lot M.0 de `docs/LOT-MACOS.md`).

#[cfg(windows)]
mod imp;

fn main() {
    #[cfg(windows)]
    imp::main();
}
