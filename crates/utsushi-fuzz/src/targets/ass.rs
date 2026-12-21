//! Cible de fuzz pour l'analyseur ASS/SSA texte simple (lot ST.3).

use utsushi_analyze::subtitles::ass::{
    MAX_CUE_DURATION_MS, MAX_CUE_LINES, MAX_CUE_TEXT_BYTES, MAX_EVENTS, MAX_TIME_MS, parse_ass,
};
use utsushi_ipc::subtitle::revalider_texte_cue;

use crate::harness::Target;

pub const ASS: Target = Target { name: "ass", seeds: ass_seeds, check: ass_check, skeleton: false };

fn ass_seeds() -> Vec<Vec<u8>> {
    vec![
        include_bytes!("../../../../fuzz/seeds/ass/st3-an8-and-overrides.ass").to_vec(),
        b"[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\\p1}m 0 0 l 10 10{\\p0}OK\n".to_vec(),
        b"[Events]\nDialogue: -1,0:00:01.00,0:00:02.00,Inconnu,,0,0,0,,{\\c&HZZZZZZ&}Repli\n".to_vec(),
    ]
}

/// Une entree ASS acceptee reste dans les bornes, sans controle, surcharge BiDi ni balise executable.
pub fn ass_check(bytes: &[u8]) -> Result<(), String> {
    let Ok(cues) = parse_ass(bytes) else { return Ok(()) };
    if cues.len() > MAX_EVENTS {
        return Err("nombre de cues ASS accepte hors bornes".to_owned());
    }
    for cue in &cues {
        if cue.start_ms >= cue.end_ms || cue.end_ms > MAX_TIME_MS || cue.end_ms - cue.start_ms > MAX_CUE_DURATION_MS {
            return Err("minutage ASS accepte hors bornes".to_owned());
        }
        if cue.lines.is_empty() || cue.lines.len() > MAX_CUE_LINES {
            return Err("lignes d'une cue ASS acceptee hors bornes".to_owned());
        }
        let mut text_bytes = 0usize;
        for line in &cue.lines {
            if line.spans.is_empty() {
                return Err("ligne ASS acceptee sans texte".to_owned());
            }
            let text = line.plain_text();
            if text.is_empty() {
                return Err("ligne ASS acceptee vide".to_owned());
            }
            text_bytes += text.len();
            if revalider_texte_cue(&text) != text {
                return Err("texte ASS accepte rejete par la revalidation IPC".to_owned());
            }
        }
        if text_bytes > MAX_CUE_TEXT_BYTES {
            return Err("texte d'une cue ASS acceptee hors bornes".to_owned());
        }
    }
    Ok(())
}
