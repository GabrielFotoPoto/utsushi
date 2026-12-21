//! Modele d'affichage et assainissement de la fenetre Proprietes (lot T2) : sans fenetre, sans chemin complet.
//!
//! Toutes les chaines provenant du fichier (nom de fichier, titres de pistes et de chapitres, codes de langue)
//! passent par [`sanitize_plain_text`] : aucun caractere de controle, invisible,separateur de ligne ou BiDi ne sort
//! vers l'interface ni vers le presse-papiers, et la longueur est strictement bornee.
//!
//! Regle C29 : [`FileProperties`], [`PropertiesTrack`] et [`PropertiesChapter`] implementent un `Debug` masque qui
//! n'expose jamais de nom de fichier, de titre ni de langue.

use std::fmt;

use crate::format_time;
use crate::i18n::Language;

/// Longueur maximale (en caracteres Unicode) d'un nom de fichier affiche ou copie.
pub const MAX_FILE_NAME_CHARS: usize = 120;

/// Longueur maximale (en caracteres Unicode) d'un titre de piste ou de chapitre affiche ou copie.
pub const MAX_TITLE_CHARS: usize = 64;

/// Longueur maximale (en caracteres Unicode) d'un code de langue affiche ou copie.
pub const MAX_LANGUAGE_CHARS: usize = 16;

/// Longueur maximale (en caracteres Unicode) d'un nom de codec ou de conteneur affiche ou copie.
pub const MAX_LABEL_CHARS: usize = 32;

/// Valeur affichee pour tout champ absent ou inconnu.
pub const UNKNOWN_VALUE: &str = "-";

/// Caracteres interdits dans toute chaine affichee ou copiee depuis un fichier :
/// controles C0/C1, separateurs de ligne/paragraphe (U+2028, U+2029), ALM (U+061C),
/// invisibles et marques de direction (U+200B..=U+200F), formatage BiDi (U+202A..=U+202E),
/// liant de mot et operateurs invisibles (U+2060..=U+2064), isolats BiDi (U+2066..=U+2069),
/// et BOM (U+FEFF). Meme perimetre que `is_forbidden_in_title` de `utsushi-ipc`.
pub fn is_forbidden_plain_char(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{061C}' | '\u{2028}' | '\u{2029}' | '\u{FEFF}')
        || ('\u{200B}'..='\u{200F}').contains(&c)
        || ('\u{202A}'..='\u{202E}').contains(&c)
        || ('\u{2060}'..='\u{2064}').contains(&c)
        || ('\u{2066}'..='\u{2069}').contains(&c)
}

/// Assainit une chaine non fiable pour un affichage ou une copie en texte brut uniquement :
/// retire tous les caracteres interdits par [`is_forbidden_plain_char`] et borne la longueur
/// a `max_chars` caracteres Unicode (sans couper un caractere UTF-8).
/// Ajoute `"..."` si le texte est tronque et que `max_chars >= 3`.
pub fn sanitize_plain_text(raw: &str, max_chars: usize) -> String {
    let mut clean = String::new();
    let mut count = 0usize;
    let mut truncated = false;
    for c in raw.chars() {
        if is_forbidden_plain_char(c) {
            continue;
        }
        if count == max_chars {
            truncated = true;
            break;
        }
        clean.push(c);
        count += 1;
    }
    if truncated && max_chars >= 3 {
        let keep = max_chars - 3;
        let end = clean.char_indices().nth(keep).map_or(clean.len(), |(idx, _)| idx);
        clean.truncate(end);
        clean.push_str("...");
    }
    clean
}

/// Extrait uniquement le nom du fichier seul depuis un chemin eventuel (Windows ou POSIX),
/// sans dossier parent, ni lettre de lecteur, ni chemin UNC, ni nom d'utilisateur.
/// Retourne [`UNKNOWN_VALUE`] si aucun nom utilisable ne reste apres assainissement.
pub fn file_name_only(raw_path: &str) -> String {
    let trimmed = raw_path.trim_end_matches(['\\', '/']);
    let after_sep = trimmed.rsplit(['\\', '/']).next().unwrap_or("");
    // Retire un eventuel prefixe de lecteur Windows residuel (ex. "C:video.mp4").
    let without_drive = match after_sep.as_bytes() {
        [drive, b':', ..] if drive.is_ascii_alphabetic() => &after_sep[2..],
        _ => after_sep,
    };
    let clean = sanitize_plain_text(without_drive, MAX_FILE_NAME_CHARS);
    if clean.trim().is_empty() { UNKNOWN_VALUE.to_owned() } else { clean }
}

/// Formate une taille de fichier en octets de facon lisible, ou [`UNKNOWN_VALUE`] si absente.
pub fn format_file_size(bytes: Option<u64>, language: Language) -> String {
    let Some(bytes) = bytes else {
        return UNKNOWN_VALUE.to_owned();
    };
    let (units, dec_sep) = match language {
        Language::French => (["o", "Ko", "Mo", "Go", "To"], ','),
        Language::English => (["B", "KB", "MB", "GB", "TB"], '.'),
    };
    if bytes < 1024 {
        return format!("{bytes} {}", units[0]);
    }
    let mut value = bytes as f64;
    let mut unit_index = 0usize;
    while value >= 1024.0 && unit_index + 1 < units.len() {
        value /= 1024.0;
        unit_index += 1;
    }
    let formatted = format!("{value:.1}");
    let localized = if dec_sep == ',' { formatted.replace('.', ",") } else { formatted };
    format!("{localized} {}", units[unit_index])
}

/// Formate une duree en millisecondes (`mm:ss` ou `h:mm:ss`).
pub fn format_duration_ms(duration_ms: u64) -> String {
    let us = i64::try_from(duration_ms).unwrap_or(i64::MAX / 1000).saturating_mul(1000);
    format_time(us)
}

/// Formate un nombre de canaux audio (`0` -> `"-"`).
pub fn format_channels(channels: u8) -> String {
    if channels == 0 { UNKNOWN_VALUE.to_owned() } else { channels.to_string() }
}

/// Formate une frequence d'echantillonnage en Hz (`0` -> `"-"`).
pub fn format_sample_rate(sample_rate_hz: u32) -> String {
    if sample_rate_hz == 0 {
        UNKNOWN_VALUE.to_owned()
    } else if sample_rate_hz.is_multiple_of(1000) {
        format!("{} kHz", sample_rate_hz / 1000)
    } else if sample_rate_hz.is_multiple_of(100) {
        format!("{}.{} kHz", sample_rate_hz / 1000, (sample_rate_hz % 1000) / 100)
    } else {
        format!("{sample_rate_hz} Hz")
    }
}

/// Formate un code de langue ISO 639-2 sur 3 octets (`None` ou invalide -> `"-"`).
pub fn format_language_code(code: Option<[u8; 3]>) -> String {
    let Some(bytes) = code else {
        return UNKNOWN_VALUE.to_owned();
    };
    if !bytes.iter().all(|b| b.is_ascii_alphabetic()) {
        return UNKNOWN_VALUE.to_owned();
    }
    let raw = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
    let clean = sanitize_plain_text(&raw, MAX_LANGUAGE_CHARS);
    if clean.is_empty() { UNKNOWN_VALUE.to_owned() } else { clean }
}

/// Formate une resolution video (`0x0` -> `"-"`).
pub fn format_resolution(width: u32, height: u32) -> String {
    if width == 0 || height == 0 { UNKNOWN_VALUE.to_owned() } else { format!("{width} x {height}") }
}

/// Assainit et borne un nom de codec pour l'affichage ou la copie (vide ou invalide -> `"-"`).
pub fn format_codec_label(raw: &str) -> String {
    let clean = sanitize_plain_text(raw, MAX_LABEL_CHARS);
    if clean.trim().is_empty() { UNKNOWN_VALUE.to_owned() } else { clean }
}

/// Identifiant stable du type de piste (le texte localise vient de `Texts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackCategory {
    Video,
    Audio,
    Subtitle,
    Other,
}

impl TrackCategory {
    pub fn id(self) -> &'static str {
        match self {
            TrackCategory::Video => "video",
            TrackCategory::Audio => "audio",
            TrackCategory::Subtitle => "subtitle",
            TrackCategory::Other => "other",
        }
    }

    pub fn label(self, language: Language) -> &'static str {
        match (self, language) {
            (TrackCategory::Video, Language::French) => "Video",
            (TrackCategory::Video, Language::English) => "Video",
            (TrackCategory::Audio, Language::French) => "Audio",
            (TrackCategory::Audio, Language::English) => "Audio",
            (TrackCategory::Subtitle, Language::French) => "Sous-titres",
            (TrackCategory::Subtitle, Language::English) => "Subtitles",
            (TrackCategory::Other, Language::French) => "Autre",
            (TrackCategory::Other, Language::English) => "Other",
        }
    }
}

/// Une piste prete a afficher ou copier (chaines deja assainies et bornees).
#[derive(Clone, PartialEq, Eq)]
pub struct PropertiesTrack {
    pub category: TrackCategory,
    pub codec: String,
    pub language: String,
    pub title: String,
    pub channels: String,
    pub sample_rate: String,
    pub is_default: bool,
}

/// Regle C29 : ne jamais ecrire la langue ni le titre dans un `Debug`.
impl fmt::Debug for PropertiesTrack {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PropertiesTrack")
            .field("category", &self.category)
            .field("codec", &self.codec)
            .field("language_len", &self.language.len())
            .field("title_len", &self.title.len())
            .field("channels", &self.channels)
            .field("sample_rate", &self.sample_rate)
            .field("is_default", &self.is_default)
            .finish()
    }
}

/// Un chapitre pret a afficher ou copier (titre deja assaini et borne).
#[derive(Clone, PartialEq, Eq)]
pub struct PropertiesChapter {
    pub time: String,
    pub title: String,
}

/// Regle C29 : ne jamais ecrire le titre du chapitre dans un `Debug`.
impl fmt::Debug for PropertiesChapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PropertiesChapter").field("time", &self.time).field("title_len", &self.title.len()).finish()
    }
}

/// Proprietes d'un fichier ouvert, pretes pour la fenetre et le presse-papiers.
/// Ne contient jamais de chemin complet, ni de dossier parent, ni de nom d'utilisateur.
#[derive(Clone, PartialEq, Eq)]
pub struct FileProperties {
    pub file_name: String,
    pub file_size: String,
    pub container: String,
    pub duration: String,
    pub video_codec: String,
    pub video_resolution: String,
    pub tracks: Vec<PropertiesTrack>,
    pub chapters: Vec<PropertiesChapter>,
}

/// Regle C29 : ne jamais ecrire le nom du fichier ni le detail des pistes/chapitres dans un `Debug`.
impl fmt::Debug for FileProperties {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileProperties")
            .field("file_name_len", &self.file_name.len())
            .field("file_size", &self.file_size)
            .field("container", &self.container)
            .field("duration", &self.duration)
            .field("video_codec", &self.video_codec)
            .field("video_resolution", &self.video_resolution)
            .field("tracks_count", &self.tracks.len())
            .field("chapters_count", &self.chapters.len())
            .finish()
    }
}

impl FileProperties {
    /// Genere le texte brut formate pour le bouton « Copier » / « Copy ».
    /// Ne contient que le nom de fichier seul et les metadonnees deja assainies (jamais de chemin ni d'utilisateur).
    pub fn format_clipboard_text(&self, language: Language) -> String {
        let mut lines = Vec::new();
        match language {
            Language::French => {
                lines.push(format!("Fichier : {}", self.file_name));
                lines.push(format!("Taille : {}", self.file_size));
                lines.push(format!("Conteneur : {}", self.container));
                lines.push(format!("Duree : {}", self.duration));
                lines.push(format!("Video : {} ({})", self.video_codec, self.video_resolution));
                if !self.tracks.is_empty() {
                    lines.push(String::from("Pistes :"));
                    for (index, track) in self.tracks.iter().enumerate() {
                        let mut parts = vec![
                            format!("{}. {}", index + 1, track.category.label(language)),
                            format!("codec={}", track.codec),
                            format!("langue={}", track.language),
                            format!("canaux={}", track.channels),
                            format!("frequence={}", track.sample_rate),
                        ];
                        if track.is_default {
                            parts.push(String::from("par defaut"));
                        }
                        if !track.title.is_empty() {
                            parts.push(format!("titre={}", track.title));
                        }
                        lines.push(format!("  - {}", parts.join(", ")));
                    }
                }
                if !self.chapters.is_empty() {
                    lines.push(String::from("Chapitres :"));
                    for chapter in &self.chapters {
                        if chapter.title.is_empty() {
                            lines.push(format!("  - {}", chapter.time));
                        } else {
                            lines.push(format!("  - {} {}", chapter.time, chapter.title));
                        }
                    }
                }
            }
            Language::English => {
                lines.push(format!("File: {}", self.file_name));
                lines.push(format!("Size: {}", self.file_size));
                lines.push(format!("Container: {}", self.container));
                lines.push(format!("Duration: {}", self.duration));
                lines.push(format!("Video: {} ({})", self.video_codec, self.video_resolution));
                if !self.tracks.is_empty() {
                    lines.push(String::from("Tracks:"));
                    for (index, track) in self.tracks.iter().enumerate() {
                        let mut parts = vec![
                            format!("{}. {}", index + 1, track.category.label(language)),
                            format!("codec={}", track.codec),
                            format!("language={}", track.language),
                            format!("channels={}", track.channels),
                            format!("sample_rate={}", track.sample_rate),
                        ];
                        if track.is_default {
                            parts.push(String::from("default"));
                        }
                        if !track.title.is_empty() {
                            parts.push(format!("title={}", track.title));
                        }
                        lines.push(format!("  - {}", parts.join(", ")));
                    }
                }
                if !self.chapters.is_empty() {
                    lines.push(String::from("Chapters:"));
                    for chapter in &self.chapters {
                        if chapter.title.is_empty() {
                            lines.push(format!("  - {}", chapter.time));
                        } else {
                            lines.push(format!("  - {} {}", chapter.time, chapter.title));
                        }
                    }
                }
            }
        }
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_control_characters_when_sanitized_then_all_are_removed() {
        let raw = "Film\0\u{0007}\n\r\t\u{001B}\u{007F}\u{0085}Test";
        assert_eq!(sanitize_plain_text(raw, MAX_TITLE_CHARS), "FilmTest");
    }

    #[test]
    fn given_bidi_and_invisible_characters_when_sanitized_then_all_are_removed() {
        let raw = concat!(
            "A",
            "\u{061C}",
            "\u{200B}\u{200C}\u{200D}\u{200E}\u{200F}",
            "\u{2028}\u{2029}",
            "\u{202A}\u{202B}\u{202C}\u{202D}\u{202E}",
            "\u{2060}\u{2061}\u{2062}\u{2063}\u{2064}",
            "\u{2066}\u{2067}\u{2068}\u{2069}",
            "\u{FEFF}",
            "B"
        );
        assert_eq!(sanitize_plain_text(raw, MAX_TITLE_CHARS), "AB");
    }

    #[test]
    fn given_an_overlong_string_when_sanitized_then_it_is_bounded_with_ellipsis() {
        let raw = "x".repeat(200);
        let clean = sanitize_plain_text(&raw, MAX_TITLE_CHARS);
        assert_eq!(clean.chars().count(), MAX_TITLE_CHARS);
        assert!(clean.ends_with("..."));
    }

    #[test]
    fn given_a_full_windows_path_when_extracting_file_name_then_no_directory_or_user_remains() {
        let raw = r"C:\Users\Alice\Videos\SecretFolder\mon_film.mp4";
        let name = file_name_only(raw);
        assert_eq!(name, "mon_film.mp4");
        assert!(!name.contains("Users"));
        assert!(!name.contains("Alice"));
        assert!(!name.contains("SecretFolder"));
        assert!(!name.contains('\\'));
        assert!(!name.contains(':'));
    }

    #[test]
    fn given_a_path_with_bidi_spoofing_when_extracting_file_name_then_only_clean_name_remains() {
        let raw = r"\\server\share\dir\clip\u{202E}4pm.exe";
        let with_char = raw.replace(r"\u{202E}", "\u{202E}");
        let name = file_name_only(&with_char);
        assert!(!name.chars().any(is_forbidden_plain_char));
        assert!(!name.contains("server"));
        assert!(!name.contains("share"));
        assert!(!name.contains('\\'));
    }

    #[test]
    fn given_empty_or_separator_only_path_when_extracting_file_name_then_dash_is_returned() {
        assert_eq!(file_name_only(""), "-");
        assert_eq!(file_name_only(r"C:\"), "-");
        assert_eq!(file_name_only("///"), "-");
    }

    #[test]
    fn given_missing_or_zero_fields_when_formatted_then_dash_is_returned() {
        assert_eq!(format_file_size(None, Language::French), "-");
        assert_eq!(format_file_size(None, Language::English), "-");
        assert_eq!(format_channels(0), "-");
        assert_eq!(format_sample_rate(0), "-");
        assert_eq!(format_language_code(None), "-");
        assert_eq!(format_language_code(Some(*b"12?")), "-");
        assert_eq!(format_resolution(0, 1080), "-");
        assert_eq!(format_resolution(1920, 0), "-");
    }

    #[test]
    fn given_valid_sizes_and_audio_values_when_formatted_then_they_are_readable() {
        assert_eq!(format_file_size(Some(512), Language::French), "512 o");
        assert_eq!(format_file_size(Some(1536), Language::French), "1,5 Ko");
        assert_eq!(format_file_size(Some(1536), Language::English), "1.5 KB");
        assert_eq!(format_channels(2), "2");
        assert_eq!(format_sample_rate(48_000), "48 kHz");
        assert_eq!(format_sample_rate(44_100), "44.1 kHz");
        assert_eq!(format_sample_rate(22_050), "22050 Hz");
        assert_eq!(format_language_code(Some(*b"FRE")), "fre");
        assert_eq!(format_resolution(1920, 1080), "1920 x 1080");
    }

    #[test]
    fn given_properties_with_sensitive_strings_when_formatted_with_debug_then_nothing_leaks() {
        let props = FileProperties {
            file_name: String::from("ZZ-TEST-SECRET-FILE.mkv"),
            file_size: String::from("12,3 Mo"),
            container: String::from("MKV"),
            duration: String::from("02:15"),
            video_codec: String::from("H.264"),
            video_resolution: String::from("1920 x 1080"),
            tracks: vec![PropertiesTrack {
                category: TrackCategory::Audio,
                codec: String::from("FLAC"),
                language: String::from("fre"),
                title: String::from("ZZ-TEST-TRACK-SECRET"),
                channels: String::from("2"),
                sample_rate: String::from("48 kHz"),
                is_default: true,
            }],
            chapters: vec![PropertiesChapter {
                time: String::from("00:30"),
                title: String::from("ZZ-TEST-CHAPTER-SECRET"),
            }],
        };
        let debug = format!("{props:?}");
        assert!(!debug.contains("ZZ-TEST-SECRET-FILE.mkv"), "nom de fichier divulgue : {debug}");
        assert!(!debug.contains("ZZ-TEST-TRACK-SECRET"), "titre de piste divulgue : {debug}");
        assert!(!debug.contains("ZZ-TEST-CHAPTER-SECRET"), "titre de chapitre divulgue : {debug}");
        assert!(!debug.contains("fre"), "langue divulguee : {debug}");

        let track_debug = format!("{:?}", props.tracks[0]);
        assert!(!track_debug.contains("ZZ-TEST-TRACK-SECRET"), "{track_debug}");
        assert!(!track_debug.contains("fre"), "{track_debug}");

        let chapter_debug = format!("{:?}", props.chapters[0]);
        assert!(!chapter_debug.contains("ZZ-TEST-CHAPTER-SECRET"), "{chapter_debug}");
    }

    #[test]
    fn given_properties_built_from_a_user_path_when_copied_then_clipboard_text_has_no_path_or_username() {
        let raw_path = r"C:\Users\DemoUser\Videos\PrivateDir\sample_video.mp4";
        let props = FileProperties {
            file_name: file_name_only(raw_path),
            file_size: format_file_size(Some(2_097_152), Language::French),
            container: String::from("MP4"),
            duration: format_duration_ms(90_000),
            video_codec: String::from("H.264"),
            video_resolution: format_resolution(1280, 720),
            tracks: vec![PropertiesTrack {
                category: TrackCategory::Audio,
                codec: String::from("AAC"),
                language: format_language_code(Some(*b"eng")),
                title: sanitize_plain_text("Stereo\u{202E}Track", MAX_TITLE_CHARS),
                channels: format_channels(2),
                sample_rate: format_sample_rate(48_000),
                is_default: true,
            }],
            chapters: vec![PropertiesChapter {
                time: format_duration_ms(0),
                title: sanitize_plain_text("Intro\u{2066}Hidden", MAX_TITLE_CHARS),
            }],
        };
        let text_fr = props.format_clipboard_text(Language::French);
        assert!(text_fr.contains("sample_video.mp4"));
        assert!(!text_fr.contains("DemoUser"));
        assert!(!text_fr.contains("PrivateDir"));
        assert!(!text_fr.contains(r"C:\"));
        assert!(!text_fr.chars().any(|c| c != '\n' && is_forbidden_plain_char(c)));

        let text_en = props.format_clipboard_text(Language::English);
        assert!(text_en.contains("File: sample_video.mp4"));
        assert!(!text_en.contains("DemoUser"));
        assert!(!text_en.contains("PrivateDir"));
        assert!(!text_en.contains(r"C:\"));
    }

    #[test]
    fn given_overlong_or_invalid_codec_label_when_formatted_then_it_is_bounded_and_sanitized() {
        assert_eq!(format_codec_label("HEVC"), "HEVC");
        assert_eq!(format_codec_label("H.264"), "H.264");
        assert_eq!(format_codec_label(""), "-");
        assert_eq!(format_codec_label("   "), "-");
        assert_eq!(format_codec_label("\0\u{202E}\n\r"), "-");
        assert_eq!(format_codec_label("H\0E\u{202E}V\u{2066}C"), "HEVC");
        let overlong = "C".repeat(MAX_LABEL_CHARS + 20);
        let bounded = format_codec_label(&overlong);
        assert_eq!(bounded.chars().count(), MAX_LABEL_CHARS);
        assert!(bounded.ends_with("..."));
    }
}
