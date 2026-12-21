//! Cible de fuzz pour l'analyseur tx3g (`mov_text`, MP4).

use utsushi_analyze::subtitles::cue::{MAX_CUE_DURATION_MS, MAX_CUE_LINES, MAX_CUE_TEXT_BYTES, MAX_TIME_MS};
use utsushi_analyze::subtitles::tx3g::parse_sample;
use utsushi_ipc::subtitle::revalider_texte_cue;

use crate::harness::Target;

pub const TX3G: Target = Target { name: "tx3g", seeds: tx3g_seeds, check: tx3g_check, skeleton: false };

fn tx3g_seeds() -> Vec<Vec<u8>> {
    vec![
        include_bytes!("../../../../fuzz/seeds/tx3g/st4-01-valid.bin").to_vec(),
        include_bytes!("../../../../fuzz/seeds/tx3g/st4-02-bom-utf8.bin").to_vec(),
        include_bytes!("../../../../fuzz/seeds/tx3g/st4-03-utf16le.bin").to_vec(),
        include_bytes!("../../../../fuzz/seeds/tx3g/04-windows1252.bin").to_vec(),
        include_bytes!("../../../../fuzz/seeds/tx3g/05-hostile-boxes.bin").to_vec(),
        include_bytes!("../../../../fuzz/seeds/tx3g/06-invalid-length.bin").to_vec(),
    ]
}

/// Une entree tx3g acceptee reste dans les bornes, sans controle ni texte non assaini.
pub fn tx3g_check(bytes: &[u8]) -> Result<(), String> {
    let Some(cue) = parse_sample(bytes, 0, 1_000) else { return Ok(()) };
    if cue.start_ms >= cue.end_ms || cue.end_ms > MAX_TIME_MS || cue.end_ms - cue.start_ms > MAX_CUE_DURATION_MS {
        return Err("minutage tx3g accepte hors bornes".to_owned());
    }
    if cue.lines.is_empty() || cue.lines.len() > MAX_CUE_LINES {
        return Err("lignes d'une cue tx3g acceptee hors bornes".to_owned());
    }
    let mut text_bytes = 0usize;
    for line in &cue.lines {
        if line.spans.is_empty() {
            return Err("ligne tx3g acceptee sans texte".to_owned());
        }
        let text = line.plain_text();
        if text.is_empty() {
            return Err("ligne tx3g acceptee vide".to_owned());
        }
        text_bytes += text.len();
        if revalider_texte_cue(&text) != text {
            return Err("texte tx3g accepte rejete par la revalidation IPC".to_owned());
        }
    }
    if text_bytes > MAX_CUE_TEXT_BYTES {
        return Err("texte d'une cue tx3g acceptee hors bornes".to_owned());
    }
    Ok(())
}
