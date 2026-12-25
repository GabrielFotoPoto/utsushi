//! Journal borné, sans chemin ni nom ni titre (C29, menace 7).
//!
//! Un événement est un **identifiant fixe** (`Event`), jamais un texte libre : un chemin ne peut pas y entrer
//! par construction. Une ligne : `<date Unix> <identifiant>`. Taille bornée : au-delà de 32 Kio, le journal
//! passe dans `utsushi.log.1` (remplacé) et un nouveau commence, soit 64 Kio au plus en tout.

use crate::fsio;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

pub const FILE_NAME: &str = "utsushi.log";
pub const ROTATED_NAME: &str = "utsushi.log.1";
/// Taille à partir de laquelle le journal tourne, en octets.
pub const MAX_BYTES: u64 = 32 * 1024;

/// Ce que le stockage peut signaler. Des identifiants, jamais du texte venu d'un fichier ou de l'utilisateur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    PreferencesRefused(crate::prefs::PrefsFault),
    ResumeCacheDiscarded,
    RecentsDiscarded,
    KeyDiscarded,
    IntroDiscarded,
    WriteFailed(&'static str, ErrorKind),
    CryptoFailed,
    /// Une opération du programme a échoué sans autre trace : seul son nom fixe est écrit (jamais le chemin).
    OperationFailed(&'static str),
    /// La langue choisie n'a pas pu être appliquée à l'interface.
    LanguageNotApplied,
    /// Une instance du lecteur existe mais n'a pas répondu dans les temps : ce lancement démarre seul (2.2, C54).
    InstanceNotJoined,
    /// Le tube de l'instance unique est déjà tenu par un autre processus ou refusé : pas de canal (2.2, C55).
    InstancePipeRefused,
    /// Les contrôles multimédia système (SMTC) n'ont pas pu être initialisés : le lecteur continue sans eux (2.10, C101).
    SmtcUnavailable,
    /// Action de reparation des droits du confinement (lot pre-version Windows, V2) : issue fixe, aucun chemin.
    SandboxRepair(&'static str),
    /// Plafond de sous-titres atteint : son nom fixe seul.
    SubtitleLimit(&'static str),
}

impl Event {
    fn render(self) -> String {
        match self {
            Self::PreferencesRefused(fault) => fault.code().to_owned(),
            Self::ResumeCacheDiscarded => "resume-discarded".to_owned(),
            Self::RecentsDiscarded => "recents-discarded".to_owned(),
            Self::KeyDiscarded => "key-discarded".to_owned(),
            Self::IntroDiscarded => "intro-discarded".to_owned(),
            Self::WriteFailed(what, kind) => format!("write-failed {what} {kind:?}"),
            Self::CryptoFailed => "crypto-failed".to_owned(),
            Self::OperationFailed(what) => format!("operation-failed {what}"),
            Self::LanguageNotApplied => "language-not-applied".to_owned(),
            Self::InstanceNotJoined => "instance-not-joined".to_owned(),
            Self::InstancePipeRefused => "instance-pipe-refused".to_owned(),
            Self::SmtcUnavailable => "smtc-unavailable".to_owned(),
            Self::SandboxRepair(outcome) => format!("sandbox-repair {outcome}"),
            Self::SubtitleLimit(limit) => format!("subtitle-limit {limit}"),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Journal {
    dir: PathBuf,
}

impl Journal {
    pub(crate) fn new(dir: &Path) -> Self {
        Self { dir: dir.to_owned() }
    }

    /// Ajoute une ligne. Un échec du journal est ignoré : il ne doit jamais empêcher le lecteur de fonctionner.
    pub(crate) fn record(&self, event: Event, now: u64) {
        let _ = self.try_record(event, now);
    }

    fn try_record(&self, event: Event, now: u64) -> std::io::Result<()> {
        fsio::create_private_dir(&self.dir)?;
        let path = self.dir.join(FILE_NAME);
        if std::fs::metadata(&path).is_ok_and(|m| m.len() >= MAX_BYTES) {
            std::fs::rename(&path, self.dir.join(ROTATED_NAME))?;
        }
        let mut file = fsio::private_file().create(true).append(true).open(&path)?;
        writeln!(file, "{now} {}", event.render())
    }

    pub(crate) fn erase(&self) {
        let _ = fsio::remove_if_exists(&self.dir.join(FILE_NAME));
        let _ = fsio::remove_if_exists(&self.dir.join(ROTATED_NAME));
    }
}
