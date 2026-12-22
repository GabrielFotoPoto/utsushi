//! Analyseur ASS/SSA texte simple (lot ST.3, sans dépendance, aucun pixel).
//!
//! Couvre `[Script Info]`, `[V4+ Styles]` / `[V4 Styles]` (colonnes `Format:` réordonnées), `[Events]`
//! (`Dialogue:` + fonction pure de bloc MKV `S_TEXT/ASS`), sauts `\N`, gras/italique/souligné, couleur primaire
//! (`&HAABBGGRR` / `&HBBGGRR`), alignement 1 à 9 (`\an`), et surcharges `\b`, `\i`, `\u`, `\c`/`\1c`, `\an`, `\r`.
//! Les positions libres (`\pos`, `\move`, `\org`), polices (`\fn`, `[Fonts]`), effets (`\t`, `\fad`, `\k`, `\clip`,
//! `Effect`) et dessins (`\p1`..`\p9`, `[Graphics]`) sont jetés ici (repris par ST.16/ST.18).
//!
//! Aligné sur le socle ST.1 (`subtitles/cue.rs` et `subtitles/text.rs`).

use std::collections::HashMap;
use std::fmt;

pub use super::cue::{
    Alignment, Color, Cue, CueLine, CueSpan, MAX_CUE_DURATION_MS, MAX_CUE_LINES, MAX_CUE_TEXT_BYTES, MAX_TIME_MS,
};
pub use super::text::MAX_TAGS_PER_FILE;
use super::text::{
    MAX_RAW_LINE_BYTES, MAX_TEXT_BYTES, MAX_TOTAL_LINES, decode_text, normalize_newlines, sanitize_segment,
};

/// Taille maximale du fichier ASS/SSA externe (8 Mio).
pub const MAX_ASS_BYTES: usize = MAX_TEXT_BYTES;
/// Nombre maximal d'événements `Dialogue` analysés (cadrage 4.3).
pub const MAX_EVENTS: usize = 20_000;
/// Nombre maximal de styles nommés (cadrage 4.3).
pub const MAX_STYLES: usize = 1_024;
/// Profondeur maximale d'accolades `{...}` (cadrage 4.3).
pub const MAX_BRACE_DEPTH: usize = 64;

/// Alignement retenu selon le réglage « respecter le style du fichier » (critère 3.5 / CT8) :
/// si faux, renvoie `None` afin que le style de l'utilisateur s'applique.
pub fn resolved_alignment(cue: &Cue, respect_file_style: bool) -> Option<Alignment> {
    if respect_file_style { cue.alignment } else { None }
}

/// Style nommé lu dans `[V4+ Styles]` ou `[V4 Styles]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AssStyle {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub primary_color: Option<Color>,
    pub alignment: Option<Alignment>,
}

/// En-tête ASS (`[Script Info]` + `[V4+ Styles]` / `[V4 Styles]`), réutilisable pour `CodecPrivate` MKV.
#[derive(Debug, Clone, Default)]
pub struct AssHeader {
    styles: HashMap<String, AssStyle>,
}

impl AssHeader {
    /// Retrouve un style par nom (retire un éventuel `*` initial), avec repli sur `"Default"`.
    pub fn style(&self, name: &str) -> AssStyle {
        let trimmed = name.trim().trim_start_matches('*');
        if let Some(style) = self.styles.get(trimmed) {
            return *style;
        }
        self.styles.get("Default").copied().unwrap_or_default()
    }

    pub fn style_count(&self) -> usize {
        self.styles.len()
    }
}

/// Erreur typée de l'analyseur ASS. Aucun message ne contient d'extrait venu du fichier (C29).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssError {
    TooLarge,
    Empty,
    InvalidFormat,
    InvalidTimestamp,
    NegativeTimestamp,
    TimestampOutOfRange,
    InvalidTimingOrder,
    CueTooLong,
    TooManyEvents,
    TooManyStyles,
    CueTooLarge,
    BraceNestingTooDeep,
    TooManyTags,
}

impl fmt::Display for AssError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            AssError::TooLarge => "le fichier ASS est trop volumineux",
            AssError::Empty => "le fichier ASS est vide",
            AssError::InvalidFormat => "le format du fichier ASS est invalide",
            AssError::InvalidTimestamp => "un horodatage ASS est invalide",
            AssError::NegativeTimestamp => "un horodatage ASS est négatif",
            AssError::TimestampOutOfRange => "un horodatage ASS est hors bornes",
            AssError::InvalidTimingOrder => "la fin d'une cue ASS doit être postérieure à son début",
            AssError::CueTooLong => "une cue ASS dépasse la durée maximale",
            AssError::TooManyEvents => "le fichier ASS contient trop d'événements",
            AssError::TooManyStyles => "le fichier ASS contient trop de styles",
            AssError::CueTooLarge => "une cue ASS dépasse les bornes de taille",
            AssError::BraceNestingTooDeep => "les accolades ASS sont trop imbriquées",
            AssError::TooManyTags => "le fichier ASS contient trop de balises",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for AssError {}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Section {
    None,
    ScriptInfo,
    V4PlusStyles,
    V4Styles,
    Events,
    Ignored,
}

#[derive(Default)]
struct StyleColumns {
    count: usize,
    name: Option<usize>,
    primary_color: Option<usize>,
    bold: Option<usize>,
    italic: Option<usize>,
    underline: Option<usize>,
    alignment: Option<usize>,
}

#[derive(Default)]
struct EventColumns {
    count: usize,
    start: Option<usize>,
    end: Option<usize>,
    style: Option<usize>,
    text: Option<usize>,
}

impl EventColumns {
    fn default_v4_plus() -> Self {
        // Format standard : Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
        Self { count: 10, start: Some(1), end: Some(2), style: Some(3), text: Some(9) }
    }
}

/// Analyse un en-tête ASS (`CodecPrivate` d'une piste MKV `S_TEXT/ASS` ou début de fichier `.ass`).
pub fn parse_ass_header(bytes: &[u8]) -> Result<AssHeader, AssError> {
    if bytes.is_empty() {
        return Err(AssError::Empty);
    }
    if bytes.len() > MAX_ASS_BYTES {
        return Err(AssError::TooLarge);
    }
    let decoded = decode_text(bytes, MAX_ASS_BYTES).map_err(|_| AssError::TooLarge)?;
    let normalized = normalize_newlines(&decoded);
    let mut header = AssHeader::default();
    let mut section = Section::None;
    let mut style_cols: Option<StyleColumns> = None;

    for (line_idx, raw_line) in normalized.split('\n').enumerate() {
        if line_idx >= MAX_TOTAL_LINES {
            return Err(AssError::TooManyEvents);
        }
        if raw_line.len() > MAX_RAW_LINE_BYTES {
            return Err(AssError::CueTooLarge);
        }
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if let Some(next_sec) = parse_section_header(line) {
            section = next_sec;
            if matches!(section, Section::V4PlusStyles | Section::V4Styles) {
                style_cols = None;
            }
            continue;
        }
        if matches!(section, Section::V4PlusStyles | Section::V4Styles) {
            if let Some(rest) = strip_prefix_ignore_ascii_case(line, "Format:") {
                style_cols = Some(parse_style_format(rest));
            } else if let Some(rest) = strip_prefix_ignore_ascii_case(line, "Style:") {
                let Some(cols) = style_cols.as_ref() else { continue };
                if header.styles.len() >= MAX_STYLES {
                    return Err(AssError::TooManyStyles);
                }
                if let Some((name, style)) = parse_style_line(rest, cols, section == Section::V4Styles) {
                    header.styles.insert(name, style);
                }
            }
        }
    }
    Ok(header)
}

/// Résultat d'une analyse ASS : les cues lues et le nombre d'événements ignorés.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssReport {
    /// Cues valides, dans l'ordre du fichier.
    pub cues: Vec<Cue>,
    /// Nombre d'événements ignorés (minutage, ordre, durée, accolades trop imbriquées).
    pub ignored_cues: usize,
}

/// Analyse un fichier ASS/SSA complet en mémoire (critères 3.1, 3.3, 3.4, 3.5).
pub fn parse_ass(bytes: &[u8]) -> Result<Vec<Cue>, AssError> {
    parse_ass_report(bytes).map(|report| report.cues)
}

/// Comme [`parse_ass`], avec le nombre d'événements ignorés. Un événement fautif n'est ignoré que s'il reste au
/// moins une cue valide ; sinon la première erreur rencontrée est renvoyée.
pub fn parse_ass_report(bytes: &[u8]) -> Result<AssReport, AssError> {
    if bytes.is_empty() {
        return Err(AssError::Empty);
    }
    if bytes.len() > MAX_ASS_BYTES {
        return Err(AssError::TooLarge);
    }
    let decoded = decode_text(bytes, MAX_ASS_BYTES).map_err(|_| AssError::TooLarge)?;
    let normalized = normalize_newlines(&decoded);
    if normalized.chars().all(char::is_whitespace) {
        return Err(AssError::Empty);
    }

    let mut header = AssHeader::default();
    let mut section = Section::None;
    let mut saw_known_section = false;
    let mut style_cols: Option<StyleColumns> = None;
    let mut event_cols = EventColumns::default_v4_plus();
    let mut cues = Vec::new();
    let mut processed_events = 0usize;
    let mut tag_count = 0usize;
    let mut ignored_cues = 0usize;
    let mut first_error: Option<AssError> = None;

    for (line_idx, raw_line) in normalized.split('\n').enumerate() {
        if line_idx >= MAX_TOTAL_LINES {
            return Err(AssError::TooManyEvents);
        }
        if raw_line.len() > MAX_RAW_LINE_BYTES {
            return Err(AssError::CueTooLarge);
        }
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if let Some(next_sec) = parse_section_header(line) {
            section = next_sec;
            if matches!(section, Section::ScriptInfo | Section::V4PlusStyles | Section::V4Styles | Section::Events) {
                saw_known_section = true;
            }
            if matches!(section, Section::V4PlusStyles | Section::V4Styles) {
                style_cols = None;
            }
            continue;
        }
        match section {
            Section::V4PlusStyles | Section::V4Styles => {
                if let Some(rest) = strip_prefix_ignore_ascii_case(line, "Format:") {
                    style_cols = Some(parse_style_format(rest));
                } else if let Some(rest) = strip_prefix_ignore_ascii_case(line, "Style:") {
                    let Some(cols) = style_cols.as_ref() else { continue };
                    if header.styles.len() >= MAX_STYLES {
                        return Err(AssError::TooManyStyles);
                    }
                    if let Some((name, style)) = parse_style_line(rest, cols, section == Section::V4Styles) {
                        header.styles.insert(name, style);
                    }
                }
            }
            Section::Events => {
                if let Some(rest) = strip_prefix_ignore_ascii_case(line, "Format:") {
                    event_cols = parse_event_format(rest);
                } else if let Some(rest) = strip_prefix_ignore_ascii_case(line, "Dialogue:") {
                    processed_events += 1;
                    if processed_events > MAX_EVENTS {
                        return Err(AssError::TooManyEvents);
                    }
                    let rest = rest.strip_prefix(' ').unwrap_or(rest);
                    let avant = tag_count;
                    match parse_dialogue_line(rest, &event_cols, &header, &mut tag_count) {
                        Ok(Some(cue)) => cues.push(cue),
                        Ok(None) => {}
                        Err(error) if is_ignorable(error) => {
                            // L'événement est ignoré : ses balises comptent quand même, une seule fois, sans
                            // remettre le plafond à zéro.
                            tag_count = avant;
                            count_tags(rest, &mut tag_count)?;
                            ignored_cues += 1;
                            first_error.get_or_insert(error);
                        }
                        Err(error) => return Err(error),
                    }
                }
            }
            Section::None | Section::ScriptInfo | Section::Ignored => {}
        }
    }

    if !saw_known_section {
        return Err(AssError::InvalidFormat);
    }
    if cues.is_empty()
        && let Some(error) = first_error
    {
        return Err(error);
    }
    Ok(AssReport { cues, ignored_cues })
}

/// Erreurs propres à un événement : elles rendent l'événement ignorable. Les plafonds globaux n'en font pas partie.
fn is_ignorable(error: AssError) -> bool {
    matches!(
        error,
        AssError::InvalidTimestamp
            | AssError::NegativeTimestamp
            | AssError::TimestampOutOfRange
            | AssError::InvalidTimingOrder
            | AssError::CueTooLong
            | AssError::BraceNestingTooDeep
    )
}

/// Compte au plus large les balises d'un événement ignoré : les `\` des blocs `{...}` de la ligne, comme
/// `apply_override_block`.
fn count_tags(line: &str, tag_count: &mut usize) -> Result<(), AssError> {
    let mut rest = line;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        let (block, suite) = match after.find('}') {
            Some(close) => (&after[..close], &after[close + 1..]),
            None => (after, ""),
        };
        for _ in block.bytes().filter(|octet| *octet == b'\\') {
            *tag_count = tag_count.saturating_add(1);
            if *tag_count > MAX_TAGS_PER_FILE {
                return Err(AssError::TooManyTags);
            }
        }
        rest = suite;
    }
    Ok(())
}

/// Fonction pure de bloc MKV `S_TEXT/ASS` (`ReadOrder,Layer,Style,Name,MarginL,MarginR,MarginV,Effect,Text`) :
/// le style nommé est retrouvé dans `header`, et le minutage vient strictement de `start_ms`/`end_ms` (critère 3.2).
pub fn parse_mkv_ass_block(
    block: &[u8],
    start_ms: u64,
    end_ms: u64,
    header: &AssHeader,
) -> Result<Option<Cue>, AssError> {
    if block.len() > MAX_RAW_LINE_BYTES {
        return Err(AssError::CueTooLarge);
    }
    if start_ms > MAX_TIME_MS || end_ms > MAX_TIME_MS {
        return Err(AssError::TimestampOutOfRange);
    }
    if end_ms <= start_ms {
        return Err(AssError::InvalidTimingOrder);
    }
    if end_ms - start_ms > MAX_CUE_DURATION_MS {
        return Err(AssError::CueTooLong);
    }
    // Un bloc MKV S_TEXT/ASS est toujours encodé en UTF-8 (spécification Matroska).
    let decoded = String::from_utf8_lossy(block);
    let trimmed = decoded.trim_end_matches(['\r', '\n', '\0']);
    // Format MKV S_TEXT/ASS : 9 champs séparés par virgule (Text est le 9e, peut contenir des virgules).
    let fields: Vec<&str> = trimmed.splitn(9, ',').collect();
    if fields.len() < 9 {
        return Err(AssError::InvalidFormat);
    }
    let style_name = fields[2].trim();
    let text = fields[8];
    let base_style = header.style(style_name);
    let mut tag_count = 0usize;
    parse_cue_text(text, start_ms, end_ms, base_style, header, &mut tag_count)
}

pub(crate) fn parse_section_header(line: &str) -> Option<Section> {
    let inner = line.strip_prefix('[')?.strip_suffix(']')?.trim();
    if inner.eq_ignore_ascii_case("Script Info") {
        Some(Section::ScriptInfo)
    } else if inner.eq_ignore_ascii_case("V4+ Styles") {
        Some(Section::V4PlusStyles)
    } else if inner.eq_ignore_ascii_case("V4 Styles") {
        Some(Section::V4Styles)
    } else if inner.eq_ignore_ascii_case("Events") {
        Some(Section::Events)
    } else {
        // [Fonts], [Graphics] ou section inconnue : ignorée.
        Some(Section::Ignored)
    }
}

pub(crate) fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &s[prefix.len()..])
}

fn parse_style_format(rest: &str) -> StyleColumns {
    let mut cols = StyleColumns::default();
    for (idx, raw) in rest.split(',').enumerate() {
        cols.count = idx + 1;
        let name = raw.trim();
        if name.eq_ignore_ascii_case("Name") {
            cols.name = Some(idx);
        } else if name.eq_ignore_ascii_case("PrimaryColour") {
            cols.primary_color = Some(idx);
        } else if name.eq_ignore_ascii_case("Bold") {
            cols.bold = Some(idx);
        } else if name.eq_ignore_ascii_case("Italic") {
            cols.italic = Some(idx);
        } else if name.eq_ignore_ascii_case("Underline") {
            cols.underline = Some(idx);
        } else if name.eq_ignore_ascii_case("Alignment") {
            cols.alignment = Some(idx);
        }
    }
    cols
}

fn parse_style_line(rest: &str, cols: &StyleColumns, legacy_v4: bool) -> Option<(String, AssStyle)> {
    if cols.count == 0 {
        return None;
    }
    let fields: Vec<&str> = rest.splitn(cols.count, ',').collect();
    let name_idx = cols.name?;
    let name = fields.get(name_idx)?.trim();
    if name.is_empty() {
        return None;
    }
    let flag = |idx: Option<usize>| -> bool {
        idx.and_then(|i| fields.get(i)).is_some_and(|v| matches!(v.trim(), "-1" | "1"))
    };
    let primary_color = cols.primary_color.and_then(|i| fields.get(i)).and_then(|v| parse_ass_color(v.trim()));
    let alignment = cols
        .alignment
        .and_then(|i| fields.get(i))
        .and_then(|v| v.trim().parse::<u8>().ok())
        .and_then(|n| if legacy_v4 { map_legacy_ssa_alignment(n) } else { Alignment::from_ass_an(n) });

    Some((
        name.to_owned(),
        AssStyle {
            bold: flag(cols.bold),
            italic: flag(cols.italic),
            underline: flag(cols.underline),
            primary_color,
            alignment,
        },
    ))
}

pub(crate) fn map_legacy_ssa_alignment(v4: u8) -> Option<Alignment> {
    let mapped = match v4 {
        1 => 1,
        2 => 2,
        3 => 3,
        5 => 7,
        6 => 8,
        7 => 9,
        9 => 4,
        10 => 5,
        11 => 6,
        _ => return None,
    };
    Alignment::from_ass_an(mapped)
}

fn parse_event_format(rest: &str) -> EventColumns {
    let mut cols = EventColumns::default();
    for (idx, raw) in rest.split(',').enumerate() {
        cols.count = idx + 1;
        let name = raw.trim();
        if name.eq_ignore_ascii_case("Start") {
            cols.start = Some(idx);
        } else if name.eq_ignore_ascii_case("End") {
            cols.end = Some(idx);
        } else if name.eq_ignore_ascii_case("Style") {
            cols.style = Some(idx);
        } else if name.eq_ignore_ascii_case("Text") {
            cols.text = Some(idx);
        }
    }
    cols
}

fn parse_dialogue_line(
    rest: &str,
    cols: &EventColumns,
    header: &AssHeader,
    tag_count: &mut usize,
) -> Result<Option<Cue>, AssError> {
    if cols.count == 0 {
        return Ok(None);
    }
    let fields: Vec<&str> = rest.splitn(cols.count, ',').collect();
    let (Some(start_idx), Some(end_idx), Some(text_idx)) = (cols.start, cols.end, cols.text) else {
        return Ok(None);
    };
    let (Some(&start_str), Some(&end_str), Some(&text)) =
        (fields.get(start_idx), fields.get(end_idx), fields.get(text_idx))
    else {
        return Ok(None);
    };
    let start_ms = parse_ass_timestamp(start_str.trim())?;
    let end_ms = parse_ass_timestamp(end_str.trim())?;
    if end_ms <= start_ms {
        return Err(AssError::InvalidTimingOrder);
    }
    if end_ms - start_ms > MAX_CUE_DURATION_MS {
        return Err(AssError::CueTooLong);
    }
    let style_name = cols.style.and_then(|i| fields.get(i)).map_or("Default", |s| s.trim());
    let base_style = header.style(style_name);
    parse_cue_text(text, start_ms, end_ms, base_style, header, tag_count)
}

/// Analyse un horodatage ASS `H:MM:SS.cc` (centièmes de seconde -> millisecondes).
pub(crate) fn parse_ass_timestamp(token: &str) -> Result<u64, AssError> {
    if token.is_empty() {
        return Err(AssError::InvalidTimestamp);
    }
    if token.starts_with('-') {
        return Err(AssError::NegativeTimestamp);
    }
    let (hms, frac) = token.split_once('.').ok_or(AssError::InvalidTimestamp)?;
    if frac.is_empty() || frac.len() > 3 || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AssError::InvalidTimestamp);
    }
    let mut parts = hms.split(':');
    let h_str = parts.next().ok_or(AssError::InvalidTimestamp)?;
    let m_str = parts.next().ok_or(AssError::InvalidTimestamp)?;
    let s_str = parts.next().ok_or(AssError::InvalidTimestamp)?;
    if parts.next().is_some()
        || h_str.is_empty()
        || !h_str.bytes().all(|b| b.is_ascii_digit())
        || m_str.len() != 2
        || !m_str.bytes().all(|b| b.is_ascii_digit())
        || s_str.len() != 2
        || !s_str.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(AssError::InvalidTimestamp);
    }
    let hours: u64 = h_str.parse().map_err(|_| AssError::TimestampOutOfRange)?;
    let minutes: u64 = m_str.parse().map_err(|_| AssError::InvalidTimestamp)?;
    let seconds: u64 = s_str.parse().map_err(|_| AssError::InvalidTimestamp)?;
    if minutes >= 60 || seconds >= 60 {
        return Err(AssError::InvalidTimestamp);
    }
    let frac_val: u64 = frac.parse().map_err(|_| AssError::InvalidTimestamp)?;
    let millis = match frac.len() {
        1 => frac_val * 100,
        2 => frac_val * 10,
        _ => frac_val,
    };
    let total = hours
        .checked_mul(3_600_000)
        .and_then(|v| v.checked_add(minutes * 60_000))
        .and_then(|v| v.checked_add(seconds * 1_000))
        .and_then(|v| v.checked_add(millis))
        .ok_or(AssError::TimestampOutOfRange)?;
    if total > MAX_TIME_MS {
        return Err(AssError::TimestampOutOfRange);
    }
    Ok(total)
}

/// Analyse une couleur ASS `&HAABBGGRR&`, `&HBBGGRR&`, `&HAABBGGRR` ou `&HBBGGRR` (ordre BGR).
/// Toute couleur invalide (ex. `&HZZZZZZ&`) renvoie `None` et est ignorée (critère 3.4).
pub(crate) fn parse_ass_color(raw: &str) -> Option<Color> {
    let trimmed = raw.trim().trim_end_matches('&');
    let hex = trimmed.strip_prefix("&H").or_else(|| trimmed.strip_prefix("&h"))?;
    if hex.is_empty() || hex.len() > 8 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let val = u32::from_str_radix(hex, 16).ok()?;
    let b = ((val >> 16) & 0xFF) as u8;
    let g = ((val >> 8) & 0xFF) as u8;
    let r = (val & 0xFF) as u8;
    Some(Color { r, g, b })
}

fn parse_cue_text(
    text: &str,
    start_ms: u64,
    end_ms: u64,
    base_style: AssStyle,
    header: &AssHeader,
    tag_count: &mut usize,
) -> Result<Option<Cue>, AssError> {
    let mut state = base_style;
    let mut cue_alignment = base_style.alignment;
    let mut override_alignment_set = false;
    let mut in_drawing = false;

    let mut lines: Vec<CueLine> = vec![CueLine::default()];
    let mut total_text_bytes = 0usize;
    let mut brace_depth = 0usize;

    let bytes = text.as_bytes();
    let mut idx = 0usize;
    while idx < text.len() {
        if bytes[idx] == b'{' {
            brace_depth += 1;
            if brace_depth > MAX_BRACE_DEPTH {
                return Err(AssError::BraceNestingTooDeep);
            }
            let block_start = idx + 1;
            idx += 1;
            // Ferme au premier `}` (comportement libass), tout en bornant les `{` imbriquées sans fermeture.
            let mut closed = false;
            while idx < text.len() {
                match bytes[idx] {
                    b'{' => {
                        brace_depth += 1;
                        if brace_depth > MAX_BRACE_DEPTH {
                            return Err(AssError::BraceNestingTooDeep);
                        }
                    }
                    b'}' => {
                        brace_depth = 0;
                        closed = true;
                        idx += 1;
                        break;
                    }
                    _ => {}
                }
                idx += 1;
            }
            let block_end = if closed { idx - 1 } else { idx };
            let block = &text[block_start..block_end];
            apply_override_block(
                block,
                base_style,
                header,
                &mut state,
                &mut cue_alignment,
                &mut override_alignment_set,
                &mut in_drawing,
                tag_count,
            )?;
            continue;
        }
        if bytes[idx] == b'}' {
            // Accolade fermante isolée : texte littéral ignoré ou conservé.
            idx += 1;
            continue;
        }

        // Segment de texte jusqu'à la prochaine accolade.
        let next_brace = text[idx..].find(['{', '}']).map_or(text.len(), |rel| idx + rel);
        let segment = &text[idx..next_brace];
        idx = next_brace;

        if in_drawing {
            continue;
        }

        // Traite \N (saut de ligne), \n et \h (espace) dans le texte.
        let mut s_idx = 0usize;
        let s_bytes = segment.as_bytes();
        let mut buf = String::new();
        while s_idx < segment.len() {
            if s_bytes[s_idx] == b'\\' && s_idx + 1 < segment.len() {
                match s_bytes[s_idx + 1] {
                    b'N' => {
                        flush_text(&mut lines, &mut total_text_bytes, &buf, state)?;
                        buf.clear();
                        if lines.len() >= MAX_CUE_LINES {
                            return Err(AssError::CueTooLarge);
                        }
                        lines.push(CueLine::default());
                        s_idx += 2;
                        continue;
                    }
                    b'n' | b'h' => {
                        buf.push(' ');
                        s_idx += 2;
                        continue;
                    }
                    _ => {}
                }
            }
            let ch = segment[s_idx..].chars().next().unwrap_or('\0');
            buf.push(ch);
            s_idx += ch.len_utf8();
        }
        flush_text(&mut lines, &mut total_text_bytes, &buf, state)?;
    }

    lines.retain(|l| !l.spans.is_empty());
    if lines.is_empty() {
        return Ok(None);
    }
    Ok(Some(Cue { start_ms, end_ms, alignment: cue_alignment, lines }))
}

#[allow(clippy::too_many_arguments)]
fn apply_override_block(
    block: &str,
    base_style: AssStyle,
    header: &AssHeader,
    state: &mut AssStyle,
    cue_alignment: &mut Option<Alignment>,
    override_alignment_set: &mut bool,
    in_drawing: &mut bool,
    tag_count: &mut usize,
) -> Result<(), AssError> {
    let bytes = block.as_bytes();
    let mut i = 0usize;
    while i < block.len() {
        let Some(rel) = block[i..].find('\\') else { break };
        i += rel + 1;
        *tag_count = tag_count.saturating_add(1);
        if *tag_count > MAX_TAGS_PER_FILE {
            return Err(AssError::TooManyTags);
        }
        // Trouve la fin de cette balise (prochain '\', en sautant les parenthèses d'un \t(...) ou \clip(...)).
        let start = i;
        let mut paren_depth = 0usize;
        while i < block.len() {
            match bytes[i] {
                b'(' => paren_depth += 1,
                b')' => paren_depth = paren_depth.saturating_sub(1),
                b'\\' | b'{' if paren_depth == 0 => break,
                _ => {}
            }
            i += 1;
        }
        let tag = block[start..i].trim();
        apply_single_tag(tag, base_style, header, state, cue_alignment, override_alignment_set, in_drawing);
    }
    Ok(())
}

fn apply_single_tag(
    tag: &str,
    base_style: AssStyle,
    header: &AssHeader,
    state: &mut AssStyle,
    cue_alignment: &mut Option<Alignment>,
    override_alignment_set: &mut bool,
    in_drawing: &mut bool,
) {
    if tag.is_empty() {
        return;
    }
    // Surcharges avec parenthèses (\t, \pos, \move, \org, \fad, \clip, \iclip) : jetées en ST.3.
    if tag.contains('(') {
        return;
    }
    if let Some(rest) = tag.strip_prefix("an") {
        if !*override_alignment_set
            && let Ok(n) = rest.trim().parse::<u8>()
            && let Some(align) = Alignment::from_ass_an(n)
        {
            *cue_alignment = Some(align);
            *override_alignment_set = true;
        }
        return;
    }
    if let Some(rest) = tag.strip_prefix("1c") {
        if rest.is_empty() {
            state.primary_color = base_style.primary_color;
        } else if let Some(color) = parse_ass_color(rest) {
            state.primary_color = Some(color);
        }
        return;
    }
    if let Some(rest) = tag.strip_prefix('c')
        && (rest.is_empty() || rest.starts_with('&'))
    {
        if rest.is_empty() {
            state.primary_color = base_style.primary_color;
        } else if let Some(color) = parse_ass_color(rest) {
            state.primary_color = Some(color);
        }
        return;
    }
    if let Some(rest) = tag.strip_prefix('b')
        && (rest.is_empty() || rest.bytes().all(|b| b.is_ascii_digit()))
    {
        state.bold = if rest.is_empty() { base_style.bold } else { rest.parse::<u32>().is_ok_and(|n| n > 0) };
        return;
    }
    if let Some(rest) = tag.strip_prefix('i')
        && (rest.is_empty() || rest.bytes().all(|b| b.is_ascii_digit()))
    {
        state.italic = if rest.is_empty() { base_style.italic } else { rest != "0" };
        return;
    }
    if let Some(rest) = tag.strip_prefix('u')
        && (rest.is_empty() || rest.bytes().all(|b| b.is_ascii_digit()))
    {
        state.underline = if rest.is_empty() { base_style.underline } else { rest != "0" };
        return;
    }
    if let Some(rest) = tag.strip_prefix('p')
        && !rest.is_empty()
        && rest.bytes().all(|b| b.is_ascii_digit())
    {
        *in_drawing = rest.parse::<u32>().is_ok_and(|n| n > 0);
        return;
    }
    if let Some(rest) = tag.strip_prefix('r') {
        let target = rest.trim();
        *state = if target.is_empty() { base_style } else { header.style(target) };
    }
}

fn flush_text(lines: &mut [CueLine], total_text_bytes: &mut usize, raw: &str, state: AssStyle) -> Result<(), AssError> {
    let cleaned = sanitize_segment(raw);
    if cleaned.is_empty() {
        return Ok(());
    }
    if total_text_bytes.saturating_add(cleaned.len()) > MAX_CUE_TEXT_BYTES {
        return Err(AssError::CueTooLarge);
    }
    *total_text_bytes += cleaned.len();
    if let Some(line) = lines.last_mut() {
        if let Some(last) = line.spans.last_mut()
            && last.bold == state.bold
            && last.italic == state.italic
            && last.underline == state.underline
            && last.color == state.primary_color
        {
            last.text.push_str(&cleaned);
        } else {
            line.spans.push(CueSpan {
                text: cleaned,
                bold: state.bold,
                italic: state.italic,
                underline: state.underline,
                color: state.primary_color,
            });
        }
    }
    Ok(())
}
