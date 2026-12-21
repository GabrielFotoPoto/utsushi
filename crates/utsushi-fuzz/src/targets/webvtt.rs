//! Cible de fuzz pour l'analyseur WebVTT (lot ST.2).

use utsushi_analyze::subtitles::webvtt::{
    MAX_CUE_DURATION_MS, MAX_CUE_LINES, MAX_CUE_TEXT_BYTES, MAX_CUES, MAX_TIME_MS, parse_webvtt,
};
use utsushi_ipc::subtitle::revalider_texte_cue;

use crate::harness::Target;

pub const WEBVTT: Target = Target { name: "webvtt", seeds: webvtt_seeds, check: webvtt_check, skeleton: false };

fn webvtt_seeds() -> Vec<Vec<u8>> {
    vec![
        include_bytes!("../../../../fuzz/seeds/webvtt/01-valid.vtt").to_vec(),
        include_bytes!("../../../../fuzz/seeds/webvtt/02-bom-utf8.vtt").to_vec(),
        include_bytes!("../../../../fuzz/seeds/webvtt/03-notes-styles-regions.vtt").to_vec(),
        include_bytes!("../../../../fuzz/seeds/webvtt/04-line-top.vtt").to_vec(),
        include_bytes!("../../../../fuzz/seeds/webvtt/05-tags-entities.vtt").to_vec(),
        include_bytes!("../../../../fuzz/seeds/webvtt/06-hostile.vtt").to_vec(),
    ]
}

/// Une entree WebVTT acceptee reste dans les bornes, sans controle, surcharge BiDi ni balise executable.
pub fn webvtt_check(bytes: &[u8]) -> Result<(), String> {
    let Ok(cues) = parse_webvtt(bytes) else { return Ok(()) };
    if cues.len() > MAX_CUES {
        return Err("nombre de cues WebVTT accepte hors bornes".to_owned());
    }
    for cue in &cues {
        if cue.start_ms >= cue.end_ms || cue.end_ms > MAX_TIME_MS || cue.end_ms - cue.start_ms > MAX_CUE_DURATION_MS {
            return Err("minutage WebVTT accepte hors bornes".to_owned());
        }
        if cue.lines.is_empty() || cue.lines.len() > MAX_CUE_LINES {
            return Err("lignes d'une cue WebVTT acceptee hors bornes".to_owned());
        }
        let mut text_bytes = 0usize;
        for line in &cue.lines {
            if line.spans.is_empty() {
                return Err("ligne WebVTT acceptee sans texte".to_owned());
            }
            let text = line.plain_text();
            if text.is_empty() {
                return Err("ligne WebVTT acceptee vide".to_owned());
            }
            text_bytes += text.len();
            if revalider_texte_cue(&text) != text {
                return Err("texte WebVTT accepte rejete par la revalidation IPC".to_owned());
            }
        }
        if text_bytes > MAX_CUE_TEXT_BYTES {
            return Err("texte d'une cue WebVTT acceptee hors bornes".to_owned());
        }
    }
    Ok(())
}
