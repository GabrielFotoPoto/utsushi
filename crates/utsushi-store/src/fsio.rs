//! Lecture bornée et écriture atomique dans le dossier de données.

use crate::error::StoreError;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

/// Résultat d'une lecture bornée.
pub(crate) enum Loaded {
    Absent,
    Bytes(Vec<u8>),
    TooLarge,
    Unreadable,
}

/// Lit un fichier de `max` octets au plus : la taille est contrôlée avant et pendant la lecture.
pub(crate) fn read_bounded(path: &Path, max: usize) -> Loaded {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Loaded::Absent,
        Err(_) => return Loaded::Unreadable,
    };
    let Ok(meta) = file.metadata() else {
        return Loaded::Unreadable;
    };
    if !meta.is_file() {
        return Loaded::Unreadable;
    }
    if meta.len() > max as u64 {
        return Loaded::TooLarge;
    }
    let mut bytes = Vec::new();
    // Un octet de plus que la borne : un fichier qui grandit pendant la lecture est refusé.
    match file.take(max as u64 + 1).read_to_end(&mut bytes) {
        Ok(_) if bytes.len() > max => Loaded::TooLarge,
        Ok(_) => Loaded::Bytes(bytes),
        Err(_) => Loaded::Unreadable,
    }
}

/// Écrit `bytes` dans `dir/name` : fichier temporaire du même dossier, vidé sur le disque, puis renommé
/// par-dessus le fichier final. Un échec laisse l'ancien contenu intact.
pub(crate) fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> Result<(), StoreError> {
    fs::create_dir_all(dir)?;
    let temp = dir.join(format!("{name}.tmp"));
    remove_if_exists(&temp)?;
    let written = (|| -> io::Result<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()
    })();
    let renamed = written.and_then(|()| fs::rename(&temp, dir.join(name)));
    if let Err(e) = renamed {
        let _ = fs::remove_file(&temp);
        return Err(e.into());
    }
    Ok(())
}

/// Supprime un fichier ; l'absence n'est pas une erreur.
pub(crate) fn remove_if_exists(path: &Path) -> Result<(), StoreError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}
