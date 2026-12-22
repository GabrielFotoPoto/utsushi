//! Processus de décodage audio confiné AppContainer D10 (`utsushi-audio.exe`, lot son S.1).
//!
//! Sur macOS (`docs/LOT-MACOS.md`, M.10) : profil Seatbelt. Ailleurs, le confinement n'existe pas : le binaire se termine
//! aussitôt avec le code 4 (confinement absent, aucun repli, CS3), sans lire ni décoder quoi que ce soit.

use std::process::ExitCode;

#[cfg(any(windows, target_os = "macos"))]
fn main() -> ExitCode {
    utsushi_audio::child_main::run()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn main() -> ExitCode {
    ExitCode::from(4)
}
