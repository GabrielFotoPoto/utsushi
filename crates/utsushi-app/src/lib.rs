//! Processus principal d'Utsushi (sous-lot 1.7) : moteur de lecture, fenêtres, dialogue d'ouverture, anti-veille.
//!
//! `engine` ne connaît ni Slint ni le clavier ; `map` traduit tout ce qui peut mal
//! tourner en une erreur lisible ; l'interface (`utsushi-ui`) décide, ce crate exécute. Le code `unsafe` est
//! confiné à `about_window`, `app`, `menu_window`, `osd`, `placement`, `properties_window`, `shortcuts_window`, `sizing` et `snapping` (fenêtres et écrans Win32), `dialog` et `location` (COM, shell), chaque bloc avec sa justification.
//!
//! Sur macOS (sous-lot M.8 de `docs/LOT-MACOS.md`), tout est dans `macos` ; seule la table `map` est commune.

#![deny(unsafe_code)]

#[cfg(all(feature = "test-hooks", not(debug_assertions)))]
compile_error!(
    "La feature `test-hooks` de utsushi-app est reservee aux tests (debug) et interdite en build release (CD8)."
);

#[cfg(windows)]
pub mod about_window;
#[cfg(windows)]
pub mod app;
#[cfg(any(windows, target_os = "macos"))]
pub mod audio;
#[cfg(any(windows, target_os = "macos"))]
mod audio_sync;
#[cfg(any(windows, target_os = "macos"))]
pub mod capture;
#[cfg(windows)]
pub mod clock;
#[cfg(windows)]
pub mod current;
#[cfg(any(windows, target_os = "macos"))]
pub mod data;
#[cfg(windows)]
pub mod dialog;
#[cfg(windows)]
pub mod engine;
#[cfg(windows)]
pub mod factory;
#[cfg(any(windows, target_os = "macos"))]
pub mod folder;
#[cfg(any(windows, target_os = "macos"))]
pub mod formats;
#[cfg(windows)]
pub mod location;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(any(windows, target_os = "macos"))]
pub mod map;
#[cfg(any(windows, target_os = "macos"))]
pub mod media_controls;
#[cfg(windows)]
pub mod menu_window;
#[cfg(any(windows, target_os = "macos"))]
pub mod normalization;
#[cfg(windows)]
pub mod osd;
#[cfg(any(windows, target_os = "macos"))]
pub mod panels;
#[cfg(any(windows, target_os = "macos"))]
pub mod piste_audio;
#[cfg(windows)]
pub mod piste_soustitres;
#[cfg(windows)]
pub mod placement;
#[cfg(windows)]
pub mod properties_window;
#[cfg(windows)]
pub mod ratio;
#[cfg(windows)]
pub mod scaling;
#[cfg(windows)]
pub mod shortcuts_window;
#[cfg(windows)]
pub mod single;
#[cfg(windows)]
pub mod sizing;
#[cfg(windows)]
pub mod smtc;
#[cfg(windows)]
pub mod snap;
#[cfg(windows)]
pub mod snapping;
#[cfg(windows)]
pub mod subtitle_style;
#[cfg(windows)]
pub mod subtitles;
#[cfg(windows)]
pub mod window_scale;
