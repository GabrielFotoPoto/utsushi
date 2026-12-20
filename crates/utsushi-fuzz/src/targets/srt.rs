//! Cible de fuzz pour l'analyseur SRT.

use utsushi_analyze::subtitles::srt::{
    MAX_CUE_DURATION_MS, MAX_CUE_LINES, MAX_CUE_TEXT_BYTES, MAX_CUES, MAX_TIME_MS, parse_srt,
};
use utsushi_ipc::subtitle::revalider_texte_cue;

use crate::harness::Target;

pub const SRT: Target = Target { name: "srt", seeds: srt_seeds, check: srt_check, skeleton: false };

fn srt_seeds() -> Vec<Vec<u8>> {
    vec![
        include_bytes!("../../../../fuzz/seeds/srt/01-valid.srt").to_vec(),
        include_bytes!("../../../../fuzz/seeds/srt/02-bom-utf8.srt").to_vec(),
        include_bytes!("../../../../fuzz/seeds/srt/03-utf16le.srt").to_vec(),
        include_bytes!("../../../../fuzz/seeds/srt/04-cp1252.srt").to_vec(),
        include_bytes!("../../../../fuzz/seeds/srt/05-hostile.srt").to_vec(),
        include_bytes!("../../../../fuzz/seeds/srt/06-utf16-invalide.srt").to_vec(),
    ]
}

/// Une entree SRT acceptee reste dans les bornes, sans controle, surcharge BiDi ni balise executable.
pub fn srt_check(bytes: &[u8]) -> Result<(), String> {
    let Ok(cues) = parse_srt(bytes) else { return Ok(()) };
    if cues.is_empty() || cues.len() > MAX_CUES {
        return Err("nombre de cues SRT accepte hors bornes".to_owned());
    }
    for cue in &cues {
        if cue.start_ms >= cue.end_ms || cue.end_ms > MAX_TIME_MS || cue.end_ms - cue.start_ms > MAX_CUE_DURATION_MS {
            return Err("minutage SRT accepte hors bornes".to_owned());
        }
        if cue.lines.is_empty() || cue.lines.len() > MAX_CUE_LINES {
            return Err("lignes d'une cue SRT acceptee hors bornes".to_owned());
        }
        let mut text_bytes = 0usize;
        for line in &cue.lines {
            if line.spans.is_empty() {
                return Err("ligne SRT acceptee sans texte".to_owned());
            }
            let text = line.plain_text();
            if text.is_empty() {
                return Err("ligne SRT acceptee vide".to_owned());
            }
            text_bytes += text.len();
            if revalider_texte_cue(&text) != text {
                return Err("texte SRT accepte rejete par la revalidation IPC".to_owned());
            }
        }
        if text_bytes > MAX_CUE_TEXT_BYTES {
            return Err("texte d'une cue SRT acceptee hors bornes".to_owned());
        }
    }
    Ok(())
}
