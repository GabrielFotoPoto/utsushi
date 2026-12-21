//! Analyseur WebVTT pur (lot ST.2, sans dépendance) : en-tête `WEBVTT`, horodatages `mm:ss.mmm` et
//! `hh:mm:ss.mmm`, balises `<b>`/`<i>`/`<u>`, retrait des balises de voix/classe/karaoké, blocs `NOTE`/`STYLE`/`REGION`
//! ignorés, position verticale `line:0`/`line:5%`, texte assaini et bornes mémoire strictes.

use std::fmt;

pub use super::cue::{
    Alignment, Cue, CueLine, CueSpan, MAX_CUE_DURATION_MS, MAX_CUE_LINES, MAX_CUE_TEXT_BYTES, MAX_CUES, MAX_TIME_MS,
};
pub use super::text::MAX_TAGS_PER_FILE;
use super::text::{MAX_RAW_LINE_BYTES, MAX_TEXT_BYTES, MAX_TOTAL_LINES, normalize_newlines, sanitize_segment};

/// Taille maximale du fichier WebVTT externe (8 Mio).
pub const MAX_VTT_BYTES: usize = MAX_TEXT_BYTES;
/// Profondeur maximale d'imbrication des balises.
pub const MAX_TAG_DEPTH: usize = 16;
/// Nombre maximal de lignes brutes dans un bloc ignoré (`NOTE`, `STYLE`, `REGION`, en-tête).
const MAX_SKIPPED_BLOCK_LINES: usize = 4_096;

/// Erreur typée de l'analyseur WebVTT. Aucun message ne contient d'extrait venu du fichier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebVttError {
    /// Fichier au-delà de [`MAX_VTT_BYTES`].
    TooLarge,
    /// Fichier vide ou uniquement blanc.
    Empty,
    /// En-tête `WEBVTT` absent ou fichier binaire / format invalide.
    InvalidFormat,
    /// Bloc ou cue mal formé.
    InvalidCue,
    /// Horodatage mal formé.
    InvalidTimestamp,
    /// Horodatage négatif.
    NegativeTimestamp,
    /// Horodatage au-delà de sept jours.
    TimestampOutOfRange,
    /// Fin égale ou antérieure au début.
    InvalidTimingOrder,
    /// Durée de cue supérieure à une heure.
    CueTooLong,
    /// Plus de [`MAX_CUES`] cues ou trop de lignes dans le fichier.
    TooManyCues,
    /// Plus de 10 lignes, 2 048 octets de texte ou ligne brute trop longue.
    CueTooLarge,
    /// Plus de [`MAX_TAGS_PER_FILE`] balises.
    TooManyTags,
    /// Plus de [`MAX_TAG_DEPTH`] balises imbriquées.
    TagNestingTooDeep,
}

impl fmt::Display for WebVttError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            WebVttError::TooLarge => "le fichier de sous-titres est trop volumineux",
            WebVttError::Empty => "le fichier de sous-titres est vide",
            WebVttError::InvalidFormat => "le format du fichier WebVTT est invalide",
            WebVttError::InvalidCue => "une cue du fichier WebVTT est invalide",
            WebVttError::InvalidTimestamp => "un horodatage WebVTT est invalide",
            WebVttError::NegativeTimestamp => "un horodatage WebVTT est négatif",
            WebVttError::TimestampOutOfRange => "un horodatage WebVTT est hors bornes",
            WebVttError::InvalidTimingOrder => "la fin d'une cue doit être postérieure à son début",
            WebVttError::CueTooLong => "une cue WebVTT dépasse la durée maximale",
            WebVttError::TooManyCues => "le fichier WebVTT contient trop de cues ou de lignes",
            WebVttError::CueTooLarge => "une cue WebVTT dépasse les bornes de taille",
            WebVttError::TooManyTags => "le fichier WebVTT contient trop de balises",
            WebVttError::TagNestingTooDeep => "les balises WebVTT sont trop imbriquées",
        };
        f.write_str(message)
    }
}

impl std::error::Error for WebVttError {}

/// Résultat d'une analyse WebVTT : les cues lues et le nombre de cues ignorées.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebVttReport {
    /// Cues valides, dans l'ordre du fichier.
    pub cues: Vec<Cue>,
    /// Nombre de cues ignorées (minutage, ordre, durée, balises trop imbriquées).
    pub ignored_cues: usize,
}

/// Analyse un fichier WebVTT en mémoire. Toute entrée hostile produit une erreur typée ou un texte assaini.
pub fn parse_webvtt(bytes: &[u8]) -> Result<Vec<Cue>, WebVttError> {
    parse_webvtt_report(bytes).map(|report| report.cues)
}

/// Comme [`parse_webvtt`], avec le nombre de cues ignorées. Une cue fautive n'est ignorée que s'il reste au moins
/// une cue valide ; sinon la première erreur rencontrée est renvoyée.
pub fn parse_webvtt_report(bytes: &[u8]) -> Result<WebVttReport, WebVttError> {
    if bytes.is_empty() {
        return Err(WebVttError::Empty);
    }
    if bytes.len() > MAX_VTT_BYTES {
        return Err(WebVttError::TooLarge);
    }
    let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if body.is_empty() {
        return Err(WebVttError::Empty);
    }
    // La specification W3C WebVTT impose UTF-8 uniquement (BOM UTF-8 optionnel retire ; octets invalides -> U+FFFD).
    let decoded = String::from_utf8_lossy(body);
    let normalized = normalize_newlines(&decoded);

    let mut lines = normalized.split('\n');
    let first_line = lines.next().ok_or(WebVttError::Empty)?;
    if first_line.len() > MAX_RAW_LINE_BYTES {
        return Err(WebVttError::CueTooLarge);
    }
    if !is_valid_webvtt_signature(first_line) {
        if normalized.chars().all(char::is_whitespace) {
            return Err(WebVttError::Empty);
        }
        return Err(WebVttError::InvalidFormat);
    }

    let mut total_lines = 1usize;
    let mut cues = Vec::new();
    let mut block: Vec<&str> = Vec::new();
    let mut processed_blocks = 0usize;
    // En-tête optionnel (ex. Kind:, Language:, X-TIMESTAMP-MAP) jusqu'à la première ligne vide
    // ou la première ligne portant `-->` (pour ne pas avaler une cue collée à l'en-tête).
    let mut header_lines = 0usize;
    for line in &mut lines {
        total_lines += 1;
        if total_lines > MAX_TOTAL_LINES {
            return Err(WebVttError::TooManyCues);
        }
        if line.len() > MAX_RAW_LINE_BYTES {
            return Err(WebVttError::CueTooLarge);
        }
        if line.trim_matches([' ', '\t']).is_empty() {
            break;
        }
        if line.contains("-->") {
            block.push(line);
            break;
        }
        header_lines += 1;
        if header_lines > MAX_SKIPPED_BLOCK_LINES {
            return Err(WebVttError::CueTooLarge);
        }
    }

    let mut skipping_block = false;
    let mut skipped_lines = 0usize;
    let mut tag_count = 0usize;
    let mut ignored_cues = 0usize;
    let mut first_error: Option<WebVttError> = None;

    for line in lines {
        total_lines += 1;
        if total_lines > MAX_TOTAL_LINES {
            return Err(WebVttError::TooManyCues);
        }
        if line.len() > MAX_RAW_LINE_BYTES {
            return Err(WebVttError::CueTooLarge);
        }
        if line.trim_matches([' ', '\t']).is_empty() {
            if skipping_block {
                skipping_block = false;
                skipped_lines = 0;
            } else if !block.is_empty() {
                processed_blocks += 1;
                if processed_blocks > MAX_CUES {
                    return Err(WebVttError::TooManyCues);
                }
                consume_block(&block, &mut cues, &mut tag_count, &mut ignored_cues, &mut first_error)?;
                block.clear();
            }
            continue;
        }
        if skipping_block {
            skipped_lines += 1;
            if skipped_lines > MAX_SKIPPED_BLOCK_LINES {
                return Err(WebVttError::CueTooLarge);
            }
            continue;
        }
        if block.is_empty() {
            if is_ignored_block_header(line) {
                skipping_block = true;
                skipped_lines = 1;
                continue;
            }
            if processed_blocks >= MAX_CUES {
                return Err(WebVttError::TooManyCues);
            }
        }
        if block.len() >= 2 + MAX_CUE_LINES {
            // Une cue trop grande est un plafond global : elle fait échouer le fichier, comme pour le SRT.
            return Err(WebVttError::CueTooLarge);
        }
        block.push(line);
    }

    if !skipping_block && !block.is_empty() {
        processed_blocks += 1;
        if processed_blocks > MAX_CUES {
            return Err(WebVttError::TooManyCues);
        }
        consume_block(&block, &mut cues, &mut tag_count, &mut ignored_cues, &mut first_error)?;
    }

    if cues.is_empty()
        && let Some(error) = first_error
    {
        return Err(error);
    }
    Ok(WebVttReport { cues, ignored_cues })
}

/// Analyse un bloc cue : une cue fautive est ignorée sans faire échouer le fichier, tandis que les plafonds
/// globaux (`TooManyTags`, `CueTooLarge`, nombre de cues) restent fatals et cumulés sur tout le fichier.
fn consume_block(
    block: &[&str],
    cues: &mut Vec<Cue>,
    tag_count: &mut usize,
    ignored_cues: &mut usize,
    first_error: &mut Option<WebVttError>,
) -> Result<(), WebVttError> {
    let avant = *tag_count;
    match parse_block(block, tag_count) {
        Ok(Some(cue)) => cues.push(cue),
        Ok(None) => {}
        Err(error) if is_ignorable(error) => {
            // La cue est ignorée : ses balises comptent quand même, une seule fois, sans remettre le plafond à zéro.
            *tag_count = avant;
            count_tags(block.iter().copied(), tag_count)?;
            *ignored_cues += 1;
            first_error.get_or_insert(error);
        }
        Err(error) => return Err(error),
    }
    Ok(())
}

/// Erreurs propres à une cue : elles rendent la cue ignorable. Les plafonds globaux n'en font pas partie.
fn is_ignorable(error: WebVttError) -> bool {
    matches!(
        error,
        WebVttError::InvalidCue
            | WebVttError::InvalidTimestamp
            | WebVttError::NegativeTimestamp
            | WebVttError::TimestampOutOfRange
            | WebVttError::InvalidTimingOrder
            | WebVttError::CueTooLong
            | WebVttError::TagNestingTooDeep
    )
}

/// Compte au plus large les balises des lignes d'une cue ignorée (même règle que `parse_text_line` : un `<` suivi
/// d'un `>` dans la ligne).
fn count_tags<'a>(lines: impl IntoIterator<Item = &'a str>, tag_count: &mut usize) -> Result<(), WebVttError> {
    for line in lines {
        let mut rest = line;
        while let Some(open) = rest.find('<') {
            let after = &rest[open + 1..];
            let Some(close) = after.find('>') else {
                break;
            };
            *tag_count = tag_count.saturating_add(1);
            if *tag_count > MAX_TAGS_PER_FILE {
                return Err(WebVttError::TooManyTags);
            }
            rest = &after[close + 1..];
        }
    }
    Ok(())
}

/// La première ligne doit commencer par `WEBVTT`, suivi de fin de ligne, espace ou tabulation (W3C WebVTT).
fn is_valid_webvtt_signature(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("WEBVTT") else {
        return false;
    };
    rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t')
}

/// Blocs `NOTE`, `STYLE` et `REGION` ignorés selon ST.2 critère 2.2.
fn is_ignored_block_header(line: &str) -> bool {
    let trimmed = line.trim_start_matches([' ', '\t']);
    for keyword in ["NOTE", "STYLE", "REGION"] {
        if let Some(rest) = trimmed.strip_prefix(keyword)
            && (rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t'))
        {
            return true;
        }
    }
    false
}

fn parse_block(lines: &[&str], tag_count: &mut usize) -> Result<Option<Cue>, WebVttError> {
    let (timing_line, text_start) = if lines[0].contains("-->") {
        (lines[0], 1)
    } else if let Some(&second) = lines.get(1)
        && second.contains("-->")
    {
        (second, 2)
    } else {
        return Err(WebVttError::InvalidCue);
    };

    let (start_ms, end_ms, alignment) = parse_timing_line(timing_line)?;
    if end_ms <= start_ms {
        return Err(WebVttError::InvalidTimingOrder);
    }
    if end_ms - start_ms > MAX_CUE_DURATION_MS {
        return Err(WebVttError::CueTooLong);
    }

    let mut cue_lines = Vec::new();
    let mut total_text_bytes = 0usize;
    for raw in &lines[text_start..] {
        let line = parse_text_line(raw, tag_count)?;
        if line.spans.is_empty() {
            continue;
        }
        let line_bytes = line.plain_text().len();
        if line_bytes == 0 {
            continue;
        }
        if cue_lines.len() >= MAX_CUE_LINES || total_text_bytes.saturating_add(line_bytes) > MAX_CUE_TEXT_BYTES {
            return Err(WebVttError::CueTooLarge);
        }
        total_text_bytes += line_bytes;
        cue_lines.push(line);
    }

    if cue_lines.is_empty() {
        return Ok(None);
    }
    Ok(Some(Cue { start_ms, end_ms, lines: cue_lines, alignment }))
}

fn parse_timing_line(line: &str) -> Result<(u64, u64, Option<Alignment>), WebVttError> {
    let (left, right) = line.split_once("-->").ok_or(WebVttError::InvalidTimestamp)?;
    let mut left_tokens = left.split_whitespace();
    let start_token = left_tokens.next().ok_or(WebVttError::InvalidTimestamp)?;
    if left_tokens.next().is_some() {
        return Err(WebVttError::InvalidTimestamp);
    }
    let mut right_tokens = right.split_whitespace();
    let end_token = right_tokens.next().ok_or(WebVttError::InvalidTimestamp)?;
    let start_ms = parse_timestamp(start_token)?;
    let end_ms = parse_timestamp(end_token)?;
    let alignment = parse_cue_settings(right_tokens);
    Ok((start_ms, end_ms, alignment))
}

/// Seul `line:0` ou `line:5%` (pourcentage de 0 % à 10 %) place la cue en haut (`Some(Alignment::TopCenter)`) ;
/// toute autre valeur la laisse par défaut (`None`, en bas).
fn parse_cue_settings<'a>(tokens: impl Iterator<Item = &'a str>) -> Option<Alignment> {
    let mut alignment = None;
    for token in tokens {
        if let Some(raw_value) = token.strip_prefix("line:") {
            // Un réglage WebVTT peut porter un suffixe d'alignement (`line:0,start`, `line:5%,end`).
            let value = raw_value.split(',').next().unwrap_or("");
            alignment = if is_top_line_setting(value) { Some(Alignment::TopCenter) } else { None };
        }
    }
    alignment
}

fn is_top_line_setting(value: &str) -> bool {
    if value == "0" {
        return true;
    }
    if let Some(pct_str) = value.strip_suffix('%')
        && let Some(pct) = parse_vtt_percentage(pct_str)
    {
        return (0.0..=10.0).contains(&pct);
    }
    false
}

/// Pourcentage WebVTT strict `[0-9]+(\.[0-9]+)?` (refuse `1e1`, `+5`, `-0`, `NaN`, `.5`, `5.`).
fn parse_vtt_percentage(s: &str) -> Option<f64> {
    if s.is_empty() {
        return None;
    }
    let mut parts = s.split('.');
    let int_part = parts.next()?;
    if int_part.is_empty() || !int_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if let Some(frac_part) = parts.next() {
        if frac_part.is_empty() || !frac_part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if parts.next().is_some() {
            return None;
        }
    }
    let val = s.parse::<f64>().ok()?;
    val.is_finite().then_some(val)
}

/// Analyse un horodatage WebVTT : `mm:ss.mmm` ou `hh:mm:ss.mmm` (point obligatoire).
fn parse_timestamp(token: &str) -> Result<u64, WebVttError> {
    if token.is_empty() {
        return Err(WebVttError::InvalidTimestamp);
    }
    if token.starts_with('-') {
        return Err(WebVttError::NegativeTimestamp);
    }
    let (hms, millis_text) = token.split_once('.').ok_or(WebVttError::InvalidTimestamp)?;
    if millis_text.len() != 3 || !millis_text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(WebVttError::InvalidTimestamp);
    }
    let parts: Vec<&str> = hms.split(':').collect();
    let (hours, minutes_text, seconds_text) = match parts.as_slice() {
        [mm, ss] => (0u64, *mm, *ss),
        [hh, mm, ss] => {
            if hh.len() < 2 || !hh.bytes().all(|b| b.is_ascii_digit()) {
                return Err(WebVttError::InvalidTimestamp);
            }
            let h: u64 = hh.parse().map_err(|_| WebVttError::TimestampOutOfRange)?;
            (h, *mm, *ss)
        }
        _ => return Err(WebVttError::InvalidTimestamp),
    };
    if minutes_text.len() != 2
        || !minutes_text.bytes().all(|b| b.is_ascii_digit())
        || seconds_text.len() != 2
        || !seconds_text.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(WebVttError::InvalidTimestamp);
    }
    let minutes: u64 = minutes_text.parse().map_err(|_| WebVttError::InvalidTimestamp)?;
    let seconds: u64 = seconds_text.parse().map_err(|_| WebVttError::InvalidTimestamp)?;
    let millis: u64 = millis_text.parse().map_err(|_| WebVttError::InvalidTimestamp)?;
    if minutes >= 60 || seconds >= 60 {
        return Err(WebVttError::InvalidTimestamp);
    }
    let total = hours
        .checked_mul(3_600_000)
        .and_then(|v| v.checked_add(minutes * 60_000))
        .and_then(|v| v.checked_add(seconds * 1_000))
        .and_then(|v| v.checked_add(millis))
        .ok_or(WebVttError::TimestampOutOfRange)?;
    if total > MAX_TIME_MS {
        return Err(WebVttError::TimestampOutOfRange);
    }
    Ok(total)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StyleTag {
    Bold,
    Italic,
    Underline,
}

fn parse_text_line(line: &str, tag_count: &mut usize) -> Result<CueLine, WebVttError> {
    let mut spans: Vec<CueSpan> = Vec::new();
    let mut open_tags: Vec<String> = Vec::new();
    let mut style_stack: Vec<StyleTag> = Vec::new();
    let bytes = line.as_bytes();
    let mut index = 0usize;

    while index < line.len() {
        if bytes[index] == b'<' {
            if let Some(relative_end) = line[index + 1..].find('>') {
                let end = index + 1 + relative_end;
                *tag_count = tag_count.saturating_add(1);
                if *tag_count > MAX_TAGS_PER_FILE {
                    return Err(WebVttError::TooManyTags);
                }
                let content = line[index + 1..end].trim();
                // Horodatage interne de karaoké (`<00:00:01.000>` ou `<01:02.345>`) : retiré sans empiler.
                if is_inline_timestamp_tag(content) {
                    index = end + 1;
                    continue;
                }
                let (closing, name_part) = match content.strip_prefix('/') {
                    Some(rest) => (true, rest.trim()),
                    None => (false, content),
                };
                // En WebVTT une balise peut porter des classes : `<b.loud>`, `<v.speaker Nom>`, `<c.yellow>`.
                let base_name =
                    name_part.split(|c: char| c.is_whitespace() || c == '.').next().unwrap_or("").to_ascii_lowercase();

                if !closing && matches!(base_name.as_str(), "script" | "style") {
                    index = skip_raw_tag_body(line, end + 1, &base_name, tag_count)?;
                    continue;
                }

                if closing {
                    if let Some(open_pos) = open_tags.iter().rposition(|open| open == &base_name) {
                        open_tags.remove(open_pos);
                        if let Some(tag) = style_tag(&base_name)
                            && let Some(pos) = style_stack.iter().rposition(|open| *open == tag)
                        {
                            style_stack.remove(pos);
                        }
                    }
                } else if !base_name.is_empty() {
                    if open_tags.len() >= MAX_TAG_DEPTH || style_stack.len() >= MAX_TAG_DEPTH {
                        return Err(WebVttError::TagNestingTooDeep);
                    }
                    if let Some(tag) = style_tag(&base_name) {
                        style_stack.push(tag);
                    }
                    open_tags.push(base_name);
                }
                index = end + 1;
                continue;
            }
            // Aucun '>' dans le reste de la ligne : texte littéral.
            let text = sanitize_and_unescape(&line[index..]);
            if !text.is_empty() {
                push_span(&mut spans, &text, &style_stack);
            }
            break;
        }
        let next_tag = line[index..].find('<').map_or(line.len(), |rel| index + rel);
        let text = sanitize_and_unescape(&line[index..next_tag]);
        if !text.is_empty() {
            push_span(&mut spans, &text, &style_stack);
        }
        index = next_tag;
    }

    Ok(CueLine { spans })
}

/// Saute le corps d'une balise `<script>`/`<style>` en O(n) sans allocation, en comptant la balise fermante.
fn skip_raw_tag_body(line: &str, start: usize, tag_name: &str, tag_count: &mut usize) -> Result<usize, WebVttError> {
    let mut scan = start;
    while let Some(rel_lt) = line[scan..].find('<') {
        let lt = scan + rel_lt;
        let Some(rel_gt) = line[lt + 1..].find('>') else {
            return Ok(line.len());
        };
        let gt = lt + 1 + rel_gt;
        let between = &line[lt + 1..gt];
        if let Some(rel_inner_lt) = between.rfind('<') {
            let candidate = &between[rel_inner_lt + 1..];
            if is_matching_close_tag(candidate, tag_name) {
                *tag_count = tag_count.saturating_add(1);
                if *tag_count > MAX_TAGS_PER_FILE {
                    return Err(WebVttError::TooManyTags);
                }
                return Ok(gt + 1);
            }
            scan = gt + 1;
            continue;
        }
        if is_matching_close_tag(between, tag_name) {
            *tag_count = tag_count.saturating_add(1);
            if *tag_count > MAX_TAGS_PER_FILE {
                return Err(WebVttError::TooManyTags);
            }
            return Ok(gt + 1);
        }
        scan = gt + 1;
    }
    Ok(line.len())
}

fn is_matching_close_tag(inner: &str, tag_name: &str) -> bool {
    let Some(after_slash) = inner.trim().strip_prefix('/') else {
        return false;
    };
    after_slash
        .trim()
        .split(|c: char| c.is_whitespace() || c == '.')
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case(tag_name))
}

fn is_inline_timestamp_tag(content: &str) -> bool {
    content.bytes().next().is_some_and(|b| b.is_ascii_digit()) && content.contains(':') && content.contains('.')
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
    spans.push(CueSpan { text: text.to_owned(), bold, italic, underline, color: None });
}

/// Décode les entités WebVTT standard (`&amp;`, `&lt;`, `&gt;`, `&nbsp;`, `&lrm;`, `&rlm;`) puis assainit via `text.rs`.
fn sanitize_and_unescape(segment: &str) -> String {
    let mut unescaped = String::with_capacity(segment.len());
    let mut rest = segment;
    while let Some(amp) = rest.find('&') {
        unescaped.push_str(&rest[..amp]);
        rest = &rest[amp..];
        if let Some(after) = rest.strip_prefix("&amp;") {
            unescaped.push('&');
            rest = after;
        } else if let Some(after) = rest.strip_prefix("&lt;") {
            unescaped.push('<');
            rest = after;
        } else if let Some(after) = rest.strip_prefix("&gt;") {
            unescaped.push('>');
            rest = after;
        } else if let Some(after) = rest.strip_prefix("&nbsp;") {
            unescaped.push(' ');
            rest = after;
        } else if let Some(after) = rest.strip_prefix("&lrm;").or_else(|| rest.strip_prefix("&rlm;")) {
            // Marques de direction retirées (cohérent avec le filtrage BiDi).
            rest = after;
        } else {
            unescaped.push('&');
            rest = &rest[1..];
        }
    }
    unescaped.push_str(rest);
    sanitize_segment(&unescaped)
}
