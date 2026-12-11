//! Processus principal d'Utsushi (sous-lot 1.7) : moteur de lecture, fenêtres, dialogue d'ouverture, anti-veille.
//!
//! Windows seulement (lot 1). `engine` ne connaît ni Slint ni le clavier ; `map` traduit tout ce qui peut mal
//! tourner en une erreur lisible ; l'interface (`utsushi-ui`) décide, ce crate exécute.

#![cfg(windows)]
#![deny(unsafe_code)]

pub mod engine;
pub mod map;
