//! Cache de reprise de lecture : identifiant haché, position en secondes, date, et piste audio sans langue
//! optionnelle (C25, C27, C28).
//!
//! Fichier texte, une ligne par entrée : `<64 chiffres hexadécimaux> <position en secondes> <date Unix> [piste audio]`,
//! après la ligne d'en-tête `utsushi-resume 1`. La 4e colonne est facultative (compatibilité 0.3.0 / 0.4.0-rc.1) et
//! omise lorsqu'elle vaut `None`. Aucun chemin, aucun nom, aucun titre.

use crate::identity::ResumeId;

/// Durée de conservation d'une entrée : 365 jours (`docs/CADRAGE.md:173`).
pub const RETENTION_SECS: u64 = 365 * 24 * 3600;
/// Nombre maximal d'entrées : au-delà, la plus ancienne est remplacée (borne de lecture, ajoutée au cadrage).
pub const MAX_ENTRIES: usize = 1000;
/// Position maximale, en secondes : 7 jours, comme la durée maximale du contrat IPC.
pub const MAX_POSITION_SECS: u32 = 7 * 24 * 3600;
/// Taille maximale du fichier, en octets.
pub const MAX_FILE_BYTES: usize = 1 << 20;
/// Une date plus d'un jour dans le futur est une horloge fausse ou un fichier forgé : l'entrée est purgée.
pub(crate) const MAX_FUTURE_SECS: u64 = 24 * 3600;

const HEADER: &str = "utsushi-resume 1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResumeEntry {
    pub id: ResumeId,
    pub position_secs: u32,
    pub saved_at: u64,
    /// Identifiant de piste audio du conteneur (`> 0`) retenu pour ce fichier seul (piste sans langue).
    pub audio_track_id: Option<u32>,
}

/// Fichier de reprise illisible ou hors bornes : il est jeté en entier, un cache se reconstruit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResumeFault;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResumeCache {
    entries: Vec<ResumeEntry>,
}

impl ResumeCache {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, id: &ResumeId) -> Option<&ResumeEntry> {
        self.entries.iter().find(|e| e.id == *id)
    }

    /// Ajoute ou remplace l'entrée de ce fichier ; au-delà de [`MAX_ENTRIES`], la plus ancienne disparaît.
    pub fn upsert(&mut self, entry: ResumeEntry) {
        self.entries.retain(|e| e.id != entry.id);
        self.entries.push(entry);
        if self.entries.len() > MAX_ENTRIES {
            let oldest = self.entries.iter().enumerate().min_by_key(|(_, e)| e.saved_at).map(|(index, _)| index);
            if let Some(index) = oldest {
                self.entries.remove(index);
            }
        }
    }

    pub fn remove(&mut self, id: &ResumeId) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.id != *id);
        self.entries.len() != before
    }

    /// Efface `audio_track_id` sur toutes les entrées en conservant intactes toutes les positions de reprise et leurs
    /// horodatages (`saved_at`). Les entrées qui n'avaient pas de position (`position_secs == 0`) sont retirées.
    /// Renvoie `true` si au moins une entrée a changé.
    pub fn clear_all_audio_tracks(&mut self) -> bool {
        let mut changed = false;
        self.entries.retain_mut(|e| {
            if e.audio_track_id.is_some() {
                changed = true;
                e.audio_track_id = None;
                e.position_secs > 0
            } else {
                true
            }
        });
        changed
    }

    /// Purge au démarrage (C28) : entrées de plus de 365 jours ou datées de plus d'un jour dans le futur.
    /// Renvoie `true` si quelque chose a été retiré.
    pub fn purge(&mut self, now: u64) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| {
            now.saturating_sub(e.saved_at) <= RETENTION_SECS && e.saved_at <= now.saturating_add(MAX_FUTURE_SECS)
        });
        self.entries.len() != before
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, ResumeFault> {
        if bytes.len() > MAX_FILE_BYTES {
            return Err(ResumeFault);
        }
        let text = std::str::from_utf8(bytes).map_err(|_| ResumeFault)?;
        let mut lines = text.lines();
        if lines.next() != Some(HEADER) {
            return Err(ResumeFault);
        }
        let mut cache = Self::default();
        for line in lines {
            if cache.entries.len() == MAX_ENTRIES {
                return Err(ResumeFault);
            }
            let mut fields = line.split(' ');
            let (Some(id), Some(position), Some(saved_at)) = (fields.next(), fields.next(), fields.next()) else {
                return Err(ResumeFault);
            };
            let audio_field = fields.next();
            if fields.next().is_some() {
                return Err(ResumeFault);
            }
            let id = ResumeId::from_hex(id).ok_or(ResumeFault)?;
            let position_secs = parse_number(position, 7).and_then(|v| u32::try_from(v).ok()).ok_or(ResumeFault)?;
            if position_secs > MAX_POSITION_SECS {
                return Err(ResumeFault);
            }
            let saved_at = parse_number(saved_at, 12).ok_or(ResumeFault)?;
            // Une 4e colonne illisible retombe sur `None` sans perdre la position ni refuser le fichier.
            let audio_track_id = audio_field
                .and_then(|raw| parse_number(raw, 10))
                .and_then(|v| u32::try_from(v).ok())
                .filter(|&v| v > 0);
            if cache.entries.iter().any(|e| e.id == id) {
                return Err(ResumeFault);
            }
            cache.entries.push(ResumeEntry { id, position_secs, saved_at, audio_track_id });
        }
        Ok(cache)
    }

    pub fn render(&self) -> String {
        let mut text = String::from(HEADER);
        text.push('\n');
        for e in &self.entries {
            match e.audio_track_id.filter(|&id| id > 0) {
                Some(track_id) => {
                    text.push_str(&format!("{} {} {} {}\n", e.id.to_hex(), e.position_secs, e.saved_at, track_id));
                }
                None => {
                    text.push_str(&format!("{} {} {}\n", e.id.to_hex(), e.position_secs, e.saved_at));
                }
            }
        }
        text
    }
}

pub(crate) fn parse_number(text: &str, max_digits: usize) -> Option<u64> {
    if text.is_empty() || text.len() > max_digits || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}
