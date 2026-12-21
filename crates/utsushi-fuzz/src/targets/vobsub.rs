//! Cible de fuzz pour le decodeur VobSub (lot ST.6).

use utsushi_analyze::subtitles::image::ImageCue;
use utsushi_analyze::subtitles::vobsub::{
    MAX_IMAGE_CUES, MAX_LIVE_INDEXED_BYTES, MAX_TOTAL_EMITTED_BYTES, VobSubDecoder, parse_idx, parse_vobsub_pair,
};

use crate::harness::Target;

pub const VOBSUB: Target = Target { name: "vobsub", seeds: vobsub_seeds, check: vobsub_check, skeleton: false };

fn vobsub_seeds() -> Vec<Vec<u8>> {
    vec![
        include_bytes!("../../../../fuzz/seeds/vobsub/st6-01-ZZ-TEST-idx-sub-valid.bin").to_vec(),
        include_bytes!("../../../../fuzz/seeds/vobsub/st6-02-ZZ-TEST-mkv-spu-valid.spu").to_vec(),
        include_bytes!("../../../../fuzz/seeds/vobsub/st6-03-ZZ-TEST-cyclic-ctrl.spu").to_vec(),
        include_bytes!("../../../../fuzz/seeds/vobsub/st6-04-ZZ-TEST-hostile-rle.spu").to_vec(),
        include_bytes!("../../../../fuzz/seeds/vobsub/st6-05-ZZ-TEST-bad-coords-offsets.spu").to_vec(),
        include_bytes!("../../../../fuzz/seeds/vobsub/st6-06-ZZ-TEST-truncated-idx.idx").to_vec(),
        include_bytes!("../../../../fuzz/seeds/vobsub/st6-07-ZZ-TEST-same-filepos.bin").to_vec(),
    ]
}

fn cues_indexed_bytes(cues: &[ImageCue]) -> usize {
    let mut total = 0usize;
    for cue in cues {
        for img in &cue.images {
            total = total.saturating_add(img.pixels.len()).saturating_add(img.palette.len().saturating_mul(4));
        }
    }
    total
}

fn check_vobsub_cues(cues: &[ImageCue]) -> Result<(), String> {
    if cues.len() > MAX_IMAGE_CUES {
        return Err("nombre de cues VobSub accepte hors bornes".to_owned());
    }
    let mut total_indexed_bytes = 0usize;
    for cue in cues {
        cue.validate().map_err(|e| format!("invariant VobSub viole : {e}"))?;
        for img in &cue.images {
            for color in &img.palette {
                if color.r > color.a || color.g > color.a || color.b > color.a {
                    return Err("couleur de palette VobSub non premultipliee".to_owned());
                }
            }
            total_indexed_bytes = total_indexed_bytes
                .saturating_add(img.pixels.len())
                .saturating_add(img.palette.len().saturating_mul(4));
        }
    }
    if total_indexed_bytes > MAX_LIVE_INDEXED_BYTES {
        return Err("budget memoire cumule des cues VobSub depasse".to_owned());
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

    // 3. Analyse comme blocs SPU bruts MKV `S_VOBSUB` avec chemin fenetre (`drain_cues()`).
    const DEFAULT_CODEC_PRIVATE: &[u8] = b"size: 720x576\n";
    if let Ok(mut dec) = VobSubDecoder::from_codec_private(DEFAULT_CODEC_PRIVATE) {
        let mut total_emitted_cues = 0usize;
        let mut total_emitted_bytes = 0usize;

        // Soumet `bytes` puis une seconde tranche (ou le meme bloc) en exercant `drain_cues()`.
        let slices: [&[u8]; 2] = if bytes.len() >= 8 {
            let mid = bytes.len() / 2;
            [bytes, &bytes[mid..]]
        } else {
            [bytes, bytes]
        };

        for (i, slice) in slices.iter().enumerate() {
            let pts_ms = (i as u64 + 1) * 2_000;
            if dec.push_mkv_block(pts_ms, slice).is_ok() {
                if dec.live_indexed_bytes() > MAX_LIVE_INDEXED_BYTES {
                    return Err("live_indexed_bytes VobSub depasse apres push_mkv_block".to_owned());
                }
                if dec.total_emitted_bytes() > MAX_TOTAL_EMITTED_BYTES {
                    return Err("total_emitted_bytes VobSub depasse apres push_mkv_block".to_owned());
                }
                let drained = dec.drain_cues();
                check_vobsub_cues(&drained)?;
                total_emitted_cues = total_emitted_cues.saturating_add(drained.len());
                total_emitted_bytes = total_emitted_bytes.saturating_add(cues_indexed_bytes(&drained));
                if dec.live_indexed_bytes() > MAX_LIVE_INDEXED_BYTES {
                    return Err("live_indexed_bytes VobSub depasse apres drain_cues".to_owned());
                }
            }
        }

        let rest = dec.finish();
        check_vobsub_cues(&rest)?;
        total_emitted_cues = total_emitted_cues.saturating_add(rest.len());
        total_emitted_bytes = total_emitted_bytes.saturating_add(cues_indexed_bytes(&rest));

        if total_emitted_cues > MAX_IMAGE_CUES {
            return Err("nombre cumule de cues VobSub depasse MAX_IMAGE_CUES".to_owned());
        }
        if total_emitted_bytes > MAX_TOTAL_EMITTED_BYTES {
            return Err("volume cumule de cues VobSub depasse MAX_TOTAL_EMITTED_BYTES".to_owned());
        }
    }
    Ok(())
}
