//! Analyseur tx3g (`mov_text`, MP4) : echantillon texte borne, sans dependance ni affichage.
//!
//! Un echantillon tx3g commence par la longueur du texte sur 16 bits grand-boutiste, suivie du texte
//! (UTF-8 ou UTF-16 avec BOM) et de boites de style (`styl`, `hlit`, `krok`) ignorees. Le minutage vient
//! du conteneur (ST.8) ; un echantillon vide, invalide ou hors bornes est ignore sans empecher les suivants.

use super::srt::{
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
    Some(Cue { start_ms, end_ms, lines })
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
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return decode_utf16(rest, true);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return decode_utf16(rest, false);
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    std::str::from_utf8(bytes).ok().map(str::to_owned)
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> Option<String> {
    let (chunks, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    let mut out = String::new();
    for decoded in char::decode_utf16(chunks.iter().map(|chunk| {
        if little_endian { u16::from_le_bytes([chunk[0], chunk[1]]) } else { u16::from_be_bytes([chunk[0], chunk[1]]) }
    })) {
        out.push(decoded.ok()?);
    }
    Some(out)
}

fn build_lines(text: &str) -> Option<Vec<CueLine>> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines = Vec::new();
    let mut text_bytes = 0usize;
    for raw in normalized.split('\n') {
        let clean = sanitize_line(raw);
        if clean.is_empty() {
            continue;
        }
        if lines.len() >= MAX_CUE_LINES || text_bytes.saturating_add(clean.len()) > MAX_CUE_TEXT_BYTES {
            return None;
        }
        text_bytes += clean.len();
        lines.push(CueLine { spans: vec![CueSpan { text: clean, bold: false, italic: false, underline: false }] });
    }
    if lines.is_empty() { None } else { Some(lines) }
}

fn sanitize_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for c in line.chars() {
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
