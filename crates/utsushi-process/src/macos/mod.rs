//! Lancement et confinement des fils sur macOS (sous-lot M.3a de `docs/LOT-MACOS.md`, voie prouvée par le spike M.1).
//!
//! ```text
//! principal (Launcher)              faucheur (reaper_main)               fils (child_side::confine)
//!   socket de commande       --->     posix_spawn, environnement    -->    applique son profil Seatbelt,
//!                                     vide, limite mémoire noyau           puis s'annonce prêt
//!   prouve le confinement par le système, puis seulement envoie le fichier (SCM_RIGHTS)
//! ```
//!
//! Le faucheur est le parent de tous les fils : il les tue tous dès que le principal disparaît, sans leur
//! coopération (CM7), et ne libère jamais un PID sans l'avoir annoncé au principal. Aucune erreur ne porte de chemin.

pub mod child_side;
mod launcher;
mod os;
mod profile;
mod protocol;
mod reaper;

#[cfg(all(feature = "test-faults", debug_assertions))]
pub use launcher::LaunchFault;
pub use launcher::{ChildEnd, ChildSpec, ConfinedChild, LaunchStage, Launcher, SpawnError};
pub use profile::{AUDIO_MEMORY_LIMIT_BYTES, ChildRole, Proof, SUBTITLE_MEMORY_LIMIT_BYTES};
pub use reaper::reaper_main;

/// Canal hérité au lancement (paire `AF_UNIX` anonyme) : commandes pour le faucheur, transmission du fichier pour un
/// fils.
const CONTROL_FD: std::os::fd::RawFd = 3;
