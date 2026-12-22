//! Tests TDD du lot F.6b.2 : demultiplexeur video AVI MPEG-4 Part 2 (Xvid/DivX) dans `utsushi-analyze`.
//!
//! Donnees fictives et generees uniquement (`ZZ-TEST-*`), 0 `unsafe`, aucune dependance nouvelle.

use std::io::Cursor;

use utsushi_analyze::demux::DemuxPacket;
use utsushi_analyze::demux::avi::AviDemuxer;
use utsushi_ipc::mpeg4::{VopType, find_and_parse_vol};
use utsushi_ipc::{Codec, ErrorCode};

/// Ecrivain bit a bit pour construire des en-tetes VOL MPEG-4 Part 2 synthetiques.
struct BitWriter {
    bytes: Vec<u8>,
    cur: u8,
    bits: u8,
}

impl BitWriter {
    fn new() -> Self {
        Self { bytes: Vec::new(), cur: 0, bits: 0 }
    }

    fn write_bits(&mut self, value: u32, count: u8) {
        for i in (0..count).rev() {
            let bit = ((value >> i) & 1) as u8;
            self.cur = (self.cur << 1) | bit;
            self.bits += 1;
            if self.bits == 8 {
                self.bytes.push(self.cur);
                self.cur = 0;
                self.bits = 0;
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.cur <<= 8 - self.bits;
            self.bytes.push(self.cur);
        }
        self.bytes
    }
}

fn build_vol(width: u16, height: u16, qpel: bool, gmc: bool, interlaced: bool) -> Vec<u8> {
    let mut out = vec![0x00, 0x00, 0x01, 0x20];
    let mut bw = BitWriter::new();
    bw.write_bits(0, 1); // random_accessible_vol
    bw.write_bits(1, 8); // video_object_type_indication
    bw.write_bits(1, 1); // is_object_layer_identifier = 1
    bw.write_bits(2, 4); // verid = 2 (pour QPel / GMC)
    bw.write_bits(1, 3); // priority
    bw.write_bits(1, 4); // aspect_ratio_info = 1:1
    bw.write_bits(1, 1); // vol_control_parameters = 1
    bw.write_bits(1, 2); // chroma_format = 4:2:0
    bw.write_bits(0, 1); // low_delay
    bw.write_bits(0, 1); // vbv_parameters = 0
    bw.write_bits(0, 2); // shape = rectangular
    bw.write_bits(1, 1); // marker
    bw.write_bits(30_000, 16); // vop_time_increment_resolution
    bw.write_bits(1, 1); // marker
    bw.write_bits(0, 1); // fixed_vop_rate = 0
    bw.write_bits(1, 1); // marker
    bw.write_bits(u32::from(width), 13);
    bw.write_bits(1, 1); // marker
    bw.write_bits(u32::from(height), 13);
    bw.write_bits(1, 1); // marker
    bw.write_bits(u32::from(interlaced), 1);
    bw.write_bits(1, 1); // obmc_disable
    let sprite_enable = if gmc { 2 } else { 0 };
    bw.write_bits(sprite_enable, 2);
    if gmc {
        bw.write_bits(1, 6); // no_of_sprite_warping_points
        bw.write_bits(0, 2); // sprite_warping_accuracy
        bw.write_bits(0, 1); // sprite_brightness_change
    }
    bw.write_bits(0, 1); // not_8_bit = 0
    bw.write_bits(0, 1); // quant_type = 0
    bw.write_bits(u32::from(qpel), 1); // quarter_sample
    bw.write_bits(1, 1); // complexity_estimation_disable
    bw.write_bits(1, 1); // resync_marker_disable
    bw.write_bits(0, 1); // data_partitioned = 0
    bw.write_bits(0, 1); // newpred_enable = 0 (verid = 2)
    bw.write_bits(0, 1); // reduced_resolution_vop_enable = 0 (verid = 2)
    bw.write_bits(0, 1); // scalability = 0
    out.extend_from_slice(&bw.finish());
    out
}

/// Construit un en-tete VOP MPEG-4 Part 2 conforme ISO/IEC 14496-2 6.2.5 pour `vop_time_increment_resolution = 30_000`
/// (15 bits de `vop_time_increment`).
fn make_vop(vop_type: VopType, payload: &[u8]) -> Vec<u8> {
    let type_bits = match vop_type {
        VopType::I => 0u32,
        VopType::P => 1,
        VopType::B => 2,
        VopType::S => 3,
    };
    let mut bw = BitWriter::new();
    bw.write_bits(type_bits, 2); // vop_coding_type
    bw.write_bits(0, 1); // modulo_time_base = 0
    bw.write_bits(1, 1); // marker_bit
    bw.write_bits(0, 15); // vop_time_increment (15 bits pour res = 30_000)
    bw.write_bits(1, 1); // marker_bit
    bw.write_bits(1, 1); // vop_coded = 1
    let mut out = vec![0x00, 0x00, 0x01, 0xB6];
    out.extend_from_slice(&bw.finish());
    out.extend_from_slice(payload);
    out
}

/// N-VOP minimal de 7 octets (packed bitstream Xvid, `vop_coded = 0`, conforme ISO/IEC 14496-2 6.2.5).
fn make_nvop() -> Vec<u8> {
    let mut bw = BitWriter::new();
    bw.write_bits(1, 2); // vop_coding_type = P
    bw.write_bits(0, 1); // modulo_time_base = 0
    bw.write_bits(1, 1); // marker_bit
    bw.write_bits(0, 15); // vop_time_increment
    bw.write_bits(1, 1); // marker_bit
    bw.write_bits(0, 1); // vop_coded = 0 (N-VOP)
    let mut out = vec![0x00, 0x00, 0x01, 0xB6];
    out.extend_from_slice(&bw.finish());
    out
}

fn push_chunk(dst: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) {
    dst.extend_from_slice(id);
    dst.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
    dst.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        dst.push(0);
    }
}

fn make_list(list_type: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(4 + body.len());
    payload.extend_from_slice(list_type);
    payload.extend_from_slice(body);
    let mut out = Vec::new();
    push_chunk(&mut out, b"LIST", &payload);
    out
}

struct Mpeg4AviSpec<'a> {
    fourcc: [u8; 4],
    width: u32,
    height: u32,
    scale: u32,
    rate: u32,
    strf_extra: &'a [u8],
    /// `(payload, idx1_keyframe_flag)` pour chaque chunk `00dc`.
    frames: &'a [(Vec<u8>, bool)],
    with_idx1: bool,
}

fn build_mpeg4_avi(spec: &Mpeg4AviSpec<'_>) -> Vec<u8> {
    let mut avih = [0u8; 56];
    let us_per_frame = if spec.rate > 0 {
        u32::try_from((u64::from(spec.scale) * 1_000_000) / u64::from(spec.rate)).unwrap_or(33_333)
    } else {
        33_333
    };
    avih[0..4].copy_from_slice(&us_per_frame.to_le_bytes());
    avih[16..20].copy_from_slice(&u32::try_from(spec.frames.len()).unwrap().to_le_bytes());
    avih[24..28].copy_from_slice(&1u32.to_le_bytes());
    avih[32..36].copy_from_slice(&spec.width.to_le_bytes());
    avih[36..40].copy_from_slice(&spec.height.to_le_bytes());

    let mut strh = [0u8; 56];
    strh[0..4].copy_from_slice(b"vids");
    strh[4..8].copy_from_slice(&spec.fourcc);
    strh[20..24].copy_from_slice(&spec.scale.to_le_bytes());
    strh[24..28].copy_from_slice(&spec.rate.to_le_bytes());
    strh[32..36].copy_from_slice(&u32::try_from(spec.frames.len()).unwrap().to_le_bytes());

    let mut strf = vec![0u8; 40 + spec.strf_extra.len()];
    strf[0..4].copy_from_slice(&40u32.to_le_bytes());
    strf[4..8].copy_from_slice(&(spec.width as i32).to_le_bytes());
    strf[8..12].copy_from_slice(&(spec.height as i32).to_le_bytes());
    strf[12..14].copy_from_slice(&1u16.to_le_bytes());
    strf[14..16].copy_from_slice(&24u16.to_le_bytes());
    strf[16..20].copy_from_slice(&spec.fourcc);
    strf[40..].copy_from_slice(spec.strf_extra);

    let mut strl_body = Vec::new();
    push_chunk(&mut strl_body, b"strh", &strh);
    push_chunk(&mut strl_body, b"strf", &strf);

    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&make_list(b"strl", &strl_body));

    let mut movi_body = Vec::new();
    let mut idx1_body = Vec::new();
    for (data, is_key) in spec.frames {
        let off = 4u32 + u32::try_from(movi_body.len()).unwrap();
        push_chunk(&mut movi_body, b"00dc", data);
        idx1_body.extend_from_slice(b"00dc");
        let flags: u32 = if *is_key { 0x10 } else { 0 };
        idx1_body.extend_from_slice(&flags.to_le_bytes());
        idx1_body.extend_from_slice(&off.to_le_bytes());
        idx1_body.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
    }

    let mut riff_payload = b"AVI ".to_vec();
    riff_payload.extend_from_slice(&make_list(b"hdrl", &hdrl_body));
    riff_payload.extend_from_slice(&make_list(b"movi", &movi_body));
    if spec.with_idx1 {
        push_chunk(&mut riff_payload, b"idx1", &idx1_body);
    }

    let mut avi = b"RIFF".to_vec();
    avi.extend_from_slice(&u32::try_from(riff_payload.len()).unwrap().to_le_bytes());
    avi.extend_from_slice(&riff_payload);
    avi
}

fn drain_packets(demux: &mut AviDemuxer<Cursor<Vec<u8>>>) -> Vec<DemuxPacket> {
    std::iter::from_fn(|| demux.next_packet().expect("paquet valide")).collect()
}

/// F.6b.2 : GIVEN un AVI Xvid valide avec VOL dans le premier I-VOP, un chunk `00dc` vide,
/// un N-VOP de 7 octets et une seconde image cle WHEN on le lit et on fait un `Seek`
/// THEN le VOL est extrait dans `codec_private`, le chunk vide avance l'indice sans etre emis,
/// le N-VOP est emis tel quel, `dts_us == None`, et `discontinuity == true` apres `Seek`.
#[test]
fn f6b2_given_valid_xvid_with_empty_chunk_and_nvop_when_demuxed_and_seeked_then_contract_holds() {
    let vol = build_vol(512, 272, false, false, false);
    let mut key0 = vol.clone();
    key0.extend_from_slice(&make_vop(VopType::I, b"ZZ-TEST-key0"));
    let p1 = make_vop(VopType::P, b"ZZ-TEST-p1");
    let nvop2 = make_nvop();
    let empty3 = Vec::new();
    let key4 = make_vop(VopType::I, b"ZZ-TEST-key4");
    let p5 = make_vop(VopType::P, b"ZZ-TEST-p5");

    let frames = vec![
        (key0.clone(), true),
        (p1.clone(), false),
        (nvop2.clone(), false),
        (empty3, false),
        (key4.clone(), true),
        (p5.clone(), false),
    ];

    for fourcc in [*b"XVID", *b"DIVX", *b"DX50", *b"MP4V", *b"FMP4"] {
        let avi = build_mpeg4_avi(&Mpeg4AviSpec {
            fourcc,
            width: 512,
            height: 272,
            scale: 1001,
            rate: 30_000,
            strf_extra: &[],
            frames: &frames,
            with_idx1: true,
        });
        let mut demux = AviDemuxer::open(Cursor::new(avi)).expect("ouverture AVI MPEG-4");
        let cfg = demux.video_config();
        assert_eq!(cfg.codec, Codec::Mpeg4Part2);
        assert_eq!((cfg.width, cfg.height), (512, 272));
        let parsed_vol = find_and_parse_vol(&cfg.codec_private).expect("VOL valide dans codec_private");
        assert_eq!((parsed_vol.width, parsed_vol.height), (512, 272));

        let pkts = drain_packets(&mut demux);
        // 6 chunks dont 1 vide (indice 3) -> 5 paquets emis ; N-VOP (indice 2) conserve tel quel !
        assert_eq!(pkts.len(), 5, "fourcc={fourcc:?}");
        assert_eq!(pkts[0].data, key0);
        assert!(pkts[0].is_keyframe);
        assert!(!pkts[0].discontinuity);
        assert_eq!(pkts[2].data, nvop2, "N-VOP doit etre emis tel quel");
        assert!(!pkts[2].is_keyframe);
        assert_eq!(pkts[3].data, key4);
        assert!(pkts[3].is_keyframe);
        // Horodatages : floor(idx * 1001 * 1_000_000 / 30_000) pour idx = 0, 1, 2, 4, 5
        let expected_pts: Vec<i64> = [0i64, 1, 2, 4, 5].iter().map(|&i| (i * 1001 * 1_000_000) / 30_000).collect();
        let got_pts: Vec<i64> = pkts.iter().map(|p| p.pts_us).collect();
        assert_eq!(got_pts, expected_pts);
        assert!(pkts.iter().all(|p| p.dts_us.is_none()), "dts_us doit toujours etre None");

        // Seek vers l'indice 4 (~133 466 us) : atterrit sur key4 avec discontinuity = true.
        demux.seek(140_000).expect("seek sur key4");
        let after = drain_packets(&mut demux);
        assert_eq!(after.len(), 2);
        assert_eq!(after[0].data, key4);
        assert!(after[0].is_keyframe);
        assert!(after[0].discontinuity, "premier paquet apres Seek doit avoir discontinuity = true");
        assert!(!after[1].discontinuity, "paquet suivant ne doit plus avoir discontinuity");
    }
}

/// F.6b.2 : GIVEN un chunk marque `AVIIF_KEYFRAME` dans `idx1` mais contenant un VOP P (faux drapeau)
/// WHEN on demultiplexe ou qu'on fait un `Seek` THEN ce chunk ne sert jamais de point d'entree.
/// Et si aucune vraie image cle (VOP I) n'existe, `open()` renvoie `CorruptMedia`.
#[test]
fn f6b2_given_fake_aviif_keyframe_when_opened_or_seeked_then_never_used_as_entry_point() {
    let vol = build_vol(320, 240, false, false, false);
    let fake_key0 = make_vop(VopType::P, b"ZZ-TEST-fake-key0");
    let true_key1 = make_vop(VopType::I, b"ZZ-TEST-true-key1");
    let fake_key2 = make_vop(VopType::P, b"ZZ-TEST-fake-key2");

    // Cas 1 : faux keyframe en 0 et 2, vrai VOP I en 1.
    let avi = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &vol,
        frames: &[(fake_key0.clone(), true), (true_key1.clone(), true), (fake_key2.clone(), true)],
        with_idx1: true,
    });
    let mut demux = AviDemuxer::open(Cursor::new(avi)).expect("ouverture avec 1 vraie cle");
    let pkts = drain_packets(&mut demux);
    assert_eq!(pkts.len(), 2, "doit demarrer a l'indice 1 (vrai VOP I), pas a 0");
    assert_eq!(pkts[0].data, true_key1);
    assert!(pkts[0].is_keyframe);
    assert_eq!(pkts[1].data, fake_key2);
    assert!(!pkts[1].is_keyframe, "faux drapeau idx1 ne doit pas produire is_keyframe = true");

    // Seek a 80 ms (indice 2, qui a un faux drapeau idx1) -> doit atterrir sur indice 1 (vrai VOP I).
    demux.seek(80_000).expect("seek sur faux keyframe");
    let after = drain_packets(&mut demux);
    assert_eq!(after[0].data, true_key1);
    assert!(after[0].is_keyframe);
    assert!(after[0].discontinuity);

    // Cas 2 : uniquement des faux drapeaux idx1 (aucun VOP I) -> CorruptMedia.
    let no_key_avi = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &vol,
        frames: &[(fake_key0, true), (fake_key2, true)],
        with_idx1: true,
    });
    let err = AviDemuxer::open(Cursor::new(no_key_avi)).err().expect("aucune vraie cle -> CorruptMedia");
    assert_eq!(err.code(), ErrorCode::CorruptMedia);
}

/// F.6b.2 : GIVEN un VOL avec QPel, GMC, dimensions excessives ou un codec voisin (`DIV3`/`MP43`)
/// WHEN on ouvre `AviDemuxer` THEN refus type sans panique.
#[test]
fn f6b2_given_qpel_gmc_oversized_or_div3_when_opened_then_typed_rejection() {
    let valid_vop = make_vop(VopType::I, b"ZZ-TEST-I");

    // 1. QPel -> UnsupportedProfile
    let qpel_vol = build_vol(320, 240, true, false, false);
    let avi_qpel = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &qpel_vol,
        frames: &[(valid_vop.clone(), true)],
        with_idx1: true,
    });
    assert_eq!(AviDemuxer::open(Cursor::new(avi_qpel)).err().map(|e| e.code()), Some(ErrorCode::UnsupportedProfile));

    // 2. GMC -> UnsupportedProfile
    let gmc_vol = build_vol(320, 240, false, true, false);
    let avi_gmc = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &gmc_vol,
        frames: &[(valid_vop.clone(), true)],
        with_idx1: true,
    });
    assert_eq!(AviDemuxer::open(Cursor::new(avi_gmc)).err().map(|e| e.code()), Some(ErrorCode::UnsupportedProfile));

    // 3. Dimensions > MAX_DIMENSION -> LimitExceeded
    let ok_vol = build_vol(320, 240, false, false, false);
    let avi_huge = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: utsushi_ipc::limits::MAX_DIMENSION + 2,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &ok_vol,
        frames: &[(valid_vop.clone(), true)],
        with_idx1: true,
    });
    assert_eq!(AviDemuxer::open(Cursor::new(avi_huge)).err().map(|e| e.code()), Some(ErrorCode::LimitExceeded));

    // 4. Codecs voisins MSMPEG4v1/v2/v3 refuses -> UnsupportedFormat
    for fourcc in [*b"DIV3", *b"DIV4", *b"DIV5", *b"MP42", *b"MP43", *b"MPG4"] {
        let avi_div3 = build_mpeg4_avi(&Mpeg4AviSpec {
            fourcc,
            width: 320,
            height: 240,
            scale: 1,
            rate: 25,
            strf_extra: &ok_vol,
            frames: &[(valid_vop.clone(), true)],
            with_idx1: true,
        });
        assert_eq!(
            AviDemuxer::open(Cursor::new(avi_div3)).err().map(|e| e.code()),
            Some(ErrorCode::UnsupportedFormat),
            "fourcc={fourcc:?} doit rester refuse"
        );
    }

    // 5. dwScale == 0 ou dwRate == 0 ou fichier tronque -> CorruptMedia sans panique
    let avi_zero_scale = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 0,
        rate: 25,
        strf_extra: &ok_vol,
        frames: &[(valid_vop.clone(), true)],
        with_idx1: true,
    });
    assert_eq!(AviDemuxer::open(Cursor::new(avi_zero_scale)).err().map(|e| e.code()), Some(ErrorCode::CorruptMedia));

    let avi_valid = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &ok_vol,
        frames: &[(valid_vop, true)],
        with_idx1: true,
    });
    let truncated = avi_valid[..48].to_vec();
    assert_eq!(AviDemuxer::open(Cursor::new(truncated)).err().map(|e| e.code()), Some(ErrorCode::CorruptMedia));
}

/// F.6b.2 (Astra #1) : `idx1` avec entree fausse (FourCC/taille), en double ou en desordre -> repli borne `movi` ;
/// si `movi` echoue aussi -> erreur typee.
#[test]
fn f6b2_idx1_false_duplicate_or_out_of_order_falls_back_to_movi_or_errors() {
    let vol = build_vol(320, 240, false, false, false);
    let k0 = make_vop(VopType::I, b"ZZ-TEST-k0");
    let p1 = make_vop(VopType::P, b"ZZ-TEST-p1");
    let p2 = make_vop(VopType::P, b"ZZ-TEST-p2");
    let frames = vec![(k0.clone(), true), (p1.clone(), false), (p2.clone(), false)];
    let base_avi = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &vol,
        frames: &frames,
        with_idx1: true,
    });
    let idx1_pos = base_avi.windows(4).rposition(|w| w == b"idx1").unwrap() + 8;
    let e0 = idx1_pos;
    let e1 = idx1_pos + 16;

    // 1. Taille fausse dans idx1 -> repli movi OK.
    let mut wrong_size = base_avi.clone();
    wrong_size[e1 + 12..e1 + 16].copy_from_slice(&3u32.to_le_bytes());
    let mut d = AviDemuxer::open(Cursor::new(wrong_size)).expect("repli movi taille fausse");
    assert_eq!(drain_packets(&mut d).len(), 3);

    // 2. Doublon dans idx1 -> repli movi OK (exactement 3 paquets, pas 4 ni doublon).
    let mut dup = base_avi.clone();
    let copy_e0 = dup[e0..e0 + 16].to_vec();
    dup[e1..e1 + 16].copy_from_slice(&copy_e0);
    let mut d = AviDemuxer::open(Cursor::new(dup)).expect("repli movi doublon");
    let pkts = drain_packets(&mut d);
    assert_eq!(pkts.len(), 3);
    assert_eq!(pkts[1].data, p1);

    // 3. Desordre dans idx1 (e0 et e1 permutees) -> repli movi OK dans le bon ordre.
    let mut swapped = base_avi.clone();
    let a = swapped[e0..e0 + 16].to_vec();
    let b = swapped[e1..e1 + 16].to_vec();
    swapped[e0..e0 + 16].copy_from_slice(&b);
    swapped[e1..e1 + 16].copy_from_slice(&a);
    let mut d = AviDemuxer::open(Cursor::new(swapped)).expect("repli movi desordre");
    let pkts = drain_packets(&mut d);
    assert_eq!(pkts.len(), 3);
    assert_eq!(pkts[0].data, k0);
    assert_eq!(pkts[1].data, p1);

    // 4. idx1 faux + movi egalement corrompu -> erreur typee CorruptMedia.
    let mut both_broken = base_avi.clone();
    both_broken[e1 + 12..e1 + 16].copy_from_slice(&3u32.to_le_bytes());
    let dc_pos = both_broken.windows(4).position(|w| w == b"00dc").unwrap();
    both_broken[dc_pos + 4..dc_pos + 8].copy_from_slice(&0x00FF_FFFFu32.to_le_bytes());
    assert_eq!(AviDemuxer::open(Cursor::new(both_broken)).err().map(|e| e.code()), Some(ErrorCode::CorruptMedia));

    // 5. idx1 incomplet (chunk video manquant au milieu ou a la fin) -> repli movi OK (tous les 3 paquets).
    let drop_entry = |src: &[u8], idx: usize| -> Vec<u8> {
        let tag = src.windows(4).rposition(|w| w == b"idx1").unwrap();
        let len = u32::from_le_bytes(src[tag + 4..tag + 8].try_into().unwrap()) as usize;
        let start = tag + 8;
        let end = start + len;
        let rm = start + idx * 16;
        let mut out = Vec::with_capacity(src.len() - 16);
        out.extend_from_slice(&src[..rm]);
        out.extend_from_slice(&src[rm + 16..end]);
        out.extend_from_slice(&src[end..]);
        out[tag + 4..tag + 8].copy_from_slice(&((len - 16) as u32).to_le_bytes());
        let new_riff_len = (out.len() - 8) as u32;
        out[4..8].copy_from_slice(&new_riff_len.to_le_bytes());
        out
    };
    let mut d_mid = AviDemuxer::open(Cursor::new(drop_entry(&base_avi, 1))).expect("idx1 sans chunk milieu");
    let pkts_mid = drain_packets(&mut d_mid);
    assert_eq!(pkts_mid.len(), 3);
    assert_eq!(pkts_mid[1].data, p1);
    assert_eq!(pkts_mid[2].data, p2);

    let mut d_last = AviDemuxer::open(Cursor::new(drop_entry(&base_avi, 2))).expect("idx1 sans dernier chunk");
    let pkts_last = drain_packets(&mut d_last);
    assert_eq!(pkts_last.len(), 3);
    assert_eq!(pkts_last[2].data, p2);
}

/// F.6b.2 (Astra #2) : OpenDML `RIFF....AVIX` sur MPEG-4 Part 2 est refuse avec UnsupportedFormat.
#[test]
fn f6b2_given_opendml_avix_mpeg4_when_opened_then_unsupported_format() {
    let vol = build_vol(320, 240, false, false, false);
    let k0 = make_vop(VopType::I, b"ZZ-TEST-k0");
    let mut avi = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &vol,
        frames: &[(k0, true)],
        with_idx1: true,
    });
    let avix_body = make_list(b"movi", &[]);
    let mut avix_payload = b"AVIX".to_vec();
    avix_payload.extend_from_slice(&avix_body);
    avi.extend_from_slice(b"RIFF");
    avi.extend_from_slice(&u32::try_from(avix_payload.len()).unwrap().to_le_bytes());
    avi.extend_from_slice(&avix_payload);

    assert_eq!(AviDemuxer::open(Cursor::new(avi)).err().map(|e| e.code()), Some(ErrorCode::UnsupportedFormat));
}

/// F.6b.2 (Astra #7) : numerotation unifiee des `strl` (`00dc`, `02dc` et `strl` sans `strh`).
#[test]
fn f6b2_track_numbering_00dc_02dc_and_strl_without_strh() {
    let vol = build_vol(320, 240, false, false, false);
    let k0 = make_vop(VopType::I, b"ZZ-TEST-k0");
    let make_avi = |prefix_slots: &[Option<&[u8; 4]>]| -> Vec<u8> {
        let vid_slot = prefix_slots.len();
        let mut avih = [0u8; 56];
        avih[0..4].copy_from_slice(&40_000u32.to_le_bytes());
        avih[16..20].copy_from_slice(&1u32.to_le_bytes());
        avih[24..28].copy_from_slice(&u32::try_from(vid_slot + 1).unwrap().to_le_bytes());
        avih[32..36].copy_from_slice(&320u32.to_le_bytes());
        avih[36..40].copy_from_slice(&240u32.to_le_bytes());

        let mut hdrl_body = Vec::new();
        push_chunk(&mut hdrl_body, b"avih", &avih);
        for slot in prefix_slots {
            match slot {
                None => {
                    let mut empty = Vec::new();
                    push_chunk(&mut empty, b"JUNK", &[0u8; 8]);
                    hdrl_body.extend_from_slice(&make_list(b"strl", &empty));
                }
                Some(fcc) => {
                    let mut sh = [0u8; 56];
                    sh[0..4].copy_from_slice(*fcc);
                    let mut body = Vec::new();
                    push_chunk(&mut body, b"strh", &sh);
                    hdrl_body.extend_from_slice(&make_list(b"strl", &body));
                }
            }
        }
        let mut vid_strh = [0u8; 56];
        vid_strh[0..4].copy_from_slice(b"vids");
        vid_strh[4..8].copy_from_slice(b"XVID");
        vid_strh[20..24].copy_from_slice(&1u32.to_le_bytes());
        vid_strh[24..28].copy_from_slice(&25u32.to_le_bytes());
        vid_strh[32..36].copy_from_slice(&1u32.to_le_bytes());
        let mut vid_strf = vec![0u8; 40 + vol.len()];
        vid_strf[0..4].copy_from_slice(&40u32.to_le_bytes());
        vid_strf[4..8].copy_from_slice(&320i32.to_le_bytes());
        vid_strf[8..12].copy_from_slice(&240i32.to_le_bytes());
        vid_strf[12..14].copy_from_slice(&1u16.to_le_bytes());
        vid_strf[14..16].copy_from_slice(&24u16.to_le_bytes());
        vid_strf[16..20].copy_from_slice(b"XVID");
        vid_strf[40..].copy_from_slice(&vol);
        let mut vid_strl = Vec::new();
        push_chunk(&mut vid_strl, b"strh", &vid_strh);
        push_chunk(&mut vid_strl, b"strf", &vid_strf);
        hdrl_body.extend_from_slice(&make_list(b"strl", &vid_strl));

        let chunk_id = [b'0' + (vid_slot / 10) as u8, b'0' + (vid_slot % 10) as u8, b'd', b'c'];
        let mut movi_body = Vec::new();
        push_chunk(&mut movi_body, &chunk_id, &k0);

        let mut riff_payload = b"AVI ".to_vec();
        riff_payload.extend_from_slice(&make_list(b"hdrl", &hdrl_body));
        riff_payload.extend_from_slice(&make_list(b"movi", &movi_body));
        let mut avi = b"RIFF".to_vec();
        avi.extend_from_slice(&u32::try_from(riff_payload.len()).unwrap().to_le_bytes());
        avi.extend_from_slice(&riff_payload);
        avi
    };

    // Piste 0 (`00dc`), piste 2 (`02dc`), et piste 1 apres `strl` sans `strh` (`01dc`).
    for slots in [&[][..], &[Some(b"auds"), Some(b"txts")][..], &[None][..]] {
        let mut d = AviDemuxer::open(Cursor::new(make_avi(slots))).expect("ouverture slot video");
        let pkts = drain_packets(&mut d);
        assert_eq!(pkts.len(), 1);
        assert_eq!(pkts[0].data, k0);
    }
}

/// F.6b.2 : un VOL repete en cours de flux avec des parametres differents est refuse.
#[test]
fn f6b2_given_changed_vol_mid_stream_when_demuxed_then_error() {
    let vol1 = build_vol(320, 240, false, false, false);
    let vol2 = build_vol(640, 480, false, false, false);
    let k0 = make_vop(VopType::I, b"ZZ-TEST-k0");
    let mut k1_changed = vol2;
    k1_changed.extend_from_slice(&make_vop(VopType::I, b"ZZ-TEST-k1"));
    let avi = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &vol1,
        frames: &[(k0, true), (k1_changed, true)],
        with_idx1: true,
    });
    let mut d = AviDemuxer::open(Cursor::new(avi)).expect("ouverture avant changement VOL");
    assert!(d.next_packet().expect("paquet 0 OK").is_some());
    let err = d.next_packet().expect_err("changement de VOL doit echouer");
    assert_eq!(err.code(), ErrorCode::CorruptMedia);
}

/// Source instrumentee comptant les appels `read` et `seek` pour prouver O(1) seeks a l'ouverture `idx1`.
struct CountingReader {
    inner: Cursor<Vec<u8>>,
    reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    seeks: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl CountingReader {
    fn new(
        bytes: Vec<u8>,
    ) -> (Self, std::sync::Arc<std::sync::atomic::AtomicUsize>, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seeks = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        (Self { inner: Cursor::new(bytes), reads: reads.clone(), seeks: seeks.clone() }, reads, seeks)
    }
}

impl std::io::Read for CountingReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.inner.read(buf)
    }
}

impl std::io::Seek for CountingReader {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        self.seeks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.inner.seek(pos)
    }
}

/// F.6b.2 (`utsushi-riff`) : a l'ouverture avec `idx1`, le nombre d'appels `read`/`seek` ne croit pas
/// avec le nombre de chunks (hormis la lecture sequentielle de `idx1` par blocs de 64 Kio).
#[test]
fn f6b2_open_with_idx1_io_calls_do_not_scale_with_chunk_count() {
    use std::sync::atomic::Ordering;

    let vol = build_vol(320, 240, false, false, false);
    let key = make_vop(VopType::I, b"ZZ-TEST-K");
    let p = make_vop(VopType::P, b"ZZ-TEST-P");

    let measure = |n_chunks: usize| -> (usize, usize) {
        let frames: Vec<(Vec<u8>, bool)> =
            (0..n_chunks).map(|i| if i % 10 == 0 { (key.clone(), true) } else { (p.clone(), false) }).collect();
        let avi = build_mpeg4_avi(&Mpeg4AviSpec {
            fourcc: *b"XVID",
            width: 320,
            height: 240,
            scale: 1,
            rate: 25,
            strf_extra: &vol,
            frames: &frames,
            with_idx1: true,
        });
        let (reader, reads, seeks) = CountingReader::new(avi);
        let _demux = AviDemuxer::open(reader).expect("ouverture AVI");
        (reads.load(Ordering::Relaxed), seeks.load(Ordering::Relaxed))
    };

    // 200 chunks (idx1 = 3 200 o -> 1 bloc 64 Kio) vs 4 000 chunks (idx1 = 64 000 o -> 1 bloc 64 Kio).
    let (reads_200, seeks_200) = measure(200);
    let (reads_4000, seeks_4000) = measure(4_000);
    assert_eq!(seeks_4000, seeks_200, "le nombre de seeks ne doit pas croitre avec le nombre de chunks");
    assert_eq!(reads_4000, reads_200, "le nombre de reads ne doit pas croitre tant que idx1 tient dans 1 bloc 64 Kio");

    // 10 000 chunks (idx1 = 160 000 o -> 3 blocs 64 Kio) vs 20 000 chunks (320 000 o -> 5 blocs 64 Kio) :
    // au plus +1 seek pour revenir a idx1 apres resolve_idx1_base, puis 0 seek supplementaire ensuite.
    let (reads_10000, seeks_10000) = measure(10_000);
    let (reads_20000, seeks_20000) = measure(20_000);
    assert!(seeks_10000 <= seeks_200 + 1, "au plus +1 seek pour reprendre idx1 apres resolve_idx1_base");
    assert_eq!(seeks_20000, seeks_10000, "0 seek supplementaire entre 10 000 et 20 000 chunks");
    assert_eq!(reads_10000, reads_200 + 2, "seulement +2 lectures sequentielles 64 Kio pour 3 blocs");
    assert_eq!(reads_20000, reads_10000 + 2, "seulement +2 lectures sequentielles 64 Kio pour 5 blocs");
}

/// F.6b.2 (`utsushi-riff`) : un en-tete RIFF reel different de l'index au milieu du flux renvoie
/// `CorruptMedia` exact a la lecture, sans repli en cours de lecture.
#[test]
fn f6b2_mid_stream_header_mismatch_returns_corrupt_media_without_fallback() {
    let vol = build_vol(320, 240, false, false, false);
    let k0 = make_vop(VopType::I, b"ZZ-TEST-k0");
    let p1 = make_vop(VopType::P, b"ZZ-TEST-p1");
    let p2 = make_vop(VopType::P, b"ZZ-TEST-p2");
    let base_avi = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &vol,
        frames: &[(k0.clone(), true), (p1.clone(), false), (p2.clone(), false)],
        with_idx1: true,
    });

    // Trouve la position du 2e chunk `00dc` (p1) dans `movi`.
    let first_dc = base_avi.windows(4).position(|w| w == b"00dc").unwrap();
    let second_dc = first_dc + 4 + base_avi[first_dc + 4..].windows(4).position(|w| w == b"00dc").unwrap();

    // Cas A : FourCC reel mute en `99xx` au milieu du flux (meme taille -> idx1 continu a l'ouverture).
    let mut bad_fourcc = base_avi.clone();
    bad_fourcc[second_dc..second_dc + 4].copy_from_slice(b"99xx");
    let mut d = AviDemuxer::open(Cursor::new(bad_fourcc)).expect("ouverture sans sondage du milieu");
    assert_eq!(d.next_packet().expect("paquet 0 OK").unwrap().data, k0);
    let err = d.next_packet().expect_err("ecart FourCC reel au milieu -> CorruptMedia");
    assert_eq!(err.code(), ErrorCode::CorruptMedia);

    // Cas B : taille reelle dans l'en-tete du 2e chunk mutee -> CorruptMedia exact a la lecture.
    let mut bad_size = base_avi;
    bad_size[second_dc + 4..second_dc + 8].copy_from_slice(&((p1.len() as u32) + 1).to_le_bytes());
    let mut d = AviDemuxer::open(Cursor::new(bad_size)).expect("ouverture sans sondage du milieu");
    assert_eq!(d.next_packet().expect("paquet 0 OK").unwrap().data, k0);
    let err = d.next_packet().expect_err("ecart taille reelle au milieu -> CorruptMedia");
    assert_eq!(err.code(), ErrorCode::CorruptMedia);
}

/// Construit un AVI MPEG-4 Part 2 avec `strh.fccHandler` et `strf.biCompression` distincts.
fn build_mpeg4_avi_with_handler(handler: [u8; 4], spec: &Mpeg4AviSpec<'_>) -> Vec<u8> {
    let mut avi = build_mpeg4_avi(spec);
    let strh_pos = avi.windows(4).position(|w| w == b"strh").unwrap();
    avi[strh_pos + 12..strh_pos + 16].copy_from_slice(&handler);
    avi
}

/// Point 1 : GIVEN une entree `idx1` de taille 0 qui masque un chunk reel de 124 octets (taille reelle != 0)
/// WHEN on ouvre l'AVI (avant la 1re cle) ou qu'on lit le paquet (apres la 1re cle)
/// THEN `CorruptMedia` exact est renvoye (le chunk ne disparait pas silencieusement).
#[test]
fn f6b2_empty_idx1_entry_hiding_real_chunk_returns_corrupt_media() {
    let vol = build_vol(320, 240, false, false, false);
    let k0 = make_vop(VopType::I, b"ZZ-TEST-k0");
    let p2 = make_vop(VopType::P, b"ZZ-TEST-p2");

    // Cas A : entree vide a l'indice 0 (avant la 1re cle a l'indice 1) avec taille reelle mutee a 124.
    // Note : pour que resolve_idx1_base reussisse sur la 1re entree, on place un chunk `01wb` en 0
    // ou on mute l'entree 1 (vide) avant la 1re cle en 2.
    let avi_before_key = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &vol,
        frames: &[(p2.clone(), false), (Vec::new(), false), (k0.clone(), true)],
        with_idx1: true,
    });
    let first_dc = avi_before_key.windows(4).position(|w| w == b"00dc").unwrap();
    let second_dc = first_dc + 4 + avi_before_key[first_dc + 4..].windows(4).position(|w| w == b"00dc").unwrap();
    let mut mutated_before = avi_before_key;
    mutated_before[second_dc + 4..second_dc + 8].copy_from_slice(&124u32.to_le_bytes());
    let err = AviDemuxer::open(Cursor::new(mutated_before)).err().expect("taille reelle 124 != 0 a open()");
    assert_eq!(err.code(), ErrorCode::CorruptMedia);

    // Cas B : entree vide a l'indice 1 (apres la 1re cle en 0) avec taille reelle mutee a 124.
    let avi_after_key = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &vol,
        frames: &[(k0.clone(), true), (Vec::new(), false), (p2, false)],
        with_idx1: true,
    });
    let first_dc = avi_after_key.windows(4).position(|w| w == b"00dc").unwrap();
    let second_dc = first_dc + 4 + avi_after_key[first_dc + 4..].windows(4).position(|w| w == b"00dc").unwrap();
    let mut mutated_after = avi_after_key;
    mutated_after[second_dc + 4..second_dc + 8].copy_from_slice(&124u32.to_le_bytes());
    let mut d = AviDemuxer::open(Cursor::new(mutated_after)).expect("ouverture avant chunk vide mute");
    assert_eq!(d.next_packet().expect("paquet 0 OK").unwrap().data, k0);
    let err = d.next_packet().expect_err("taille reelle 124 != 0 a next_packet()");
    assert_eq!(err.code(), ErrorCode::CorruptMedia);
}

/// Point 4 : GIVEN un `idx1` sans aucun drapeau `AVIIF_KEYFRAME` (ou dont la 1re image I n'est pas marquee)
/// WHEN on ouvre l'AVI et qu'on fait un `Seek`
/// THEN l'ouverture trouve la 1re vraie image I sans perdre le debut et le `Seek` trouve la vraie cle precedente.
#[test]
fn f6b2_idx1_without_keyframe_flags_opens_and_seeks_bounded() {
    let vol = build_vol(320, 240, false, false, false);
    let k0 = make_vop(VopType::I, b"ZZ-TEST-k0-unflagged");
    let p1 = make_vop(VopType::P, b"ZZ-TEST-p1");
    let k2 = make_vop(VopType::I, b"ZZ-TEST-k2-unflagged");
    let p3 = make_vop(VopType::P, b"ZZ-TEST-p3");

    // Cas A : aucun drapeau AVIIF_KEYFRAME dans tout idx1.
    let avi_none = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &vol,
        frames: &[(k0.clone(), false), (p1.clone(), false), (k2.clone(), false), (p3.clone(), false)],
        with_idx1: true,
    });
    let mut d = AviDemuxer::open(Cursor::new(avi_none.clone())).expect("idx1 sans AVIIF_KEYFRAME doit s'ouvrir");
    // Seek AVANT toute lecture (k2 encore non verifie) -> doit trouver la vraie cle k2 (indice 2).
    d.seek(120_000).expect("seek sans drapeau idx1 avant lecture");
    let after = drain_packets(&mut d);
    assert_eq!(after.len(), 2);
    assert_eq!(after[0].data, k2);
    assert!(after[0].is_keyframe);
    assert!(after[0].discontinuity);

    // Lecture complete depuis le debut sur une instance neuve : toutes les 4 images sont emises.
    let mut d_full = AviDemuxer::open(Cursor::new(avi_none)).expect("ouverture complete sans AVIIF_KEYFRAME");
    let pkts = drain_packets(&mut d_full);
    assert_eq!(pkts.len(), 4, "toutes les images a partir de la 1re I doivent etre emises");
    assert_eq!(pkts[0].data, k0);
    assert!(pkts[0].is_keyframe);
    assert_eq!(pkts[2].data, k2);
    assert!(pkts[2].is_keyframe);

    // Cas B : 1re image I non marquee, 2e image I marquee -> ne doit pas perdre le debut.
    let avi_first_unflagged = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &vol,
        frames: &[(k0.clone(), false), (p1, false), (k2, true), (p3, false)],
        with_idx1: true,
    });
    let mut d2 = AviDemuxer::open(Cursor::new(avi_first_unflagged)).expect("ouverture 1re I non marquee");
    let pkts2 = drain_packets(&mut d2);
    assert_eq!(pkts2.len(), 4, "le debut avant la cle marquee ne doit pas etre perdu");
    assert_eq!(pkts2[0].data, k0);
}

/// Point 5 : GIVEN un `strf` `DIV3`, `MP43` ou `MPG4` avec `strh` handler `XVID`
/// WHEN on ouvre `AviDemuxer` THEN refus `UnsupportedFormat` ;
/// et GIVEN un `strf` nul `[0; 4]` avec handler `XVID` THEN ouverture OK.
#[test]
fn f6b2_strf_div3_mp43_mpg4_with_xvid_handler_is_rejected_and_zero_strf_uses_handler() {
    let vol = build_vol(320, 240, false, false, false);
    let k0 = make_vop(VopType::I, b"ZZ-TEST-k0");

    for bad_strf in [*b"DIV3", *b"MP43", *b"MPG4"] {
        let avi = build_mpeg4_avi_with_handler(
            *b"XVID",
            &Mpeg4AviSpec {
                fourcc: bad_strf,
                width: 320,
                height: 240,
                scale: 1,
                rate: 25,
                strf_extra: &vol,
                frames: &[(k0.clone(), true)],
                with_idx1: true,
            },
        );
        assert_eq!(
            AviDemuxer::open(Cursor::new(avi)).err().map(|e| e.code()),
            Some(ErrorCode::UnsupportedFormat),
            "strf={bad_strf:?} + handler=XVID doit etre refuse"
        );
    }

    // strf == [0; 4] avec handler == XVID -> accepte via handler.
    let avi_zero_strf = build_mpeg4_avi_with_handler(
        *b"XVID",
        &Mpeg4AviSpec {
            fourcc: [0; 4],
            width: 320,
            height: 240,
            scale: 1,
            rate: 25,
            strf_extra: &vol,
            frames: &[(k0, true)],
            with_idx1: true,
        },
    );
    let d = AviDemuxer::open(Cursor::new(avi_zero_strf)).expect("strf nul + handler XVID doit s'ouvrir");
    assert_eq!(d.video_config().codec, Codec::Mpeg4Part2);
}

/// Point 6 : GIVEN un AVI a 23,976, 25 et 29,97 i/s
/// WHEN on fait un `Seek` au PTS exact d'une image cle THEN on atterrit sur cette image cle (jamais la precedente).
#[test]
fn f6b2_seek_exact_keyframe_pts_lands_on_that_keyframe_at_23976_25_and_2997_fps() {
    let vol = build_vol(320, 240, false, false, false);
    let frames: Vec<(Vec<u8>, bool)> =
        (0..20).map(|i| (make_vop(VopType::I, format!("ZZ-TEST-frame-{i:02}").as_bytes()), true)).collect();

    for (scale, rate) in [(1001u32, 24_000u32), (1, 25), (1001, 30_000)] {
        let avi = build_mpeg4_avi(&Mpeg4AviSpec {
            fourcc: *b"XVID",
            width: 320,
            height: 240,
            scale,
            rate,
            strf_extra: &vol,
            frames: &frames,
            with_idx1: true,
        });
        let mut demux = AviDemuxer::open(Cursor::new(avi)).expect("ouverture AVI");
        let all = drain_packets(&mut demux);
        assert_eq!(all.len(), frames.len());

        for (i, pkt) in all.iter().enumerate() {
            demux.seek(pkt.pts_us).expect("seek PTS exact");
            let got = demux.next_packet().expect("paquet apres seek").expect("present");
            assert_eq!(got.pts_us, pkt.pts_us, "seek exact sur idx={i} ({scale}/{rate}) doit atterrir sur idx={i}");
            assert_eq!(got.data, frames[i].0);
            if i > 0 {
                demux.seek(pkt.pts_us - 1).expect("seek PTS - 1 us");
                let prev = demux.next_packet().expect("paquet apres seek-1").expect("present");
                assert_eq!(
                    prev.pts_us,
                    all[i - 1].pts_us,
                    "seek a pts-1 sur idx={i} ({scale}/{rate}) doit atterrir sur idx={}",
                    i - 1
                );
            }
        }
    }
}

/// Point 2 : defenses complementaires dans `AviDemuxer` MPEG-4 Part 2 :
/// entrelace, dimensions impaires, desaccord dimensions VOL/strf, borne PTS / overflow,
/// et ecart d'en-tete au `Seek`.
#[test]
fn f6b2_defenses_interlaced_odd_dims_vol_mismatch_pts_overflow_and_seek_header_mismatch() {
    let valid_vop = make_vop(VopType::I, b"ZZ-TEST-I");

    // 1. VOL entrelace -> UnsupportedProfile
    let interlaced_vol = build_vol(320, 240, false, false, true);
    let avi_interlaced = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &interlaced_vol,
        frames: &[(valid_vop.clone(), true)],
        with_idx1: true,
    });
    assert_eq!(
        AviDemuxer::open(Cursor::new(avi_interlaced)).err().map(|e| e.code()),
        Some(ErrorCode::UnsupportedProfile)
    );

    // 2. Dimensions impaires -> CorruptMedia (InvalidDimensions)
    let odd_vol = build_vol(321, 240, false, false, false);
    let avi_odd = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 321,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &odd_vol,
        frames: &[(valid_vop.clone(), true)],
        with_idx1: true,
    });
    assert_eq!(AviDemuxer::open(Cursor::new(avi_odd)).err().map(|e| e.code()), Some(ErrorCode::CorruptMedia));

    // 3. Desaccord dimensions VOL (640x480) vs strf (320x240) -> CorruptMedia
    let vol_640 = build_vol(640, 480, false, false, false);
    let avi_mismatch = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &vol_640,
        frames: &[(valid_vop.clone(), true)],
        with_idx1: true,
    });
    assert_eq!(AviDemuxer::open(Cursor::new(avi_mismatch)).err().map(|e| e.code()), Some(ErrorCode::CorruptMedia));

    // 4. Borne PTS / depassement MAX_POSITION_US -> CorruptMedia (InvalidTimestamp)
    let ok_vol = build_vol(320, 240, false, false, false);
    let avi_pts_overflow = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: u32::MAX,
        rate: 1,
        strf_extra: &ok_vol,
        frames: &[(valid_vop.clone(), true), (valid_vop.clone(), true)],
        with_idx1: true,
    });
    assert_eq!(AviDemuxer::open(Cursor::new(avi_pts_overflow)).err().map(|e| e.code()), Some(ErrorCode::CorruptMedia));

    // 5. Ecart d'en-tete RIFF au Seek sur un chunk marque AVIIF_KEYFRAME -> CorruptMedia
    let k1 = make_vop(VopType::I, b"ZZ-TEST-k1");
    let avi_seek = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &ok_vol,
        frames: &[(valid_vop, true), (k1, true)],
        with_idx1: true,
    });
    let first_dc = avi_seek.windows(4).position(|w| w == b"00dc").unwrap();
    let second_dc = first_dc + 4 + avi_seek[first_dc + 4..].windows(4).position(|w| w == b"00dc").unwrap();
    let mut bad_seek = avi_seek;
    bad_seek[second_dc..second_dc + 4].copy_from_slice(b"99xx");
    let mut d = AviDemuxer::open(Cursor::new(bad_seek)).expect("ouverture OK avant seek");
    let err = d.seek(40_000).expect_err("seek sur en-tete mute doit echouer");
    assert_eq!(err.code(), ErrorCode::CorruptMedia);
}

/// Point 2 & 4 : bornes `MAX_KEYFRAME_SCAN` (ouverture et seek) et `MAX_CODEC_PRIVATE_BYTES` (`strf` extradata).
#[test]
fn f6b2_defenses_keyframe_scan_bound_and_codec_private_limit() {
    use std::sync::atomic::Ordering;

    let vol = build_vol(320, 240, false, false, false);
    let k0 = make_vop(VopType::I, b"ZZ-TEST-k0");
    let p = make_vop(VopType::P, b"ZZ-TEST-p");

    // 1. strf extradata > MAX_CODEC_PRIVATE_BYTES -> LimitExceeded
    let mut huge_extra = vol.clone();
    huge_extra.resize(utsushi_analyze::limits::MAX_CODEC_PRIVATE_BYTES + 1, 0);
    let avi_huge_extra = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &huge_extra,
        frames: &[(k0.clone(), true)],
        with_idx1: true,
    });
    assert_eq!(AviDemuxer::open(Cursor::new(avi_huge_extra)).err().map(|e| e.code()), Some(ErrorCode::LimitExceeded));

    // 2. Recherche bornee a l'ouverture (1005 P-frames puis 1 I-frame au-dela de MAX_KEYFRAME_SCAN=1000) -> CorruptMedia
    let mut frames_open: Vec<(Vec<u8>, bool)> = (0..1005).map(|_| (p.clone(), false)).collect();
    frames_open.push((k0.clone(), true));
    let avi_far_key = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &vol,
        frames: &frames_open,
        with_idx1: true,
    });
    let (reader, reads, _) = CountingReader::new(avi_far_key);
    assert_eq!(AviDemuxer::open(reader).err().map(|e| e.code()), Some(ErrorCode::CorruptMedia));
    assert!(reads.load(Ordering::Relaxed) <= 1050, "ouverture doit rester bornee par MAX_KEYFRAME_SCAN");

    // 3. Recherche bornee au seek (I en 0, puis 1005 P sans AVIIF_KEYFRAME) -> retombe sur 0 sans scanner plus de 1000 chunks
    let mut frames_seek: Vec<(Vec<u8>, bool)> = Vec::with_capacity(1006);
    frames_seek.push((k0.clone(), false));
    for _ in 0..1005 {
        frames_seek.push((p.clone(), false));
    }
    let avi_seek_bound = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &vol,
        frames: &frames_seek,
        with_idx1: true,
    });
    let (reader, reads, _) = CountingReader::new(avi_seek_bound);
    let mut d = AviDemuxer::open(reader).expect("ouverture OK sur I en 0");
    let before = reads.load(Ordering::Relaxed);
    d.seek(1005 * 40_000).expect("seek borne OK");
    let delta = reads.load(Ordering::Relaxed) - before;
    assert!(delta <= 1000, "seek doit rester borne par MAX_KEYFRAME_SCAN (delta={delta})");
    let first = d.next_packet().expect("paquet 0").expect("present");
    assert_eq!(first.data, k0);
}

/// Point 3 (`container.rs:606`) : source synthetique virtuelle (sans allouer le fichier en RAM) avec
/// `MAX_LONG_INDEX_ENTRIES + 50_000` entrees video `00dc` dans `idx1`. Prouve que `parse_idx1`
/// rejette des `MAX_LONG_INDEX_ENTRIES` entrees gardees sans lire le reste de `idx1`.
#[test]
fn f6b2_idx1_enforces_max_long_index_entries_inside_parse_idx1() {
    use std::io::{Read, Seek, SeekFrom};

    const TOTAL_ENTRIES: u64 = utsushi_analyze::limits::MAX_LONG_INDEX_ENTRIES as u64 + 50_000;
    const CHUNK_DISK_BYTES: u64 = 8; // chunk `00dc` de taille 0 (8 octets)

    let vol = build_vol(320, 240, false, false, false);
    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&40_000u32.to_le_bytes());
    avih[24..28].copy_from_slice(&1u32.to_le_bytes());
    avih[32..36].copy_from_slice(&320u32.to_le_bytes());
    avih[36..40].copy_from_slice(&240u32.to_le_bytes());
    let mut strh = [0u8; 56];
    strh[0..4].copy_from_slice(b"vids");
    strh[4..8].copy_from_slice(b"XVID");
    strh[20..24].copy_from_slice(&1u32.to_le_bytes());
    strh[24..28].copy_from_slice(&25u32.to_le_bytes());
    let mut strf = vec![0u8; 40 + vol.len()];
    strf[0..4].copy_from_slice(&40u32.to_le_bytes());
    strf[4..8].copy_from_slice(&320i32.to_le_bytes());
    strf[8..12].copy_from_slice(&240i32.to_le_bytes());
    strf[12..14].copy_from_slice(&1u16.to_le_bytes());
    strf[14..16].copy_from_slice(&24u16.to_le_bytes());
    strf[16..20].copy_from_slice(b"XVID");
    strf[40..].copy_from_slice(&vol);
    let mut strl_body = Vec::new();
    push_chunk(&mut strl_body, b"strh", &strh);
    push_chunk(&mut strl_body, b"strf", &strf);
    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&make_list(b"strl", &strl_body));
    let hdrl = make_list(b"hdrl", &hdrl_body);

    let movi_body_len = TOTAL_ENTRIES * CHUNK_DISK_BYTES;
    let idx1_body_len = TOTAL_ENTRIES * 16;
    let riff_payload_len = 4 + hdrl.len() as u64 + 12 + movi_body_len + 8 + idx1_body_len;

    let mut prefix = Vec::new();
    prefix.extend_from_slice(b"RIFF");
    prefix.extend_from_slice(&u32::try_from(riff_payload_len).unwrap().to_le_bytes());
    prefix.extend_from_slice(b"AVI ");
    prefix.extend_from_slice(&hdrl);
    prefix.extend_from_slice(b"LIST");
    prefix.extend_from_slice(&u32::try_from(4 + movi_body_len).unwrap().to_le_bytes());
    prefix.extend_from_slice(b"movi");

    let movi_start = prefix.len() as u64;
    let idx1_hdr_start = movi_start + movi_body_len;
    let idx1_body_start = idx1_hdr_start + 8;
    let total_len = idx1_body_start + idx1_body_len;

    struct VirtualAvi {
        prefix: Vec<u8>,
        movi_start: u64,
        idx1_hdr_start: u64,
        idx1_body_start: u64,
        idx1_body_len: u32,
        total_len: u64,
        pos: u64,
        max_idx1_offset_read: u64,
    }

    impl Read for VirtualAvi {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            if self.pos >= self.total_len {
                return Ok(0);
            }
            let avail = usize::try_from(self.total_len - self.pos).unwrap_or(usize::MAX).min(out.len());
            let mut written = 0usize;
            while written < avail {
                let p = self.pos + written as u64;
                if p < self.movi_start {
                    let n = (self.movi_start - p) as usize;
                    let take = n.min(avail - written);
                    out[written..written + take].copy_from_slice(&self.prefix[p as usize..p as usize + take]);
                    written += take;
                } else if p < self.idx1_hdr_start {
                    let rel = (p - self.movi_start) % 8;
                    let chunk = [b'0', b'0', b'd', b'c', 0, 0, 0, 0];
                    let take = (8 - rel as usize).min(avail - written);
                    out[written..written + take].copy_from_slice(&chunk[rel as usize..rel as usize + take]);
                    written += take;
                } else if p < self.idx1_body_start {
                    let mut hdr = [0u8; 8];
                    hdr[0..4].copy_from_slice(b"idx1");
                    hdr[4..8].copy_from_slice(&self.idx1_body_len.to_le_bytes());
                    let rel = (p - self.idx1_hdr_start) as usize;
                    let take = (8 - rel).min(avail - written);
                    out[written..written + take].copy_from_slice(&hdr[rel..rel + take]);
                    written += take;
                } else {
                    let idx_rel = p - self.idx1_body_start;
                    let entry_idx = idx_rel / 16;
                    let off_in_entry = (idx_rel % 16) as usize;
                    let chunk_off = 4u32 + (entry_idx * CHUNK_DISK_BYTES) as u32;
                    let mut entry = [0u8; 16];
                    entry[0..4].copy_from_slice(b"00dc");
                    entry[8..12].copy_from_slice(&chunk_off.to_le_bytes());
                    let take = (16 - off_in_entry).min(avail - written);
                    out[written..written + take].copy_from_slice(&entry[off_in_entry..off_in_entry + take]);
                    written += take;
                    self.max_idx1_offset_read = self.max_idx1_offset_read.max(idx_rel + take as u64);
                }
            }
            self.pos += written as u64;
            Ok(written)
        }
    }

    impl Seek for VirtualAvi {
        fn seek(&mut self, from: SeekFrom) -> std::io::Result<u64> {
            let next = match from {
                SeekFrom::Start(p) => p as i64,
                SeekFrom::End(d) => self.total_len as i64 + d,
                SeekFrom::Current(d) => self.pos as i64 + d,
            };
            self.pos = u64::try_from(next).unwrap_or(0);
            Ok(self.pos)
        }
    }

    let mut reader = VirtualAvi {
        prefix,
        movi_start,
        idx1_hdr_start,
        idx1_body_start,
        idx1_body_len: u32::try_from(idx1_body_len).unwrap(),
        total_len,
        pos: 0,
        max_idx1_offset_read: 0,
    };
    let err = AviDemuxer::open(&mut reader).err().expect("doit refuser > MAX_LONG_INDEX_ENTRIES");
    assert_eq!(err.code(), ErrorCode::LimitExceeded);
    // parse_idx1 doit s'arreter des MAX_LONG_INDEX_ENTRIES (1 bloc de 64 Kio pres), sans lire les 50 000 suivantes.
    let expected_stop = (utsushi_analyze::limits::MAX_LONG_INDEX_ENTRIES as u64 + 4096) * 16;
    assert!(
        reader.max_idx1_offset_read <= expected_stop,
        "parse_idx1 a lu trop loin ({} > {expected_stop})",
        reader.max_idx1_offset_read
    );
}

/// Point 4 : GIVEN un `idx1` partiellement marque (seule la 1re cle est marquee, mais une vraie I non marquee
/// existe plus pres de la cible) WHEN on fait un `Seek` THEN on atterrit sur cette vraie I plus proche ;
/// et GIVEN un fichier bien marque THEN le cout I/O au `Seek` reste faible et borne.
#[test]
fn f6b2_seek_partially_flagged_idx1_finds_closer_unflagged_keyframe_and_well_flagged_stays_cheap() {
    use std::sync::atomic::Ordering;

    let vol = build_vol(320, 240, false, false, false);
    let k0 = make_vop(VopType::I, b"ZZ-TEST-k0");
    let k20 = make_vop(VopType::I, b"ZZ-TEST-k20-unflagged");
    let p = make_vop(VopType::P, b"ZZ-TEST-p");

    // (a) Seule la cle 0 est marquee, mais une vraie I non marquee est en 20 ; cible = 25 -> atterrit sur 20.
    let mut partial_frames: Vec<(Vec<u8>, bool)> = (0..30)
        .map(|i| match i {
            0 => (k0.clone(), true),
            20 => (k20.clone(), false),
            _ => (p.clone(), false),
        })
        .collect();
    let avi_partial = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &vol,
        frames: &partial_frames,
        with_idx1: true,
    });
    partial_frames.clear();
    let mut d_partial = AviDemuxer::open(Cursor::new(avi_partial)).expect("ouverture idx1 partiellement marque");
    d_partial.seek(25 * 40_000).expect("seek sur cible 25");
    let pkt = d_partial.next_packet().expect("paquet 20").expect("present");
    assert_eq!(pkt.data, k20, "doit atterrir sur la vraie I non marquee en 20, pas en 0");
    assert_eq!(pkt.pts_us, 20 * 40_000);
    assert!(pkt.is_keyframe);
    assert!(pkt.discontinuity);

    // (b) Fichier bien marque (cle marquee toutes les 20 images sur 200 images) ; cible = 185 -> cout faible.
    let well_frames: Vec<(Vec<u8>, bool)> = (0..200)
        .map(|i| {
            if i % 20 == 0 {
                (make_vop(VopType::I, format!("ZZ-TEST-key-{i:03}").as_bytes()), true)
            } else {
                (p.clone(), false)
            }
        })
        .collect();
    let expected_180 = well_frames[180].0.clone();
    let avi_well = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &vol,
        frames: &well_frames,
        with_idx1: true,
    });
    let (reader, reads, _) = CountingReader::new(avi_well);
    let mut d_well = AviDemuxer::open(reader).expect("ouverture fichier bien marque");
    let before = reads.load(Ordering::Relaxed);
    d_well.seek(185 * 40_000).expect("seek cible 185");
    let delta = reads.load(Ordering::Relaxed) - before;
    assert!(delta <= 10, "cout seek sur fichier bien marque doit rester faible (delta={delta})");
    let pkt = d_well.next_packet().expect("paquet 180").expect("present");
    assert_eq!(pkt.data, expected_180);
    assert_eq!(pkt.pts_us, 180 * 40_000);
}

/// Arbitrage Lot A (pt 2a) : GIVEN un AVI avec 600 fausses cles marquees (1..=600) suivies de 600 P non marquees (601..=1200)
/// WHEN on seek en 1200
/// THEN les deux phases partagent UN SEUL budget `MAX_KEYFRAME_SCAN` (<= 1000 lectures au total, pas 1200) et retombent sur 0.
#[test]
fn avi_seek_shares_single_max_keyframe_scan_budget_across_both_phases() {
    use std::sync::atomic::Ordering;

    let vol = build_vol(320, 240, false, false, false);
    let k0 = make_vop(VopType::I, b"ZZ-TEST-k0-shared-budget");
    let p = make_vop(VopType::P, b"ZZ-TEST-p-shared-budget");

    let mut frames: Vec<(Vec<u8>, bool)> = Vec::with_capacity(1201);
    frames.push((k0.clone(), true));
    for _ in 1..=600 {
        frames.push((p.clone(), true)); // faux drapeau AVIIF_KEYFRAME
    }
    for _ in 601..=1200 {
        frames.push((p.clone(), false));
    }

    let avi = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &vol,
        frames: &frames,
        with_idx1: true,
    });
    let (reader, reads, _) = CountingReader::new(avi);
    let mut d = AviDemuxer::open(reader).expect("ouverture OK sur I en 0");
    let before = reads.load(Ordering::Relaxed);
    d.seek(1200 * 40_000).expect("seek borne OK");
    let delta = reads.load(Ordering::Relaxed) - before;
    assert!(delta <= 1000, "le budget MAX_KEYFRAME_SCAN doit etre partage entre les 2 phases (delta={delta})");
    let first = d.next_packet().expect("paquet 0").expect("present");
    assert_eq!(first.data, k0);
    assert_eq!(first.pts_us, 0);
}

/// Arbitrage Lot A (pt 2b) : GIVEN une cle marquee au drapeau faux en 10 et une vraie cle marquee en 5
/// WHEN on seek en 14
/// THEN le seek remonte avant la fausse cle 10 et atterrit sur la vraie cle 5.
#[test]
fn avi_seek_walks_back_past_falsely_marked_keyframe_to_real_previous_keyframe() {
    let vol = build_vol(320, 240, false, false, false);
    let k0 = make_vop(VopType::I, b"ZZ-TEST-k0-false-flag");
    let k5 = make_vop(VopType::I, b"ZZ-TEST-k5-real-key");
    let p = make_vop(VopType::P, b"ZZ-TEST-p-false-flag");

    let mut frames: Vec<(Vec<u8>, bool)> = Vec::with_capacity(15);
    frames.push((k0, true));
    for _ in 1..=4 {
        frames.push((p.clone(), false));
    }
    frames.push((k5.clone(), true));
    for _ in 6..=9 {
        frames.push((p.clone(), false));
    }
    frames.push((p.clone(), true)); // 10 : faux drapeau AVIIF_KEYFRAME
    for _ in 11..=14 {
        frames.push((p.clone(), false));
    }

    let avi = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &vol,
        frames: &frames,
        with_idx1: true,
    });
    let mut d = AviDemuxer::open(Cursor::new(avi)).expect("ouverture OK");
    d.seek(14 * 40_000).expect("seek cible 14");
    let pkt = d.next_packet().expect("paquet 5").expect("present");
    assert_eq!(pkt.data, k5, "doit remonter avant la fausse cle 10 jusqu'a la vraie cle 5");
    assert_eq!(pkt.pts_us, 5 * 40_000);
    assert!(pkt.is_keyframe);
    assert!(pkt.discontinuity);
}

/// GIVEN un AVI avec une vraie cle marquee en 0, une vraie cle marquee en 100, puis 1200 images P non marquees
/// WHEN on seek a la fin (indice 1300)
/// THEN le seek reprend sur la cle marquee en 100 (pas en 0) tout en restant <= MAX_KEYFRAME_SCAN (1000 lectures).
#[test]
fn avi_seek_reserves_budget_for_phase2_marked_keyframe_after_long_p_run() {
    use std::sync::atomic::Ordering;

    let vol = build_vol(320, 240, false, false, false);
    let k0 = make_vop(VopType::I, b"ZZ-TEST-k0-reserve-phase2");
    let k100 = make_vop(VopType::I, b"ZZ-TEST-k100-reserve-phase2");
    let p = make_vop(VopType::P, b"ZZ-TEST-p-reserve-phase2");

    let mut frames: Vec<(Vec<u8>, bool)> = Vec::with_capacity(1301);
    frames.push((k0, true));
    for _ in 1..100 {
        frames.push((p.clone(), false));
    }
    frames.push((k100.clone(), true));
    for _ in 0..1200 {
        frames.push((p.clone(), false));
    }

    let avi = build_mpeg4_avi(&Mpeg4AviSpec {
        fourcc: *b"XVID",
        width: 320,
        height: 240,
        scale: 1,
        rate: 25,
        strf_extra: &vol,
        frames: &frames,
        with_idx1: true,
    });
    let (reader, reads, _) = CountingReader::new(avi);
    let mut d = AviDemuxer::open(reader).expect("ouverture OK sur I en 0");
    let before = reads.load(Ordering::Relaxed);
    d.seek(1300 * 40_000).expect("seek a la fin OK");
    let delta = reads.load(Ordering::Relaxed) - before;
    assert!(delta <= 1000, "le total des lectures des deux phases doit rester <= MAX_KEYFRAME_SCAN (delta={delta})");
    let pkt = d.next_packet().expect("paquet 100").expect("present");
    assert_eq!(pkt.data, k100, "doit reprendre a la cle marquee 100, pas retomber a 0");
    assert_eq!(pkt.pts_us, 100 * 40_000);
    assert!(pkt.is_keyframe);
    assert!(pkt.discontinuity);
}
