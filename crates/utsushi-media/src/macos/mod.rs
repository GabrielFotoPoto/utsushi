//! Décodage sur macOS (sous-lot M.5c de `docs/LOT-MACOS.md`) : le fils reçoit des paquets du fils d'analyse, les décode
//! avec VideoToolbox, matériel seulement, et transmet chaque image au principal par une IOSurface.
//!
//! - [`player`] : la session, mêmes règles que le pont de paquets de Windows (`packet_bridge.rs`) ;
//! - `inbox` : files d'entrée bornées ; `parameters` : lecture de `avcC` et `hvcC` ; `reorder` : ordre d'affichage ;
//! - `video_toolbox` : le décodeur du système.

mod bitrate;
mod inbox;
mod parameters;
pub mod player;
mod reorder;
/// Vidéos de synthèse (tests uniquement).
#[cfg(feature = "synth")]
#[allow(unsafe_code)]
pub mod synth;
#[allow(unsafe_code)]
mod video_toolbox;
