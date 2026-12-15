//! Modèle d'erreur unique du contrat. Aucune variante ne porte de texte libre ni de chemin.

use std::fmt;
use std::io;

use crate::message::Kind;
use crate::session::State;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcError {
    /// Erreur du tube (rupture, etc.) ; seul le genre est conservé.
    Io(io::ErrorKind),
    /// Le flux s'est arrêté au milieu d'une trame, ou la charge est plus courte que son type l'exige.
    Truncated,
    /// Trame de longueur nulle : il manque au moins l'étiquette.
    EmptyFrame,
    /// Longueur annoncée supérieure à `limits::MAX_FRAME_LEN` ; la charge n'est pas lue.
    FrameTooLarge(usize),
    UnknownTag(u8),
    /// Le marqueur de la poignée de main n'est pas celui d'Utsushi.
    BadMagic,
    UnsupportedVersion(u16),
    /// Octets restants après la fin de la charge du message.
    TrailingBytes(Kind),
    /// Valeur hors bornes ou énumération inconnue ; le nom du champ est une constante du contrat.
    InvalidField(&'static str),

    /// Message valide mais interdit dans l'état courant de la session.
    OutOfSequence {
        message: Kind,
        state: State,
    },
    /// Message qu'un pair n'a pas le droit d'envoyer (ex. `FrameRelease` venu du fils).
    WrongDirection(Kind),
    /// La session est fermée (erreur du fils ou violation précédente).
    SessionClosed,
    /// La poignée de main du fils annonce un autre rôle que celui du processus lancé.
    RoleMismatch,
    EpochMismatch {
        expected: u32,
        got: u32,
    },
    EpochFromFuture {
        current: u32,
        got: u32,
    },
    EpochNotIncreasing {
        current: u32,
        got: u32,
    },
    /// Trop de messages d'une époque périmée depuis le dernier `Open`.
    StaleFlood,
    /// Un `Open` de seek porte une autre poignée de fichier que le premier.
    DifferentFile,
    SlotOutOfPool {
        slot: u32,
        pool_len: usize,
    },
    /// `FrameReady` pour un emplacement que le principal tient encore.
    SlotBusy(u32),
    /// `FrameRelease` pour un emplacement que le principal ne tient pas.
    SlotNotHeld(u32),
    /// `FrameRelease` dont la fence n'est pas celle de l'image annoncée.
    FenceMismatch {
        slot: u32,
    },
    FenceRegression {
        last: u64,
        got: u64,
    },
    /// Trop de messages en attente dans la file de réception du fils avant validation.
    ReceiveQueueFull,
    /// Trop de blocs PCM audio annoncés sans `AudioBlockRelease` (dépassement de `MAX_AUDIO_PENDING_BLOCKS`).
    AudioQueueFull,
    /// `AudioBlockRelease` pour un bloc qui n'est pas (ou plus) en attente de libération.
    AudioBlockNotPending {
        offset_bytes: u32,
        frames: u32,
    },
}

impl fmt::Display for IpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IpcError::Io(kind) => write!(f, "erreur de communication ({kind})"),
            IpcError::Truncated => f.write_str("message tronqué"),
            IpcError::EmptyFrame => f.write_str("message vide"),
            IpcError::FrameTooLarge(len) => write!(f, "message trop grand ({len} octets)"),
            IpcError::UnknownTag(tag) => write!(f, "type de message inconnu ({tag})"),
            IpcError::BadMagic => f.write_str("poignée de main invalide"),
            IpcError::UnsupportedVersion(v) => write!(f, "version du protocole non prise en charge ({v})"),
            IpcError::TrailingBytes(kind) => write!(f, "octets en trop dans le message {kind:?}"),
            IpcError::InvalidField(name) => write!(f, "valeur invalide pour le champ {name}"),
            IpcError::OutOfSequence { message, state } => {
                write!(f, "message {message:?} hors séquence (état {state:?})")
            }
            IpcError::WrongDirection(kind) => write!(f, "message {kind:?} dans le mauvais sens"),
            IpcError::SessionClosed => f.write_str("session fermée"),
            IpcError::RoleMismatch => f.write_str("rôle annoncé inattendu"),
            IpcError::EpochMismatch { expected, got } => write!(f, "époque {got} au lieu de {expected}"),
            IpcError::EpochFromFuture { current, got } => write!(f, "époque {got} postérieure à {current}"),
            IpcError::EpochNotIncreasing { current, got } => write!(f, "époque {got} non supérieure à {current}"),
            IpcError::StaleFlood => f.write_str("trop de messages d'une époque périmée"),
            IpcError::DifferentFile => f.write_str("un seek ne peut pas changer de fichier"),
            IpcError::SlotOutOfPool { slot, pool_len } => write!(f, "emplacement {slot} hors du pool de {pool_len}"),
            IpcError::SlotBusy(slot) => write!(f, "emplacement {slot} déjà tenu"),
            IpcError::SlotNotHeld(slot) => write!(f, "emplacement {slot} non tenu"),
            IpcError::FenceMismatch { slot } => write!(f, "fence inattendue pour l'emplacement {slot}"),
            IpcError::FenceRegression { last, got } => write!(f, "fence {got} non supérieure à {last}"),
            IpcError::ReceiveQueueFull => f.write_str("file de réception du fils saturée"),
            IpcError::AudioQueueFull => f.write_str("trop de blocs audio en attente de libération"),
            IpcError::AudioBlockNotPending { offset_bytes, frames } => {
                write!(f, "bloc audio non en attente de libération (offset={offset_bytes}, frames={frames})")
            }
        }
    }
}

impl std::error::Error for IpcError {}
