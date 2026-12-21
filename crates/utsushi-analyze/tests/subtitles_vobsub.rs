//! Tests TDD du decodeur VobSub (lot ST.6, cadrage 2026-12-20).
//!
//! 100 % donnees synthetiques (`ZZ-TEST-*`), aucun acces reseau ni disque.

use std::time::{Duration, Instant};

use utsushi_analyze::subtitles::image::{ImageCue, ImageError, PalettedImage, Rgba, SubtitleRect};
use utsushi_analyze::subtitles::vobsub::{
    MAX_CUE_DURATION_MS, MAX_IDX_BYTES, MAX_IMAGE_CUES, MAX_IMAGE_DIM, MAX_IMAGES_PER_CUE, MAX_LIVE_INDEXED_BYTES,
    MAX_PALETTE_ENTRIES, MAX_SPU_BYTES, MAX_SUB_BYTES, MAX_TIME_MS, MAX_TOTAL_EMITTED_BYTES, VobSubDecoder,
    VobSubError, parse_idx, parse_vobsub_pair, rgb_nibble_alpha_to_premultiplied,
};

/// Construit un paquet SPU synthetique valide avec les parametres donnes.
#[allow(clippy::too_many_arguments)]
fn build_spu(
    x1: u16,
    y1: u16,
    x2: u16,
    y2: u16,
    color_indices: [u8; 4],
    alpha_nibbles: [u8; 4],
    top_rle: &[u8],
    bottom_rle: &[u8],
    start_delay_ticks: u16,
    stop_delay_ticks: Option<u16>,
    forced: bool,
    extra_chg_colcon: bool,
) -> Vec<u8> {
    let top_offset = 4usize;
    let bottom_offset = top_offset + top_rle.len();
    let ctrl_offset = bottom_offset + bottom_rle.len();

    let mut spu = Vec::new();
    // Placeholders pour spu_size et ctrl_offset.
    spu.extend_from_slice(&[0, 0, 0, 0]);
    spu.extend_from_slice(top_rle);
    spu.extend_from_slice(bottom_rle);

    // Sequence 1 : parametres + start (ou force start).
    let mut seq1_cmds = Vec::new();
    seq1_cmds.push(if forced { 0x00 } else { 0x01 });
    // 0x03 SET_COLOR : [c3<<4 | c2, c1<<4 | c0]
    seq1_cmds.push(0x03);
    seq1_cmds.push(((color_indices[3] & 0x0F) << 4) | (color_indices[2] & 0x0F));
    seq1_cmds.push(((color_indices[1] & 0x0F) << 4) | (color_indices[0] & 0x0F));
    // 0x04 SET_CONTR : [a3<<4 | a2, a1<<4 | a0]
    seq1_cmds.push(0x04);
    seq1_cmds.push(((alpha_nibbles[3] & 0x0F) << 4) | (alpha_nibbles[2] & 0x0F));
    seq1_cmds.push(((alpha_nibbles[1] & 0x0F) << 4) | (alpha_nibbles[0] & 0x0F));
    // 0x05 SET_DAREA : x1(12), x2(12), y1(12), y2(12)
    seq1_cmds.push(0x05);
    seq1_cmds.push((x1 >> 4) as u8);
    seq1_cmds.push((((x1 & 0x0F) << 4) | ((x2 >> 8) & 0x0F)) as u8);
    seq1_cmds.push((x2 & 0xFF) as u8);
    seq1_cmds.push((y1 >> 4) as u8);
    seq1_cmds.push((((y1 & 0x0F) << 4) | ((y2 >> 8) & 0x0F)) as u8);
    seq1_cmds.push((y2 & 0xFF) as u8);
    // 0x06 SET_DSPXA : top_offset, bottom_offset
    seq1_cmds.push(0x06);
    seq1_cmds.extend_from_slice(&(top_offset as u16).to_be_bytes());
    seq1_cmds.extend_from_slice(&(bottom_offset as u16).to_be_bytes());
    if extra_chg_colcon {
        // 0x07 CHG_COLCON de 6 octets (longueur incluse) : doit etre ignore sans panique.
        seq1_cmds.push(0x07);
        seq1_cmds.extend_from_slice(&6u16.to_be_bytes());
        seq1_cmds.extend_from_slice(&[0x11, 0x22, 0x33, 0x44]);
    }
    seq1_cmds.push(0xFF);

    let seq2_offset = ctrl_offset + 4 + seq1_cmds.len();
    let seq1_next = if stop_delay_ticks.is_some() { seq2_offset } else { ctrl_offset };

    spu.extend_from_slice(&start_delay_ticks.to_be_bytes());
    spu.extend_from_slice(&(seq1_next as u16).to_be_bytes());
    spu.extend_from_slice(&seq1_cmds);

    if let Some(stop_ticks) = stop_delay_ticks {
        spu.extend_from_slice(&stop_ticks.to_be_bytes());
        spu.extend_from_slice(&(seq2_offset as u16).to_be_bytes());
        spu.push(0x02); // STP_DSP
        spu.push(0xFF); // CMD_END
    }

    let total_size = spu.len() as u16;
    spu[0..2].copy_from_slice(&total_size.to_be_bytes());
    spu[2..4].copy_from_slice(&(ctrl_offset as u16).to_be_bytes());
    spu
}

/// Encapsule un paquet SPU dans un ou plusieurs packs MPEG-2 PS / PES Private Stream 1 (`0xBD`, substream `0x20`).
fn wrap_spu_in_mpeg2_ps(spu: &[u8], chunk_size: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let step = chunk_size.max(1);
    for chunk in spu.chunks(step) {
        // Pack header MPEG-2 PS (14 octets, 0 stuffing).
        out.extend_from_slice(&[0x00, 0x00, 0x01, 0xBA, 0x44, 0x00, 0x04, 0x00, 0x04, 0x01, 0x01, 0x89, 0xC3, 0xF8]);
        // PES Private Stream 1 (0xBD) : 3 octets d'en-tete PES + 1 octet substream_id (0x20) + chunk.
        let pes_len = (3 + 1 + chunk.len()) as u16;
        out.extend_from_slice(&[0x00, 0x00, 0x01, 0xBD]);
        out.extend_from_slice(&pes_len.to_be_bytes());
        out.extend_from_slice(&[0x80, 0x00, 0x00, 0x20]);
        out.extend_from_slice(chunk);
    }
    out
}

/// Texte `.idx` synthetique de reference (`ZZ-TEST-vobsub`).
fn sample_idx_header() -> String {
    concat!(
        "# ZZ-TEST-vobsub VobSub index file, v7\n",
        "size: 720x576\n",
        "palette: 000000, ffffff, ff0000, 00ff00, 0000ff, ffff00, ff00ff, 00ffff, ",
        "808080, 404040, c0c0c0, 800000, 008000, 000080, 808000, 008080\n",
    )
    .to_owned()
}

/// Construit une image 4x2 valide en RLE 2 bits entrelace :
/// - ligne 0 (paire) : 2 pixels couleur 1, 2 pixels couleur 2 -> nibbles `0x9` (`10_01`), `0xA` (`10_10`) => `[0x9A]`
/// - ligne 1 (impaire) : fin de ligne couleur 3 -> `0x0003` => `[0x00, 0x03]`
fn sample_spu_4x2(stop_ticks: Option<u16>) -> Vec<u8> {
    build_spu(10, 20, 13, 21, [0, 1, 2, 3], [0, 15, 15, 8], &[0x9A], &[0x00, 0x03], 0, stop_ticks, false, true)
}

fn sample_valid_image() -> PalettedImage {
    PalettedImage {
        canvas_width: 720,
        canvas_height: 576,
        rect: SubtitleRect { x: 10, y: 20, width: 4, height: 2 },
        palette: vec![
            Rgba { r: 0, g: 0, b: 0, a: 0 },
            Rgba { r: 255, g: 255, b: 255, a: 255 },
            Rgba { r: 255, g: 0, b: 0, a: 255 },
            Rgba { r: 0, g: 136, b: 0, a: 136 },
        ],
        pixels: vec![1, 1, 2, 2, 3, 3, 3, 3],
    }
}

fn sample_valid_cue() -> ImageCue {
    ImageCue { start_ms: 1_000, end_ms: 3_000, images: vec![sample_valid_image()] }
}

// =================================================================================================
// Critere 6.1 : paire `.idx` + `.sub` synthetique
// =================================================================================================

#[test]
fn given_idx_et_sub_synthetiques_when_decodes_then_image_4_couleurs_position_palette_et_minutage_produits() {
    let spu = sample_spu_4x2(Some(180)); // 180 * 1024 / 90 = 2048 ms
    // Decoupe en 2 paquets PES pour verifier aussi le reassemblage multi-paquets dans `.sub`.
    let sub = wrap_spu_in_mpeg2_ps(&spu, 16);
    let idx = format!("{}timestamp: 00:00:01:000, filepos: 000000000\n", sample_idx_header());

    let cues = parse_vobsub_pair(idx.as_bytes(), &sub).expect("decodage paire VobSub valide");
    assert_eq!(cues.len(), 1);
    let cue = &cues[0];
    assert_eq!(cue.validate(), Ok(()));
    assert_eq!(cue.start_ms, 1_000);
    assert_eq!(cue.end_ms, 1_000 + (180 * 1_024) / 90);
    assert_eq!(cue.images.len(), 1);
    let img = &cue.images[0];
    assert_eq!(img.rect, SubtitleRect { x: 10, y: 20, width: 4, height: 2 });
    assert_eq!((img.canvas_width, img.canvas_height), (720, 576));
    assert_eq!(img.palette.len(), 4);
    assert_eq!(img.palette[0], Rgba::default());
    assert_eq!(img.palette[1], Rgba { r: 255, g: 255, b: 255, a: 255 });
    assert_eq!(img.palette[2], Rgba { r: 255, g: 0, b: 0, a: 255 });
    assert_eq!(img.palette[3], rgb_nibble_alpha_to_premultiplied([0, 255, 0], 8));
    // Ligne 0 (paire) = [1, 1, 2, 2], ligne 1 (impaire) = [3, 3, 3, 3].
    assert_eq!(img.pixels, vec![1, 1, 2, 2, 3, 3, 3, 3]);
}

// =================================================================================================
// Critere 6.2 : SPU en MKV `S_VOBSUB` (`CodecPrivate` = `.idx`, bloc = SPU sans PES)
// =================================================================================================

#[test]
fn given_spu_mkv_codec_private_when_decode_par_vobsub_decoder_then_meme_resultat_sans_pes() {
    let spu1 = sample_spu_4x2(Some(90)); // 90 * 1024 / 90 = 1024 ms
    let spu2 = build_spu(
        0,
        0,
        3,
        1,
        [0, 4, 5, 6],
        [0, 15, 15, 15],
        &[0x11],       // 4 pixels couleur 1 (code 8 bits : 0x11 = (4 << 2) | 1)
        &[0x00, 0x02], // fin de ligne couleur 2
        0,
        None, // pas de STP_DSP : fermee par fin de flux (+5s)
        true,
        false,
    );

    let mut dec = VobSubDecoder::from_codec_private(sample_idx_header().as_bytes()).expect("CodecPrivate valide");
    dec.push_mkv_block(2_000, &spu1).expect("bloc 1 valide");
    dec.push_mkv_block(5_000, &spu2).expect("bloc 2 valide");
    let cues = dec.finish();

    assert_eq!(cues.len(), 2);
    assert_eq!(cues[0].start_ms, 2_000);
    assert_eq!(cues[0].end_ms, 3_024);
    assert_eq!(cues[0].images[0].pixels, vec![1, 1, 2, 2, 3, 3, 3, 3]);

    assert_eq!(cues[1].start_ms, 5_000);
    assert_eq!(cues[1].end_ms, 10_000);
    assert_eq!(cues[1].images[0].palette[1], Rgba { r: 0, g: 0, b: 255, a: 255 }); // index 4 = 0000ff
    assert_eq!(cues[1].images[0].palette[2], Rgba { r: 255, g: 255, b: 0, a: 255 }); // index 5 = ffff00
    assert_eq!(cues[1].images[0].pixels, vec![1, 1, 1, 1, 2, 2, 2, 2]);
}

#[test]
fn given_rle_12bits_et_16bits_et_alignement_octet_when_decodes_then_pixels_exacts() {
    // Largeur 80, hauteur 2 :
    // - ligne 0 (paire) : 16 pixels couleur 1 (12 bits : (16<<2)|1 = 0x041 -> nibbles 0,4,1)
    //                   + 64 pixels couleur 2 (16 bits : (64<<2)|2 = 0x0102 -> nibbles 0,1,0,2)
    //   Total 7 nibbles -> 0x04, 0x10, 0x10, 0x20 (le dernier nibble 0 est ignore par align_to_byte).
    // - ligne 1 (impaire) : fin de ligne couleur 3 (0x00, 0x03).
    let top_rle = [0x04, 0x10, 0x10, 0x20];
    let bottom_rle = [0x00, 0x03];
    let spu = build_spu(0, 0, 79, 1, [0, 1, 2, 3], [0, 15, 15, 15], &top_rle, &bottom_rle, 0, Some(90), false, false);

    let mut dec = VobSubDecoder::from_codec_private(sample_idx_header().as_bytes()).expect("idx valide");
    dec.push_mkv_block(1_000, &spu).expect("bloc RLE valide");
    let cues = dec.finish();

    assert_eq!(cues.len(), 1);
    let pixels = &cues[0].images[0].pixels;
    assert_eq!(pixels.len(), 160);
    assert!(pixels[0..16].iter().all(|&p| p == 1));
    assert!(pixels[16..80].iter().all(|&p| p == 2));
    assert!(pixels[80..160].iter().all(|&p| p == 3));
}

// =================================================================================================
// Critere 6.3 : cas hostiles (ecartes sans panique, suivants lus)
// =================================================================================================

#[test]
fn given_spu_incoherent_rle_depassant_offset_hors_paquet_et_suivant_valide_when_decodes_then_hostiles_ecartes_suivant_lu()
 {
    let mut dec = VobSubDecoder::from_codec_private(sample_idx_header().as_bytes()).expect("idx valide");

    // 1. Taille SPU incoherente (declare 500 octets sur un paquet de 10 octets).
    let bad_size = [0x01, 0xF4, 0x00, 0x04, 0x00, 0x00, 0x00, 0x04, 0x01, 0xFF];
    dec.push_mkv_block(1_000, &bad_size).expect("ecarte sans erreur fatale");

    // 2. RLE qui depasse la largeur (largeur 4, run de 15 pixels couleur 1 : 0x3D).
    let rle_overflow =
        build_spu(0, 0, 3, 1, [0, 1, 2, 3], [0, 15, 15, 15], &[0x3D], &[0x00, 0x01], 0, Some(90), false, false);
    dec.push_mkv_block(2_000, &rle_overflow).expect("ecarte sans panique");

    // 3. Decalage de trame hors du paquet (SET_DSPXA pointe au-dela de ctrl_offset).
    let mut bad_offset = sample_spu_4x2(Some(90));
    let ctrl_offset = usize::from(u16::from_be_bytes([bad_offset[2], bad_offset[3]]));
    // Dans sample_spu_4x2 : seq1 commence a ctrl_offset + 4, commandes : 0x01(1) + 0x03(3) + 0x04(3) + 0x05(7) = 14 octets avant 0x06.
    let dspxa_pos = ctrl_offset + 4 + 14;
    assert_eq!(bad_offset[dspxa_pos], 0x06);
    bad_offset[dspxa_pos + 1] = 0xFF;
    bad_offset[dspxa_pos + 2] = 0xFF;
    dec.push_mkv_block(3_000, &bad_offset).expect("ecarte sans panique");

    // 4. Boucle infinie sur `next_ctrl_offset` (seq1 -> seq2 -> seq1).
    let cyclic = [
        0x00, 0x10, // spu_size = 16
        0x00, 0x04, // ctrl_offset = 4
        // seq1 @ 4 : delay=0, next=10, STA_DSP, END
        0x00, 0x00, 0x00, 0x0A, 0x01, 0xFF, // seq2 @ 10 : delay=10, next=4 (cycle !), STP_DSP, END
        0x00, 0x0A, 0x00, 0x04, 0x02, 0xFF,
    ];
    dec.push_mkv_block(4_000, &cyclic).expect("cycle rejete sans boucle infinie");

    // 5. Coordonnees inversees (x1 > x2).
    let bad_coords = build_spu(
        20,
        10,
        5,
        12,
        [0, 1, 2, 3],
        [0, 15, 15, 15],
        &[0x00, 0x01],
        &[0x00, 0x01],
        0,
        Some(90),
        false,
        false,
    );
    dec.push_mkv_block(5_000, &bad_coords).expect("x1 > x2 rejete sans panique");

    // 6. Paquet valide apres tous les hostiles : doit etre lu !
    let good = sample_spu_4x2(Some(90));
    dec.push_mkv_block(6_000, &good).expect("paquet valide suivant lu");

    let cues = dec.finish();
    assert_eq!(cues.len(), 1);
    assert_eq!(cues[0].start_ms, 6_000);
}

#[test]
fn given_filepos_hors_fichier_dans_idx_when_decode_paire_then_entree_ecartee_suivante_lue() {
    let spu = sample_spu_4x2(Some(90));
    let sub = wrap_spu_in_mpeg2_ps(&spu, 64);
    let idx = format!(
        "{}timestamp: 00:00:01:000, filepos: 0000fffff\ntimestamp: 00:00:03:000, filepos: 000000000\n",
        sample_idx_header()
    );

    let cues = parse_vobsub_pair(idx.as_bytes(), &sub).expect("paire decodee malgre filepos hors fichier");
    assert_eq!(cues.len(), 1);
    assert_eq!(cues[0].start_ms, 3_000);
}

#[test]
fn given_idx_trop_grand_ou_invalide_when_analyse_then_erreur_typee() {
    // > 8 Mio (critere 6.3 : .idx de 100 Mio refuse avant parcours).
    let oversized = vec![b' '; MAX_IDX_BYTES + 1];
    assert_eq!(parse_idx(&oversized), Err(VobSubError::IdxTooLarge));

    // `size: 0x0` invalide.
    assert_eq!(parse_idx(b"size: 0x0\n"), Err(VobSubError::InvalidIdx));

    // `size: 65535x65535` hors plafond 4 096 / 4 Mpx.
    assert_eq!(parse_idx(b"size: 65535x65535\n"), Err(VobSubError::InvalidIdx));

    // Palette UTF-8 multi-octets de 6 octets (ex. "€€") ne panique pas.
    let utf8_palette = "size: 720x576\npalette: €€, ffffff\n";
    let parsed = parse_idx(utf8_palette.as_bytes()).expect("palette malformee ignoree sans panique");
    assert!(!parsed.has_palette);
}

#[test]
fn given_spu_ou_sub_au_dela_des_plafonds_when_soumis_then_erreur_typee() {
    let mut dec = VobSubDecoder::from_codec_private(sample_idx_header().as_bytes()).expect("idx valide");
    let huge_spu = vec![0u8; MAX_SPU_BYTES + 1];
    assert_eq!(dec.push_mkv_block(1_000, &huge_spu), Err(VobSubError::SpuTooLarge));

    let huge_sub = vec![0u8; MAX_SUB_BYTES + 1];
    assert_eq!(parse_vobsub_pair(sample_idx_header().as_bytes(), &huge_sub), Err(VobSubError::SubTooLarge));
}

// =================================================================================================
// Budget memoire vivant (32 Mio), drain_cues et MAX_IMAGE_CUES (50 000)
// =================================================================================================

/// Construit un SPU valide de dimensions `width x height` (hauteur paire >= 2) en RLE compact
/// (code fin de ligne `0x00, 0x01` pour chaque ligne de chaque champ).
fn build_large_compact_spu(width: u16, height: u16, stop_ticks: Option<u16>) -> Vec<u8> {
    let field_rows = usize::from(height) / 2;
    let mut field_rle = Vec::with_capacity(field_rows * 2);
    for _ in 0..field_rows {
        field_rle.extend_from_slice(&[0x00, 0x01]);
    }
    build_spu(
        0,
        0,
        width - 1,
        height - 1,
        [0, 1, 2, 3],
        [0, 15, 15, 15],
        &field_rle,
        &field_rle,
        0,
        stop_ticks,
        false,
        false,
    )
}

#[test]
fn given_spu_annoncant_grande_taille_sans_donnees_rle_when_soumis_then_rejete_sans_allocation_et_suivant_lu() {
    let idx = b"# ZZ-TEST-vobsub\nsize: 2000x2000\n";
    let mut dec = VobSubDecoder::from_codec_private(idx).expect("idx valide");

    // Annonce une zone 2000x2000 (4 Mio de pixels) mais seulement 2 octets de RLE tronque par champ.
    let hostile = build_spu(
        0,
        0,
        1_999,
        1_999,
        [0, 1, 2, 3],
        [0, 15, 15, 15],
        &[0x00, 0x01],
        &[0x00, 0x01],
        0,
        Some(90),
        false,
        false,
    );
    dec.push_mkv_block(1_000, &hostile).expect("rejete sans panique");
    assert_eq!(dec.live_indexed_bytes(), 0);
    assert_eq!(dec.discarded_packets(), 1);
    assert_eq!(dec.budget_discarded_packets(), 0);

    // Un paquet valide suivant est bien decode.
    let good = sample_spu_4x2(Some(90));
    dec.push_mkv_block(2_000, &good).expect("paquet valide suivant lu");
    let cues = dec.finish();
    assert_eq!(cues.len(), 1);
    assert_eq!(cues[0].start_ms, 2_000);
}

#[test]
fn given_grosses_cues_depassant_32_mio_when_non_videes_then_budget_plafonne_et_drain_libere() {
    let mut dec = VobSubDecoder::from_codec_private(sample_idx_header().as_bytes()).expect("idx valide");
    // 720 x 120 = 86 400 pixels + 16 octets de palette = 86 416 octets par cue.
    // 32 Mio / 86 416 = 388 cues vivantes au maximum.
    let big_spu = build_large_compact_spu(720, 120, Some(90));
    let expected_max = MAX_LIVE_INDEXED_BYTES / (720 * 120 + 16);

    for i in 0..(expected_max + 10) {
        let pts = (i as u64) * 2_000;
        dec.push_mkv_block(pts, &big_spu).expect("aucune erreur fatale sur depassement de budget");
        assert!(dec.live_indexed_bytes() <= MAX_LIVE_INDEXED_BYTES);
    }

    assert_eq!(dec.budget_discarded_packets(), 10);
    let drained_len = dec.drain_cues().len();
    assert_eq!(drained_len, expected_max);
    assert_eq!(dec.live_indexed_bytes(), 0);

    // Apres drain_cues() (et liberation immediate par l'appelant), le budget vivant est libere
    // et une nouvelle grosse cue est acceptee tant que le plafond cumule 64 Mio n'est pas atteint.
    dec.push_mkv_block(1_000_000, &big_spu).expect("nouvelle cue acceptee apres drain");
    let rest = dec.finish();
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0].start_ms, 1_000_000);
}

#[test]
fn given_flux_45_mio_puis_depassement_64_mio_when_vide_par_drain_cues_then_45_mio_passe_et_64_mio_plafonne() {
    let mut dec = VobSubDecoder::from_codec_private(sample_idx_header().as_bytes()).expect("idx valide");
    let big_spu = build_large_compact_spu(720, 120, Some(90));
    let cue_bytes = 720 * 120 + 16; // 86 416 octets par cue
    let phase1_cues = 545usize; // ~45 Mio (> 32 Mio, <= 64 Mio)
    let max_total_cues = MAX_TOTAL_EMITTED_BYTES / cue_bytes;
    assert!(phase1_cues < max_total_cues);

    let mut collected = 0usize;
    for i in 0..phase1_cues {
        let pts = (i as u64) * 2_000;
        dec.push_mkv_block(pts, &big_spu).expect("bloc valide");
        assert!(dec.live_indexed_bytes() <= MAX_LIVE_INDEXED_BYTES);
        assert!(dec.total_emitted_bytes() <= MAX_TOTAL_EMITTED_BYTES);
        if (i + 1) % 50 == 0 {
            // Les cues retournees sont comptees puis liberees aussitot (aucune accumulation en Vec).
            collected += dec.drain_cues().len();
            assert_eq!(dec.live_indexed_bytes(), 0);
        }
    }
    collected += dec.drain_cues().len();
    assert_eq!(collected, phase1_cues);
    assert_eq!(dec.budget_discarded_packets(), 0);
    assert!(dec.total_emitted_bytes() > MAX_LIVE_INDEXED_BYTES);
    assert!(dec.total_emitted_bytes() <= MAX_TOTAL_EMITTED_BYTES);

    // Poursuite du flux au-dela du plafond cumule global de 64 Mio : les cues excedentaires
    // sont ecartees proprement avant allocation.
    let extra = 10usize;
    for i in phase1_cues..(max_total_cues + extra) {
        let pts = (i as u64) * 2_000;
        dec.push_mkv_block(pts, &big_spu).expect("depassement 64 Mio sans erreur fatale");
        assert!(dec.live_indexed_bytes() <= MAX_LIVE_INDEXED_BYTES);
        assert!(dec.total_emitted_bytes() <= MAX_TOTAL_EMITTED_BYTES);
        if (i + 1) % 50 == 0 {
            collected += dec.drain_cues().len();
        }
    }
    assert_eq!(dec.budget_discarded_packets(), extra as u64);
    assert!(dec.budget_discarded_packets() > 0);
    collected += dec.finish().len();
    assert_eq!(collected, max_total_cues);
}

#[test]
fn given_50_000_entrees_idx_meme_filepos_when_parse_vobsub_pair_then_termine_vite_et_ecarte_doublons() {
    // SPU valide ~62 Kio (< 65 535 octets encodables en u16) : 220x576 en RLE 2 bits (110 octets/ligne).
    let field_rle = vec![0x55u8; 110 * 288];
    let spu =
        build_spu(0, 0, 219, 575, [0, 1, 2, 3], [0, 15, 15, 15], &field_rle, &field_rle, 0, Some(90), false, false);
    assert!(spu.len() > 60_000 && spu.len() <= 65_535);
    let sub = wrap_spu_in_mpeg2_ps(&spu, 2_000);

    let mut idx = String::with_capacity(50_000 * 48 + 256);
    idx.push_str(&sample_idx_header());
    for i in 0..50_000u64 {
        let sec = i % 60;
        let min = (i / 60) % 60;
        let hour = i / 3_600;
        idx.push_str(&format!("timestamp: {hour:02}:{min:02}:{sec:02}:000, filepos: 000000000\n"));
    }

    let started = Instant::now();
    let cues = parse_vobsub_pair(idx.as_bytes(), &sub).expect("paire VobSub avec filepos repetes");
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(2),
        "parse_vobsub_pair trop lent sur 50 000 doublons de filepos : {elapsed:?}"
    );
    assert_eq!(cues.len(), 1);
    assert_eq!(cues[0].validate(), Ok(()));
}

#[test]
fn given_plus_de_50_000_cues_when_decodees_then_50_000_premieres_conservees_et_surplus_compte() {
    let mut dec = VobSubDecoder::from_codec_private(sample_idx_header().as_bytes()).expect("idx valide");
    let small_spu = sample_spu_4x2(Some(90));
    let extra = 5usize;
    let mut total_collected = 0usize;

    for i in 0..(MAX_IMAGE_CUES + extra) {
        let pts = (i as u64) * 1_500;
        dec.push_mkv_block(pts, &small_spu).expect("plafond MAX_IMAGE_CUES sans erreur fatale");
        if (i + 1) % 10_000 == 0 {
            total_collected += dec.drain_cues().len();
        }
    }
    assert_eq!(dec.dropped_cues(), extra as u64);
    total_collected += dec.finish().len();
    assert_eq!(total_collected, MAX_IMAGE_CUES);
}

// =================================================================================================
// Plafonds section 4.3 : reutilisation directe de `subtitles/image.rs::validate`
// =================================================================================================

#[test]
fn given_dimensions_overflow_u32_when_validees_via_socle_image_then_dimension_overflow_distinct_de_pixel_count_mismatch()
 {
    let mut img = sample_valid_image();
    img.rect.width = 70_000;
    img.rect.height = 70_000;
    assert_eq!(img.validate(), Err(ImageError::DimensionOverflow));
}

#[test]
fn given_chaque_plafond_section_4_3_depasse_when_valide_via_socle_image_then_erreur_exacte() {
    // Dimension nulle.
    let mut cue = sample_valid_cue();
    cue.images[0].rect.width = 0;
    assert_eq!(cue.validate(), Err(ImageError::EmptyRect));

    // Cote > 4 096.
    let mut img = sample_valid_image();
    img.rect.width = u32::from(MAX_IMAGE_DIM) + 1;
    img.rect.height = 1;
    assert_eq!(img.validate(), Err(ImageError::DimensionTooLarge));

    // Aire > 4 Mpx (2 001 x 2 000 = 4 002 000 > 4 000 000).
    let mut img = sample_valid_image();
    img.canvas_width = 2_001;
    img.canvas_height = 2_000;
    img.rect = SubtitleRect { x: 0, y: 0, width: 2_001, height: 2_000 };
    assert_eq!(img.validate(), Err(ImageError::AreaTooLarge));

    // Rectangle hors du canevas.
    let mut cue = sample_valid_cue();
    cue.images[0].rect.x = 718; // 718 + 4 = 722 > 720
    assert_eq!(cue.validate(), Err(ImageError::OutOfBounds));

    // Palette vide.
    let mut cue = sample_valid_cue();
    cue.images[0].palette.clear();
    assert_eq!(cue.validate(), Err(ImageError::EmptyPalette));

    // Palette > 256 entrees.
    let mut cue = sample_valid_cue();
    cue.images[0].palette = vec![Rgba::default(); MAX_PALETTE_ENTRIES + 1];
    assert_eq!(cue.validate(), Err(ImageError::PaletteTooLarge));

    // Nombre de pixels incoherent.
    let mut cue = sample_valid_cue();
    cue.images[0].pixels.pop();
    assert_eq!(cue.validate(), Err(ImageError::PixelCountMismatch));

    // Index de palette hors bornes.
    let mut cue = sample_valid_cue();
    cue.images[0].pixels[0] = 4; // palette.len() == 4
    assert_eq!(cue.validate(), Err(ImageError::InvalidPixelIndex));

    // Ordre temporel invalide (start >= end).
    let mut cue = sample_valid_cue();
    cue.end_ms = cue.start_ms;
    assert_eq!(cue.validate(), Err(ImageError::InvalidTimingOrder));

    // Horodatage > 7 jours.
    let mut cue = sample_valid_cue();
    cue.start_ms = MAX_TIME_MS;
    cue.end_ms = MAX_TIME_MS + 1;
    assert_eq!(cue.validate(), Err(ImageError::TimestampOutOfRange));

    // Duree > 1 heure.
    let mut cue = sample_valid_cue();
    cue.start_ms = 1_000;
    cue.end_ms = 1_000 + MAX_CUE_DURATION_MS + 1;
    assert_eq!(cue.validate(), Err(ImageError::CueTooLong));

    // Trop d'images dans une ImageCue (> 16).
    let cue_too_many =
        ImageCue { start_ms: 1_000, end_ms: 3_000, images: vec![sample_valid_image(); MAX_IMAGES_PER_CUE + 1] };
    assert_eq!(cue_too_many.validate(), Err(ImageError::TooManyImages));
    let cue_ok = ImageCue { start_ms: 1_000, end_ms: 3_000, images: vec![sample_valid_image(); MAX_IMAGES_PER_CUE] };
    assert_eq!(cue_ok.validate(), Ok(()));
}

// =================================================================================================
// Lot ST.14 : indicateur is_partially_read() sur VobSubDecoder
// =================================================================================================

#[test]
fn given_vobsub_flux_sain_ou_depassement_budget_et_cues_then_is_partially_read_exact() {
    // Flux sain : is_partially_read() == false.
    let mut healthy = VobSubDecoder::from_codec_private(sample_idx_header().as_bytes()).expect("idx valide");
    healthy.push_mkv_block(1_000, &sample_spu_4x2(Some(90))).expect("spu valide");
    assert!(!healthy.is_partially_read(), "flux sain ne doit pas etre partiellement lu");

    // Depassement du budget memoire vivant (32 Mio) : is_partially_read() == true.
    let big_idx = "size: 2000x1000\n";
    let top = [0x00, 0x01].repeat(500);
    let bottom = [0x00, 0x01].repeat(500);
    let big_spu = build_spu(0, 0, 1999, 999, [0, 1, 2, 3], [0, 15, 15, 15], &top, &bottom, 0, Some(90), false, false);
    let mut over_budget = VobSubDecoder::from_codec_private(big_idx.as_bytes()).expect("idx valide");
    for i in 0..20u64 {
        over_budget.push_mkv_block(i * 2_000 + 1_000, &big_spu).expect("bloc valide");
    }
    assert!(over_budget.budget_discarded_packets() > 0);
    assert!(over_budget.is_partially_read(), "depassement budget doit marquer la piste partiellement lue");

    // Depassement de MAX_IMAGE_CUES : is_partially_read() == true.
    let tiny_spu = sample_spu_4x2(Some(90));
    let mut over_cues = VobSubDecoder::from_codec_private(sample_idx_header().as_bytes()).expect("idx valide");
    for i in 0..(MAX_IMAGE_CUES as u64 + 5) {
        over_cues.push_mkv_block(i * 100 + 100, &tiny_spu).expect("bloc valide");
        if i % 1_000 == 999 {
            let _ = over_cues.drain_cues();
        }
    }
    assert!(over_cues.dropped_cues() > 0);
    assert!(over_cues.is_partially_read(), "depassement MAX_IMAGE_CUES doit marquer la piste partiellement lue");
}
