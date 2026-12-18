//! Processus de décodage audio confiné AppContainer D10 (`utsushi-audio.exe`, lot son S.1).
//!
//! Hors Windows, le confinement n'existe pas encore (portage macOS : `docs/LOT-MACOS.md`) : le binaire se termine
//! aussitôt avec le code 4 (confinement absent, aucun repli, CS3), sans lire ni décoder quoi que ce soit.

use std::process::ExitCode;

#[cfg(windows)]
fn main() -> ExitCode {
    utsushi_audio::child_main::run()
}

#[cfg(not(windows))]
fn main() -> ExitCode {
    ExitCode::from(4)
}
