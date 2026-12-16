//! Table unique des formats et extensions connus d'Utsushi (sous-lot F.1).
//!
//! Centralise en un seul endroit ce qui était dupliqué dans `dialog.rs` et `folder.rs`. Distingue vidéo et audio,
//! ainsi que ce que la version courante sait lire (`playable`) de ce que la sonde reconnaît déjà pour préparer
//! F.2 à F.6.
//!
//! La table ne remplace jamais la sonde par signature d'en-tête (`utsushi-analyze`, CF1) : elle filtre
//! uniquement le dialogue d'ouverture (hors « Tous les fichiers ») et le parcours de dossier.

use std::ffi::OsStr;
use std::path::Path;

use utsushi_ipc::Container;

/// Famille d'un format média (vidéo ou audio seul).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Video,
    Audio,
}

/// Entrée du registre unique des formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatEntry {
    pub extension: &'static str,
    pub container: Container,
    pub kind: MediaKind,
    /// `true` si cette version sait lire ce format de bout en bout (filtre du dialogue et fichier suivant/précédent).
    pub playable: bool,
}

/// Registre unique des extensions reconnues (en minuscules, sans point).
pub const FORMATS: &[FormatEntry] = &[
    // Vidéo
    FormatEntry { extension: "mp4", container: Container::Mp4, kind: MediaKind::Video, playable: true },
    FormatEntry { extension: "m4v", container: Container::Mp4, kind: MediaKind::Video, playable: false },
    FormatEntry { extension: "mov", container: Container::Mov, kind: MediaKind::Video, playable: true },
    FormatEntry { extension: "mkv", container: Container::Mkv, kind: MediaKind::Video, playable: true },
    FormatEntry { extension: "webm", container: Container::WebM, kind: MediaKind::Video, playable: false },
    FormatEntry { extension: "ogv", container: Container::Ogg, kind: MediaKind::Video, playable: false },
    FormatEntry { extension: "avi", container: Container::Avi, kind: MediaKind::Video, playable: false },
    FormatEntry { extension: "ts", container: Container::MpegTs, kind: MediaKind::Video, playable: true },
    FormatEntry { extension: "m2ts", container: Container::MpegTs, kind: MediaKind::Video, playable: true },
    // Audio seul
    FormatEntry { extension: "m4a", container: Container::Mp4, kind: MediaKind::Audio, playable: false },
    FormatEntry { extension: "mka", container: Container::Mkv, kind: MediaKind::Audio, playable: false },
    FormatEntry { extension: "flac", container: Container::Flac, kind: MediaKind::Audio, playable: false },
    FormatEntry { extension: "wav", container: Container::Wav, kind: MediaKind::Audio, playable: false },
    FormatEntry { extension: "ogg", container: Container::Ogg, kind: MediaKind::Audio, playable: false },
    FormatEntry { extension: "oga", container: Container::Ogg, kind: MediaKind::Audio, playable: false },
    FormatEntry { extension: "mp3", container: Container::Mp3, kind: MediaKind::Audio, playable: false },
];

/// Recherche une entrée par extension (insensible à la casse ASCII).
pub fn find_extension(ext: &str) -> Option<&'static FormatEntry> {
    FORMATS.iter().find(|entry| entry.extension.eq_ignore_ascii_case(ext))
}

/// `true` si l'extension est actuellement lisible par cette version.
pub fn is_playable_extension(ext: &str) -> bool {
    find_extension(ext).is_some_and(|entry| entry.playable)
}

/// `true` si le nom de fichier (entrée non fiable) n'a aucun caractère de contrôle et porte une extension lisible.
pub fn is_playable_name(name: &OsStr) -> bool {
    extract_clean_extension(name).is_some_and(is_playable_extension)
}

/// Spécification de filtre Windows (`"*.mp4"` ou `"*.mp4;*.mkv"`) pour les formats actuellement lisibles.
pub fn playable_dialog_spec() -> String {
    join_dialog_spec(FORMATS.iter().filter(|entry| entry.playable))
}

/// Spécification de filtre Windows pour tous les formats connus d'une famille (`Video` ou `Audio`).
pub fn dialog_spec_for(kind: MediaKind) -> String {
    join_dialog_spec(FORMATS.iter().filter(|entry| entry.kind == kind))
}

fn join_dialog_spec<'a>(entries: impl Iterator<Item = &'a FormatEntry>) -> String {
    let mut out = String::new();
    for entry in entries {
        if !out.is_empty() {
            out.push(';');
        }
        out.push_str("*.");
        out.push_str(entry.extension);
    }
    out
}

fn extract_clean_extension(name: &OsStr) -> Option<&str> {
    let text = name.to_str()?;
    if text.chars().any(char::is_control) {
        return None;
    }
    Path::new(text).extension().and_then(OsStr::to_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_the_format_table_when_checked_then_extensions_are_unique_lowercase_and_split_by_kind() {
        let mut seen = Vec::new();
        for entry in FORMATS {
            assert!(!entry.extension.is_empty());
            assert!(entry.extension.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()));
            assert!(!seen.contains(&entry.extension), "doublon : {}", entry.extension);
            seen.push(entry.extension);
        }
        assert!(FORMATS.iter().any(|e| e.kind == MediaKind::Video));
        assert!(FORMATS.iter().any(|e| e.kind == MediaKind::Audio));
    }

    #[test]
    fn given_known_and_unknown_extensions_when_checked_then_only_playable_passes_folder_filter() {
        assert!(is_playable_name(OsStr::new("ZZ-TEST-film.mp4")));
        assert!(is_playable_name(OsStr::new("ZZ-TEST-film.MP4")));
        assert!(is_playable_name(OsStr::new("ZZ-TEST-clip.mov")));
        assert!(is_playable_name(OsStr::new("ZZ-TEST-clip.MOV")));
        assert!(is_playable_name(OsStr::new("ZZ-TEST-clip.mkv")));
        assert!(is_playable_name(OsStr::new("ZZ-TEST-clip.MKV")));
        assert!(is_playable_name(OsStr::new("ZZ-TEST-clip.ts")));
        assert!(is_playable_name(OsStr::new("ZZ-TEST-clip.TS")));
        assert!(is_playable_name(OsStr::new("ZZ-TEST-clip.m2ts")));
        assert!(is_playable_name(OsStr::new("ZZ-TEST-clip.M2TS")));
        // WebM et FLAC sont dans la table mais pas encore lisibles (suivant/précédent).
        assert!(!is_playable_name(OsStr::new("ZZ-TEST-clip.webm")));
        assert!(!is_playable_name(OsStr::new("ZZ-TEST-son.flac")));
        assert!(find_extension("webm").is_some());
        assert!(find_extension("FLAC").is_some());
        for bad in ["ZZ-TEST.txt", "ZZ-TEST.exe", "ZZ-TEST", "", "ZZ-TEST\n.mp4", "ZZ-TEST\u{0}.mkv"] {
            assert!(!is_playable_name(OsStr::new(bad)), "{bad:?}");
        }
    }

    #[test]
    fn given_the_dialog_specs_when_built_then_they_come_from_the_single_table() {
        assert_eq!(playable_dialog_spec(), "*.mp4;*.mov;*.mkv;*.ts;*.m2ts");
        let video = dialog_spec_for(MediaKind::Video);
        let audio = dialog_spec_for(MediaKind::Audio);
        assert!(
            video.contains("*.mp4") && video.contains("*.mov") && video.contains("*.mkv") && video.contains("*.webm")
        );
        assert!(audio.contains("*.flac") && audio.contains("*.wav") && audio.contains("*.mp3"));
        assert!(!video.contains("*.flac") && !audio.contains("*.mkv"));
    }
}
