//! `utsushi-reaper` : faucheur des fils sur macOS, lancé par le principal (`utsushi_process::Launcher`). Il lance les
//! fils confinés et les tue tous si le principal disparaît. Sans objet ailleurs : sous Windows, le job object du
//! principal joue ce rôle, et ce programme n'est pas livré.

#![forbid(unsafe_code)]

use std::process::ExitCode;

#[cfg(target_os = "macos")]
fn main() -> ExitCode {
    utsushi_process::reaper_main()
}

#[cfg(not(target_os = "macos"))]
fn main() -> ExitCode {
    ExitCode::from(1)
}
