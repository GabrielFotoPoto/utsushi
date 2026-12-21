//! Processus principal d'Utsushi (sous-lot 1.7) : moteur de lecture, fenêtres, dialogue d'ouverture, anti-veille.
//!
//! Windows seulement (lot 1). `engine` ne connaît ni Slint ni le clavier ; `map` traduit tout ce qui peut mal
//! tourner en une erreur lisible ; l'interface (`utsushi-ui`) décide, ce crate exécute. Le code `unsafe` est
//! confiné à `app`, `menu_window`, `osd`, `placement`, `properties_window`, `shortcuts_window`, `sizing` et `snapping` (fenêtres et écrans Win32), `dialog` et `location` (COM, shell), chaque bloc avec sa justification.

#![cfg(windows)]
#![deny(unsafe_code)]

#[cfg(all(feature = "test-hooks", not(debug_assertions)))]
compile_error!(
    "La feature `test-hooks` de utsushi-app est reservee aux tests (debug) et interdite en build release (CD8)."
);

pub mod app;
pub mod audio;
pub mod clock;
pub mod current;
pub mod data;
pub mod dialog;
pub mod engine;
pub mod factory;
pub mod folder;
pub mod formats;
pub mod location;
pub mod map;
pub mod menu_window;
pub mod osd;
pub mod piste_audio;
pub mod piste_soustitres;
pub mod placement;
pub mod properties_window;
pub mod ratio;
pub mod shortcuts_window;
pub mod single;
pub mod sizing;
pub mod smtc;
pub mod snap;
pub mod snapping;
pub mod subtitle_style;
pub mod subtitles;
