//! Erreurs du stockage. Aucune ne porte de chemin, de nom de fichier ni de texte venu d'un fichier (C29).

use std::fmt;
use std::io;

const SYSTEM: &str = if cfg!(target_os = "macos") { "macOS" } else { "Windows" };

/// Échec d'une opération de stockage. Le texte affiché est fixe : il peut aller dans un journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreError {
    /// Échec d'entrée-sortie (la nature seule, jamais le chemin).
    Io(io::ErrorKind),
    /// Échec du chiffrement du système (code `NTSTATUS` de Windows, ou de CommonCrypto).
    Crypto(i32),
    /// Valeur hors des bornes (position de lecture trop grande).
    OutOfRange,
    /// Chemin qui ne peut pas être enregistré (vide, trop long, caractère de contrôle, pas en UTF-8).
    NotRecordable,
    /// Le dossier de données de l'utilisateur est introuvable (`%LOCALAPPDATA%`, ou dossier personnel sur macOS, absent ou relatif).
    NoDataDir,
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(kind) => write!(f, "erreur d'entree-sortie ({kind})"),
            Self::Crypto(status) => write!(f, "erreur de chiffrement {SYSTEM} (0x{status:08X})"),
            Self::OutOfRange => f.write_str("valeur hors bornes"),
            Self::NotRecordable => f.write_str("chemin non enregistrable"),
            Self::NoDataDir => f.write_str("dossier de donnees introuvable"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<io::Error> for StoreError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}
