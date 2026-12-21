//! Decodage et assainissement de texte partages entre les analyseurs de sous-titres.

use std::fmt;

/// Taille maximale par defaut d'un flux texte externe (8 Mio).
pub const MAX_TEXT_BYTES: usize = 8 * 1024 * 1024;
/// Taille maximale d'une ligne brute (128 Kio).
pub const MAX_RAW_LINE_BYTES: usize = 128 * 1024;
/// Nombre maximal total de lignes dans un fichier de sous-titres texte.
pub const MAX_TOTAL_LINES: usize = 300_000;
/// Nombre maximal de balises analysees dans un fichier de sous-titres texte.
pub const MAX_TAGS_PER_FILE: usize = 100_000;

/// Erreur typee lors du decodage borne d'un flux texte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextError {
    /// Entree au-dela de la taille maximale autorisee.
    TooLarge,
}

impl fmt::Display for TextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TextError::TooLarge => f.write_str("le fichier de sous-titres est trop volumineux"),
        }
    }
}

impl std::error::Error for TextError {}

/// Decode des octets en texte Unicode avec borne de taille verifiee avant decodage.
///
/// Ordre de detection : BOM UTF-8 (lossy), BOM UTF-16 LE/BE (U+FFFD sur paire invalide ou octet impair),
/// UTF-8 strict sans BOM, puis repli Windows-1252.
pub fn decode_text(bytes: &[u8], max_bytes: usize) -> Result<String, TextError> {
    if bytes.len() > max_bytes {
        return Err(TextError::TooLarge);
    }
    Ok(decode_bytes(bytes))
}

fn decode_bytes(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return decode_utf16(&bytes[2..], true);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return decode_utf16(&bytes[2..], false);
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => decode_windows_1252(bytes),
    }
}

/// Decode une tranche UTF-16 (sans BOM) ; les unites non appairees et l'octet impair final deviennent U+FFFD.
pub(crate) fn decode_utf16(bytes: &[u8], little_endian: bool) -> String {
    let (chunks, remainder) = bytes.as_chunks::<2>();
    let mut out: String = char::decode_utf16(chunks.iter().map(|chunk| {
        if little_endian { u16::from_le_bytes([chunk[0], chunk[1]]) } else { u16::from_be_bytes([chunk[0], chunk[1]]) }
    }))
    .map(|result| result.unwrap_or('\u{FFFD}'))
    .collect();
    if !remainder.is_empty() {
        out.push('\u{FFFD}');
    }
    out
}

const CP1252_80_9F: [Option<char>; 32] = [
    Some('\u{20AC}'),
    None,
    Some('\u{201A}'),
    Some('\u{0192}'),
    Some('\u{201E}'),
    Some('\u{2026}'),
    Some('\u{2020}'),
    Some('\u{2021}'),
    Some('\u{02C6}'),
    Some('\u{2030}'),
    Some('\u{0160}'),
    Some('\u{2039}'),
    Some('\u{0152}'),
    None,
    Some('\u{017D}'),
    None,
    None,
    Some('\u{2018}'),
    Some('\u{2019}'),
    Some('\u{201C}'),
    Some('\u{201D}'),
    Some('\u{2022}'),
    Some('\u{2013}'),
    Some('\u{2014}'),
    Some('\u{02DC}'),
    Some('\u{2122}'),
    Some('\u{0161}'),
    Some('\u{203A}'),
    Some('\u{0153}'),
    None,
    Some('\u{017E}'),
    Some('\u{0178}'),
];

/// Decode des octets selon la table Windows-1252 ; les positions non definies deviennent U+FFFD.
pub(crate) fn decode_windows_1252(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &byte in bytes {
        let c = match byte {
            0x80..=0x9F => CP1252_80_9F[usize::from(byte - 0x80)].unwrap_or('\u{FFFD}'),
            _ => char::from(byte),
        };
        out.push(c);
    }
    out
}

/// Normalise les fins de ligne CRLF et CR en LF.
pub fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Indique si un caractere doit etre retire du texte d'une cue (controles C0/C1, surcharges BiDi, invisibles).
///
/// Les marques de direction U+200E, U+200F, U+061C et le caractere de remplacement U+FFFD sont conserves.
pub fn is_forbidden_char(c: char) -> bool {
    let code = c as u32;
    code <= 0x1F
        || (0x7F..=0x9F).contains(&code)
        || (0x2028..=0x2029).contains(&code)
        || (0x202A..=0x202E).contains(&code)
        || (0x2061..=0x2064).contains(&code)
        || (0x2066..=0x2069).contains(&code)
        || (0x200B..=0x200D).contains(&code)
        || code == 0x2060
        || (0xE0000..=0xE007F).contains(&code)
        || code == 0x180E
        || code == 0x3164
        || code == 0xFFA0
        || code == 0xFEFF
}

/// Assainit un segment de texte d'une ligne de cue : tabulations en espace, caracteres interdits retires.
pub fn sanitize_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for c in segment.chars() {
        if c == '\t' {
            out.push(' ');
            continue;
        }
        if !is_forbidden_char(c) {
            out.push(c);
        }
    }
    out
}
