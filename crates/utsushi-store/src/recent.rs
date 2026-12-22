//! Liste des fichiers récents : les 10 derniers, du plus récent au plus ancien (C25, C28).
//!
//! Seule donnée de la crate qui contient un chemin en clair (il faut le rouvrir) : elle est documentée comme
//! telle dans `docs/LOT-1.md` (cinq questions) et jamais copiée dans la reprise, le journal ni une erreur.
//! Fichier texte : en-tête `utsushi-recent 1`, puis une ligne `<date Unix> <chemin>` par entrée.

use crate::error::StoreError;
use crate::identity::normalize;
use std::path::Path;

/// Nombre maximal d'entrées conservées.
pub const MAX_ENTRIES: usize = 10;
/// Longueur maximale d'un chemin enregistrable, en caractères : un chemin plus long n'est pas enregistré.
pub const MAX_PATH_CHARS: usize = 1024;
/// Taille maximale du fichier, en octets (10 chemins de 1024 caractères de 4 octets, avec marge).
pub const MAX_FILE_BYTES: usize = 64 * 1024;
/// Nombre de lignes lues au plus : au-delà, le fichier est refusé (borne avant la purge à 10).
const MAX_PARSED_LINES: usize = 1000;

const HEADER: &str = "utsushi-recent 1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentEntry {
    pub path: String,
    pub opened_at: u64,
}

/// Fichier de récents illisible ou hors bornes : il est jeté en entier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecentFault;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecentList {
    entries: Vec<RecentEntry>,
}

/// Un chemin enregistrable : UTF-8, non vide, sans caractère de contrôle, de 1024 caractères au plus.
pub(crate) fn recordable(path: &Path) -> Result<&str, StoreError> {
    let text = path.to_str().ok_or(StoreError::NotRecordable)?;
    if text.is_empty() || text.chars().count() > MAX_PATH_CHARS || text.chars().any(char::is_control) {
        return Err(StoreError::NotRecordable);
    }
    Ok(text)
}

impl RecentList {
    pub fn entries(&self) -> &[RecentEntry] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Place ce fichier en tête (un doublon remonte) et retient les 10 plus récents.
    pub fn push(&mut self, path: &Path, now: u64) -> Result<(), StoreError> {
        let text = recordable(path)?;
        let key = normalize(path);
        self.entries.retain(|e| normalize(Path::new(&e.path)) != key);
        self.entries.insert(0, RecentEntry { path: text.to_owned(), opened_at: now });
        self.entries.truncate(MAX_ENTRIES);
        Ok(())
    }

    /// Retire les entrées dont le chemin satisfait `exclude` ; rend leur nombre.
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn remove_where(&mut self, exclude: impl Fn(&str) -> bool) -> usize {
        let before = self.entries.len();
        self.entries.retain(|e| !exclude(&e.path));
        before - self.entries.len()
    }

    /// Purge au démarrage (C28) : au-delà de 10 entrées, les plus anciennes disparaissent.
    /// Renvoie `true` si quelque chose a été retiré.
    pub fn purge(&mut self) -> bool {
        let before = self.entries.len();
        self.entries.truncate(MAX_ENTRIES);
        self.entries.len() != before
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, RecentFault> {
        if bytes.len() > MAX_FILE_BYTES {
            return Err(RecentFault);
        }
        let text = std::str::from_utf8(bytes).map_err(|_| RecentFault)?;
        let mut lines = text.lines();
        if lines.next() != Some(HEADER) {
            return Err(RecentFault);
        }
        let mut list = Self::default();
        for line in lines.take(MAX_PARSED_LINES + 1) {
            if list.entries.len() == MAX_PARSED_LINES {
                return Err(RecentFault);
            }
            let (date, path) = line.split_once(' ').ok_or(RecentFault)?;
            let digits_ok = !date.is_empty() && date.len() <= 12 && date.bytes().all(|b| b.is_ascii_digit());
            if !digits_ok || recordable(Path::new(path)).is_err() {
                return Err(RecentFault);
            }
            let opened_at = date.parse().map_err(|_| RecentFault)?;
            list.entries.push(RecentEntry { path: path.to_owned(), opened_at });
        }
        // Du plus récent au plus ancien, quel que soit l'ordre du fichier (tri stable).
        list.entries.sort_by_key(|e| std::cmp::Reverse(e.opened_at));
        Ok(list)
    }

    pub fn render(&self) -> String {
        let mut text = String::from(HEADER);
        text.push('\n');
        for e in &self.entries {
            text.push_str(&format!("{} {}\n", e.opened_at, e.path));
        }
        text
    }
}
