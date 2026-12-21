//! Cible de fuzz pour le decodeur PGS (lot ST.5).

use utsushi_analyze::subtitles::image::ImageCue;
use utsushi_analyze::subtitles::pgs::{
    MAX_IMAGE_CUES, MAX_LIVE_INDEXED_BYTES, MAX_TOTAL_EMITTED_BYTES, PgsDecoder, parse_pgs_sup,
};

use crate::harness::Target;

pub const PGS: Target = Target { name: "pgs", seeds: pgs_seeds, check: pgs_check, skeleton: false };

fn pgs_seeds() -> Vec<Vec<u8>> {
    vec![
        include_bytes!("../../../../fuzz/seeds/pgs/st5-01-ZZ-TEST-two-epochs.sup").to_vec(),
        include_bytes!("../../../../fuzz/seeds/pgs/st5-02-ZZ-TEST-multi-object-crop.sup").to_vec(),
        include_bytes!("../../../../fuzz/seeds/pgs/st5-03-ZZ-TEST-hostile-dimensions.sup").to_vec(),
        include_bytes!("../../../../fuzz/seeds/pgs/st5-04-ZZ-TEST-hostile-rle.sup").to_vec(),
        include_bytes!("../../../../fuzz/seeds/pgs/st5-05-ZZ-TEST-invalid-palette.sup").to_vec(),
        include_bytes!("../../../../fuzz/seeds/pgs/st5-06-ZZ-TEST-truncated.sup").to_vec(),
    ]
}

fn check_pgs_cues(cues: &[ImageCue]) -> Result<(), String> {
    if cues.len() > MAX_IMAGE_CUES {
        return Err("nombre de cues PGS accepte hors bornes".to_owned());
    }
    let mut total_indexed_bytes = 0usize;
    for cue in cues {
        cue.validate().map_err(|e| format!("invariant PGS viole : {e}"))?;
        for img in &cue.images {
            total_indexed_bytes = total_indexed_bytes
                .saturating_add(img.pixels.len())
                .saturating_add(img.palette.len().saturating_mul(4));
        }
    }
    if total_indexed_bytes > MAX_LIVE_INDEXED_BYTES {
        return Err("budget memoire cumule des cues PGS depasse".to_owned());
    }
    Ok(())
}

/// Une entree PGS (`.sup` ou bloc MKV brut) ne panique jamais et toute cue acceptee respecte les bornes.
pub fn pgs_check(bytes: &[u8]) -> Result<(), String> {
    if let Ok(cues) = parse_pgs_sup(bytes) {
        check_pgs_cues(&cues)?;
    }
    let mut dec = PgsDecoder::new();
    if dec.push_mkv_block(1_000, bytes).is_ok() {
        if dec.total_emitted_bytes() > MAX_TOTAL_EMITTED_BYTES {
            return Err("plafond cumule global des cues PGS depasse".to_owned());
        }
        let cues = dec.finish();
        check_pgs_cues(&cues)?;
    }
    Ok(())
}
