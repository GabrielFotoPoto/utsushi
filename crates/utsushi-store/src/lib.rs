//! Données locales du lecteur (sous-lot 1.9 du lot 1) : préférences versionnées, clé locale, reprise de
//! lecture, fichiers récents et journal borné, dans `%LOCALAPPDATA%\Utsushi\` seulement (macOS :
//! `~/Library/Application Support/Utsushi/`).
//!
//! Cette crate ne fait aucune interface : elle expose [`Store`], que le sous-lot 1.7 branche sur la fenêtre
//! (panneau des préférences, message de première utilisation, liste des récents sur l'écran vide).
//!
//! Règles tenues par construction (voir `docs/DONNEES-LOCALES.md`) :
//! - rien n'est écrit en mode privé, ni pour une fonction désactivée (C26, C31) ;
//! - le fichier de reprise ne contient que des HMAC-SHA256 par Windows CNG ou CommonCrypto (macOS), clé locale de
//!   32 octets (C27, D5) ;
//! - un fichier de préférences refusé (sans version, d'une autre version ou hors schéma) n'est jamais écrasé
//!   sans décision de l'utilisateur (C32, C43) ;
//! - toute écriture est atomique (fichier temporaire du même dossier, puis renommage) ;
//! - aucune erreur ni ligne de journal ne porte de chemin ni de nom de fichier (C29).
//!
//! La liste « Documents récents » de Windows n'est jamais appelée (`SHAddToRecentDocs` est absent de la crate).

#![deny(unsafe_code)]

#[cfg(windows)]
mod cng;
#[cfg(target_os = "macos")]
mod common_crypto;
mod error;
#[cfg(any(windows, target_os = "macos"))]
pub mod exclusions;
#[cfg(any(windows, target_os = "macos"))]
mod fsio;
mod identity;
#[cfg(any(windows, target_os = "macos"))]
pub mod intro;
#[cfg(any(windows, target_os = "macos"))]
mod journal;
pub mod prefs;
pub mod recent;
#[cfg(any(windows, target_os = "macos"))]
pub mod resume;
#[cfg(any(windows, target_os = "macos"))]
mod store;

pub use error::StoreError;
#[cfg(any(windows, target_os = "macos"))]
pub use exclusions::{ExclusionError, ExclusionFault};
#[cfg(any(windows, target_os = "macos"))]
pub use identity::{ResumeId, identify};
#[cfg(any(windows, target_os = "macos"))]
pub use journal::{
    Event, FILE_NAME as JOURNAL_FILE_NAME, MAX_BYTES as JOURNAL_MAX_BYTES, ROTATED_NAME as JOURNAL_ROTATED_NAME,
};
pub use prefs::{
    ColorChoice, Language, Preferences, PrefsFault, Schema, SubtitleChoice, SubtitleKind, SubtitleLanguage,
    SubtitleStyle, Theme, WindowPlacement,
};
pub use recent::RecentEntry;
#[cfg(any(windows, target_os = "macos"))]
pub use store::{AddedExclusion, CacheKind, NotWritten, SaveOutcome, Store, default_dir};

/// Le chiffrement du système : mêmes noms et mêmes tailles sous Windows et macOS.
#[cfg(windows)]
use cng as system_crypto;
#[cfg(target_os = "macos")]
use common_crypto as system_crypto;

/// Primitives du système exposées pour leurs vecteurs de test (RFC 4231) et la génération de la clé locale.
#[cfg(any(windows, target_os = "macos"))]
pub mod crypto {
    pub use crate::system_crypto::{KEY_LEN, MAC_LEN, hmac_sha256, random_key};
}
