//! Tests du decodeur PGS pur (lot ST.5).
//!
//! Toutes les donnees de ce fichier sont 100 % synthetiques (`ZZ-TEST-pgs`).

use utsushi_analyze::subtitles::pgs::{
    ImageValidationError, MAX_CUE_DURATION_MS, MAX_IMAGE_DIM, MAX_IMAGE_PIXELS, MAX_IMAGES_PER_CUE,
    MAX_PGS_BLOCK_BYTES, MAX_TIME_MS, PgsDecoder, PgsError, SEG_END, SEG_ODS, SEG_PCS, SEG_PDS, SEG_WDS,
    SubtitleImageCue, parse_pgs_sup, validate_image_cue_images, validate_image_dimensions_u32,
    ycbcr_to_rgba_premultiplied,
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
    assert_eq!(c1.start_ms, 1_000);
    assert_eq!(c1.end_ms, 3_500);
    assert_eq!((c1.x, c1.y, c1.width, c1.height), (100, 900, 4, 2));
    assert_eq!((c1.canvas_width, c1.canvas_height), (1920, 1080));
    assert_eq!(c1.pixels, vec![1u8; 8]);
    assert_eq!(c1.palette[1], [255, 255, 255, 255]);

    let c2 = &cues[1];
    assert_eq!(c2.start_ms, 5_000);
    assert_eq!(c2.end_ms, 8_000);
    assert_eq!((c2.x, c2.y, c2.width, c2.height), (200, 950, 6, 3));
    assert_eq!((c2.canvas_width, c2.canvas_height), (1920, 1080));
    assert_eq!(c2.pixels, vec![2u8; 18]);
    // Blanc demi-transparent (alpha=128) en RGBA premultiplie : 255 * 128 / 255 = 128
    assert_eq!(c2.palette[2], [128, 128, 128, 128]);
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
    assert_eq!((c.x, c.y, c.width, c.height), (10, 20, 8, 4));
    assert_eq!(c.pixels.len(), 8 * 4);
    // Coin haut-gauche (objet 0) = index 1
    assert_eq!(c.pixels[0], 1);
    assert_eq!(c.pixels[3], 1);
    // Zone vide entre les deux objets = index 0 (transparent)
    assert_eq!(c.pixels[5], 0);
    // Coin bas-droit (objet 1 croppe en (6..8, 2..4) dans la boite) = index 2
    assert_eq!(c.pixels[2 * 8 + 6], 2);
    assert_eq!(c.pixels[3 * 8 + 7], 2);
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
    // Blanc studio (Y=235, Cr=128, Cb=128, A=255) -> [255, 255, 255, 255]
    assert_eq!(ycbcr_to_rgba_premultiplied(235, 128, 128, 255), [255, 255, 255, 255]);
    // Noir studio (Y=16, Cr=128, Cb=128, A=255) -> [0, 0, 0, 255]
    assert_eq!(ycbcr_to_rgba_premultiplied(16, 128, 128, 255), [0, 0, 0, 255]);
    // Transparent total (A=0) -> toujours [0, 0, 0, 0]
    assert_eq!(ycbcr_to_rgba_premultiplied(235, 240, 240, 0), [0, 0, 0, 0]);
    // Rouge BT.709 studio (Y=63, Cr=240, Cb=102, A=255) -> proche de [255, 0, 0, 255]
    let red = ycbcr_to_rgba_premultiplied(63, 240, 102, 255);
    assert!(red[0] >= 250 && red[1] <= 5 && red[2] <= 5 && red[3] == 255, "rouge BT.709 inattendu : {red:?}");
    // Vert BT.709 studio (Y=173, Cr=26, Cb=42, A=255) -> proche de [0, 255, 0, 255]
    let green = ycbcr_to_rgba_premultiplied(173, 26, 42, 255);
    assert!(green[0] <= 5 && green[1] >= 250 && green[2] <= 5 && green[3] == 255, "vert BT.709 inattendu : {green:?}");
    // Bleu BT.709 studio (Y=32, Cr=118, Cb=240, A=255) -> proche de [0, 0, 255, 255]
    let blue = ycbcr_to_rgba_premultiplied(32, 118, 240, 255);
    assert!(blue[0] <= 5 && blue[1] <= 5 && blue[2] >= 250 && blue[3] == 255, "bleu BT.709 inattendu : {blue:?}");
    // Demi-opacite : invariant de premultiplication r,g,b <= a
    for a in [0u8, 1, 64, 128, 200, 255] {
        let px = ycbcr_to_rgba_premultiplied(235, 240, 240, a);
        assert!(px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3], "premultiplication violee : {px:?}");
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
    assert_eq!(cues[0].pixels.len(), 200);
    assert_eq!(cues[0].pixels[0], 0);
    assert_eq!(cues[0].pixels[70], 255);
    assert_eq!(cues[0].pixels[100], 1);
    assert_eq!(cues[0].palette[0], [0, 0, 0, 0]);
    assert_eq!(cues[0].palette[255], [0, 0, 0, 0]);
    assert_eq!(cues[0].palette[1], [255, 255, 255, 255]);
}

#[test]
fn given_entete_sup_invalide_ou_tronque_then_erreur_typee_sans_fuite() {
    assert_eq!(parse_pgs_sup(b"NOT_A_PG_STREAM_12345"), Err(PgsError::InvalidHeader));
    assert_eq!(parse_pgs_sup(b"PG\x00\x01"), Err(PgsError::TruncatedSegment));
    assert_eq!(parse_pgs_sup(b""), Ok(Vec::new()));
    let msg = PgsError::InvalidHeader.to_string();
    assert!(!msg.contains("NOT_A_PG_STREAM"));
}

// --- Validation des plafonds section 4.3 (porte d'entree image, complement ST.1/ST.5) ------------

fn valid_image_cue() -> SubtitleImageCue {
    SubtitleImageCue {
        start_ms: 1_000,
        end_ms: 3_000,
        x: 10,
        y: 20,
        width: 4,
        height: 2,
        canvas_width: 1920,
        canvas_height: 1080,
        palette: vec![[0, 0, 0, 0], [255, 255, 255, 255]],
        pixels: vec![1u8; 8],
    }
}

#[test]
fn given_dimensions_u32_en_depassement_when_validate_then_dimension_overflow_et_non_pixel_mismatch() {
    // 100_000 * 100_000 deborde u32::MAX (4_294_967_295)
    assert_eq!(
        validate_image_dimensions_u32(100_000, 100_000, 1920, 1080, 0, 0),
        Err(ImageValidationError::DimensionOverflow)
    );
    // x + width deborde u32::MAX
    assert_eq!(
        validate_image_dimensions_u32(10, 10, 1920, 1080, u32::MAX - 5, 0),
        Err(ImageValidationError::DimensionOverflow)
    );
    // y + height deborde u32::MAX
    assert_eq!(
        validate_image_dimensions_u32(10, 10, 1920, 1080, 0, u32::MAX - 5),
        Err(ImageValidationError::DimensionOverflow)
    );
    // canvas_width * canvas_height deborde u32::MAX
    assert_eq!(
        validate_image_dimensions_u32(10, 10, 100_000, 100_000, 0, 0),
        Err(ImageValidationError::DimensionOverflow)
    );
}

#[test]
fn given_cote_image_depasse_4096_when_validate_then_dimension_too_large() {
    assert_eq!(
        validate_image_dimensions_u32(u32::from(MAX_IMAGE_DIM) + 1, 1, 4096, 1, 0, 0),
        Err(ImageValidationError::DimensionTooLarge)
    );
    let mut cue = valid_image_cue();
    cue.width = MAX_IMAGE_DIM + 1;
    cue.height = 1;
    cue.pixels = vec![1u8; usize::from(cue.width)];
    assert_eq!(cue.validate(), Err(ImageValidationError::DimensionTooLarge));
}

#[test]
fn given_aire_image_depasse_4_mpx_when_validate_then_area_too_large() {
    // 2500 x 2000 = 5_000_000 > 4_000_000 alors que chaque cote <= 4096
    assert_eq!(validate_image_dimensions_u32(2500, 2000, 2500, 2000, 0, 0), Err(ImageValidationError::AreaTooLarge));
    let mut cue = valid_image_cue();
    cue.width = 2500;
    cue.height = 2000;
    cue.canvas_width = 2500;
    cue.canvas_height = 2000;
    cue.x = 0;
    cue.y = 0;
    assert_eq!(cue.validate(), Err(ImageValidationError::AreaTooLarge));
}

#[test]
fn given_canevas_hors_bornes_ou_rectangle_hors_canevas_when_validate_then_canvas_out_of_bounds() {
    // Canevas cote > 4096
    assert_eq!(
        validate_image_dimensions_u32(10, 10, u32::from(MAX_IMAGE_DIM) + 1, 100, 0, 0),
        Err(ImageValidationError::CanvasOutOfBounds)
    );
    // Canevas aire > 4 Mpx (3000 x 2000 = 6 Mpx)
    assert_eq!(validate_image_dimensions_u32(10, 10, 3000, 2000, 0, 0), Err(ImageValidationError::CanvasOutOfBounds));
    // Rectangle deborde a droite du canevas
    let mut cue = valid_image_cue();
    cue.x = 1918;
    cue.width = 4; // 1918 + 4 = 1922 > 1920
    assert_eq!(cue.validate(), Err(ImageValidationError::CanvasOutOfBounds));
    // Rectangle deborde en bas du canevas
    let mut cue_y = valid_image_cue();
    cue_y.y = 1079;
    cue_y.height = 2; // 1079 + 2 = 1081 > 1080
    assert_eq!(cue_y.validate(), Err(ImageValidationError::CanvasOutOfBounds));
}

#[test]
fn given_nombre_images_par_cue_depasse_16_when_validate_then_too_many_images() {
    let images = vec![valid_image_cue(); MAX_IMAGES_PER_CUE + 1];
    assert_eq!(validate_image_cue_images(1_000, 3_000, &images), Err(ImageValidationError::TooManyImages));
    let ok_images = vec![valid_image_cue(); MAX_IMAGES_PER_CUE];
    assert_eq!(validate_image_cue_images(1_000, 3_000, &ok_images), Ok(()));
}

#[test]
fn given_minutage_ou_duree_image_cue_hors_bornes_when_validate_then_erreur_dediee() {
    let img = valid_image_cue();
    // start >= end
    let mut bad_order = img.clone();
    bad_order.start_ms = 5_000;
    bad_order.end_ms = 5_000;
    assert_eq!(bad_order.validate(), Err(ImageValidationError::InvalidTimingOrder));
    assert_eq!(
        validate_image_cue_images(5_000, 4_000, std::slice::from_ref(&img)),
        Err(ImageValidationError::InvalidTimingOrder)
    );

    // Horodatage > 7 jours
    let mut bad_range = img.clone();
    bad_range.start_ms = MAX_TIME_MS;
    bad_range.end_ms = MAX_TIME_MS + 1;
    assert_eq!(bad_range.validate(), Err(ImageValidationError::TimestampOutOfRange));
    assert_eq!(
        validate_image_cue_images(MAX_TIME_MS, MAX_TIME_MS + 1, std::slice::from_ref(&img)),
        Err(ImageValidationError::TimestampOutOfRange)
    );

    // Duree > 1 heure
    let mut too_long = img.clone();
    too_long.start_ms = 1_000;
    too_long.end_ms = 1_000 + MAX_CUE_DURATION_MS + 1;
    assert_eq!(too_long.validate(), Err(ImageValidationError::CueTooLong));
    assert_eq!(
        validate_image_cue_images(1_000, 1_000 + MAX_CUE_DURATION_MS + 1, std::slice::from_ref(&img)),
        Err(ImageValidationError::CueTooLong)
    );
}

#[test]
fn given_pixels_ou_palette_invalides_when_validate_then_erreur_dediee() {
    let mut bad_len = valid_image_cue();
    bad_len.pixels.pop();
    assert_eq!(bad_len.validate(), Err(ImageValidationError::PixelCountMismatch));

    let mut empty_pal = valid_image_cue();
    empty_pal.palette.clear();
    assert_eq!(empty_pal.validate(), Err(ImageValidationError::EmptyPalette));

    let mut huge_pal = valid_image_cue();
    huge_pal.palette = vec![[0, 0, 0, 0]; 257];
    assert_eq!(huge_pal.validate(), Err(ImageValidationError::PaletteTooLarge));

    let mut non_premul = valid_image_cue();
    non_premul.palette[1] = [200, 0, 0, 100];
    assert_eq!(non_premul.validate(), Err(ImageValidationError::NonPremultipliedColor));

    let mut bad_idx = valid_image_cue();
    bad_idx.pixels[0] = 5;
    assert_eq!(bad_idx.validate(), Err(ImageValidationError::PaletteIndexOutOfBounds));
}
