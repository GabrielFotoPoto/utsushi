//! Données locales du lecteur (sous-lot 1.9 du lot 1) : préférences versionnées, clé locale, reprise de
//! lecture, fichiers récents et journal borné, dans `%LOCALAPPDATA%\Utsushi\` seulement.
//!
//! Cette crate ne fait aucune interface : elle expose [`Store`], que le sous-lot 1.7 branche sur la fenêtre
//! (panneau des préférences, message de première utilisation, liste des récents sur l'écran vide).
//!
//! Règles tenues par construction (voir `docs/DONNEES-LOCALES.md`) :
//! - rien n'est écrit en mode privé, ni pour une fonction désactivée (C26, C31) ;
//! - le fichier de reprise ne contient que des HMAC-SHA256 par Windows CNG, clé locale de 32 octets (C27, D5) ;
//! - un fichier de préférences refusé (sans version, d'une autre version ou hors schéma) n'est jamais écrasé
//!   sans décision de l'utilisateur (C32, C43) ;
//! - toute écriture est atomique (fichier temporaire du même dossier, puis renommage) ;
//! - aucune erreur ni ligne de journal ne porte de chemin ni de nom de fichier (C29).
//!
//! La liste « Documents récents » de Windows n'est jamais appelée (`SHAddToRecentDocs` est absent de la crate).

#![deny(unsafe_code)]

#[cfg(windows)]
mod cng;
mod error;
#[cfg(windows)]
pub mod exclusions;
#[cfg(windows)]
mod fsio;
mod identity;
#[cfg(windows)]
mod journal;
pub mod prefs;
pub mod recent;
#[cfg(windows)]
pub mod resume;
#[cfg(windows)]
mod store;

pub use error::StoreError;
#[cfg(windows)]
pub use exclusions::{ExclusionError, ExclusionFault};
#[cfg(windows)]
pub use identity::{ResumeId, identify};
#[cfg(windows)]
pub use journal::{
    Event, FILE_NAME as JOURNAL_FILE_NAME, MAX_BYTES as JOURNAL_MAX_BYTES, ROTATED_NAME as JOURNAL_ROTATED_NAME,
};
pub use prefs::{
    ColorChoice, Language, Preferences, PrefsFault, Schema, SubtitleLanguage, SubtitleStyle, Theme, WindowPlacement,
};
pub use recent::RecentEntry;
#[cfg(windows)]
pub use store::{AddedExclusion, CacheKind, NotWritten, SaveOutcome, Store, default_dir};

/// Primitives CNG exposées pour leurs vecteurs de test (RFC 4231) et la génération de la clé locale.
#[cfg(windows)]
pub mod crypto {
    pub use crate::cng::{KEY_LEN, MAC_LEN, hmac_sha256, random_key};
}
