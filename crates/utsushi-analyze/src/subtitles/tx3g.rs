//! Analyseur tx3g (`mov_text`, MP4) : echantillon texte borne, sans dependance ni affichage.
//!
//! Un echantillon tx3g commence par la longueur du texte sur 16 bits grand-boutiste, suivie du texte
//! (UTF-8 ou UTF-16 avec BOM) et de boites de style (`styl`, `hlit`, `krok`) ignorees. Le minutage vient
//! du conteneur (ST.8) ; un echantillon vide, invalide ou hors bornes est ignore sans empecher les suivants.

use super::cue::{
    Cue, CueLine, CueSpan, MAX_CUE_DURATION_MS, MAX_CUE_LINES, MAX_CUE_TEXT_BYTES, MAX_CUES, MAX_TIME_MS,
};

/// Taille maximale d'un echantillon tx3g (64 Kio, cadrage 4.3).
pub const MAX_TX3G_SAMPLE_BYTES: usize = 64 * 1024;

/// Un echantillon tx3g brut avec son minutage, tel que lu par le demultiplexeur MP4 (ST.8).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Tx3gSample<'a> {
    pub start_ms: u64,
    pub end_ms: u64,
    pub data: &'a [u8],
}

impl std::fmt::Debug for Tx3gSample<'_> {
    /// Sans le contenu de l'echantillon (texte venu du fichier, C29).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tx3gSample")
            .field("start_ms", &self.start_ms)
            .field("end_ms", &self.end_ms)
            .field("data_len", &self.data.len())
            .finish()
    }
}

/// Analyse un echantillon tx3g et rend sa cue, ou `None` s'il est vide, invalide ou hors bornes.
pub fn parse_sample(sample: &[u8], start_ms: u64, end_ms: u64) -> Option<Cue> {
    if sample.is_empty() || sample.len() > MAX_TX3G_SAMPLE_BYTES {
        return None;
    }
    if end_ms <= start_ms || end_ms > MAX_TIME_MS || end_ms - start_ms > MAX_CUE_DURATION_MS {
        return None;
    }
    if sample.len() < 2 {
        return None;
    }
    let text_len = usize::from(u16::from_be_bytes([sample[0], sample[1]]));
    if text_len == 0 {
        return None;
    }
    let end = 2usize.checked_add(text_len)?;
    if end > sample.len() {
        return None;
    }
    let text = decode_text(&sample[2..end])?;
    let lines = build_lines(&text)?;
    Some(Cue { start_ms, end_ms, lines, alignment: None })
}

/// Analyse une suite d'echantillons : un echantillon ignore n'empeche pas de lire les suivants.
pub fn parse_samples(samples: &[Tx3gSample<'_>]) -> Vec<Cue> {
    let mut cues = Vec::new();
    for sample in samples {
        if cues.len() >= MAX_CUES {
            break;
        }
        if let Some(cue) = parse_sample(sample.data, sample.start_ms, sample.end_ms) {
            cues.push(cue);
        }
    }
    cues
}

fn decode_text(bytes: &[u8]) -> Option<String> {
    if !valid_encoding(bytes) {
        return None;
    }
    super::text::decode_text(bytes, MAX_TX3G_SAMPLE_BYTES).ok()
}

fn valid_encoding(bytes: &[u8]) -> bool {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return valid_utf16(rest, true);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return valid_utf16(rest, false);
    }
    let rest = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    std::str::from_utf8(rest).is_ok()
}

fn valid_utf16(bytes: &[u8], little_endian: bool) -> bool {
    let (chunks, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return false;
    }
    char::decode_utf16(chunks.iter().map(|chunk| {
        if little_endian { u16::from_le_bytes([chunk[0], chunk[1]]) } else { u16::from_be_bytes([chunk[0], chunk[1]]) }
    }))
    .all(|decoded| decoded.is_ok())
}

fn build_lines(text: &str) -> Option<Vec<CueLine>> {
    let normalized = super::text::normalize_newlines(text);
    let mut lines = Vec::new();
    let mut text_bytes = 0usize;
    for raw in normalized.split('\n') {
        let clean = super::text::sanitize_segment(raw);
        if clean.is_empty() {
            continue;
        }
        if lines.len() >= MAX_CUE_LINES || text_bytes.saturating_add(clean.len()) > MAX_CUE_TEXT_BYTES {
            return None;
        }
        text_bytes += clean.len();
        lines.push(CueLine {
            spans: vec![CueSpan { text: clean, bold: false, italic: false, underline: false, color: None }],
        });
    }
    if lines.is_empty() { None } else { Some(lines) }
}
