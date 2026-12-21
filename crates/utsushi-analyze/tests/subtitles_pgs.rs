//! Tests du decodeur PGS pur (lot ST.5).
//!
//! Toutes les donnees de ce fichier sont 100 % synthetiques (`ZZ-TEST-pgs`).

use utsushi_analyze::subtitles::image::{Rgba, SubtitleRect};
use utsushi_analyze::subtitles::pgs::{
    MAX_EPOCH_OBJECTS, MAX_EPOCH_PALETTES, MAX_IMAGE_CUES, MAX_IMAGE_DIM, MAX_IMAGE_PIXELS, MAX_LIVE_INDEXED_BYTES,
    MAX_PGS_BLOCK_BYTES, MAX_PGS_STREAM_BYTES, MAX_TOTAL_EMITTED_BYTES, PgsDecoder, PgsError, SEG_END, SEG_ODS,
    SEG_PCS, SEG_PDS, SEG_WDS, parse_pgs_sup, ycbcr_to_rgba_premultiplied,
};

/// Empaquete un segment au format `.sup` (`"PG"` + PTS 90 kHz + DTS 0 + type + len + payload).
fn sup_segment(pts_ms: u64, seg_type: u8, payload: &[u8]) -> Vec<u8> {
    let pts_90k = u32::try_from(pts_ms.saturating_mul(90)).expect("PTS 90 kHz dans u32");
    let len = u16::try_from(payload.len()).expect("taille segment dans u16");
    let mut out = Vec::with_capacity(13 + payload.len());
    out.extend_from_slice(b"PG");
    out.extend_from_slice(&pts_90k.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.push(seg_type);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// Empaquete un segment brut pour un bloc MKV `S_HDMV/PGS` (type + len + payload).
fn mkv_segment(seg_type: u8, payload: &[u8]) -> Vec<u8> {
    let len = u16::try_from(payload.len()).expect("taille segment dans u16");
    let mut out = Vec::with_capacity(3 + payload.len());
    out.push(seg_type);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

struct PcsObj {
    object_id: u16,
    window_id: u8,
    x: u16,
    y: u16,
    crop: Option<(u16, u16, u16, u16)>,
}

fn build_pcs(canvas_w: u16, canvas_h: u16, comp_num: u16, state: u8, palette_id: u8, objects: &[PcsObj]) -> Vec<u8> {
    let mut p = Vec::new();
    p.extend_from_slice(&canvas_w.to_be_bytes());
    p.extend_from_slice(&canvas_h.to_be_bytes());
    p.push(0x10); // frame rate
    p.extend_from_slice(&comp_num.to_be_bytes());
    p.push(state);
    p.push(0x00); // palette update flag
    p.push(palette_id);
    p.push(u8::try_from(objects.len()).expect("nb objets"));
    for obj in objects {
        p.extend_from_slice(&obj.object_id.to_be_bytes());
        p.push(obj.window_id);
        match obj.crop {
            None => {
                p.push(0x00);
                p.extend_from_slice(&obj.x.to_be_bytes());
                p.extend_from_slice(&obj.y.to_be_bytes());
            }
            Some((cx, cy, cw, ch)) => {
                p.push(0x40);
                p.extend_from_slice(&obj.x.to_be_bytes());
                p.extend_from_slice(&obj.y.to_be_bytes());
                p.extend_from_slice(&cx.to_be_bytes());
                p.extend_from_slice(&cy.to_be_bytes());
                p.extend_from_slice(&cw.to_be_bytes());
                p.extend_from_slice(&ch.to_be_bytes());
            }
        }
    }
    p
}

fn build_wds(windows: &[(u8, u16, u16, u16, u16)]) -> Vec<u8> {
    let mut p = Vec::with_capacity(1 + windows.len() * 9);
    p.push(u8::try_from(windows.len()).expect("nb fenetres"));
    for &(id, x, y, w, h) in windows {
        p.push(id);
        p.extend_from_slice(&x.to_be_bytes());
        p.extend_from_slice(&y.to_be_bytes());
        p.extend_from_slice(&w.to_be_bytes());
        p.extend_from_slice(&h.to_be_bytes());
    }
    p
}

fn build_pds(palette_id: u8, version: u8, entries: &[(u8, u8, u8, u8, u8)]) -> Vec<u8> {
    let mut p = Vec::with_capacity(2 + entries.len() * 5);
    p.push(palette_id);
    p.push(version);
    for &(id, y, cr, cb, a) in entries {
        p.extend_from_slice(&[id, y, cr, cb, a]);
    }
    p
}

/// Encode un rectangle uniforme de couleur `color` en RLE PGS (ligne par ligne avec EOL).
fn encode_rle_solid(width: u16, height: u16, color: u8) -> Vec<u8> {
    let mut out = Vec::new();
    for _ in 0..height {
        let mut remaining = usize::from(width);
        while remaining > 0 {
            let chunk = remaining.min(16_383);
            if color == 0 {
                if chunk <= 63 {
                    out.push(0x00);
                    out.push(chunk as u8);
                } else {
                    out.push(0x00);
                    out.push(0x40 | ((chunk >> 8) as u8));
                    out.push((chunk & 0xFF) as u8);
                }
            } else if chunk == 1 {
                out.push(color);
            } else if chunk <= 63 {
                out.push(0x00);
                out.push(0x80 | (chunk as u8));
                out.push(color);
            } else {
                out.push(0x00);
                out.push(0xC0 | ((chunk >> 8) as u8));
                out.push((chunk & 0xFF) as u8);
                out.push(color);
            }
            remaining -= chunk;
        }
        out.extend_from_slice(&[0x00, 0x00]); // EOL
    }
    out
}

fn build_ods_single(object_id: u16, version: u8, width: u16, height: u16, rle: &[u8]) -> Vec<u8> {
    let total_len = 4 + rle.len();
    let mut p = Vec::with_capacity(11 + rle.len());
    p.extend_from_slice(&object_id.to_be_bytes());
    p.push(version);
    p.push(0xC0); // first + last
    p.push(((total_len >> 16) & 0xFF) as u8);
    p.push(((total_len >> 8) & 0xFF) as u8);
    p.push((total_len & 0xFF) as u8);
    p.extend_from_slice(&width.to_be_bytes());
    p.extend_from_slice(&height.to_be_bytes());
    p.extend_from_slice(rle);
    p
}

fn build_ods_fragments(
    object_id: u16,
    version: u8,
    width: u16,
    height: u16,
    rle: &[u8],
    split_at: usize,
) -> (Vec<u8>, Vec<u8>) {
    let total_len = 4 + rle.len();
    let mut first = Vec::new();
    first.extend_from_slice(&object_id.to_be_bytes());
    first.push(version);
    first.push(0x80); // first
    first.push(((total_len >> 16) & 0xFF) as u8);
    first.push(((total_len >> 8) & 0xFF) as u8);
    first.push((total_len & 0xFF) as u8);
    first.extend_from_slice(&width.to_be_bytes());
    first.extend_from_slice(&height.to_be_bytes());
    first.extend_from_slice(&rle[..split_at]);

    let mut last = Vec::new();
    last.extend_from_slice(&object_id.to_be_bytes());
    last.push(version);
    last.push(0x40); // last
    last.extend_from_slice(&rle[split_at..]);
    (first, last)
}

/// Construit un flux synthetique valide `ZZ-TEST-pgs` a deux epoques (avec fragments ODS et effacements).
fn synthetic_two_epochs_sup() -> Vec<u8> {
    let mut stream = Vec::new();

    // Epoque 1 : t = 1000 ms .. 3500 ms, canevas 1920x1080, objet 0 en deux fragments (4x2 couleur 1)
    let rle1 = encode_rle_solid(4, 2, 1);
    let (ods1_a, ods1_b) = build_ods_fragments(0, 0, 4, 2, &rle1, rle1.len() / 2);
    stream.extend_from_slice(&sup_segment(
        1_000,
        SEG_PCS,
        &build_pcs(1920, 1080, 1, 0x80, 0, &[PcsObj { object_id: 0, window_id: 0, x: 100, y: 900, crop: None }]),
    ));
    stream.extend_from_slice(&sup_segment(1_000, SEG_WDS, &build_wds(&[(0, 100, 900, 4, 2)])));
    stream.extend_from_slice(&sup_segment(
        1_000,
        SEG_PDS,
        &build_pds(0, 0, &[(0, 16, 128, 128, 0), (1, 235, 128, 128, 255)]),
    ));
    stream.extend_from_slice(&sup_segment(1_000, SEG_ODS, &ods1_a));
    stream.extend_from_slice(&sup_segment(1_000, SEG_ODS, &ods1_b));
    stream.extend_from_slice(&sup_segment(1_000, SEG_END, &[]));

    // Effacement d'ecran a t = 3500 ms (PCS sans objet)
    stream.extend_from_slice(&sup_segment(3_500, SEG_PCS, &build_pcs(1920, 1080, 2, 0x00, 0, &[])));
    stream.extend_from_slice(&sup_segment(3_500, SEG_END, &[]));

    // Epoque 2 : t = 5000 ms .. 8000 ms, canevas 1920x1080, objet 1 (6x3 couleur 2)
    let rle2 = encode_rle_solid(6, 3, 2);
    stream.extend_from_slice(&sup_segment(
        5_000,
        SEG_PCS,
        &build_pcs(1920, 1080, 3, 0x80, 1, &[PcsObj { object_id: 1, window_id: 0, x: 200, y: 950, crop: None }]),
    ));
    stream.extend_from_slice(&sup_segment(5_000, SEG_WDS, &build_wds(&[(0, 200, 950, 6, 3)])));
    stream.extend_from_slice(&sup_segment(
        5_000,
        SEG_PDS,
        &build_pds(1, 0, &[(0, 16, 128, 128, 0), (2, 235, 128, 128, 128)]),
    ));
    stream.extend_from_slice(&sup_segment(5_000, SEG_ODS, &build_ods_single(1, 0, 6, 3, &rle2)));
    stream.extend_from_slice(&sup_segment(5_000, SEG_END, &[]));

    // Effacement d'ecran a t = 8000 ms
    stream.extend_from_slice(&sup_segment(8_000, SEG_PCS, &build_pcs(1920, 1080, 4, 0x00, 1, &[])));
    stream.extend_from_slice(&sup_segment(8_000, SEG_END, &[]));

    stream
}

// --- Critere 5.1 & 5.2 ---------------------------------------------------------------------------

#[test]
fn st5_1_et_5_2_given_flux_synthetique_deux_epoques_avec_fragments_et_effacement_then_deux_images_minutees() {
    let stream = synthetic_two_epochs_sup();
    let cues = parse_pgs_sup(&stream).expect("flux synthetique valide");

    assert_eq!(cues.len(), 2, "deux epoques doivent produire deux cues");

    let c1 = &cues[0];
    assert_eq!(c1.validate(), Ok(()));
    assert_eq!(c1.start_ms, 1_000);
    assert_eq!(c1.end_ms, 3_500);
    assert_eq!(c1.images.len(), 1);
    let img1 = &c1.images[0];
    assert_eq!(img1.rect, SubtitleRect { x: 100, y: 900, width: 4, height: 2 });
    assert_eq!((img1.canvas_width, img1.canvas_height), (1920, 1080));
    assert_eq!(img1.pixels, vec![1u8; 8]);
    assert_eq!(img1.palette[1], Rgba { r: 255, g: 255, b: 255, a: 255 });

    let c2 = &cues[1];
    assert_eq!(c2.validate(), Ok(()));
    assert_eq!(c2.start_ms, 5_000);
    assert_eq!(c2.end_ms, 8_000);
    assert_eq!(c2.images.len(), 1);
    let img2 = &c2.images[0];
    assert_eq!(img2.rect, SubtitleRect { x: 200, y: 950, width: 6, height: 3 });
    assert_eq!((img2.canvas_width, img2.canvas_height), (1920, 1080));
    assert_eq!(img2.pixels, vec![2u8; 18]);
    // Blanc demi-transparent (alpha=128) en RGBA premultiplie : 255 * 128 / 255 = 128
    assert_eq!(img2.palette[2], Rgba { r: 128, g: 128, b: 128, a: 128 });
}

#[test]
fn st5_2_given_affichage_sans_objet_then_ferme_image_precedente_meme_sans_clear_final() {
    let mut dec = PgsDecoder::new();
    let mut block1 = Vec::new();
    block1.extend_from_slice(&mkv_segment(
        SEG_PCS,
        &build_pcs(1280, 720, 1, 0x80, 0, &[PcsObj { object_id: 0, window_id: 0, x: 10, y: 20, crop: None }]),
    ));
    block1.extend_from_slice(&mkv_segment(SEG_WDS, &build_wds(&[(0, 10, 20, 2, 2)])));
    block1.extend_from_slice(&mkv_segment(SEG_PDS, &build_pds(0, 0, &[(1, 235, 128, 128, 255)])));
    block1.extend_from_slice(&mkv_segment(SEG_ODS, &build_ods_single(0, 0, 2, 2, &encode_rle_solid(2, 2, 1))));
    block1.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(2_000, &block1).expect("bloc 1 valide");

    let mut block2 = Vec::new();
    block2.extend_from_slice(&mkv_segment(SEG_PCS, &build_pcs(1280, 720, 2, 0x00, 0, &[])));
    block2.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(4_250, &block2).expect("bloc 2 effacement");

    let cues = dec.finish();
    assert_eq!(cues.len(), 1);
    assert_eq!(cues[0].start_ms, 2_000);
    assert_eq!(cues[0].end_ms, 4_250);
}

// --- Composition multi-objets et crop ------------------------------------------------------------

#[test]
fn given_composition_multi_objets_et_crop_when_decode_then_boite_englobante_composee() {
    let mut dec = PgsDecoder::new();
    // Objet 0 : 4x2 couleur 1, place en (10, 20)
    // Objet 1 : 4x4 couleur 2, croppe en (1, 1, 2, 2) et place en (16, 22)
    // Boite englobante attendue : x=10, y=20, w=8 (10..18), h=4 (20..24)
    let mut block = Vec::new();
    block.extend_from_slice(&mkv_segment(
        SEG_PCS,
        &build_pcs(
            1920,
            1080,
            1,
            0x80,
            0,
            &[
                PcsObj { object_id: 0, window_id: 0, x: 10, y: 20, crop: None },
                PcsObj { object_id: 1, window_id: 1, x: 16, y: 22, crop: Some((1, 1, 2, 2)) },
            ],
        ),
    ));
    block.extend_from_slice(&mkv_segment(SEG_WDS, &build_wds(&[(0, 10, 20, 4, 2), (1, 16, 22, 2, 2)])));
    block.extend_from_slice(&mkv_segment(
        SEG_PDS,
        &build_pds(0, 0, &[(0, 16, 128, 128, 0), (1, 235, 128, 128, 255), (2, 63, 240, 102, 255)]),
    ));
    block.extend_from_slice(&mkv_segment(SEG_ODS, &build_ods_single(0, 0, 4, 2, &encode_rle_solid(4, 2, 1))));
    block.extend_from_slice(&mkv_segment(SEG_ODS, &build_ods_single(1, 0, 4, 4, &encode_rle_solid(4, 4, 2))));
    block.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(1_000, &block).expect("multi-objets");

    let mut clear = Vec::new();
    clear.extend_from_slice(&mkv_segment(SEG_PCS, &build_pcs(1920, 1080, 2, 0x00, 0, &[])));
    clear.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(2_000, &clear).expect("clear");

    let cues = dec.finish();
    assert_eq!(cues.len(), 1);
    let c = &cues[0];
    assert_eq!(c.validate(), Ok(()));
    let img = &c.images[0];
    assert_eq!(img.rect, SubtitleRect { x: 10, y: 20, width: 8, height: 4 });
    assert_eq!(img.pixels.len(), 8 * 4);
    // Coin haut-gauche (objet 0) = index 1
    assert_eq!(img.pixels[0], 1);
    assert_eq!(img.pixels[3], 1);
    // Zone vide entre les deux objets = index 0 (transparent)
    assert_eq!(img.pixels[5], 0);
    // Coin bas-droit (objet 1 croppe en (6..8, 2..4) dans la boite) = index 2
    assert_eq!(img.pixels[2 * 8 + 6], 2);
    assert_eq!(img.pixels[3 * 8 + 7], 2);
}

// --- Critere 5.3 : entrees hostiles ecartees avant toute reservation, les suivants lus -----------

#[test]
fn st5_3_given_objet_65535x65535_then_ecarte_avant_reservation_et_suivant_lu() {
    let mut stream = Vec::new();
    // Display set 1 hostile : objet 65535 x 65535
    stream.extend_from_slice(&sup_segment(
        1_000,
        SEG_PCS,
        &build_pcs(1920, 1080, 1, 0x80, 0, &[PcsObj { object_id: 0, window_id: 0, x: 0, y: 0, crop: None }]),
    ));
    stream.extend_from_slice(&sup_segment(1_000, SEG_PDS, &build_pds(0, 0, &[(1, 235, 128, 128, 255)])));
    stream.extend_from_slice(&sup_segment(
        1_000,
        SEG_ODS,
        &build_ods_single(0, 0, 65_535, 65_535, &[0x01, 0x00, 0x00]),
    ));
    stream.extend_from_slice(&sup_segment(1_000, SEG_END, &[]));

    // Display set 2 valide a t=5000..7000
    stream.extend_from_slice(&sup_segment(
        5_000,
        SEG_PCS,
        &build_pcs(1920, 1080, 2, 0x80, 0, &[PcsObj { object_id: 1, window_id: 0, x: 50, y: 50, crop: None }]),
    ));
    stream.extend_from_slice(&sup_segment(5_000, SEG_WDS, &build_wds(&[(0, 50, 50, 2, 2)])));
    stream.extend_from_slice(&sup_segment(5_000, SEG_PDS, &build_pds(0, 0, &[(1, 235, 128, 128, 255)])));
    stream.extend_from_slice(&sup_segment(5_000, SEG_ODS, &build_ods_single(1, 0, 2, 2, &encode_rle_solid(2, 2, 1))));
    stream.extend_from_slice(&sup_segment(5_000, SEG_END, &[]));
    stream.extend_from_slice(&sup_segment(7_000, SEG_PCS, &build_pcs(1920, 1080, 3, 0x00, 0, &[])));
    stream.extend_from_slice(&sup_segment(7_000, SEG_END, &[]));

    let cues = parse_pgs_sup(&stream).expect("le flux suivant reste lisible");
    assert_eq!(cues.len(), 1);
    assert_eq!(cues[0].start_ms, 5_000);
    assert_eq!(cues[0].end_ms, 7_000);
}

#[test]
fn st5_3_given_rle_trop_long_ou_trop_court_then_ecarte_et_suivant_lu() {
    let mut dec = PgsDecoder::new();

    // Cas A : RLE produit 5 pixels sur une largeur de 4 (trop long)
    let mut bad_long = Vec::new();
    bad_long.extend_from_slice(&mkv_segment(
        SEG_PCS,
        &build_pcs(1920, 1080, 1, 0x80, 0, &[PcsObj { object_id: 0, window_id: 0, x: 0, y: 0, crop: None }]),
    ));
    bad_long.extend_from_slice(&mkv_segment(SEG_PDS, &build_pds(0, 0, &[(1, 235, 128, 128, 255)])));
    bad_long.extend_from_slice(&mkv_segment(SEG_ODS, &build_ods_single(0, 0, 4, 1, &[1, 1, 1, 1, 1, 0, 0])));
    bad_long.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(1_000, &bad_long).expect("ne panique pas");

    // Cas B : RLE produit 2 pixels sur une image 4x2 (trop court)
    let mut bad_short = Vec::new();
    bad_short.extend_from_slice(&mkv_segment(
        SEG_PCS,
        &build_pcs(1920, 1080, 2, 0x80, 0, &[PcsObj { object_id: 0, window_id: 0, x: 0, y: 0, crop: None }]),
    ));
    bad_short.extend_from_slice(&mkv_segment(SEG_PDS, &build_pds(0, 0, &[(1, 235, 128, 128, 255)])));
    bad_short.extend_from_slice(&mkv_segment(SEG_ODS, &build_ods_single(0, 0, 4, 2, &[1, 1, 0, 0])));
    bad_short.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(2_000, &bad_short).expect("ne panique pas");

    // Cas C : Display set valide
    let mut ok = Vec::new();
    ok.extend_from_slice(&mkv_segment(
        SEG_PCS,
        &build_pcs(1920, 1080, 3, 0x80, 0, &[PcsObj { object_id: 1, window_id: 0, x: 10, y: 10, crop: None }]),
    ));
    ok.extend_from_slice(&mkv_segment(SEG_WDS, &build_wds(&[(0, 10, 10, 2, 1)])));
    ok.extend_from_slice(&mkv_segment(SEG_PDS, &build_pds(0, 0, &[(1, 235, 128, 128, 255)])));
    ok.extend_from_slice(&mkv_segment(SEG_ODS, &build_ods_single(1, 0, 2, 1, &encode_rle_solid(2, 1, 1))));
    ok.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(3_000, &ok).expect("bloc valide");

    let mut clear = Vec::new();
    clear.extend_from_slice(&mkv_segment(SEG_PCS, &build_pcs(1920, 1080, 4, 0x00, 0, &[])));
    clear.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(4_000, &clear).expect("clear");

    assert_eq!(dec.discarded_display_sets(), 2);
    let cues = dec.finish();
    assert_eq!(cues.len(), 1);
    assert_eq!(cues[0].start_ms, 3_000);
    assert_eq!(cues[0].end_ms, 4_000);
}

#[test]
fn st5_3_given_fragments_ods_qui_se_chevauchent_then_ecarte_et_suivant_lu() {
    let mut dec = PgsDecoder::new();
    let rle = encode_rle_solid(4, 2, 1);
    // Deux fragments dont la somme depasse rle.len() (chevauchement / trop d'octets)
    let (frag1, mut frag2) = build_ods_fragments(0, 0, 4, 2, &rle, rle.len() / 2);
    frag2.extend_from_slice(&[1, 1, 1]); // 3 octets en trop

    let mut bad = Vec::new();
    bad.extend_from_slice(&mkv_segment(
        SEG_PCS,
        &build_pcs(1920, 1080, 1, 0x80, 0, &[PcsObj { object_id: 0, window_id: 0, x: 0, y: 0, crop: None }]),
    ));
    bad.extend_from_slice(&mkv_segment(SEG_PDS, &build_pds(0, 0, &[(1, 235, 128, 128, 255)])));
    bad.extend_from_slice(&mkv_segment(SEG_ODS, &frag1));
    bad.extend_from_slice(&mkv_segment(SEG_ODS, &frag2));
    bad.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(1_000, &bad).expect("ne panique pas");

    assert_eq!(dec.discarded_display_sets(), 1);
    assert!(dec.finish().is_empty());
}

#[test]
fn st5_3_given_index_palette_absent_then_ecarte_et_suivant_lu() {
    let mut dec = PgsDecoder::new();
    // Palette ne definit que l'index 1, mais l'objet utilise l'index 42
    let mut bad = Vec::new();
    bad.extend_from_slice(&mkv_segment(
        SEG_PCS,
        &build_pcs(1920, 1080, 1, 0x80, 0, &[PcsObj { object_id: 0, window_id: 0, x: 0, y: 0, crop: None }]),
    ));
    bad.extend_from_slice(&mkv_segment(SEG_PDS, &build_pds(0, 0, &[(1, 235, 128, 128, 255)])));
    bad.extend_from_slice(&mkv_segment(SEG_ODS, &build_ods_single(0, 0, 2, 2, &encode_rle_solid(2, 2, 42))));
    bad.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(1_000, &bad).expect("ne panique pas");

    assert_eq!(dec.discarded_display_sets(), 1);
    assert!(dec.finish().is_empty());
}

#[test]
fn st5_3_given_segment_longueur_depasse_flux_then_ecarte_sans_panique() {
    // En-tete `.sup` valide mais annoncant 500 octets alors que seuls 4 suivent
    let mut bad = Vec::new();
    bad.extend_from_slice(b"PG");
    bad.extend_from_slice(&90_000u32.to_be_bytes());
    bad.extend_from_slice(&0u32.to_be_bytes());
    bad.push(SEG_PCS);
    bad.extend_from_slice(&500u16.to_be_bytes());
    bad.extend_from_slice(&[0u8; 4]);

    let res = parse_pgs_sup(&bad);
    // Soit erreur typee TruncatedSegment soit flux vide sans panique, mais jamais de panique
    match res {
        Ok(cues) => assert!(cues.is_empty()),
        Err(PgsError::TruncatedSegment) => {}
        Err(other) => panic!("erreur inattendue : {other}"),
    }
}

#[test]
fn st5_3_given_aire_depasse_4_megapixels_ou_plus_de_2_fenetres_then_ecarte() {
    // 2500 x 2000 = 5_000_000 > MAX_IMAGE_PIXELS (4_000_000) alors que chaque cote <= 4096
    const { assert!(2500usize * 2000usize > MAX_IMAGE_PIXELS) };
    const { assert!(2500 <= MAX_IMAGE_DIM && 2000 <= MAX_IMAGE_DIM) };

    let mut dec = PgsDecoder::new();
    let mut bad_area = Vec::new();
    bad_area.extend_from_slice(&mkv_segment(
        SEG_PCS,
        &build_pcs(1920, 1080, 1, 0x80, 0, &[PcsObj { object_id: 0, window_id: 0, x: 0, y: 0, crop: None }]),
    ));
    bad_area.extend_from_slice(&mkv_segment(SEG_PDS, &build_pds(0, 0, &[(1, 235, 128, 128, 255)])));
    bad_area.extend_from_slice(&mkv_segment(SEG_ODS, &build_ods_single(0, 0, 2500, 2000, &[0x01, 0x00, 0x00])));
    bad_area.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(1_000, &bad_area).expect("ne panique pas");

    // 3 fenetres dans WDS (> MAX_WINDOWS = 2)
    let mut bad_win = Vec::new();
    bad_win.extend_from_slice(&mkv_segment(
        SEG_PCS,
        &build_pcs(1920, 1080, 2, 0x80, 0, &[PcsObj { object_id: 0, window_id: 0, x: 0, y: 0, crop: None }]),
    ));
    bad_win.extend_from_slice(&mkv_segment(
        SEG_WDS,
        &build_wds(&[(0, 0, 0, 10, 10), (1, 10, 0, 10, 10), (2, 20, 0, 10, 10)]),
    ));
    bad_win.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(2_000, &bad_win).expect("ne panique pas");

    assert_eq!(dec.discarded_display_sets(), 2);
    assert!(dec.finish().is_empty());
}

#[test]
fn st5_3_given_bloc_mkv_superieur_1_mio_then_refuse_block_too_large() {
    let mut dec = PgsDecoder::new();
    let huge = vec![0u8; MAX_PGS_BLOCK_BYTES + 1];
    assert_eq!(dec.push_mkv_block(1_000, &huge), Err(PgsError::BlockTooLarge));
}

// --- Critere 5.4 : conversion YCbCr BT.709 -> RGBA8 premultiplie ----------------------------------

#[test]
fn st5_4_given_couleurs_ycbcr_bt709_when_converties_then_rgba_premultiplie_exact() {
    // Blanc studio (Y=235, Cr=128, Cb=128, A=255) -> (255, 255, 255, 255)
    assert_eq!(ycbcr_to_rgba_premultiplied(235, 128, 128, 255), Rgba { r: 255, g: 255, b: 255, a: 255 });
    // Noir studio (Y=16, Cr=128, Cb=128, A=255) -> (0, 0, 0, 255)
    assert_eq!(ycbcr_to_rgba_premultiplied(16, 128, 128, 255), Rgba { r: 0, g: 0, b: 0, a: 255 });
    // Transparent total (A=0) -> toujours (0, 0, 0, 0)
    assert_eq!(ycbcr_to_rgba_premultiplied(235, 240, 240, 0), Rgba::default());
    // Rouge BT.709 studio (Y=63, Cr=240, Cb=102, A=255) -> proche de (255, 0, 0, 255)
    let red = ycbcr_to_rgba_premultiplied(63, 240, 102, 255);
    assert!(red.r >= 250 && red.g <= 5 && red.b <= 5 && red.a == 255, "rouge BT.709 inattendu : {red:?}");
    // Vert BT.709 studio (Y=173, Cr=26, Cb=42, A=255) -> proche de (0, 255, 0, 255)
    let green = ycbcr_to_rgba_premultiplied(173, 26, 42, 255);
    assert!(green.r <= 5 && green.g >= 250 && green.b <= 5 && green.a == 255, "vert BT.709 inattendu : {green:?}");
    // Bleu BT.709 studio (Y=32, Cr=118, Cb=240, A=255) -> proche de (0, 0, 255, 255)
    let blue = ycbcr_to_rgba_premultiplied(32, 118, 240, 255);
    assert!(blue.r <= 5 && blue.g <= 5 && blue.b >= 250 && blue.a == 255, "bleu BT.709 inattendu : {blue:?}");
    // Demi-opacite : invariant de premultiplication r,g,b <= a
    for a in [0u8, 1, 64, 128, 200, 255] {
        let px = ycbcr_to_rgba_premultiplied(235, 240, 240, a);
        assert!(px.r <= px.a && px.g <= px.a && px.b <= px.a, "premultiplication violee : {px:?}");
    }
}

// --- Cas limites supplementaires : plafonds, RLE long, palette invalide, tronques ----------------

#[test]
fn given_trop_d_objets_dans_pcs_then_display_set_ecarte() {
    let mut dec = PgsDecoder::new();
    let objs: Vec<PcsObj> = (0..9).map(|i| PcsObj { object_id: i, window_id: 0, x: i * 2, y: 0, crop: None }).collect();
    let mut block = Vec::new();
    block.extend_from_slice(&mkv_segment(SEG_PCS, &build_pcs(1920, 1080, 1, 0x80, 0, &objs)));
    block.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(1_000, &block).expect("ne panique pas");
    assert_eq!(dec.discarded_display_sets(), 1);
    assert!(dec.finish().is_empty());
}

#[test]
fn given_pds_mal_alignee_ou_palette_id_absent_then_ecarte() {
    let mut dec = PgsDecoder::new();

    // PDS avec 4 octets (2 + 2 : pas un multiple de 5)
    let mut bad_pds = Vec::new();
    bad_pds.extend_from_slice(&mkv_segment(
        SEG_PCS,
        &build_pcs(1920, 1080, 1, 0x80, 0, &[PcsObj { object_id: 0, window_id: 0, x: 0, y: 0, crop: None }]),
    ));
    bad_pds.extend_from_slice(&mkv_segment(SEG_PDS, &[0, 0, 1, 235]));
    bad_pds.extend_from_slice(&mkv_segment(SEG_ODS, &build_ods_single(0, 0, 2, 2, &encode_rle_solid(2, 2, 1))));
    bad_pds.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(1_000, &bad_pds).expect("ne panique pas");

    // PCS demandant palette_id = 7 jamais definie
    let mut missing_pal = Vec::new();
    missing_pal.extend_from_slice(&mkv_segment(
        SEG_PCS,
        &build_pcs(1920, 1080, 2, 0x80, 7, &[PcsObj { object_id: 0, window_id: 0, x: 0, y: 0, crop: None }]),
    ));
    missing_pal.extend_from_slice(&mkv_segment(SEG_PDS, &build_pds(0, 0, &[(1, 235, 128, 128, 255)])));
    missing_pal.extend_from_slice(&mkv_segment(SEG_ODS, &build_ods_single(0, 0, 2, 2, &encode_rle_solid(2, 2, 1))));
    missing_pal.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(2_000, &missing_pal).expect("ne panique pas");

    assert_eq!(dec.discarded_display_sets(), 2);
    assert!(dec.finish().is_empty());
}

#[test]
fn given_rle_runs_longs_et_index_transparents_implicites_0_et_255_then_decode_valide() {
    // 100 pixels par ligne -> force l'encodage RLE 14 bits (flags 0x40 et 0xC0)
    let mut rle = Vec::new();
    // Ligne 0 : 70 pixels couleur 0 (0x00, 0x40, 70) + 30 pixels couleur 255 (0x00, 0x80|30, 255) + EOL
    rle.extend_from_slice(&[0x00, 0x40, 70, 0x00, 0x80 | 30, 255, 0x00, 0x00]);
    // Ligne 1 : 100 pixels couleur 1 (0x00, 0xC0, 100, 1) + EOL
    rle.extend_from_slice(&[0x00, 0xC0, 100, 1, 0x00, 0x00]);

    let mut dec = PgsDecoder::new();
    let mut block = Vec::new();
    block.extend_from_slice(&mkv_segment(
        SEG_PCS,
        &build_pcs(1920, 1080, 1, 0x80, 0, &[PcsObj { object_id: 0, window_id: 0, x: 0, y: 0, crop: None }]),
    ));
    // PDS ne definit que l'index 1 : 0 et 255 sont transparents par defaut (spec HDMV Blu-ray)
    block.extend_from_slice(&mkv_segment(SEG_PDS, &build_pds(0, 0, &[(1, 235, 128, 128, 255)])));
    block.extend_from_slice(&mkv_segment(SEG_ODS, &build_ods_single(0, 0, 100, 2, &rle)));
    block.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(1_000, &block).expect("RLE long valide");

    let mut clear = Vec::new();
    clear.extend_from_slice(&mkv_segment(SEG_PCS, &build_pcs(1920, 1080, 2, 0x00, 0, &[])));
    clear.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(2_000, &clear).expect("clear");

    let cues = dec.finish();
    assert_eq!(cues.len(), 1);
    assert_eq!(cues[0].validate(), Ok(()));
    let img = &cues[0].images[0];
    assert_eq!(img.pixels.len(), 200);
    assert_eq!(img.pixels[0], 0);
    assert_eq!(img.pixels[70], 255);
    assert_eq!(img.pixels[100], 1);
    assert_eq!(img.palette[0], Rgba::default());
    assert_eq!(img.palette[255], Rgba::default());
    assert_eq!(img.palette[1], Rgba { r: 255, g: 255, b: 255, a: 255 });
}

#[test]
fn given_entete_sup_invalide_ou_tronque_then_erreur_typee_sans_fuite() {
    assert_eq!(parse_pgs_sup(b"NOT_A_PG_STREAM_12345"), Err(PgsError::InvalidHeader));
    assert_eq!(parse_pgs_sup(b"PG\x00\x01"), Err(PgsError::TruncatedSegment));
    assert_eq!(parse_pgs_sup(b""), Ok(Vec::new()));
    let msg = PgsError::InvalidHeader.to_string();
    assert!(!msg.contains("NOT_A_PG_STREAM"));
}

// --- Budget memoire 32 Mio, ODS sans pre-reservation, atomicite et plafonds ----------------------

#[test]
fn given_ods_11_octets_annoncant_1_mio_sans_donnees_then_ecarte_sans_reservation_ni_panique() {
    let mut dec = PgsDecoder::new();
    // ODS premier fragment de 11 octets annoncant data_len = MAX_PGS_BLOCK_BYTES (1 Mio) avec 0 octet RLE.
    let mut fake_ods = Vec::with_capacity(11);
    fake_ods.extend_from_slice(&0u16.to_be_bytes());
    fake_ods.push(0); // version
    fake_ods.push(0x80); // first (pas last)
    let len = MAX_PGS_BLOCK_BYTES;
    fake_ods.push(((len >> 16) & 0xFF) as u8);
    fake_ods.push(((len >> 8) & 0xFF) as u8);
    fake_ods.push((len & 0xFF) as u8);
    fake_ods.extend_from_slice(&2u16.to_be_bytes());
    fake_ods.extend_from_slice(&2u16.to_be_bytes());
    assert_eq!(fake_ods.len(), 11);

    // Un second ODS dans le meme display set annoncant aussi 1 Mio doit faire depasser la somme 1 Mio.
    let mut fake_ods_2 = fake_ods.clone();
    fake_ods_2[1] = 1; // object_id = 1

    let mut block = Vec::new();
    block.extend_from_slice(&mkv_segment(SEG_PCS, &build_pcs(1920, 1080, 1, 0x80, 0, &[])));
    block.extend_from_slice(&mkv_segment(SEG_ODS, &fake_ods));
    block.extend_from_slice(&mkv_segment(SEG_ODS, &fake_ods_2));
    block.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(1_000, &block).expect("ne panique pas");

    assert_eq!(dec.discarded_display_sets(), 1);
    assert_eq!(dec.live_indexed_bytes(), 0);
    assert!(dec.finish().is_empty());
}

#[test]
fn given_beaucoup_d_objets_4_mpx_when_decodes_then_plafonne_a_32_mio_vivants() {
    // Chaque objet fait 2000 x 2000 = 4_000_000 octets (4 Mpx).
    // 8 objets = 32_000_000 octets <= 32 Mio (33_554_432) ; le 9e (36_000_000) doit etre ecarte.
    let rle_4mpx = encode_rle_solid(2000, 2000, 1);
    assert!(rle_4mpx.len() < 32_000, "RLE d'un rectangle uniforme tres compact");

    let mut dec = PgsDecoder::new();
    for obj_id in 0u16..12 {
        let state = if obj_id == 0 { 0x80 } else { 0x00 };
        let mut block = Vec::new();
        block.extend_from_slice(&mkv_segment(SEG_PCS, &build_pcs(2000, 2000, obj_id + 1, state, 0, &[])));
        if obj_id == 0 {
            block.extend_from_slice(&mkv_segment(SEG_PDS, &build_pds(0, 0, &[(1, 235, 128, 128, 255)])));
        }
        block.extend_from_slice(&mkv_segment(SEG_ODS, &build_ods_single(obj_id, 0, 2000, 2000, &rle_4mpx)));
        block.extend_from_slice(&mkv_segment(SEG_END, &[]));
        dec.push_mkv_block(u64::from(obj_id + 1) * 1_000, &block).expect("ne panique pas");
        assert!(
            dec.live_indexed_bytes() <= MAX_LIVE_INDEXED_BYTES,
            "budget 32 Mio depasse a obj_id={obj_id} : {}",
            dec.live_indexed_bytes()
        );
    }

    assert_eq!(dec.live_indexed_bytes(), 8 * 4_000_000 + 256 * 4);
    assert_eq!(dec.budget_discarded_display_sets(), 4);
    assert_eq!(dec.discarded_display_sets(), 4);
}

#[test]
fn given_450_cues_de_100_ko_when_videes_au_fil_de_l_eau_par_drain_cues_then_aucune_cue_perdue() {
    // 450 cues de 500 x 200 = 100 000 octets chacune (~45 Mo > 32 Mio).
    // En vidant regulierement via drain_cues(), le budget vivant reste bien sous 32 Mio et 0 cue est perdue.
    let rle_100k = encode_rle_solid(500, 200, 1);
    let mut dec = PgsDecoder::new();
    let mut total_cues = 0usize;

    let mut init = Vec::new();
    init.extend_from_slice(&mkv_segment(
        SEG_PCS,
        &build_pcs(1920, 1080, 1, 0x80, 0, &[PcsObj { object_id: 0, window_id: 0, x: 0, y: 0, crop: None }]),
    ));
    init.extend_from_slice(&mkv_segment(SEG_PDS, &build_pds(0, 0, &[(1, 235, 128, 128, 255)])));
    init.extend_from_slice(&mkv_segment(SEG_ODS, &build_ods_single(0, 0, 500, 200, &rle_100k)));
    init.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(1_000, &init).expect("init");

    let mut reuse = Vec::new();
    reuse.extend_from_slice(&mkv_segment(
        SEG_PCS,
        &build_pcs(1920, 1080, 2, 0x00, 0, &[PcsObj { object_id: 0, window_id: 0, x: 0, y: 0, crop: None }]),
    ));
    reuse.extend_from_slice(&mkv_segment(SEG_END, &[]));

    for i in 1u64..450 {
        dec.push_mkv_block(1_000 + i * 100, &reuse).expect("cue valide");
        assert!(dec.live_indexed_bytes() <= MAX_LIVE_INDEXED_BYTES);
        if i % 20 == 0 {
            let drained = dec.drain_cues();
            assert!(!drained.is_empty());
            total_cues += drained.len();
        }
    }

    let mut clear = Vec::new();
    clear.extend_from_slice(&mkv_segment(SEG_PCS, &build_pcs(1920, 1080, 3, 0x00, 0, &[])));
    clear.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(1_000 + 450 * 100, &clear).expect("clear");

    assert_eq!(dec.budget_discarded_display_sets(), 0, "aucune cue ne doit etre perdue avec drain_cues()");
    assert_eq!(dec.discarded_display_sets(), 0);
    total_cues += dec.finish().len();
    assert_eq!(total_cues, 450);
}

#[test]
fn given_beaucoup_de_cues_4_mpx_when_rendues_then_plafonne_a_32_mio_et_cues_precedentes_conservees() {
    // Un objet 2000x2000 = 4_000_000 octets dans l'epoque + des cues 2000x2000 = 4_000_000 octets chacune.
    // L'epoque garde 4_000_000 octets, donc au plus 7 cues (28_000_000) peuvent coexister avec l'objet (total 32_000_000 <= 32 Mio).
    let rle_4mpx = encode_rle_solid(2000, 2000, 1);
    let mut dec = PgsDecoder::new();

    // Epoque initiale definissant objet 0 (4 Mpx) + premiere cue a t=1000.
    let mut first = Vec::new();
    first.extend_from_slice(&mkv_segment(
        SEG_PCS,
        &build_pcs(2000, 2000, 1, 0x80, 0, &[PcsObj { object_id: 0, window_id: 0, x: 0, y: 0, crop: None }]),
    ));
    first.extend_from_slice(&mkv_segment(SEG_PDS, &build_pds(0, 0, &[(1, 235, 128, 128, 255)])));
    first.extend_from_slice(&mkv_segment(SEG_ODS, &build_ods_single(0, 0, 2000, 2000, &rle_4mpx)));
    first.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(1_000, &first).expect("premiere cue");

    // 10 cues supplementaires reemployant objet 0 (chacune ferme la precedente et en ouvre une nouvelle).
    for i in 1u64..=10 {
        let mut next = Vec::new();
        next.extend_from_slice(&mkv_segment(
            SEG_PCS,
            &build_pcs(
                2000,
                2000,
                (i + 1) as u16,
                0x00,
                0,
                &[PcsObj { object_id: 0, window_id: 0, x: 0, y: 0, crop: None }],
            ),
        ));
        next.extend_from_slice(&mkv_segment(SEG_END, &[]));
        dec.push_mkv_block((i + 1) * 1_000, &next).expect("ne panique pas");
        assert!(
            dec.live_indexed_bytes() <= MAX_LIVE_INDEXED_BYTES,
            "budget 32 Mio depasse a i={i} : {}",
            dec.live_indexed_bytes()
        );
    }

    // Effacement final pour fermer la derniere cue ouverte.
    let mut clear = Vec::new();
    clear.extend_from_slice(&mkv_segment(SEG_PCS, &build_pcs(2000, 2000, 99, 0x00, 0, &[])));
    clear.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(20_000, &clear).expect("clear");

    assert!(dec.budget_discarded_display_sets() > 0, "les cues au-dela de 32 Mio doivent etre ecartees");
    let cues = dec.finish();
    assert_eq!(
        cues.len(),
        7,
        "les 7 cues valides precedentes (28 Mpx + 4 Mpx objet <= 32 Mio) doivent etre conservees"
    );
    let total_cue_bytes: usize = cues.iter().flat_map(|c| &c.images).map(|img| img.pixels.len()).sum();
    assert!(total_cue_bytes <= MAX_LIVE_INDEXED_BYTES);
}

#[test]
fn given_plus_de_50_000_cues_1x1_when_decodees_then_garde_50_000_premieres_et_compte_le_reste() {
    let mut dec = PgsDecoder::new();
    let rle_1x1 = encode_rle_solid(1, 1, 1);

    // Epoque initiale : objet 0 de 1x1 pixel (1 octet/cue -> 50 000 octets << 32 Mio).
    let mut init = Vec::new();
    init.extend_from_slice(&mkv_segment(
        SEG_PCS,
        &build_pcs(1920, 1080, 1, 0x80, 0, &[PcsObj { object_id: 0, window_id: 0, x: 0, y: 0, crop: None }]),
    ));
    init.extend_from_slice(&mkv_segment(SEG_PDS, &build_pds(0, 0, &[(1, 235, 128, 128, 255)])));
    init.extend_from_slice(&mkv_segment(SEG_ODS, &build_ods_single(0, 0, 1, 1, &rle_1x1)));
    init.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(1_000, &init).expect("init");

    let pcs_reuse = build_pcs(1920, 1080, 2, 0x00, 0, &[PcsObj { object_id: 0, window_id: 0, x: 0, y: 0, crop: None }]);
    let mut reuse_block = Vec::new();
    reuse_block.extend_from_slice(&mkv_segment(SEG_PCS, &pcs_reuse));
    reuse_block.extend_from_slice(&mkv_segment(SEG_END, &[]));

    // Total : 1 (init) + (MAX_IMAGE_CUES + 4) = 50 005 cues soumises (5 en trop).
    let extra = 5usize;
    for i in 1..(MAX_IMAGE_CUES + extra) {
        dec.push_mkv_block(1_000 + (i as u64) * 10, &reuse_block).expect("ne perd jamais les cues precedentes");
    }

    let mut clear = Vec::new();
    clear.extend_from_slice(&mkv_segment(SEG_PCS, &build_pcs(1920, 1080, 3, 0x00, 0, &[])));
    clear.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(1_000 + ((MAX_IMAGE_CUES + extra) as u64) * 10, &clear).expect("clear");

    assert_eq!(dec.dropped_cues(), extra as u64);
    assert_eq!(dec.budget_discarded_display_sets(), 0);
    let cues = dec.finish();
    assert_eq!(cues.len(), MAX_IMAGE_CUES);
    assert_eq!(cues[0].start_ms, 1_000);
    assert_eq!(cues[0].end_ms, 1_010);
}

#[test]
fn given_flux_sup_superieur_64_mio_then_refuse_stream_too_large() {
    let huge = vec![0u8; MAX_PGS_STREAM_BYTES + 1];
    assert_eq!(parse_pgs_sup(&huge), Err(PgsError::StreamTooLarge));
}

#[test]
fn given_plus_de_max_epoch_objects_then_rejet_atomique_sans_muter_l_epoque() {
    let mut dec = PgsDecoder::new();
    let rle_1x1 = encode_rle_solid(1, 1, 1);

    // Remplir exactement MAX_EPOCH_OBJECTS (64) objets dans l'epoque avec palette 0.
    for id in 0..MAX_EPOCH_OBJECTS {
        let state = if id == 0 { 0x80 } else { 0x00 };
        let mut block = Vec::new();
        block.extend_from_slice(&mkv_segment(SEG_PCS, &build_pcs(1920, 1080, (id + 1) as u16, state, 0, &[])));
        if id == 0 {
            block.extend_from_slice(&mkv_segment(SEG_PDS, &build_pds(0, 0, &[(1, 235, 128, 128, 255)])));
        }
        block.extend_from_slice(&mkv_segment(SEG_ODS, &build_ods_single(id as u16, 0, 1, 1, &rle_1x1)));
        block.extend_from_slice(&mkv_segment(SEG_END, &[]));
        dec.push_mkv_block(((id + 1) as u64) * 100, &block).expect("objet dans le plafond");
    }
    assert_eq!(dec.discarded_display_sets(), 0);

    // Display set qui ajoute une 2e palette (palette 1) ET un 65e objet (depasse MAX_EPOCH_OBJECTS).
    // Par atomicite, la palette 1 ne doit PAS etre ajoutee a l'epoque !
    let mut overflow = Vec::new();
    overflow.extend_from_slice(&mkv_segment(SEG_PCS, &build_pcs(1920, 1080, 100, 0x00, 1, &[])));
    overflow.extend_from_slice(&mkv_segment(SEG_PDS, &build_pds(1, 0, &[(1, 235, 128, 128, 255)])));
    overflow.extend_from_slice(&mkv_segment(SEG_ODS, &build_ods_single(MAX_EPOCH_OBJECTS as u16, 0, 1, 1, &rle_1x1)));
    overflow.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(10_000, &overflow).expect("ne panique pas");
    assert_eq!(dec.discarded_display_sets(), 1);

    // Verifier l'atomicite : palette 1 ne doit PAS exister dans l'epoque.
    let mut check_pal1 = Vec::new();
    check_pal1.extend_from_slice(&mkv_segment(
        SEG_PCS,
        &build_pcs(1920, 1080, 101, 0x00, 1, &[PcsObj { object_id: 0, window_id: 0, x: 0, y: 0, crop: None }]),
    ));
    check_pal1.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(11_000, &check_pal1).expect("ne panique pas");
    assert_eq!(dec.discarded_display_sets(), 2, "palette 1 ne devait pas avoir ete ecrite dans l'epoque");

    // Verifier que palette 0 et objet 0 sont toujours intacts.
    let mut check_ok = Vec::new();
    check_ok.extend_from_slice(&mkv_segment(
        SEG_PCS,
        &build_pcs(1920, 1080, 102, 0x00, 0, &[PcsObj { object_id: 0, window_id: 0, x: 0, y: 0, crop: None }]),
    ));
    check_ok.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(12_000, &check_ok).expect("cue valide");
    let mut clear = Vec::new();
    clear.extend_from_slice(&mkv_segment(SEG_PCS, &build_pcs(1920, 1080, 103, 0x00, 0, &[])));
    clear.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(13_000, &clear).expect("clear");

    let cues = dec.finish();
    assert_eq!(cues.len(), 1);
    assert_eq!((cues[0].start_ms, cues[0].end_ms), (12_000, 13_000));
}

#[test]
fn given_plus_de_max_epoch_palettes_then_rejet_atomique_sans_muter_l_epoque() {
    let mut dec = PgsDecoder::new();
    let rle_1x1 = encode_rle_solid(1, 1, 1);

    // Remplir exactement MAX_EPOCH_PALETTES (8) palettes dans l'epoque avec objet 0.
    for pal_id in 0..MAX_EPOCH_PALETTES {
        let state = if pal_id == 0 { 0x80 } else { 0x00 };
        let mut block = Vec::new();
        block.extend_from_slice(&mkv_segment(SEG_PCS, &build_pcs(1920, 1080, (pal_id + 1) as u16, state, 0, &[])));
        block.extend_from_slice(&mkv_segment(SEG_PDS, &build_pds(pal_id as u8, 0, &[(1, 235, 128, 128, 255)])));
        if pal_id == 0 {
            block.extend_from_slice(&mkv_segment(SEG_ODS, &build_ods_single(0, 0, 1, 1, &rle_1x1)));
        }
        block.extend_from_slice(&mkv_segment(SEG_END, &[]));
        dec.push_mkv_block(((pal_id + 1) as u64) * 100, &block).expect("palette dans le plafond");
    }
    assert_eq!(dec.discarded_display_sets(), 0);

    // 9e palette + fenetre 0 : doit etre rejete atomiquement (la fenetre 0 ne doit pas etre ajoutee).
    let mut overflow = Vec::new();
    overflow.extend_from_slice(&mkv_segment(SEG_PCS, &build_pcs(1920, 1080, 50, 0x00, 0, &[])));
    overflow.extend_from_slice(&mkv_segment(SEG_WDS, &build_wds(&[(0, 0, 0, 10, 10)])));
    overflow
        .extend_from_slice(&mkv_segment(SEG_PDS, &build_pds(MAX_EPOCH_PALETTES as u8, 0, &[(1, 235, 128, 128, 255)])));
    overflow.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(5_000, &overflow).expect("ne panique pas");
    assert_eq!(dec.discarded_display_sets(), 1);

    // Si fenetre 0 avait ete ajoutee, window_id = 1 serait refusee ; comme l'epoque n'a aucune fenetre,
    // la composition avec window_id = 1 et palette 0 reussit toujours.
    let mut check_ok = Vec::new();
    check_ok.extend_from_slice(&mkv_segment(
        SEG_PCS,
        &build_pcs(1920, 1080, 51, 0x00, 0, &[PcsObj { object_id: 0, window_id: 1, x: 0, y: 0, crop: None }]),
    ));
    check_ok.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(6_000, &check_ok).expect("cue valide");
    let mut clear = Vec::new();
    clear.extend_from_slice(&mkv_segment(SEG_PCS, &build_pcs(1920, 1080, 52, 0x00, 0, &[])));
    clear.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(7_000, &clear).expect("clear");

    let cues = dec.finish();
    assert_eq!(cues.len(), 1);
    assert_eq!((cues[0].start_ms, cues[0].end_ms), (6_000, 7_000));
}

// =================================================================================================
// Lot ST.14 : plafond cumule global 64 Mio (MAX_TOTAL_EMITTED_BYTES) et is_partially_read()
// =================================================================================================

#[test]
fn given_flux_pgs_sain_when_decode_then_is_partially_read_faux_et_total_emitted_positif() {
    let mut dec = PgsDecoder::new();
    let rle = encode_rle_solid(4, 2, 1);
    let mut show = Vec::new();
    show.extend_from_slice(&mkv_segment(
        SEG_PCS,
        &build_pcs(1920, 1080, 1, 0x80, 0, &[PcsObj { object_id: 0, window_id: 0, x: 10, y: 10, crop: None }]),
    ));
    show.extend_from_slice(&mkv_segment(SEG_WDS, &build_wds(&[(0, 10, 10, 4, 2)])));
    show.extend_from_slice(&mkv_segment(SEG_PDS, &build_pds(0, 0, &[(0, 16, 128, 128, 0), (1, 235, 128, 128, 255)])));
    show.extend_from_slice(&mkv_segment(SEG_ODS, &build_ods_single(0, 0, 4, 2, &rle)));
    show.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(1_000, &show).expect("bloc valide");

    let mut clear = Vec::new();
    clear.extend_from_slice(&mkv_segment(SEG_PCS, &build_pcs(1920, 1080, 2, 0x00, 0, &[])));
    clear.extend_from_slice(&mkv_segment(SEG_END, &[]));
    dec.push_mkv_block(2_500, &clear).expect("clear valide");

    assert!(!dec.is_partially_read(), "flux sain ne doit pas etre marque partiellement lu");
    assert!(dec.total_emitted_bytes() > 0, "les octets emis doivent etre comptes apres fermeture de cue");
    assert!(dec.total_emitted_bytes() <= MAX_TOTAL_EMITTED_BYTES);
    let debug = format!("{dec:?}");
    assert!(debug.contains("total_emitted_bytes"), "Debug doit exposer total_emitted_bytes : {debug}");

    let drained = dec.drain_cues();
    assert_eq!(drained.len(), 1);
    // drain_cues() ne remet jamais total_emitted_bytes a zero.
    assert!(dec.total_emitted_bytes() > 0);
}

#[test]
fn given_flux_pgs_depassant_64_mio_cumules_malgre_drain_cues_then_ecarte_avant_allocation_et_partiellement_lu() {
    let mut dec = PgsDecoder::new();
    // Objet 2000x1000 (2 000 000 pixels ~= 1,91 Mio) : 40 cues = ~76 Mio > 64 Mio.
    let w = 2_000u16;
    let h = 1_000u16;
    let rle = encode_rle_solid(w, h, 1);
    let mut show = Vec::new();
    show.extend_from_slice(&mkv_segment(
        SEG_PCS,
        &build_pcs(2_000, 1_080, 1, 0x80, 0, &[PcsObj { object_id: 0, window_id: 0, x: 0, y: 0, crop: None }]),
    ));
    show.extend_from_slice(&mkv_segment(SEG_WDS, &build_wds(&[(0, 0, 0, w, h)])));
    show.extend_from_slice(&mkv_segment(SEG_PDS, &build_pds(0, 0, &[(0, 16, 128, 128, 0), (1, 235, 128, 128, 255)])));
    show.extend_from_slice(&mkv_segment(SEG_ODS, &build_ods_single(0, 0, w, h, &rle)));
    show.extend_from_slice(&mkv_segment(SEG_END, &[]));

    let mut clear = Vec::new();
    clear.extend_from_slice(&mkv_segment(SEG_PCS, &build_pcs(2_000, 1_080, 2, 0x00, 0, &[])));
    clear.extend_from_slice(&mkv_segment(SEG_END, &[]));

    let mut total_drained_bytes = 0usize;
    let mut total_drained_cues = 0usize;
    for i in 0..40u64 {
        let start = i * 2_000 + 1_000;
        dec.push_mkv_block(start, &show).expect("bloc valide");
        dec.push_mkv_block(start + 1_000, &clear).expect("clear valide");
        for cue in dec.drain_cues() {
            total_drained_cues += 1;
            for img in &cue.images {
                total_drained_bytes += img.pixels.len() + img.palette.len() * 4;
            }
        }
        assert!(
            dec.total_emitted_bytes() <= MAX_TOTAL_EMITTED_BYTES,
            "total_emitted_bytes ne doit jamais depasser 64 Mio (iteration {i})"
        );
    }

    // Chaque cue emise fait 2000*1000 pixels (index 1) + palette compactee de 2 entrees (2 * 4 = 8 octets)
    // = 2 000 008 octets. En phase 1, PgsDecoder projette 2 000 000 + 256 * 4 = 2 001 024 octets avant compactage :
    // 33 cues sont emises (32 * 2 000 008 + 2 001 024 = 66 001 280 <= 64 Mio ; la 34e projetterait 68 001 288 > 64 Mio)
    // et 40 - 33 = 7 display sets sont ecartes pour budget.
    let bytes_per_cue = usize::from(w) * usize::from(h) + 2 * 4;
    let expected_cues = 33usize;

    assert!(dec.is_partially_read(), "depassement de 64 Mio cumules doit marquer la piste partiellement lue");
    assert_eq!(
        dec.budget_discarded_display_sets(),
        (40 - expected_cues) as u64,
        "exactement 7 display sets excedentaires doivent etre ecartes pour budget"
    );
    assert_eq!(total_drained_cues, expected_cues, "exactement 33 cues doivent etre emises sous le plafond de 64 Mio");
    assert_eq!(total_drained_bytes, expected_cues * bytes_per_cue);
    assert_eq!(dec.total_emitted_bytes(), expected_cues * bytes_per_cue);
    assert!(dec.total_emitted_bytes() <= MAX_TOTAL_EMITTED_BYTES);
}
