//! L'application sur macOS (sous-lot M.8 de `docs/LOT-MACOS.md`). Le modèle, les vues et les textes de `utsushi-ui` sont
//! les mêmes que sous Windows.

pub mod app;
mod documents;
mod errors;

pub mod engine;
pub mod menu;
pub mod now_playing;
pub mod osd;
mod sound;
pub mod storage;
pub mod system;
pub mod window;
