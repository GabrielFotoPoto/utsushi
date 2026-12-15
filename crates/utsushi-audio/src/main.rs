//! Processus de décodage audio confiné AppContainer D10 (`utsushi-audio.exe`, lot son S.1).
#![cfg(windows)]

use std::process::ExitCode;

fn main() -> ExitCode {
    utsushi_audio::child_main::run()
}
