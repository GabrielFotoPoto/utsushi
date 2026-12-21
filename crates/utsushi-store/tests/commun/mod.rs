//! Aides communes des tests : dossier temporaire unique, listage, heure fixe. Données fictives seulement.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// Heure fixe des tests (secondes Unix, janvier 2027).
pub const NOW: u64 = 1_800_000_000;
pub const DAY: u64 = 24 * 3600;
/// Fichier de synthèse : le nom est un marqueur qu'aucun fichier de données ne doit contenir.
pub const FILE_A: &str =
    if cfg!(windows) { r"C:\Videos\ZZ-TEST-film-secret.mp4" } else { "/Videos/ZZ-TEST-film-secret.mp4" };
pub const FILE_B: &str =
    if cfg!(windows) { r"D:\Autre dossier\ZZ-TEST-serie.mkv" } else { "/Autre dossier/ZZ-TEST-serie.mkv" };

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// Dossier de données propre à un test, supprimé à la fin. Il n'existe pas encore : c'est voulu (première exécution).
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new() -> Self {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!("utsushi-store-test-{}-{n}", std::process::id());
        Self(std::env::temp_dir().join(name).join("Utsushi"))
    }

    pub fn path(&self) -> PathBuf {
        self.0.clone()
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// Écrit un fichier de données comme le ferait un autre programme (ou un utilisateur).
    pub fn put(&self, name: &str, bytes: &[u8]) {
        fs::create_dir_all(&self.0).expect("dossier");
        fs::write(self.0.join(name), bytes).expect("écriture");
    }

    pub fn read(&self, name: &str) -> Vec<u8> {
        fs::read(self.0.join(name)).expect("lecture")
    }

    pub fn exists(&self, name: &str) -> bool {
        self.0.join(name).exists()
    }

    /// Noms des fichiers du dossier, triés ; vide si le dossier n'existe pas.
    pub fn names(&self) -> Vec<String> {
        names_in(&self.0)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if let Some(root) = self.0.parent() {
            let _ = fs::remove_dir_all(root);
        }
    }
}

pub fn names_in(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> =
        entries.filter_map(Result::ok).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

/// Vrai si `haystack` contient `needle`, sans tenir compte de la casse (ASCII), en octets.
pub fn contains_ci(haystack: &[u8], needle: &str) -> bool {
    let needle = needle.to_ascii_lowercase();
    let lowered = haystack.to_ascii_lowercase();
    lowered.windows(needle.len()).any(|w| w == needle.as_bytes())
}
