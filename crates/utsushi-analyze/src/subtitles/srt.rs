//! Analyseur SRT pur : encodage, minutage, texte assaini et bornes memoire.

use std::fmt;

/// Taille maximale du fichier SRT externe (8 Mio).
pub const MAX_SRT_BYTES: usize = 8 * 1024 * 1024;
/// Nombre maximal de cues d'un fichier.
pub const MAX_CUES: usize = 50_000;
/// Nombre maximal de lignes de texte par cue.
pub const MAX_CUE_LINES: usize = 10;
/// Taille maximale en octets UTF-8 du texte d'une cue.
pub const MAX_CUE_TEXT_BYTES: usize = 2_048;
/// Duree maximale d'une cue (une heure).
pub const MAX_CUE_DURATION_MS: u64 = 60 * 60 * 1_000;
/// Position maximale d'un horodatage (sept jours).
pub const MAX_TIME_MS: u64 = 7 * 24 * 60 * 60 * 1_000;
/// Profondeur maximale d'imbrication des balises b/i/u.
pub const MAX_TAG_DEPTH: usize = 16;
/// Nombre maximal de balises analysees dans un fichier.
pub const MAX_TAGS_PER_FILE: usize = 100_000;

const MAX_RAW_LINE_BYTES: usize = 128 * 1024;

/// Erreur typee de l'analyseur SRT. Aucun message ne contient de texte venu du fichier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SrtError {
    /// Fichier au-dela de [`MAX_SRT_BYTES`].
    TooLarge,
    /// Fichier vide ou uniquement blanc.
    Empty,
    /// Bloc ou ligne d'en-tete invalide.
    InvalidCue,
    /// Horodatage mal forme.
    InvalidTimestamp,
    /// Horodatage negatif.
    NegativeTimestamp,
    /// Horodatage au-dela de sept jours.
    TimestampOutOfRange,
    /// Fin egale ou anterieure au debut.
    InvalidTimingOrder,
    /// Duree de cue superieure a une heure.
    CueTooLong,
    /// Plus de [`MAX_CUES`] cues.
    TooManyCues,
    /// Plus de 10 lignes, 2048 octets de texte ou ligne brute trop longue.
    CueTooLarge,
    /// Plus de [`MAX_TAGS_PER_FILE`] balises.
    TooManyTags,
    /// Plus de [`MAX_TAG_DEPTH`] balises b/i/u ouvertes.
    TagNestingTooDeep,
}

impl fmt::Display for SrtError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            SrtError::TooLarge => "le fichier de sous-titres est trop volumineux",
            SrtError::Empty => "le fichier de sous-titres est vide",
            SrtError::InvalidCue => "le fichier de sous-titres est invalide",
            SrtError::InvalidTimestamp => "un horodatage de sous-titres est invalide",
            SrtError::NegativeTimestamp => "un horodatage de sous-titres est negatif",
            SrtError::TimestampOutOfRange => "un horodatage de sous-titres est hors bornes",
            SrtError::InvalidTimingOrder => "la fin d'une cue doit etre posterieure a son debut",
            SrtError::CueTooLong => "une cue de sous-titres depasse la duree maximale",
            SrtError::TooManyCues => "le fichier de sous-titres contient trop de cues",
            SrtError::CueTooLarge => "une cue de sous-titres depasse les bornes de taille",
            SrtError::TooManyTags => "le fichier de sous-titres contient trop de balises",
            SrtError::TagNestingTooDeep => "les balises de sous-titres sont trop imbriquees",
        };
        f.write_str(message)
    }
}

impl std::error::Error for SrtError {}

/// Fragment de texte d'une ligne de sous-titre, avec les attributs SRT minimaux.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CueSpan {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}

/// Ligne de texte brut d'une cue.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CueLine {
    pub spans: Vec<CueSpan>,
}

impl CueLine {
    /// Texte brut de la ligne, sans balisage.
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for span in &self.spans {
            out.push_str(&span.text);
        }
        out
    }
}

/// Cue SRT assainie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub lines: Vec<CueLine>,
}

impl Cue {
    /// Texte brut de la cue, lignes jointes par un saut de ligne.
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for (index, line) in self.lines.iter().enumerate() {
            if index > 0 {
                out.push('\n');
            }
            out.push_str(&line.plain_text());
        }
        out
    }
}

/// Analyse un fichier SRT en memoire. Toute entree hostile produit une erreur typee ou un texte assaini.
pub fn parse_srt(bytes: &[u8]) -> Result<Vec<Cue>, SrtError> {
    if bytes.is_empty() {
        return Err(SrtError::Empty);
    }
    if bytes.len() > MAX_SRT_BYTES {
        return Err(SrtError::TooLarge);
    }
    let decoded = decode_bytes(bytes);
    let normalized = decoded.replace("\r\n", "\n").replace('\r', "\n");
    let mut cues = Vec::new();
    let mut block: Vec<&str> = Vec::new();
    let mut tag_count = 0usize;

    for line in normalized.split('\n') {
        if line.trim().is_empty() {
            if !block.is_empty() {
                if cues.len() >= MAX_CUES {
                    return Err(SrtError::TooManyCues);
                }
                cues.push(parse_block(&block, &mut tag_count)?);
                block.clear();
            }
            continue;
        }
        if block.is_empty() && cues.len() >= MAX_CUES {
            return Err(SrtError::TooManyCues);
        }
        if block.len() >= 2 + MAX_CUE_LINES || line.len() > MAX_RAW_LINE_BYTES {
            return Err(SrtError::CueTooLarge);
        }
        block.push(line);
    }
    if !block.is_empty() {
        if cues.len() >= MAX_CUES {
            return Err(SrtError::TooManyCues);
        }
        cues.push(parse_block(&block, &mut tag_count)?);
    }
    if cues.is_empty() {
        if normalized.chars().all(char::is_whitespace) {
            return Err(SrtError::Empty);
        }
        return Err(SrtError::InvalidCue);
    }
    Ok(cues)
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

fn decode_utf16(bytes: &[u8], little_endian: bool) -> String {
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

fn decode_windows_1252(bytes: &[u8]) -> String {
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

fn parse_block(lines: &[&str], tag_count: &mut usize) -> Result<Cue, SrtError> {
    let first = lines[0].trim();
    let (timing_line, text_start) = if !first.is_empty() && first.bytes().all(|byte| byte.is_ascii_digit()) {
        let timing = *lines.get(1).ok_or(SrtError::InvalidCue)?;
        (timing, 2)
    } else if first.contains("-->") {
        (lines[0], 1)
    } else {
        return Err(SrtError::InvalidCue);
    };
    let (start_ms, end_ms) = parse_timing_line(timing_line)?;
    if end_ms <= start_ms {
        return Err(SrtError::InvalidTimingOrder);
    }
    if end_ms - start_ms > MAX_CUE_DURATION_MS {
        return Err(SrtError::CueTooLong);
    }
    let mut cue_lines = Vec::new();
    let mut total_text_bytes = 0usize;
    for raw in &lines[text_start..] {
        if raw.len() > MAX_RAW_LINE_BYTES {
            return Err(SrtError::CueTooLarge);
        }
        let line = parse_text_line(raw, tag_count)?;
        if line.spans.is_empty() {
            continue;
        }
        let line_bytes = line.plain_text().len();
        if line_bytes == 0 {
            continue;
        }
        if cue_lines.len() >= MAX_CUE_LINES || total_text_bytes.saturating_add(line_bytes) > MAX_CUE_TEXT_BYTES {
            return Err(SrtError::CueTooLarge);
        }
        total_text_bytes += line_bytes;
        cue_lines.push(line);
    }
    if cue_lines.is_empty() {
        return Err(SrtError::InvalidCue);
    }
    Ok(Cue { start_ms, end_ms, lines: cue_lines })
}

fn parse_timing_line(line: &str) -> Result<(u64, u64), SrtError> {
    let (left, right) = line.split_once("-->").ok_or(SrtError::InvalidTimestamp)?;
    let mut left_tokens = left.split_whitespace();
    let start_token = left_tokens.next().ok_or(SrtError::InvalidTimestamp)?;
    if left_tokens.next().is_some() {
        return Err(SrtError::InvalidTimestamp);
    }
    let end_token = right.split_whitespace().next().ok_or(SrtError::InvalidTimestamp)?;
    Ok((parse_timestamp(start_token)?, parse_timestamp(end_token)?))
}

fn parse_timestamp(token: &str) -> Result<u64, SrtError> {
    if token.is_empty() {
        return Err(SrtError::InvalidTimestamp);
    }
    if token.starts_with('-') {
        return Err(SrtError::NegativeTimestamp);
    }
    let mut comma_parts = token.split(',');
    let hms = comma_parts.next().ok_or(SrtError::InvalidTimestamp)?;
    let millis = comma_parts.next().ok_or(SrtError::InvalidTimestamp)?;
    if comma_parts.next().is_some() || millis.len() != 3 || !millis.bytes().all(|b| b.is_ascii_digit()) {
        return Err(SrtError::InvalidTimestamp);
    }
    let mut colon_parts = hms.split(':');
    let hours_text = colon_parts.next().ok_or(SrtError::InvalidTimestamp)?;
    let minutes_text = colon_parts.next().ok_or(SrtError::InvalidTimestamp)?;
    let seconds_text = colon_parts.next().ok_or(SrtError::InvalidTimestamp)?;
    if colon_parts.next().is_some()
        || hours_text.is_empty()
        || !hours_text.bytes().all(|b| b.is_ascii_digit())
        || minutes_text.len() != 2
        || !minutes_text.bytes().all(|b| b.is_ascii_digit())
        || seconds_text.len() != 2
        || !seconds_text.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(SrtError::InvalidTimestamp);
    }
    let hours: u64 = hours_text.parse().map_err(|_| SrtError::TimestampOutOfRange)?;
    let minutes: u64 = minutes_text.parse().map_err(|_| SrtError::InvalidTimestamp)?;
    let seconds: u64 = seconds_text.parse().map_err(|_| SrtError::InvalidTimestamp)?;
    let millis: u64 = millis.parse().map_err(|_| SrtError::InvalidTimestamp)?;
    if minutes >= 60 || seconds >= 60 {
        return Err(SrtError::InvalidTimestamp);
    }
    let total = hours
        .checked_mul(3_600_000)
        .and_then(|value| value.checked_add(minutes * 60_000))
        .and_then(|value| value.checked_add(seconds * 1_000))
        .and_then(|value| value.checked_add(millis))
        .ok_or(SrtError::TimestampOutOfRange)?;
    if total > MAX_TIME_MS {
        return Err(SrtError::TimestampOutOfRange);
    }
    Ok(total)
}

fn parse_text_line(line: &str, tag_count: &mut usize) -> Result<CueLine, SrtError> {
    let mut spans: Vec<CueSpan> = Vec::new();
    let mut style_stack: Vec<StyleTag> = Vec::new();
    let bytes = line.as_bytes();
    let mut index = 0usize;
    while index < line.len() {
        if bytes[index] == b'<' {
            if let Some(relative_end) = line[index + 1..].find('>') {
                let end = index + 1 + relative_end;
                *tag_count = tag_count.saturating_add(1);
                if *tag_count > MAX_TAGS_PER_FILE {
                    return Err(SrtError::TooManyTags);
                }
                let content = line[index + 1..end].trim();
                let (closing, name_part) = match content.strip_prefix('/') {
                    Some(rest) => (true, rest.trim()),
                    None => (false, content),
                };
                let name = name_part.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
                if !closing && matches!(name.as_str(), "script" | "style") {
                    let close_needle = format!("</{name}");
                    let rest = &line[end + 1..];
                    let lower_rest = rest.to_ascii_lowercase();
                    index = match lower_rest.find(&close_needle) {
                        Some(relative) => {
                            let after = &rest[relative..];
                            match after.find('>') {
                                Some(close_end) => end + 1 + relative + close_end + 1,
                                None => line.len(),
                            }
                        }
                        None => line.len(),
                    };
                    continue;
                }
                if let Some(tag) = style_tag(&name) {
                    if closing {
                        if let Some(position) = style_stack.iter().rposition(|open| *open == tag) {
                            style_stack.remove(position);
                        }
                    } else {
                        if style_stack.len() >= MAX_TAG_DEPTH {
                            return Err(SrtError::TagNestingTooDeep);
                        }
                        style_stack.push(tag);
                    }
                }
                index = end + 1;
                continue;
            }
            // Aucun '>' dans le reste de la ligne : tout est texte litteral, un seul scan lineaire.
            let sanitized = sanitize_segment(&line[index..]);
            if !sanitized.is_empty() {
                push_span(&mut spans, &sanitized, &style_stack);
            }
            break;
        }
        let next_tag = line[index..].find('<').map_or(line.len(), |relative| index + relative);
        let segment = &line[index..next_tag];
        let sanitized = sanitize_segment(segment);
        if !sanitized.is_empty() {
            push_span(&mut spans, &sanitized, &style_stack);
        }
        index = next_tag;
    }
    Ok(CueLine { spans })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StyleTag {
    Bold,
    Italic,
    Underline,
}

fn style_tag(name: &str) -> Option<StyleTag> {
    match name {
        "b" => Some(StyleTag::Bold),
        "i" => Some(StyleTag::Italic),
        "u" => Some(StyleTag::Underline),
        _ => None,
    }
}

fn push_span(spans: &mut Vec<CueSpan>, text: &str, style_stack: &[StyleTag]) {
    let bold = style_stack.contains(&StyleTag::Bold);
    let italic = style_stack.contains(&StyleTag::Italic);
    let underline = style_stack.contains(&StyleTag::Underline);
    if let Some(last) = spans.last_mut()
        && last.bold == bold
        && last.italic == italic
        && last.underline == underline
    {
        last.text.push_str(text);
        return;
    }
    spans.push(CueSpan { text: text.to_owned(), bold, italic, underline });
}

fn sanitize_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for c in segment.chars() {
        if c == '\t' {
            out.push(' ');
            continue;
        }
        let code = c as u32;
        let remove = code <= 0x1F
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
            || code == 0xFEFF;
        if !remove {
            out.push(c);
        }
    }
    out
}
