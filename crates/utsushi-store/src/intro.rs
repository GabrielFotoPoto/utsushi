//! Début des vidéos d'un dossier (lot D-b) : identifiant haché du dossier, secondes à passer, dernier usage.
//!
//! Fichier texte, une ligne par dossier : `<64 chiffres hexadécimaux> <secondes> <date Unix>`, après la ligne
//! d'en-tête `utsushi-intro 1`. Même clé et même procédé que la reprise, appliqués au dossier : aucun nom.

use crate::identity::ResumeId;
use crate::resume::{MAX_FUTURE_SECS, parse_number};

/// Conservation sans usage : 365 jours, comme la reprise.
pub use crate::resume::RETENTION_SECS;

/// Début le plus court, en secondes : 1 s, contre 5 s pour la reprise.
pub const MIN_SECS: u32 = 1;
/// Début le plus long, en secondes : au-delà, ce n'est plus un générique.
pub const MAX_SECS: u32 = 300;
/// Nombre maximal de dossiers : au-delà, le moins récemment utilisé est remplacé.
pub const MAX_ENTRIES: usize = 1000;
/// Taille maximale du fichier, en octets (1000 lignes de moins de 90 octets).
pub const MAX_FILE_BYTES: usize = 128 * 1024;

const HEADER: &str = "utsushi-intro 1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IntroEntry {
    pub folder: ResumeId,
    pub secs: u32,
    pub used_at: u64,
}

/// Fichier des débuts illisible ou hors bornes : il est jeté en entier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IntroFault;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IntroCache {
    entries: Vec<IntroEntry>,
}

impl IntroCache {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, folder: &ResumeId) -> Option<&IntroEntry> {
        self.entries.iter().find(|e| e.folder == *folder)
    }

    /// Ajoute ou remplace l'entrée de ce dossier ; au-delà de [`MAX_ENTRIES`], la moins récemment utilisée part.
    pub fn upsert(&mut self, entry: IntroEntry) {
        self.remove(&entry.folder);
        if self.entries.len() == MAX_ENTRIES {
            let oldest = self.entries.iter().enumerate().min_by_key(|(_, e)| e.used_at).map(|(index, _)| index);
            if let Some(index) = oldest {
                self.entries.remove(index);
            }
        }
        self.entries.push(entry);
    }

    pub fn remove(&mut self, folder: &ResumeId) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.folder != *folder);
        self.entries.len() != before
    }

    /// Purge au démarrage : plus de 365 jours sans usage, ou datée de plus d'un jour dans le futur.
    /// Renvoie `true` si quelque chose a été retiré.
    pub fn purge(&mut self, now: u64) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| {
            now.saturating_sub(e.used_at) <= RETENTION_SECS && e.used_at <= now.saturating_add(MAX_FUTURE_SECS)
        });
        self.entries.len() != before
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, IntroFault> {
        if bytes.len() > MAX_FILE_BYTES {
            return Err(IntroFault);
        }
        let text = std::str::from_utf8(bytes).map_err(|_| IntroFault)?;
        let mut lines = text.lines();
        if lines.next() != Some(HEADER) {
            return Err(IntroFault);
        }
        let mut cache = Self::default();
        for line in lines {
            let mut fields = line.split(' ');
            let (Some(folder), Some(secs), Some(used_at), None) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                return Err(IntroFault);
            };
            let folder = ResumeId::from_hex(folder).ok_or(IntroFault)?;
            let secs = parse_number(secs, 3).and_then(|v| u32::try_from(v).ok()).ok_or(IntroFault)?;
            let used_at = parse_number(used_at, 12).ok_or(IntroFault)?;
            if !(MIN_SECS..=MAX_SECS).contains(&secs)
                || cache.entries.len() == MAX_ENTRIES
                || cache.get(&folder).is_some()
            {
                return Err(IntroFault);
            }
            cache.entries.push(IntroEntry { folder, secs, used_at });
        }
        Ok(cache)
    }

    pub fn render(&self) -> String {
        let mut text = String::from(HEADER);
        text.push('\n');
        for e in &self.entries {
            text.push_str(&format!("{} {} {}\n", e.folder.to_hex(), e.secs, e.used_at));
        }
        text
    }
}
