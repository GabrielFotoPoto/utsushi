//! Contrats IPC versionnés entre le processus principal et les deux fils (sous-lot 1.2 du lot 1).
//!
//! Format binaire à longueur préfixée, écrit à la main, sans dépendance (D4 de `docs/LOT-1.md`) :
//! `[longueur u32][étiquette u8][charge]`, entiers petit-boutiens. Le décodage est borné (aucune
//! allocation ni lecture guidée par le message au-delà des bornes de [`limits`]) et toute erreur est
//! typée ([`IpcError`]). L'automate [`Session`] refuse les messages valides mais hors séquence.
//!
//! Cette crate ne fait ni tube, ni processus, ni décodage vidéo (sous-lots 1.3, 1.4 et 1.6).
//! Le protocole est décrit dans `docs/IPC.md`.

#![forbid(unsafe_code)]

mod codec;
mod error;
pub mod limits;
mod message;
mod session;

pub use codec::{decode_frame, encode_frame, read_message, write_message};
pub use error::IpcError;
pub use message::{Codec, ColorMatrix, ErrorCode, Kind, Message, PoolInit, ProbeInfo, Role};
pub use session::{Peer, Session, State, Verdict};

/// Version du protocole annoncée dans la poignée de main. Une autre valeur est refusée au décodage.
pub const PROTOCOL_VERSION: u16 = 1;
