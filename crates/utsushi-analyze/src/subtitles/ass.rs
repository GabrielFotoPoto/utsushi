//! Analyseur ASS/SSA texte simple (lot ST.3, sans dépendance, aucun pixel).
//!
//! Couvre `[Script Info]`, `[V4+ Styles]` / `[V4 Styles]` (colonnes `Format:` réordonnées), `[Events]`
//! (`Dialogue:` + fonction pure de bloc MKV `S_TEXT/ASS`), sauts `\N`, gras/italique/souligné, couleur primaire
//! (`&HAABBGGRR` / `&HBBGGRR`), alignement 1 à 9 (`\an`), et surcharges `\b`, `\i`, `\u`, `\c`/`\1c`, `\an`, `\r`.
//! Les positions libres (`\pos`, `\move`, `\org`), polices (`\fn`, `[Fonts]`), effets (`\t`, `\fad`, `\k`, `\clip`,
//! `Effect`) et dessins (`\p1`..`\p9`, `[Graphics]`) sont jetés ici (repris par ST.16/ST.18).
//!
//! En attente de ST.1 (`subtitles/cue.rs` et `subtitles/text.rs`), ce module utilise des types locaux minimaux.

use std::collections::HashMap;
use std::fmt;

/// Taille maximale du fichier ASS/SSA externe (8 Mio).
pub const MAX_ASS_BYTES: usize = 8 * 1024 * 1024;
/// Nombre maximal d'événements `Dialogue` analysés (cadrage 4.3).
pub const MAX_EVENTS: usize = 20_000;
/// Nombre maximal de styles nommés (cadrage 4.3).
pub const MAX_STYLES: usize = 1_024;
/// Profondeur maximale d'accolades `{...}` (cadrage 4.3).
pub const MAX_BRACE_DEPTH: usize = 64;
/// Nombre maximal de lignes de texte par cue.
pub const MAX_CUE_LINES: usize = 10;
/// Taille maximale en octets UTF-8 du texte d'une cue.
pub const MAX_CUE_TEXT_BYTES: usize = 2_048;
/// Durée maximale d'une cue (une heure).
pub const MAX_CUE_DURATION_MS: u64 = 60 * 60 * 1_000;
/// Position maximale d'un horodatage (sept jours).
pub const MAX_TIME_MS: u64 = 7 * 24 * 60 * 60 * 1_000;
/// Nombre maximal de balises analysées dans un fichier.
pub const MAX_TAGS_PER_FILE: usize = 100_000;
/// Taille maximale d'une ligne brute (128 Kio).
const MAX_RAW_LINE_BYTES: usize = 128 * 1024;
/// Nombre maximal total de lignes dans un fichier ASS.
const MAX_TOTAL_LINES: usize = 300_000;

/// Couleur RGB extraite d'une valeur ASS (`&HAABBGGRR` ou `&HBBGGRR`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// Alignement pavé numérique ASS (1 à 9 : 1..=3 bas, 4..=6 milieu, 7..=9 haut).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssAlignment(u8);

impl AssAlignment {
    /// Construit un alignement valide dans `1..=9`.
    pub fn new(value: u8) -> Option<Self> {
        (1..=9).contains(&value).then_some(Self(value))
    }

    pub fn value(self) -> u8 {
        self.0
    }

    /// Vrai pour les alignements du haut (`7`, `8`, `9`, dont `\an8`).
    pub fn is_top(self) -> bool {
        (7..=9).contains(&self.0)
    }
}

/// Fragment de texte ASS avec attributs de texte simple (type local minimal avant ST.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssSpan {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub color: Option<AssColor>,
}

/// Ligne de texte d'une cue ASS.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AssLine {
    pub spans: Vec<AssSpan>,
}

impl AssLine {
    /// Texte brut de la ligne, sans balisage.
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for span in &self.spans {
            out.push_str(&span.text);
        }
        out
    }
}

/// Cue ASS texte simple assainie (type local minimal avant alignement sur ST.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssCue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub alignment: Option<AssAlignment>,
    pub lines: Vec<AssLine>,
}

impl AssCue {
    /// Texte brut de la cue, lignes jointes par `\n`.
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

    /// Alignement retenu selon le réglage « respecter le style du fichier » (critère 3.5 / CT8) :
    /// si faux, renvoie `None` afin que le style de l'utilisateur s'applique.
    pub fn resolved_alignment(&self, respect_file_style: bool) -> Option<AssAlignment> {
        if respect_file_style { self.alignment } else { None }
    }
}

/// Style nommé lu dans `[V4+ Styles]` ou `[V4 Styles]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AssStyle {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub primary_color: Option<AssColor>,
    pub alignment: Option<AssAlignment>,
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
enum Section {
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
    let decoded = decode_bytes(bytes);
    let normalized = decoded.replace("\r\n", "\n").replace('\r', "\n");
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
                let cols = style_cols.as_ref().ok_or(AssError::InvalidFormat)?;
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

/// Analyse un fichier ASS/SSA complet en mémoire (critères 3.1, 3.3, 3.4, 3.5).
pub fn parse_ass(bytes: &[u8]) -> Result<Vec<AssCue>, AssError> {
    if bytes.is_empty() {
        return Err(AssError::Empty);
    }
    if bytes.len() > MAX_ASS_BYTES {
        return Err(AssError::TooLarge);
    }
    let decoded = decode_bytes(bytes);
    let normalized = decoded.replace("\r\n", "\n").replace('\r', "\n");
    if normalized.chars().all(char::is_whitespace) {
        return Err(AssError::Empty);
    }

    let mut header = AssHeader::default();
    let mut section = Section::None;
    let mut saw_known_section = false;
    let mut style_cols: Option<StyleColumns> = None;
    let mut event_cols = EventColumns::default_v4_plus();
    let mut cues = Vec::new();
    let mut tag_count = 0usize;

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
                    if cues.len() >= MAX_EVENTS {
                        return Err(AssError::TooManyEvents);
                    }
                    let rest = rest.strip_prefix(' ').unwrap_or(rest);
                    if let Some(cue) = parse_dialogue_line(rest, &event_cols, &header, &mut tag_count)? {
                        cues.push(cue);
                    }
                }
            }
            Section::None | Section::ScriptInfo | Section::Ignored => {}
        }
    }

    if !saw_known_section {
        return Err(AssError::InvalidFormat);
    }
    Ok(cues)
}

/// Fonction pure de bloc MKV `S_TEXT/ASS` (`ReadOrder,Layer,Style,Name,MarginL,MarginR,MarginV,Effect,Text`) :
/// le style nommé est retrouvé dans `header`, et le minutage vient strictement de `start_ms`/`end_ms` (critère 3.2).
pub fn parse_mkv_ass_block(
    block: &[u8],
    start_ms: u64,
    end_ms: u64,
    header: &AssHeader,
) -> Result<Option<AssCue>, AssError> {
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
    let decoded = decode_bytes(block);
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

fn parse_section_header(line: &str) -> Option<Section> {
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

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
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
        .and_then(|n| if legacy_v4 { map_legacy_ssa_alignment(n) } else { AssAlignment::new(n) });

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

fn map_legacy_ssa_alignment(v4: u8) -> Option<AssAlignment> {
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
    AssAlignment::new(mapped)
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
) -> Result<Option<AssCue>, AssError> {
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
fn parse_ass_timestamp(token: &str) -> Result<u64, AssError> {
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
fn parse_ass_color(raw: &str) -> Option<AssColor> {
    let trimmed = raw.trim().trim_end_matches('&');
    let hex = trimmed.strip_prefix("&H").or_else(|| trimmed.strip_prefix("&h"))?;
    if hex.is_empty() || hex.len() > 8 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let val = u32::from_str_radix(hex, 16).ok()?;
    let b = ((val >> 16) & 0xFF) as u8;
    let g = ((val >> 8) & 0xFF) as u8;
    let r = (val & 0xFF) as u8;
    Some(AssColor { r, g, b })
}

fn parse_cue_text(
    text: &str,
    start_ms: u64,
    end_ms: u64,
    base_style: AssStyle,
    header: &AssHeader,
    tag_count: &mut usize,
) -> Result<Option<AssCue>, AssError> {
    let mut state = base_style;
    let mut cue_alignment = base_style.alignment;
    let mut override_alignment_set = false;
    let mut in_drawing = false;

    let mut lines: Vec<AssLine> = vec![AssLine::default()];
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
            // Balaye jusqu'au '}' correspondant en suivant la profondeur d'accolades.
            while idx < text.len() && brace_depth > 0 {
                match bytes[idx] {
                    b'{' => {
                        brace_depth += 1;
                        if brace_depth > MAX_BRACE_DEPTH {
                            return Err(AssError::BraceNestingTooDeep);
                        }
                    }
                    b'}' => brace_depth -= 1,
                    _ => {}
                }
                idx += 1;
            }
            let block_end = if brace_depth == 0 { idx - 1 } else { idx };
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
                        lines.push(AssLine::default());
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
    Ok(Some(AssCue { start_ms, end_ms, alignment: cue_alignment, lines }))
}

#[allow(clippy::too_many_arguments)]
fn apply_override_block(
    block: &str,
    base_style: AssStyle,
    header: &AssHeader,
    state: &mut AssStyle,
    cue_alignment: &mut Option<AssAlignment>,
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
                b'\\' if paren_depth == 0 => break,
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
    cue_alignment: &mut Option<AssAlignment>,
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
            && let Some(align) = AssAlignment::new(n)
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

fn flush_text(lines: &mut [AssLine], total_text_bytes: &mut usize, raw: &str, state: AssStyle) -> Result<(), AssError> {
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
            line.spans.push(AssSpan {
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

fn decode_bytes(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return decode_utf16(rest, true);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return decode_utf16(rest, false);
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
    .map(|r| r.unwrap_or('\u{FFFD}'))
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
