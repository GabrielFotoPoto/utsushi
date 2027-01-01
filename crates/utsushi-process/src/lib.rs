//! Lancement, confinement par le système et supervision des deux processus fils (sous-lot 1.3 du lot 1).
//!
//! Le principal ([`Supervisor`]) lance chaque fils ([`Child`]) avec :
//! - une **liste explicite de poignées héritées** : les deux extrémités des tubes, rien d'autre (C35) ;
//! - un **job object** `KILL_ON_JOB_CLOSE` : si le principal meurt, les fils meurent (C34) ;
//! - des **politiques d'atténuation** posées à la création (C36) : pas de processus fils, pas de DLL
//!   distante, CFG ;
//! - la poignée du fichier **dupliquée en lecture seule** après le lancement, jamais un chemin (C14).
//!
//! Il tient ensuite l'automate de session de `utsushi-ipc` et des délais (C13) : toute trame illisible
//! ou hors séquence, tout silence trop long ou toute sortie du fils tue le processus et remonte une
//! [`Failure`] lisible, sans jamais arrêter le principal (C8, C15).
//!
//! Côté fils, [`child_side`] ferme la recherche de DLL (C17) et relit les politiques reçues.
//!
//! Le code `unsafe` tient dans `job`, `launch` et `child_side`, commenté.
//!
//! Tout ce qui précède décrit Windows. Sur macOS (`macos`, sous-lot M.3 de `docs/LOT-MACOS.md`), un `Launcher` lance les
//! fils confinés par Seatbelt et les supervise avec les mêmes règles, les mêmes délais et les mêmes [`Failure`].

#![cfg(any(windows, target_os = "macos"))]
#![deny(unsafe_code)]

#[cfg(all(feature = "test-faults", not(debug_assertions)))]
compile_error!("La feature `test-faults` est reservee aux tests (debug) et interdite en build release (CD8).");

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;

#[cfg(windows)]
#[allow(unsafe_code)]
mod acl_repair;
#[cfg(windows)]
#[allow(unsafe_code)]
mod appcontainer;
#[cfg(windows)]
#[allow(unsafe_code)]
mod appx;
#[cfg(windows)]
mod child;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod child_side;
mod failure;
#[cfg(windows)]
#[allow(unsafe_code)]
mod job;
#[cfg(windows)]
#[allow(unsafe_code)]
mod launch;
#[cfg(windows)]
#[allow(unsafe_code)]
mod pipe;
mod watchdog;

#[cfg(windows)]
#[cfg(all(feature = "test-faults", debug_assertions))]
pub use acl_repair::repair_packaged_in_for_test;
#[cfg(windows)]
pub use acl_repair::{DELIVERABLE_EXES, RefusalReason, RepairError, RepairOutcome, repair_packaged_executables};
#[cfg(windows)]
pub use appcontainer::{
    AppContainerProfile, TokenInfo, ensure_appcontainer_profile, is_exe_readable_by_appcontainer, profile_ac_dir,
};
#[cfg(windows)]
pub use appx::{
    ALLOWED_HEVC_APPX_FAMILIES, ALLOWED_MICROSOFT_PUBLISHER, ALLOWED_MICROSOFT_PUBLISHER_ID, AppxSignatureKind,
    ComMtaGuard, VerifiedAppxPackage, is_package_dir_protected_dacl, is_sddl_protected_dacl, is_trusted_microsoft_appx,
    query_verified_appx_package, query_verified_appx_package_with_entry_hook, query_verified_hevc_appx_package,
};
#[cfg(windows)]
pub use child::{
    AUDIO_MEMORY_LIMIT_BYTES, Child, DemuxChild, Event, PacketChild, SUBTITLE_MEMORY_LIMIT_BYTES, SendError,
    Supervisor, memory_limit_of,
};
pub use failure::Failure;
#[cfg(windows)]
pub use launch::{
    ChildSpec, Confinement, LaunchStage, Policies, SpawnError, reopen_read_only, reopen_read_only_random_access,
};
#[cfg(windows)]
#[cfg(any(test, all(feature = "test-faults", debug_assertions)))]
pub use launch::{ConfinementFault, with_confinement_fault};
#[cfg(windows)]
pub use pipe::{DuplexPipeEnd, DuplexPipeReader, DuplexPipeWriter, create_duplex_pipe};
pub use watchdog::Timeouts;

#[cfg(windows)]
/// Seuil de poignées NT du fils `utsushi-decode` au-delà duquel une pause déclenche son recyclage (issue #124).
pub const DECODE_HANDLE_RECYCLE_THRESHOLD: u32 = 5_000;

#[cfg(windows)]
/// Accès à demander à [`Child::import_handle`] pour les objets D3D annoncés par `PoolInit` : le principal ne
/// demande que ce qu'il utilise, jamais l'accès de la source.
pub mod access {
    /// Texture partagée : lecture seule (`DXGI_SHARED_RESOURCE_READ`, créée ainsi par le décodeur).
    pub const SHARED_TEXTURE_READ: u32 = 0x8000_0000;
    /// Fence partagée : lecture (`GENERIC_READ`) ; mesuré en D3D11 : ouvre et s'attend, alors que `SYNCHRONIZE` seul,
    /// avec ou sans `EVENT_MODIFY_STATE` ou `EVENT_QUERY_STATE`, n'ouvre pas. À confirmer avec D3D12 en 1.6.
    pub const SHARED_FENCE_READ: u32 = 0x8000_0000;
}
