//! Analyseur SRT pur : encodage, minutage, texte assaini et bornes memoire.

use std::fmt;

pub use super::cue::{
    Cue, CueLine, CueSpan, MAX_CUE_DURATION_MS, MAX_CUE_LINES, MAX_CUE_TEXT_BYTES, MAX_CUES, MAX_TIME_MS,
};
use super::text::{MAX_TEXT_BYTES, TextError, decode_text, normalize_newlines, sanitize_segment};

/// Taille maximale du fichier SRT externe (8 Mio).
pub const MAX_SRT_BYTES: usize = MAX_TEXT_BYTES;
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

/// Resultat d'une analyse SRT : les cues lues et le nombre de cues ignorees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SrtReport {
    /// Cues valides, dans l'ordre du fichier.
    pub cues: Vec<Cue>,
    /// Nombre de cues ignorees (minutage, ordre, duree, balises trop imbriquees).
    pub ignored_cues: usize,
}

/// Analyse un fichier SRT en memoire. Toute entree hostile produit une erreur typee ou un texte assaini.
pub fn parse_srt(bytes: &[u8]) -> Result<Vec<Cue>, SrtError> {
    parse_srt_report(bytes).map(|report| report.cues)
}

/// Comme [`parse_srt`], avec le nombre de cues ignorees. Une cue fautive n'est ignoree que s'il reste au moins une
/// cue valide ; sinon la premiere erreur rencontree est renvoyee.
pub fn parse_srt_report(bytes: &[u8]) -> Result<SrtReport, SrtError> {
    if bytes.is_empty() {
        return Err(SrtError::Empty);
    }
    let decoded = decode_text(bytes, MAX_SRT_BYTES).map_err(|TextError::TooLarge| SrtError::TooLarge)?;
    let normalized = normalize_newlines(&decoded);
    let mut cues = Vec::new();
    let mut block: Vec<&str> = Vec::new();
    let mut tag_count = 0usize;
    let mut processed_blocks = 0usize;
    let mut ignored_cues = 0usize;
    let mut first_error: Option<SrtError> = None;

    for line in normalized.split('\n') {
        if line.trim().is_empty() {
            if !block.is_empty() {
                if processed_blocks >= MAX_CUES {
                    return Err(SrtError::TooManyCues);
                }
                processed_blocks += 1;
                consume_block(&block, &mut cues, &mut tag_count, &mut ignored_cues, &mut first_error)?;
                block.clear();
            }
            continue;
        }
        if block.is_empty() && processed_blocks >= MAX_CUES {
            return Err(SrtError::TooManyCues);
        }
        if block.len() >= 2 + MAX_CUE_LINES || line.len() > MAX_RAW_LINE_BYTES {
            return Err(SrtError::CueTooLarge);
        }
        block.push(line);
    }
    if !block.is_empty() {
        if processed_blocks >= MAX_CUES {
            return Err(SrtError::TooManyCues);
        }
        consume_block(&block, &mut cues, &mut tag_count, &mut ignored_cues, &mut first_error)?;
    }
    if cues.is_empty() {
        if let Some(error) = first_error {
            return Err(error);
        }
        if normalized.chars().all(char::is_whitespace) {
            return Err(SrtError::Empty);
        }
        return Err(SrtError::InvalidCue);
    }
    Ok(SrtReport { cues, ignored_cues })
}

/// Analyse un bloc : une cue fautive (minutage, ordre, duree, balises trop imbriquees) est ignoree sans faire echouer
/// le fichier ; les plafonds globaux (taille, nombre de cues, balises) restent fatals et cumules sur tout le fichier.
fn consume_block(
    block: &[&str],
    cues: &mut Vec<Cue>,
    tag_count: &mut usize,
    ignored_cues: &mut usize,
    first_error: &mut Option<SrtError>,
) -> Result<(), SrtError> {
    match parse_block(block, tag_count) {
        Ok(cue) => cues.push(cue),
        Err(error) if is_ignorable(error) => {
            *ignored_cues += 1;
            first_error.get_or_insert(error);
        }
        Err(error) => return Err(error),
    }
    Ok(())
}

/// Erreurs propres a une cue : elles rendent la cue ignorable. Les plafonds globaux n'en font pas partie.
fn is_ignorable(error: SrtError) -> bool {
    matches!(
        error,
        SrtError::InvalidCue
            | SrtError::InvalidTimestamp
            | SrtError::NegativeTimestamp
            | SrtError::TimestampOutOfRange
            | SrtError::InvalidTimingOrder
            | SrtError::CueTooLong
            | SrtError::TagNestingTooDeep
    )
}

fn parse_block(lines: &[&str], tag_count: &mut usize) -> Result<Cue, SrtError> {
    let first = lines[0].trim();
    let (timing_line, text_start) = if !first.is_empty() && first.bytes().all(|byte| byte.is_ascii_digit()) {
        let timing = *lines.get(1).ok_or(SrtError::InvalidCue)?;
        (timing, 2)
    } else if first.contains("-->") {
        (lines[0], 1)
    } else {
        return ignored_after_counting(SrtError::InvalidCue, lines, tag_count);
    };
    let text_lines = &lines[text_start..];
    // Rien n'a encore ete compte dans ce bloc : toutes ses lignes comptent, y compris l'index et le minutage.
    let (start_ms, end_ms) = match parse_timing_line(timing_line) {
        Ok(timing) => timing,
        Err(error) => return ignored_after_counting(error, lines, tag_count),
    };
    if end_ms <= start_ms {
        return ignored_after_counting(SrtError::InvalidTimingOrder, lines, tag_count);
    }
    if end_ms - start_ms > MAX_CUE_DURATION_MS {
        return ignored_after_counting(SrtError::CueTooLong, lines, tag_count);
    }
    let mut cue_lines = Vec::new();
    let mut total_text_bytes = 0usize;
    for (index, raw) in text_lines.iter().enumerate() {
        if raw.len() > MAX_RAW_LINE_BYTES {
            return Err(SrtError::CueTooLarge);
        }
        let mut stop = 0usize;
        let line = match parse_text_line(raw, tag_count, &mut stop) {
            Ok(line) => line,
            Err(error @ SrtError::TagNestingTooDeep) => {
                // L'analyse s'est arretee au milieu de la ligne : le reste de la ligne et les suivantes comptent.
                let reste = std::iter::once(&raw[stop..]).chain(text_lines[index + 1..].iter().copied());
                count_tags(reste, tag_count)?;
                return Err(error);
            }
            Err(error) => return Err(error),
        };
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
    Ok(Cue { start_ms, end_ms, lines: cue_lines, alignment: None })
}

/// La cue est ignoree : les balises de ses lignes non analysees sont quand meme comptees, pour que le plafond de
/// balises reste cumule sur tout le fichier et qu'une cue ignoree n'en remette aucun a zero.
fn ignored_after_counting(error: SrtError, lines: &[&str], tag_count: &mut usize) -> Result<Cue, SrtError> {
    count_tags(lines.iter().copied(), tag_count)?;
    Err(error)
}

/// Compte au plus large les balises des lignes d'une cue ignoree (meme regle que `parse_text_line` : un `<` suivi
/// d'un `>` dans la ligne).
fn count_tags<'a>(lines: impl IntoIterator<Item = &'a str>, tag_count: &mut usize) -> Result<(), SrtError> {
    for line in lines {
        let mut rest = line;
        while let Some(open) = rest.find('<') {
            let after = &rest[open + 1..];
            let Some(close) = after.find('>') else {
                break;
            };
            *tag_count = tag_count.saturating_add(1);
            if *tag_count > MAX_TAGS_PER_FILE {
                return Err(SrtError::TooManyTags);
            }
            rest = &after[close + 1..];
        }
    }
    Ok(())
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

/// `stop` recoit la position ou l'analyse s'est arretee quand elle renvoie `TagNestingTooDeep`.
fn parse_text_line(line: &str, tag_count: &mut usize, stop: &mut usize) -> Result<CueLine, SrtError> {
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
                            // La balise fautive est deja comptee : reprendre apres elle, jamais sur elle.
                            *stop = end + 1;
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
        && last.color.is_none()
    {
        last.text.push_str(text);
        return;
    }
    spans.push(CueSpan { text: text.to_owned(), bold, italic, underline, color: None });
}
