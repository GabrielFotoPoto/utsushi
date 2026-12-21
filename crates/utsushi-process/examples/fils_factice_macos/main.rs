//! Faux fils des tests du confinement macOS (`tests/confinement_macos.rs`,
//! `tests/session_macos.rs`). Ailleurs, `main` ne fait rien.

#[cfg(target_os = "macos")]
mod imp;
#[cfg(target_os = "macos")]
mod session;

fn main() {
    #[cfg(target_os = "macos")]
    imp::main();
}
