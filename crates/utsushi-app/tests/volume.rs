//! Persistance du volume côté application : `Data`, mode privé, absence de dossier de données.
#![cfg(windows)]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use utsushi_app::data::{Change, Data, NotSaved, Saved};
use utsushi_store::{Store, StoreError};

const NOW: u64 = 1_800_000_000;
static COUNTER: AtomicU32 = AtomicU32::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        Self(std::env::temp_dir().join(format!("utsushi-app-volume-{}-{n}", std::process::id())).join("Utsushi"))
    }
    fn path(&self) -> PathBuf {
        self.0.clone()
    }
    fn put(&self, name: &str, bytes: &[u8]) {
        fs::create_dir_all(&self.0).expect("dossier");
        fs::write(self.0.join(name), bytes).expect("écriture");
    }
    fn read(&self, name: &str) -> Vec<u8> {
        fs::read(self.0.join(name)).expect("lecture")
    }
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.0)
            .map(|dir| dir.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        names.sort();
        names
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if let Some(root) = self.0.parent() {
            let _ = fs::remove_dir_all(root);
        }
    }
}

fn data(dir: &TempDir) -> Data {
    Data::new(Store::open(dir.path(), NOW))
}

#[test]
fn given_volume_40_when_data_reopens_then_it_is_kept_and_private_mode_stays_in_memory_only() {
    let dir = TempDir::new();
    let mut first = data(&dir);
    first.acknowledge_first_use();
    assert!(first.remember_volume(40));
    assert_eq!(data(&dir).preferences().volume, 40);
    assert!(!first.remember_volume(40), "même volume : aucune réécriture");

    let quiet = TempDir::new();
    let mut private = data(&quiet);
    assert_eq!(private.apply(Change::Private(true)), Saved::NotSaved(NotSaved::PrivateMode));
    assert!(!private.remember_volume(55));
    assert_eq!(private.preferences().volume, 55, "appliqué à la session");
    assert!(quiet.names().is_empty(), "mode privé : rien n'est écrit {:?}", quiet.names());

    let file = TempDir::new();
    let original = b"version = 2\nvolume = 40\nprivate_mode = true\n";
    file.put("preferences.toml", original);
    let mut private = data(&file);
    assert_eq!(private.preferences().volume, 40);
    assert!(!private.remember_volume(55));
    assert_eq!(private.preferences().volume, 55);
    assert_eq!(file.read("preferences.toml"), original);
    assert_eq!(data(&file).preferences().volume, 40);
}

#[test]
fn given_no_data_folder_when_volume_changes_then_it_stays_in_memory_only() {
    let mut data = Data::from_dir(Err(StoreError::NoDataDir), NOW);
    assert!(!data.remember_volume(35));
    assert_eq!(data.preferences().volume, 35);
}
