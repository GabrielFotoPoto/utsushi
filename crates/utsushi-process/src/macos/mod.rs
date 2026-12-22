//! Lancement, confinement et supervision des fils sur macOS (sous-lots M.3a et M.3b de `docs/LOT-MACOS.md`, voie prouvée par le spike M.1).
//!
//! ```text
//! principal (Launcher)              faucheur (reaper_main)               fils (child_side::confine)
//!   socket de commande       --->     posix_spawn, environnement    -->    applique son profil Seatbelt,
//!                                     vide, limite mémoire noyau           puis s'annonce prêt
//!   prouve le confinement par le système, puis seulement envoie le fichier, ou les tubes des paquets (SCM_RIGHTS)
//! ```
//!
//! Le faucheur est le parent de tous les fils : il les tue tous dès que le principal disparaît, sans leur
//! coopération (CM7). Si c'est lui qui disparaît, le principal les tue (`registry`). Il ne libère jamais un PID sans l'avoir annoncé au principal. Aucune erreur ne porte de chemin.

mod child;
pub mod child_side;
mod demux;
mod images;
mod launcher;
mod mach;
mod os;
mod packets;
mod profile;
mod protocol;
mod reaper;
mod registry;

pub use child::{Child, Event, SendError};
pub use demux::DemuxChild;
pub use images::{Image, surface_format};
#[cfg(all(feature = "test-faults", debug_assertions))]
pub use launcher::LaunchFault;
pub use launcher::{ChildEnd, ChildSpec, ConfinedChild, LaunchStage, Launcher, SpawnError};
pub use os::reopen_read_only;
pub use packets::{PacketEnd, packet_link};
pub use profile::{AUDIO_MEMORY_LIMIT_BYTES, ChildRole, Proof, SUBTITLE_MEMORY_LIMIT_BYTES};
pub use reaper::reaper_main;

/// Canal hérité au lancement (paire `AF_UNIX` anonyme) : commandes pour le faucheur, transmission du fichier pour un
/// fils.
const CONTROL_FD: std::os::fd::RawFd = 3;
