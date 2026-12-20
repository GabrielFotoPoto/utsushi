//! Cible de fuzz pour le decodeur VobSub (lot ST.6).

use utsushi_analyze::subtitles::image::ImageCue;
use utsushi_analyze::subtitles::vobsub::{
    MAX_IMAGE_CUES, VobSubDecoder, parse_idx, parse_vobsub_pair, validate_image_cue,
};

use crate::harness::Target;

pub const VOBSUB: Target = Target { name: "vobsub", seeds: vobsub_seeds, check: vobsub_check, skeleton: false };

fn vobsub_seeds() -> Vec<Vec<u8>> {
    vec![
        include_bytes!("../../../../fuzz/seeds/vobsub/01-idx-sub-valid.bin").to_vec(),
        include_bytes!("../../../../fuzz/seeds/vobsub/02-mkv-spu-valid.spu").to_vec(),
        include_bytes!("../../../../fuzz/seeds/vobsub/03-cyclic-ctrl.spu").to_vec(),
        include_bytes!("../../../../fuzz/seeds/vobsub/04-hostile-rle.spu").to_vec(),
        include_bytes!("../../../../fuzz/seeds/vobsub/05-bad-coords-offsets.spu").to_vec(),
        include_bytes!("../../../../fuzz/seeds/vobsub/06-truncated-idx.idx").to_vec(),
    ]
}

fn check_vobsub_cues(cues: &[ImageCue]) -> Result<(), String> {
    if cues.len() > MAX_IMAGE_CUES {
        return Err("nombre de cues VobSub accepte hors bornes".to_owned());
    }
    for cue in cues {
        validate_image_cue(cue).map_err(|e| format!("invariant VobSub viole : {e}"))?;
    }
    Ok(())
}

/// Une entree VobSub (`.idx`, paire `.idx` + `.sub` ou bloc SPU MKV brut) ne panique jamais
/// et toute cue acceptee respecte les bornes de la section 4.3.
pub fn vobsub_check(bytes: &[u8]) -> Result<(), String> {
    // 1. Analyse comme `.idx` / `CodecPrivate`.
    let _ = parse_idx(bytes);

    // 2. Analyse comme paire `.idx` + `.sub` si un marqueur MPEG-2 PS `00 00 01 BA` est present.
    if let Some(pos) = bytes.windows(4).position(|w| w == [0x00, 0x00, 0x01, 0xBA])
        && let Ok(cues) = parse_vobsub_pair(&bytes[..pos], &bytes[pos..])
    {
        check_vobsub_cues(&cues)?;
    }

    // 3. Analyse comme bloc SPU brut MKV `S_VOBSUB` avec un `CodecPrivate` de reference.
    const DEFAULT_CODEC_PRIVATE: &[u8] = b"size: 720x576\n";
    if let Ok(mut dec) = VobSubDecoder::from_codec_private(DEFAULT_CODEC_PRIVATE)
        && dec.push_mkv_block(1_000, bytes).is_ok()
    {
        let cues = dec.finish();
        check_vobsub_cues(&cues)?;
    }
    Ok(())
}
