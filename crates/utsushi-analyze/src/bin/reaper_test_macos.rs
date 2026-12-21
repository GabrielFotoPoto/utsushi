//! Faucheur des tests macOS (`tests/processus_macos.rs`, fonctionnalité `test-child` uniquement, absent de la livraison) :
//! le même code que `utsushi-reaper`, que Cargo ne met pas à la disposition des tests d'une autre crate.

#![forbid(unsafe_code)]

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    utsushi_process::reaper_main()
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(1)
}
