//! Tests d'integration AVI OpenDML multi-segments (`RIFF AVI ` + `RIFF AVIX`, `indx` + `ix##`).
//! Couvre les criteres 1 a 5 (sonde + demultiplexeur video MPEG-4 Part 2 et H.264) avec donnees fictives `ZZ-TEST-*`.

use std::io::Cursor;

use utsushi_analyze::demux::avi::AviDemuxer;
use utsushi_analyze::probe;
use utsushi_ipc::{Codec, Container, ErrorCode};

fn push_chunk(dst: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) -> u64 {
    let pos = dst.len() as u64;
    dst.extend_from_slice(id);
    dst.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
    dst.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        dst.push(0);
    }
    pos
}

fn make_list(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(4 + body.len());
    payload.extend_from_slice(kind);
    payload.extend_from_slice(body);
    let mut out = Vec::new();
    push_chunk(&mut out, b"LIST", &payload);
    out
}

fn pack_bits(pairs: &[(u32, u8)]) -> Vec<u8> {
    let mut out = Vec::new();
    let (mut cur, mut bits) = (0u8, 0u8);
    for &(val, count) in pairs {
        for i in (0..count).rev() {
            cur = (cur << 1) | (((val >> i) & 1) as u8);
            bits += 1;
            if bits == 8 {
                out.push(cur);
                cur = 0;
                bits = 0;
            }
        }
    }
    if bits > 0 {
        out.push(cur << (8 - bits));
    }
    out
}

/// Construit un en-tete VOL MPEG-4 Part 2 progressif 320x240 4:2:0 8-bit sans QPel/GMC (res = 25).
fn build_vol_320x240() -> Vec<u8> {
    let mut vol = vec![0x00, 0x00, 0x01, 0x20];
    vol.extend_from_slice(&pack_bits(&[
        (0, 1),
        (1, 8),
        (1, 1),
        (2, 4),
        (1, 3),
        (1, 4),
        (1, 1),
        (1, 2),
        (0, 1),
        (0, 1),
        (0, 2),
        (1, 1),
        (25, 16),
        (1, 1),
        (0, 1),
        (1, 1),
        (320, 13),
        (1, 1),
        (240, 13),
        (1, 1),
        (0, 1),
        (1, 1),
        (0, 2),
        (0, 1),
        (0, 1),
        (0, 1),
        (1, 1),
        (1, 1),
        (0, 1),
        (0, 1),
        (0, 1),
        (0, 1),
    ]));
    vol
}

fn build_vop(is_key: bool, tag: &[u8]) -> Vec<u8> {
    let mut vop = vec![0x00, 0x00, 0x01, 0xB6];
    let coding_type = if is_key { 0u32 } else { 1u32 };
    vop.extend_from_slice(&pack_bits(&[(coding_type, 2), (0, 1), (1, 1), (0, 5), (1, 1), (1, 1)]));
    vop.extend_from_slice(tag);
    vop
}

fn build_opendml_header(longs: u16, sub_type: u8, idx_type: u8, count: u32, id: &[u8; 4], base: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(24);
    out.extend_from_slice(&longs.to_le_bytes());
    out.push(sub_type);
    out.push(idx_type);
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(id);
    out.extend_from_slice(&base.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out
}

/// Construit un AVI OpenDML MPEG-4 Part 2 a `segments.len()` segments (25 fps, 40 ms/image),
/// avec `LIST odml` -> `dmlh`, super-index `indx` et sous-index `ix00` dans chaque segment.
fn build_opendml_mpeg4_avi(segments: &[Vec<(Vec<u8>, bool)>], with_dmlh: bool) -> Vec<u8> {
    let total_frames: u32 = segments.iter().map(|s| s.len() as u32).sum();
    let seg0_frames = segments.first().map_or(0, Vec::len) as u32;
    let vol = build_vol_320x240();

    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&40_000u32.to_le_bytes()); // 25 fps
    avih[16..20].copy_from_slice(&seg0_frames.to_le_bytes()); // avih ne compte que le 1er segment
    avih[24..28].copy_from_slice(&1u32.to_le_bytes());
    avih[32..36].copy_from_slice(&320u32.to_le_bytes());
    avih[36..40].copy_from_slice(&240u32.to_le_bytes());

    let mut strh = [0u8; 56];
    strh[0..4].copy_from_slice(b"vids");
    strh[4..8].copy_from_slice(b"XVID");
    strh[20..24].copy_from_slice(&1u32.to_le_bytes());
    strh[24..28].copy_from_slice(&25u32.to_le_bytes());
    strh[32..36].copy_from_slice(&total_frames.to_le_bytes());

    let mut strf = vec![0u8; 40];
    strf[0..4].copy_from_slice(&40u32.to_le_bytes());
    strf[4..8].copy_from_slice(&320i32.to_le_bytes());
    strf[8..12].copy_from_slice(&240i32.to_le_bytes());
    strf[12..14].copy_from_slice(&1u16.to_le_bytes());
    strf[14..16].copy_from_slice(&24u16.to_le_bytes());
    strf[16..20].copy_from_slice(b"XVID");
    strf.extend_from_slice(&vol);

    let super_len = 24 + segments.len() * 16;
    let indx_placeholder = vec![0u8; super_len];

    let mut strl_body = Vec::new();
    push_chunk(&mut strl_body, b"strh", &strh);
    push_chunk(&mut strl_body, b"strf", &strf);
    push_chunk(&mut strl_body, b"indx", &indx_placeholder);

    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&make_list(b"strl", &strl_body));
    if with_dmlh {
        let mut dmlh = [0u8; 248];
        dmlh[0..4].copy_from_slice(&total_frames.to_le_bytes());
        let mut odml_body = Vec::new();
        push_chunk(&mut odml_body, b"dmlh", &dmlh);
        hdrl_body.extend_from_slice(&make_list(b"odml", &odml_body));
    }
    let hdrl = make_list(b"hdrl", &hdrl_body);

    let mut file = Vec::new();
    let mut super_entries = Vec::new();
    for (seg_idx, frames) in segments.iter().enumerate() {
        let form = if seg_idx == 0 { b"AVI " } else { b"AVIX" };
        let mut body = form.to_vec();
        if seg_idx == 0 {
            body.extend_from_slice(&hdrl);
        }
        let movi_list_pos = (file.len() + 8 + body.len()) as u64;
        let movi_body_start = movi_list_pos + 12;
        let mut movi_body = Vec::new();
        let mut std_entries = Vec::new();
        for (frame, is_key) in frames {
            let chunk_rel = movi_body.len() as u64;
            push_chunk(&mut movi_body, b"00dc", frame);
            let data_rel = (4 + chunk_rel + 8) as u32;
            let dw_size = (frame.len() as u32) | if *is_key { 0 } else { 0x8000_0000 };
            std_entries.extend_from_slice(&data_rel.to_le_bytes());
            std_entries.extend_from_slice(&dw_size.to_le_bytes());
        }
        let ix_abs_pos = movi_body_start + movi_body.len() as u64;
        let mut ix_payload = build_opendml_header(2, 0, 1, frames.len() as u32, b"00dc", movi_list_pos + 8);
        ix_payload.extend_from_slice(&std_entries);
        push_chunk(&mut movi_body, b"ix00", &ix_payload);

        super_entries.extend_from_slice(&ix_abs_pos.to_le_bytes());
        super_entries.extend_from_slice(&((ix_payload.len() + 8) as u32).to_le_bytes());
        super_entries.extend_from_slice(&(frames.len() as u32).to_le_bytes());

        body.extend_from_slice(&make_list(b"movi", &movi_body));
        push_chunk(&mut file, b"RIFF", &body);
    }

    let mut super_index = build_opendml_header(4, 0, 0, segments.len() as u32, b"00dc", 0);
    super_index.extend_from_slice(&super_entries);
    let indx_pos = file.windows(4).position(|w| w == b"indx").expect("indx present");
    let start = indx_pos + 8;
    file[start..start + super_index.len()].copy_from_slice(&super_index);
    file
}

/// Critere 1 : AVI OpenDML 2 segments (`RIFF AVI ` + `RIFF AVIX`) avec `indx` + `ix00` :
/// la sonde renvoie la duree totale sur tous les segments (`dmlh`) et le demux lit toutes les images sans coupure.
#[test]
fn t2_c1_opendml_two_segments_probe_duration_and_demux_all_frames() {
    let seg0 = vec![
        (build_vop(true, b"ZZ-TEST-seg0-f0"), true),
        (build_vop(false, b"ZZ-TEST-seg0-f1"), false),
        (build_vop(false, b"ZZ-TEST-seg0-f2"), false),
    ];
    let seg1 = vec![(build_vop(true, b"ZZ-TEST-seg1-f3"), true), (build_vop(false, b"ZZ-TEST-seg1-f4"), false)];
    let avi = build_opendml_mpeg4_avi(&[seg0, seg1], true);

    // Sonde : 5 images a 40 ms = 200 ms (et non 120 ms du 1er segment).
    let info = probe(&mut Cursor::new(&avi)).expect("sonde OpenDML 2 segments");
    assert_eq!(info.container, Container::Avi);
    assert_eq!(info.duration_ms, 200);
    assert_eq!(info.video.as_ref().map(|v| v.codec), Some(Codec::Mpeg4Part2));

    // Demux video : 5 paquets continus de 0 ms a 160 ms.
    let mut demux = AviDemuxer::open(Cursor::new(&avi)).expect("demux OpenDML 2 segments");
    assert_eq!(demux.video_config().duration_us, 200_000);
    let mut pts_ms = Vec::new();
    let mut payloads = Vec::new();
    while let Some(pkt) = demux.next_packet().expect("paquet valide") {
        pts_ms.push(pkt.pts_us / 1000);
        payloads.push(pkt.data);
    }
    assert_eq!(pts_ms, vec![0, 40, 80, 120, 160]);
    assert!(payloads[0].ends_with(b"ZZ-TEST-seg0-f0"));
    assert!(payloads[3].ends_with(b"ZZ-TEST-seg1-f3"));
    assert!(payloads[4].ends_with(b"ZZ-TEST-seg1-f4"));
}

/// Critere 2 : Seek dans le 2e segment puis retour dans le 1er segment :
/// les images reprennent exactement au bon instant avec `discontinuity = true`.
#[test]
fn t2_c2_opendml_seek_to_second_segment_and_back_to_first() {
    let seg0 = vec![
        (build_vop(true, b"ZZ-TEST-s0-k0"), true),
        (build_vop(false, b"ZZ-TEST-s0-p1"), false),
        (build_vop(false, b"ZZ-TEST-s0-p2"), false),
    ];
    let seg1 = vec![(build_vop(true, b"ZZ-TEST-s1-k3"), true), (build_vop(false, b"ZZ-TEST-s1-p4"), false)];
    let avi = build_opendml_mpeg4_avi(&[seg0, seg1], true);

    let mut demux = AviDemuxer::open(Cursor::new(&avi)).expect("demux OpenDML");
    // Seek dans le 2e segment (160 ms -> image cle k3 a 120 ms).
    demux.seek(160_000).expect("seek seg1");
    let pkt1 = demux.next_packet().expect("ok").expect("pkt k3");
    assert!(pkt1.discontinuity);
    assert!(pkt1.is_keyframe);
    assert_eq!(pkt1.pts_us, 120_000);
    assert!(pkt1.data.ends_with(b"ZZ-TEST-s1-k3"));

    // Retour dans le 1er segment (40 ms -> image cle k0 a 0 ms).
    demux.seek(40_000).expect("seek retour seg0");
    let pkt0 = demux.next_packet().expect("ok").expect("pkt k0");
    assert!(pkt0.discontinuity);
    assert!(pkt0.is_keyframe);
    assert_eq!(pkt0.pts_us, 0);
    assert!(pkt0.data.ends_with(b"ZZ-TEST-s0-k0"));
}

/// Critere 5 : Fichier tronque dans le 2e segment ou segment `AVIX` non couvert par l'index -> refus explicite.
#[test]
fn t2_c5_opendml_truncated_or_uncovered_avix_is_explicitly_rejected() {
    let seg0 = vec![(build_vop(true, b"ZZ-TEST-s0-k0"), true)];
    let seg1 = vec![(build_vop(true, b"ZZ-TEST-s1-k1"), true)];
    let avi = build_opendml_mpeg4_avi(&[seg0, seg1], true);

    // 1. Troncature dans le 2e segment AVIX
    let truncated = &avi[..avi.len() - 10];
    assert_eq!(probe(&mut Cursor::new(truncated)).err().map(|e| e.code()), Some(ErrorCode::CorruptMedia));
    assert_eq!(AviDemuxer::open(Cursor::new(truncated)).err().map(|e| e.code()), Some(ErrorCode::CorruptMedia));

    // 2. Segment AVIX non couvert par le super-index (`nEntriesInUse = 1` au lieu de 2)
    let mut uncovered = avi.clone();
    let indx_pos = uncovered.windows(4).position(|w| w == b"indx").expect("indx");
    uncovered[indx_pos + 12..indx_pos + 16].copy_from_slice(&1u32.to_le_bytes());
    assert_eq!(probe(&mut Cursor::new(&uncovered)).err().map(|e| e.code()), Some(ErrorCode::CorruptMedia));
    assert_eq!(AviDemuxer::open(Cursor::new(&uncovered)).err().map(|e| e.code()), Some(ErrorCode::CorruptMedia));
}

/// Critere 4 : Index OpenDML hostile (boucle de sous-index, debordement 64 bits, offset hors fichier,
/// chevauchement d'entrees, nombre de segments demesure) -> erreur propre sans panique.
#[test]
fn t2_c4_opendml_hostile_indexes_and_too_many_segments_fail_cleanly() {
    let seg0 = vec![(build_vop(true, b"ZZ-TEST-s0-0"), true), (build_vop(false, b"ZZ-TEST-s0-1"), false)];
    let seg1 = vec![(build_vop(true, b"ZZ-TEST-s1-2"), true)];
    let avi = build_opendml_mpeg4_avi(&[seg0, seg1], true);
    let indx_pos = avi.windows(4).position(|w| w == b"indx").expect("indx");
    let e0 = indx_pos + 8 + 24;
    let e1 = e0 + 16;

    // 1. Boucle / doublon de sous-index (entree 1 == entree 0)
    let mut loop_idx = avi.clone();
    let entry0 = loop_idx[e0..e0 + 16].to_vec();
    loop_idx[e1..e1 + 16].copy_from_slice(&entry0);
    assert_eq!(probe(&mut Cursor::new(&loop_idx)).err().map(|e| e.code()), Some(ErrorCode::CorruptMedia));
    assert_eq!(AviDemuxer::open(Cursor::new(&loop_idx)).err().map(|e| e.code()), Some(ErrorCode::CorruptMedia));

    // 2. Debordement 64 bits sur `qwOffset + dwSize`
    let mut ovf = avi.clone();
    ovf[e0..e0 + 8].copy_from_slice(&(u64::MAX - 4).to_le_bytes());
    assert_eq!(probe(&mut Cursor::new(&ovf)).err().map(|e| e.code()), Some(ErrorCode::CorruptMedia));
    assert_eq!(AviDemuxer::open(Cursor::new(&ovf)).err().map(|e| e.code()), Some(ErrorCode::CorruptMedia));

    // 3. Offset hors fichier
    let mut oob = avi.clone();
    let bad_off = (oob.len() as u64) + 512;
    oob[e0..e0 + 8].copy_from_slice(&bad_off.to_le_bytes());
    assert_eq!(probe(&mut Cursor::new(&oob)).err().map(|e| e.code()), Some(ErrorCode::CorruptMedia));
    assert_eq!(AviDemuxer::open(Cursor::new(&oob)).err().map(|e| e.code()), Some(ErrorCode::CorruptMedia));

    // 4. Chevauchement entre deux entrees dans `ix00`
    let mut overlap = avi.clone();
    let qw0 = u64::from_le_bytes(overlap[e0..e0 + 8].try_into().unwrap()) as usize;
    let first_off = overlap[qw0 + 8 + 24..qw0 + 8 + 28].to_vec();
    overlap[qw0 + 8 + 32..qw0 + 8 + 36].copy_from_slice(&first_off);
    assert_eq!(probe(&mut Cursor::new(&overlap)).err().map(|e| e.code()), Some(ErrorCode::CorruptMedia));
    assert_eq!(AviDemuxer::open(Cursor::new(&overlap)).err().map(|e| e.code()), Some(ErrorCode::CorruptMedia));

    // 5. Nombre de segments > MAX_RIFF_SEGMENTS (65 segments) -> LimitExceeded
    let mut too_many = avi;
    let empty_avix = {
        let mut body = b"AVIX".to_vec();
        body.extend_from_slice(&make_list(b"movi", &[]));
        let mut chunk = Vec::new();
        push_chunk(&mut chunk, b"RIFF", &body);
        chunk
    };
    for _ in 0..64 {
        too_many.extend_from_slice(&empty_avix);
    }
    assert_eq!(probe(&mut Cursor::new(&too_many)).err().map(|e| e.code()), Some(ErrorCode::LimitExceeded));
    assert_eq!(AviDemuxer::open(Cursor::new(&too_many)).err().map(|e| e.code()), Some(ErrorCode::LimitExceeded));
}

/// Precision 1 : si `dmlh.dwTotalFrames` contredit l'index OpenDML, l'index fait foi pour la duree
/// dans la sonde comme dans le demux (et `dmlh` ne dimensionne jamais d'allocation).
#[test]
fn t2_p1_contradictory_dmlh_yields_to_opendml_index_duration() {
    let seg0 = vec![
        (build_vop(true, b"ZZ-TEST-dmlh-0"), true),
        (build_vop(false, b"ZZ-TEST-dmlh-1"), false),
        (build_vop(false, b"ZZ-TEST-dmlh-2"), false),
    ];
    let seg1 = vec![(build_vop(true, b"ZZ-TEST-dmlh-3"), true), (build_vop(false, b"ZZ-TEST-dmlh-4"), false)];
    let base = build_opendml_mpeg4_avi(&[seg0, seg1], true);
    let dmlh_pos = base.windows(4).position(|w| w == b"dmlh").expect("dmlh");

    // Teste deux falsifications : `dmlh` largement surestime (999 999) et sous-estime (1).
    for bogus_total in [999_999u32, 1u32] {
        let mut avi = base.clone();
        avi[dmlh_pos + 8..dmlh_pos + 12].copy_from_slice(&bogus_total.to_le_bytes());

        let info = probe(&mut Cursor::new(&avi)).expect("sonde doit primer sur indx");
        assert_eq!(info.duration_ms, 200, "bogus dmlh={bogus_total} ne doit pas ecraser 200 ms");

        let demux = AviDemuxer::open(Cursor::new(&avi)).expect("demux doit primer sur indx");
        assert_eq!(demux.video_config().duration_us, 200_000, "bogus dmlh={bogus_total}");
    }
}

/// Precision 2 : depassement du budget de 500 000 entrees OpenDML -> refus explicite `LimitExceeded`,
/// jamais une fin coupee en silence.
#[test]
fn t2_p2_exceeding_500k_opendml_entries_returns_limit_exceeded() {
    let seg0 = vec![(build_vop(true, b"ZZ-TEST-500k-0"), true)];
    let seg1 = vec![(build_vop(true, b"ZZ-TEST-500k-1"), true)];
    let mut avi = build_opendml_mpeg4_avi(&[seg0, seg1], true);

    let indx_pos = avi.windows(4).position(|w| w == b"indx").expect("indx");
    let e0 = indx_pos + 8 + 24;
    let qw0 = u64::from_le_bytes(avi[e0..e0 + 8].try_into().unwrap()) as usize;
    // Declare 500 001 entrees dans le sous-index `ix00`.
    let over_limit = (utsushi_riff::MAX_OPENDML_INDEX_ENTRIES as u32) + 1;
    avi[qw0 + 8 + 4..qw0 + 8 + 8].copy_from_slice(&over_limit.to_le_bytes());

    assert_eq!(probe(&mut Cursor::new(&avi)).err().map(|e| e.code()), Some(ErrorCode::LimitExceeded));
    assert_eq!(AviDemuxer::open(Cursor::new(&avi)).err().map(|e| e.code()), Some(ErrorCode::LimitExceeded));
}

/// Precision 3 : entrees OpenDML de taille nulle (`size == 0`, images repetees) consecutives dans les
/// deux segments : comptees dans la duree et les horodatages, jamais refusees.
#[test]
fn t2_p3_opendml_zero_size_repeated_frames_count_in_duration_and_pts() {
    // 25 fps (40 ms/image) :
    // seg0 : [0: I-VOP, 1: vide, 2: vide]
    // seg1 : [3: I-VOP, 4: vide, 5: P-VOP]
    // Total = 6 images = 240 ms ; 3 paquets emis aux PTS 0 ms, 120 ms, 200 ms.
    let seg0 = vec![(build_vop(true, b"ZZ-TEST-z0"), true), (Vec::new(), false), (Vec::new(), false)];
    let seg1 =
        vec![(build_vop(true, b"ZZ-TEST-z3"), true), (Vec::new(), false), (build_vop(false, b"ZZ-TEST-z5"), false)];
    let avi = build_opendml_mpeg4_avi(&[seg0, seg1], true);

    let info = probe(&mut Cursor::new(&avi)).expect("sonde OpenDML avec entrees de taille 0");
    assert_eq!(info.duration_ms, 240);

    let mut demux = AviDemuxer::open(Cursor::new(&avi)).expect("demux OpenDML avec entrees de taille 0");
    assert_eq!(demux.video_config().duration_us, 240_000);

    let mut pts_ms = Vec::new();
    while let Some(pkt) = demux.next_packet().expect("lecture valide") {
        pts_ms.push(pkt.pts_us / 1000);
    }
    assert_eq!(pts_ms, vec![0, 120, 200]);
}

/// Critere 6 (manuel `--ignored`) : mesure d'ouverture sur un AVI OpenDML fictif > 1 Gio
/// indique par `UTSUSHI_TEST_LARGE_AVI` (verifie `RIFF AVI ` + `RIFF AVIX`, temps d'ouverture
/// de la sonde et du demux video, et seek dans le 2e segment puis retour dans le 1er).
#[test]
#[ignore]
fn t2_c6_large_opendml_over_1gib_probe_and_video_demux() {
    let path = std::env::var("UTSUSHI_TEST_LARGE_AVI").expect("definir UTSUSHI_TEST_LARGE_AVI");
    let mut file = std::fs::File::open(&path).expect("ouverture fichier temporaire");
    let file_len = file.metadata().expect("metadata").len();
    assert!(file_len > 1024 * 1024 * 1024, "fichier trop petit: {file_len}");

    let segments = utsushi_riff::parse_riff_segments(&mut file, file_len, utsushi_riff::MAX_RIFF_SEGMENTS)
        .expect("parse_riff_segments");
    assert!(segments.len() >= 2, "attendu >= 2 segments RIFF, obtenu {}", segments.len());
    assert!(!segments[0].is_avix && segments[1].is_avix);

    let t0 = std::time::Instant::now();
    let info = probe(&mut file).expect("probe OpenDML > 1 Gio");
    let probe_ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(info.container, Container::Avi);
    assert!(info.duration_ms > 0, "duree nulle");

    let file2 = std::fs::File::open(&path).expect("reouverture fichier");
    let t1 = std::time::Instant::now();
    let mut demux = AviDemuxer::open(file2).expect("AviDemuxer::open > 1 Gio");
    let demux_open_ms = t1.elapsed().as_secs_f64() * 1000.0;
    let total_us = i64::try_from(demux.video_config().duration_us).unwrap_or(0);
    assert!(total_us > 0);
    assert_eq!(info.duration_ms, demux.video_config().duration_us / 1000, "duree sonde == duree demux");

    // Seek vers 75% (2e segment) puis retour vers 10% (1er segment).
    demux.seek(total_us * 3 / 4).expect("seek 75%");
    let pkt_late = demux.next_packet().expect("ok").expect("paquet 2e segment");
    assert!(pkt_late.pts_us >= total_us / 2, "pts_late={}", pkt_late.pts_us);

    demux.seek(total_us / 10).expect("seek 10%");
    let pkt_early = demux.next_packet().expect("ok").expect("paquet 1er segment");
    assert!(pkt_early.pts_us <= total_us / 4, "pts_early={}", pkt_early.pts_us);

    eprintln!(
        "C6_ANALYZE size_bytes={file_len} segments={} avix_count={} probe_duration_ms={} demux_duration_ms={} probe_ms={probe_ms:.2} demux_open_ms={demux_open_ms:.2}",
        segments.len(),
        segments.len().saturating_sub(1),
        info.duration_ms,
        demux.video_config().duration_us / 1000
    );
}

/// Construit un AVI MPEG-4 Part 2 mono-segment avec `indx` ET `idx1` optionnels.
fn build_mono_mpeg4_avi_with_indx_and_idx1(frames: &[(Vec<u8>, bool)], with_indx: bool, with_idx1: bool) -> Vec<u8> {
    let total_frames = frames.len() as u32;
    let vol = build_vol_320x240();

    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&40_000u32.to_le_bytes());
    avih[16..20].copy_from_slice(&total_frames.to_le_bytes());
    avih[24..28].copy_from_slice(&1u32.to_le_bytes());
    avih[32..36].copy_from_slice(&320u32.to_le_bytes());
    avih[36..40].copy_from_slice(&240u32.to_le_bytes());

    let mut strh = [0u8; 56];
    strh[0..4].copy_from_slice(b"vids");
    strh[4..8].copy_from_slice(b"XVID");
    strh[20..24].copy_from_slice(&1u32.to_le_bytes());
    strh[24..28].copy_from_slice(&25u32.to_le_bytes());
    strh[32..36].copy_from_slice(&total_frames.to_le_bytes());

    let mut strf = vec![0u8; 40];
    strf[0..4].copy_from_slice(&40u32.to_le_bytes());
    strf[4..8].copy_from_slice(&320i32.to_le_bytes());
    strf[8..12].copy_from_slice(&240i32.to_le_bytes());
    strf[12..14].copy_from_slice(&1u16.to_le_bytes());
    strf[14..16].copy_from_slice(&24u16.to_le_bytes());
    strf[16..20].copy_from_slice(b"XVID");
    strf.extend_from_slice(&vol);

    let mut strl_body = Vec::new();
    push_chunk(&mut strl_body, b"strh", &strh);
    push_chunk(&mut strl_body, b"strf", &strf);
    if with_indx {
        push_chunk(&mut strl_body, b"indx", &[0u8; 24 + 16]);
    }

    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&make_list(b"strl", &strl_body));
    let hdrl = make_list(b"hdrl", &hdrl_body);

    let mut body = b"AVI ".to_vec();
    body.extend_from_slice(&hdrl);
    let movi_list_pos = (8 + body.len()) as u64;
    let movi_body_start = movi_list_pos + 12;

    let mut movi_body = Vec::new();
    let mut std_entries = Vec::new();
    let mut idx1_entries = Vec::new();
    for (frame, is_key) in frames {
        let chunk_rel = movi_body.len() as u64;
        push_chunk(&mut movi_body, b"00dc", frame);
        let from_movi = (4 + chunk_rel) as u32;
        let data_rel = from_movi + 8;
        let dw_size = (frame.len() as u32) | if *is_key { 0 } else { 0x8000_0000 };
        std_entries.extend_from_slice(&data_rel.to_le_bytes());
        std_entries.extend_from_slice(&dw_size.to_le_bytes());

        idx1_entries.extend_from_slice(b"00dc");
        idx1_entries.extend_from_slice(&(if *is_key { 0x10u32 } else { 0u32 }).to_le_bytes());
        idx1_entries.extend_from_slice(&from_movi.to_le_bytes());
        idx1_entries.extend_from_slice(&(frame.len() as u32).to_le_bytes());
    }

    let ix_abs_pos = movi_body_start + movi_body.len() as u64;
    let mut ix_payload = build_opendml_header(2, 0, 1, total_frames, b"00dc", movi_list_pos + 8);
    ix_payload.extend_from_slice(&std_entries);
    if with_indx {
        push_chunk(&mut movi_body, b"ix00", &ix_payload);
    }
    body.extend_from_slice(&make_list(b"movi", &movi_body));
    if with_idx1 {
        push_chunk(&mut body, b"idx1", &idx1_entries);
    }

    let mut file = Vec::new();
    push_chunk(&mut file, b"RIFF", &body);
    if with_indx {
        let mut super_idx = build_opendml_header(4, 0, 0, 1, b"00dc", 0);
        super_idx.extend_from_slice(&ix_abs_pos.to_le_bytes());
        super_idx.extend_from_slice(&((ix_payload.len() + 8) as u32).to_le_bytes());
        super_idx.extend_from_slice(&total_frames.to_le_bytes());
        let indx_pos = file.windows(4).position(|w| w == b"indx").expect("indx");
        file[indx_pos + 8..indx_pos + 8 + super_idx.len()].copy_from_slice(&super_idx);
    }
    file
}

/// Point 1 : MPEG-4 Part 2 mono-segment avec `indx` depassant 500 000 entrees ET `idx1` valide ->
/// refus `LimitExceeded` (ne jamais ignorer `IndexTooLarge` avant repli `idx1`).
/// + Mono-segment avec `indx` ET `idx1` valides -> accepte.
#[test]
fn p1_mpeg4_mono_segment_with_indx_and_idx1_never_swallows_budget_error() {
    let frames = vec![(build_vop(true, b"ZZ-TEST-m0"), true), (build_vop(false, b"ZZ-TEST-m1"), false)];
    let avi = build_mono_mpeg4_avi_with_indx_and_idx1(&frames, true, true);

    // Cas nominal : mono-segment avec `indx` ET `idx1` -> accepte par sonde et demux.
    let info = probe(&mut Cursor::new(&avi)).expect("sonde mono indx+idx1");
    assert_eq!(info.duration_ms, 80);
    let mut demux = AviDemuxer::open(Cursor::new(&avi)).expect("demux mono indx+idx1");
    let mut count = 0usize;
    while demux.next_packet().expect("ok").is_some() {
        count += 1;
    }
    assert_eq!(count, 2);

    // Falsifie `nEntriesInUse = 500 001` dans `ix00` tout en gardant `idx1` valide :
    // le budget depasse doit etre refuse dans tous les cas (pas de repli silencieux sur `idx1`).
    let mut over = avi;
    let indx_pos = over.windows(4).position(|w| w == b"indx").expect("indx");
    let e0 = indx_pos + 8 + 24;
    let qw0 = u64::from_le_bytes(over[e0..e0 + 8].try_into().unwrap()) as usize;
    over[qw0 + 8 + 4..qw0 + 8 + 8].copy_from_slice(&500_001u32.to_le_bytes());
    assert_eq!(probe(&mut Cursor::new(&over)).err().map(|e| e.code()), Some(ErrorCode::LimitExceeded));
    assert_eq!(AviDemuxer::open(Cursor::new(&over)).err().map(|e| e.code()), Some(ErrorCode::LimitExceeded));
}

/// Point 2 : Controle borne de fin de segment :
/// - son qui continue apres la derniere image (chunks `01wb` en fin de movi) -> accepte ;
/// - chunk video `00dc` non indexe en fin de segment -> refuse (`CorruptMedia`) ;
/// - plus de `MAX_TAIL_SCAN_CHUNKS` (8 193) chunks non-video apres la derniere image :
///   accepte si `strh.dwLength` est couvert par l'index (`dwLength == 2`), refuse (`LimitExceeded`) sinon (`dwLength == 3`).
#[test]
fn p2_tail_scan_accepts_audio_tail_and_rejects_unindexed_video_or_excessive_tail() {
    let build_with_tail = |dw_length: u32, tail_chunks: &[(&[u8; 4], &[u8])]| -> Vec<u8> {
        let vol = build_vol_320x240();
        let mut avih = [0u8; 56];
        avih[0..4].copy_from_slice(&40_000u32.to_le_bytes());
        avih[16..20].copy_from_slice(&1u32.to_le_bytes());
        avih[24..28].copy_from_slice(&1u32.to_le_bytes());
        avih[32..36].copy_from_slice(&320u32.to_le_bytes());
        avih[36..40].copy_from_slice(&240u32.to_le_bytes());
        let mut strh = [0u8; 56];
        strh[0..4].copy_from_slice(b"vids");
        strh[4..8].copy_from_slice(b"XVID");
        strh[20..24].copy_from_slice(&1u32.to_le_bytes());
        strh[24..28].copy_from_slice(&25u32.to_le_bytes());
        strh[32..36].copy_from_slice(&dw_length.to_le_bytes());
        let mut strf = vec![0u8; 40];
        strf[0..4].copy_from_slice(&40u32.to_le_bytes());
        strf[4..8].copy_from_slice(&320i32.to_le_bytes());
        strf[8..12].copy_from_slice(&240i32.to_le_bytes());
        strf[16..20].copy_from_slice(b"XVID");
        strf.extend_from_slice(&vol);
        let mut strl = Vec::new();
        push_chunk(&mut strl, b"strh", &strh);
        push_chunk(&mut strl, b"strf", &strf);
        push_chunk(&mut strl, b"indx", &[0u8; 24 + 32]);
        let mut hdrl_body = Vec::new();
        push_chunk(&mut hdrl_body, b"avih", &avih);
        hdrl_body.extend_from_slice(&make_list(b"strl", &strl));
        let hdrl = make_list(b"hdrl", &hdrl_body);

        let mut file = Vec::new();
        let mut super_entries = Vec::new();
        for seg in 0..2usize {
            let mut body = if seg == 0 { b"AVI ".to_vec() } else { b"AVIX".to_vec() };
            if seg == 0 {
                body.extend_from_slice(&hdrl);
            }
            let movi_list_pos = (file.len() + 8 + body.len()) as u64;
            let movi_body_start = movi_list_pos + 12;
            let mut movi_body = Vec::new();
            let frame = build_vop(true, b"ZZ-TEST-tail-v");
            let chunk_rel = movi_body.len() as u64;
            push_chunk(&mut movi_body, b"00dc", &frame);
            let mut std_entries = Vec::new();
            std_entries.extend_from_slice(&((4 + chunk_rel + 8) as u32).to_le_bytes());
            std_entries.extend_from_slice(&(frame.len() as u32).to_le_bytes());
            if seg == 1 {
                for &(id, payload) in tail_chunks {
                    push_chunk(&mut movi_body, id, payload);
                }
            }
            let ix_abs = movi_body_start + movi_body.len() as u64;
            let mut ix_payload = build_opendml_header(2, 0, 1, 1, b"00dc", movi_list_pos + 8);
            ix_payload.extend_from_slice(&std_entries);
            push_chunk(&mut movi_body, b"ix00", &ix_payload);
            super_entries.extend_from_slice(&ix_abs.to_le_bytes());
            super_entries.extend_from_slice(&((ix_payload.len() + 8) as u32).to_le_bytes());
            super_entries.extend_from_slice(&1u32.to_le_bytes());
            body.extend_from_slice(&make_list(b"movi", &movi_body));
            push_chunk(&mut file, b"RIFF", &body);
        }
        let mut super_idx = build_opendml_header(4, 0, 0, 2, b"00dc", 0);
        super_idx.extend_from_slice(&super_entries);
        let indx_pos = file.windows(4).position(|w| w == b"indx").expect("indx");
        file[indx_pos + 8..indx_pos + 8 + super_idx.len()].copy_from_slice(&super_idx);
        file
    };

    // 1. 100 chunks audio apres la derniere image -> accepte.
    let audio_tail: Vec<(&[u8; 4], &[u8])> = vec![(b"01wb", b"ZZ"); 100];
    let ok_avi = build_with_tail(2, &audio_tail);
    assert_eq!(probe(&mut Cursor::new(&ok_avi)).expect("sonde OK").duration_ms, 80);
    assert!(AviDemuxer::open(Cursor::new(&ok_avi)).is_ok());

    // 2. Chunk video non indexe en fin de segment -> CorruptMedia.
    let unindexed_vid = build_with_tail(2, &[(b"01wb", b"ZZ"), (b"00dc", b"ZZ-unindexed")]);
    assert_eq!(probe(&mut Cursor::new(&unindexed_vid)).err().map(|e| e.code()), Some(ErrorCode::CorruptMedia));
    assert_eq!(AviDemuxer::open(Cursor::new(&unindexed_vid)).err().map(|e| e.code()), Some(ErrorCode::CorruptMedia));

    // 3. > MAX_TAIL_SCAN_CHUNKS (8 193 chunks non-video) avec dwLength == 2 couvert par l'index -> accepte.
    let huge_tail: Vec<(&[u8; 4], &[u8])> = vec![(b"01wb", b"ZZ"); 8_193];
    let ok_over_tail = build_with_tail(2, &huge_tail);
    assert_eq!(probe(&mut Cursor::new(&ok_over_tail)).expect("sonde OK sur dwLength couvert").duration_ms, 80);
    assert!(AviDemuxer::open(Cursor::new(&ok_over_tail)).is_ok());

    // 4. Meme fichier avec dwLength == 3 (> 2 images indexees) -> LimitExceeded.
    let reject_over_tail = build_with_tail(3, &huge_tail);
    assert_eq!(probe(&mut Cursor::new(&reject_over_tail)).err().map(|e| e.code()), Some(ErrorCode::LimitExceeded));
    assert_eq!(
        AviDemuxer::open(Cursor::new(&reject_over_tail)).err().map(|e| e.code()),
        Some(ErrorCode::LimitExceeded)
    );
}

/// Point 3 : La couverture video dans la sonde ne doit jamais etre prouvee par le son seul.
#[test]
fn p3_probe_video_coverage_never_proven_by_audio_index_alone() {
    let vol = build_vol_320x240();
    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&40_000u32.to_le_bytes());
    avih[16..20].copy_from_slice(&1u32.to_le_bytes());
    avih[24..28].copy_from_slice(&2u32.to_le_bytes());
    avih[32..36].copy_from_slice(&320u32.to_le_bytes());
    avih[36..40].copy_from_slice(&240u32.to_le_bytes());
    let mut v_strh = [0u8; 56];
    v_strh[0..4].copy_from_slice(b"vids");
    v_strh[4..8].copy_from_slice(b"XVID");
    v_strh[20..24].copy_from_slice(&1u32.to_le_bytes());
    v_strh[24..28].copy_from_slice(&25u32.to_le_bytes());
    let mut v_strf = vec![0u8; 40];
    v_strf[0..4].copy_from_slice(&40u32.to_le_bytes());
    v_strf[4..8].copy_from_slice(&320i32.to_le_bytes());
    v_strf[8..12].copy_from_slice(&240i32.to_le_bytes());
    v_strf[16..20].copy_from_slice(b"XVID");
    v_strf.extend_from_slice(&vol);
    // Piste video SANS `indx`.
    let mut v_strl = Vec::new();
    push_chunk(&mut v_strl, b"strh", &v_strh);
    push_chunk(&mut v_strl, b"strf", &v_strf);

    // Piste audio AVEC `indx` couvrant les 2 segments.
    let mut a_strh = [0u8; 56];
    a_strh[0..4].copy_from_slice(b"auds");
    a_strh[20..24].copy_from_slice(&1152u32.to_le_bytes());
    a_strh[24..28].copy_from_slice(&48_000u32.to_le_bytes());
    let mut a_strf = [0u8; 30];
    a_strf[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
    a_strf[2..4].copy_from_slice(&2u16.to_le_bytes());
    a_strf[4..8].copy_from_slice(&48_000u32.to_le_bytes());
    a_strf[12..14].copy_from_slice(&1152u16.to_le_bytes());
    let mut a_strl = Vec::new();
    push_chunk(&mut a_strl, b"strh", &a_strh);
    push_chunk(&mut a_strl, b"strf", &a_strf);
    push_chunk(&mut a_strl, b"indx", &[0u8; 24 + 32]);

    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&make_list(b"strl", &v_strl));
    hdrl_body.extend_from_slice(&make_list(b"strl", &a_strl));
    let hdrl = make_list(b"hdrl", &hdrl_body);

    let mut file = Vec::new();
    let mut super_entries = Vec::new();
    for seg in 0..2usize {
        let mut body = if seg == 0 { b"AVI ".to_vec() } else { b"AVIX".to_vec() };
        if seg == 0 {
            body.extend_from_slice(&hdrl);
        }
        let movi_list_pos = (file.len() + 8 + body.len()) as u64;
        let movi_body_start = movi_list_pos + 12;
        let mut movi_body = Vec::new();
        push_chunk(&mut movi_body, b"00dc", &build_vop(true, b"ZZ-TEST-v"));
        let a_rel = movi_body.len() as u64;
        push_chunk(&mut movi_body, b"01wb", b"ZZ-TEST-a");
        let ix_abs = movi_body_start + movi_body.len() as u64;
        let mut ix_payload = build_opendml_header(2, 0, 1, 1, b"01wb", movi_list_pos + 8);
        ix_payload.extend_from_slice(&((4 + a_rel + 8) as u32).to_le_bytes());
        ix_payload.extend_from_slice(&9u32.to_le_bytes());
        push_chunk(&mut movi_body, b"ix01", &ix_payload);
        super_entries.extend_from_slice(&ix_abs.to_le_bytes());
        super_entries.extend_from_slice(&((ix_payload.len() + 8) as u32).to_le_bytes());
        super_entries.extend_from_slice(&1u32.to_le_bytes());
        body.extend_from_slice(&make_list(b"movi", &movi_body));
        push_chunk(&mut file, b"RIFF", &body);
    }
    let mut super_idx = build_opendml_header(4, 0, 0, 2, b"01wb", 0);
    super_idx.extend_from_slice(&super_entries);
    let indx_pos = file.windows(4).position(|w| w == b"indx").expect("indx");
    file[indx_pos + 8..indx_pos + 8 + super_idx.len()].copy_from_slice(&super_idx);

    assert_eq!(probe(&mut Cursor::new(&file)).err().map(|e| e.code()), Some(ErrorCode::UnsupportedFormat));
}

/// Point 4 (Option A) : Si le nombre de sous-index `ix00` fait depasser `MAX_BYTES_READ = 64 Kio`,
/// la sonde renvoie `ReadBudgetExceeded` (`LimitExceeded`), jamais une duree partielle.
#[test]
fn p4_probe_option_a_exceeding_64k_read_budget_returns_limit_exceeded() {
    // 1 500 sous-index `ix00` : 1 500 * (16 + 32 + 8) = 84 000 octets > 65 536 octets.
    let n_sub = 1_500usize;
    let vol = build_vol_320x240();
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
    let mut strf = vec![0u8; 40];
    strf[0..4].copy_from_slice(&40u32.to_le_bytes());
    strf[4..8].copy_from_slice(&320i32.to_le_bytes());
    strf[8..12].copy_from_slice(&240i32.to_le_bytes());
    strf[16..20].copy_from_slice(b"XVID");
    strf.extend_from_slice(&vol);
    let mut strl = Vec::new();
    push_chunk(&mut strl, b"strh", &strh);
    push_chunk(&mut strl, b"strf", &strf);
    push_chunk(&mut strl, b"indx", &vec![0u8; 24 + n_sub * 16]);
    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&make_list(b"strl", &strl));
    let hdrl = make_list(b"hdrl", &hdrl_body);

    let mut body0 = b"AVI ".to_vec();
    body0.extend_from_slice(&hdrl);
    let movi_list_pos = (8 + body0.len()) as u64;
    let movi_body_start = movi_list_pos + 12;
    let mut movi_body = Vec::new();
    let mut super_entries = Vec::new();
    let frame = build_vop(true, b"ZZ");
    for _ in 0..n_sub {
        let chunk_rel = movi_body.len() as u64;
        push_chunk(&mut movi_body, b"00dc", &frame);
        let ix_abs = movi_body_start + movi_body.len() as u64;
        let mut ix_payload = build_opendml_header(2, 0, 1, 1, b"00dc", movi_list_pos + 8);
        ix_payload.extend_from_slice(&((4 + chunk_rel + 8) as u32).to_le_bytes());
        ix_payload.extend_from_slice(&(frame.len() as u32).to_le_bytes());
        push_chunk(&mut movi_body, b"ix00", &ix_payload);
        super_entries.extend_from_slice(&ix_abs.to_le_bytes());
        super_entries.extend_from_slice(&((ix_payload.len() + 8) as u32).to_le_bytes());
        super_entries.extend_from_slice(&1u32.to_le_bytes());
    }
    body0.extend_from_slice(&make_list(b"movi", &movi_body));
    let mut file = Vec::new();
    push_chunk(&mut file, b"RIFF", &body0);
    let mut super_idx = build_opendml_header(4, 0, 0, n_sub as u32, b"00dc", 0);
    super_idx.extend_from_slice(&super_entries);
    let indx_pos = file.windows(4).position(|w| w == b"indx").expect("indx");
    file[indx_pos + 8..indx_pos + 8 + super_idx.len()].copy_from_slice(&super_idx);

    assert_eq!(probe(&mut Cursor::new(&file)).err().map(|e| e.code()), Some(ErrorCode::LimitExceeded));
}

/// Point 5 + non-regression : octets residuels en fin de fichier (etiquette ID3, remplissage) ignores
/// en mono-segment et multi-segment, mais `RIFF AVIX` tronque toujours refuse.
#[test]
fn p5_trailing_bytes_ignored_and_truncated_avix_rejected() {
    let seg0 = vec![(build_vop(true, b"ZZ-TEST-tr0"), true)];
    let seg1 = vec![(build_vop(true, b"ZZ-TEST-tr1"), true)];
    let multi = build_opendml_mpeg4_avi(&[seg0.clone(), seg1], true);
    let mono = build_mono_mpeg4_avi_with_indx_and_idx1(&seg0, false, true);

    for (label, base, expected_ms) in [("mono", &mono, 40u64), ("multi", &multi, 80u64)] {
        // ID3 en fin de fichier -> accepte.
        let mut with_id3 = base.clone();
        with_id3.extend_from_slice(b"TAGZZ-TEST-id3-fin-de-fichier-padding");
        assert_eq!(probe(&mut Cursor::new(&with_id3)).expect(label).duration_ms, expected_ms);
        assert!(AviDemuxer::open(Cursor::new(&with_id3)).is_ok(), "{label} demux ID3");

        // Remplissage nul < 4 octets -> accepte.
        let mut with_pad = base.clone();
        with_pad.extend_from_slice(&[0u8; 3]);
        assert_eq!(probe(&mut Cursor::new(&with_pad)).expect(label).duration_ms, expected_ms);
        assert!(AviDemuxer::open(Cursor::new(&with_pad)).is_ok(), "{label} demux pad");

        // `RIFF AVIX` tronque -> refuse explicitement.
        let mut trunc_avix = base.clone();
        trunc_avix.extend_from_slice(b"RIFF\x40\0\0\0AVIXLIST");
        assert_eq!(probe(&mut Cursor::new(&trunc_avix)).err().map(|e| e.code()), Some(ErrorCode::CorruptMedia));
        assert_eq!(AviDemuxer::open(Cursor::new(&trunc_avix)).err().map(|e| e.code()), Some(ErrorCode::CorruptMedia));
    }
}

/// Point 8 : Duree et cadence :
/// - `strh` (`dwScale`/`dwRate`) en priorite sur `avih` (`dwMicroSecPerFrame`) -> 60 images a 60 i/s = 1000 ms
///   exactement dans la sonde et le demux (meme si `avih` dit 16 666 us, sans ecart de 1 ms).
/// - Index video OpenDML vide (0 entree) : pas de duree tiree du seul `dmlh`.
#[test]
fn p8_duration_prefers_strh_at_60fps_and_empty_video_index_ignores_dmlh() {
    // 1. 60 images a 60 i/s (`strh`: scale=1, rate=60 ; `avih`: 16_666 us -> donnerait 999 ms si prioritaire).
    let frames: Vec<(Vec<u8>, bool)> = (0..60).map(|i| (build_vop(i == 0, b"ZZ-60"), i == 0)).collect();
    let mut avi = build_opendml_mpeg4_avi(&[frames[..30].to_vec(), frames[30..].to_vec()], true);
    let avih_pos = avi.windows(4).position(|w| w == b"avih").expect("avih");
    avi[avih_pos + 8..avih_pos + 12].copy_from_slice(&16_666u32.to_le_bytes());
    let strh_pos = avi.windows(4).position(|w| w == b"strh").expect("strh");
    avi[strh_pos + 8 + 20..strh_pos + 8 + 24].copy_from_slice(&1u32.to_le_bytes());
    avi[strh_pos + 8 + 24..strh_pos + 8 + 28].copy_from_slice(&60u32.to_le_bytes());

    let info = probe(&mut Cursor::new(&avi)).expect("sonde 60 fps");
    let demux = AviDemuxer::open(Cursor::new(&avi)).expect("demux 60 fps");
    assert_eq!(info.duration_ms, 1_000, "strh 1/60 doit donner 1000 ms exact (pas 999 ms de avih)");
    assert_eq!(demux.video_config().duration_us / 1_000, 1_000);

    // 2. Index video OpenDML vide (0 entree) + `dmlh = 500` -> `duration_ms == 0` (jamais tiree du seul `dmlh`).
    let empty_avi = build_opendml_mpeg4_avi(&[Vec::new(), Vec::new()], true);
    let dmlh_pos = empty_avi.windows(4).position(|w| w == b"dmlh").expect("dmlh");
    let mut empty_with_dmlh = empty_avi;
    empty_with_dmlh[dmlh_pos + 8..dmlh_pos + 12].copy_from_slice(&500u32.to_le_bytes());
    let info_empty = probe(&mut Cursor::new(&empty_with_dmlh)).expect("sonde index vide");
    assert_eq!(info_empty.duration_ms, 0, "index video vide (0 entree) ne doit pas tirer sa duree de dmlh");
}

/// Point 4 (film de 3 h) : 270 000 images video (25 i/s = 3 h) + deux pistes MP3 de 450 000 entrees chacune,
/// reparti sur 2 segments OpenDML -> accepte par la sonde (Option A) et le demux video, avec mesure du temps.
#[test]
fn p4_three_hour_film_270k_video_and_two_450k_audio_tracks_accepted_and_measured() {
    let vid_per_seg = 135_000usize; // 2 * 135 000 = 270 000 images video (3 h a 25 i/s)
    let aud_per_seg = 225_000usize; // 2 * 225 000 = 450 000 entrees par piste audio (2 pistes)
    let vol = build_vol_320x240();
    let vop_i = build_vop(true, b"ZZ");
    let vop_p = build_vop(false, b"ZZ");

    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&40_000u32.to_le_bytes());
    avih[16..20].copy_from_slice(&(vid_per_seg as u32).to_le_bytes());
    avih[24..28].copy_from_slice(&3u32.to_le_bytes());
    avih[32..36].copy_from_slice(&320u32.to_le_bytes());
    avih[36..40].copy_from_slice(&240u32.to_le_bytes());

    let mut v_strh = [0u8; 56];
    v_strh[0..4].copy_from_slice(b"vids");
    v_strh[4..8].copy_from_slice(b"XVID");
    v_strh[20..24].copy_from_slice(&1u32.to_le_bytes());
    v_strh[24..28].copy_from_slice(&25u32.to_le_bytes());
    v_strh[32..36].copy_from_slice(&((vid_per_seg * 2) as u32).to_le_bytes());
    let mut v_strf = vec![0u8; 40];
    v_strf[0..4].copy_from_slice(&40u32.to_le_bytes());
    v_strf[4..8].copy_from_slice(&320i32.to_le_bytes());
    v_strf[8..12].copy_from_slice(&240i32.to_le_bytes());
    v_strf[16..20].copy_from_slice(b"XVID");
    v_strf.extend_from_slice(&vol);
    let mut v_strl = Vec::new();
    push_chunk(&mut v_strl, b"strh", &v_strh);
    push_chunk(&mut v_strl, b"strf", &v_strf);
    push_chunk(&mut v_strl, b"indx", &[0u8; 24 + 32]);

    let make_audio_strl = || {
        let mut a_strh = [0u8; 56];
        a_strh[0..4].copy_from_slice(b"auds");
        a_strh[20..24].copy_from_slice(&1152u32.to_le_bytes());
        a_strh[24..28].copy_from_slice(&48_000u32.to_le_bytes());
        a_strh[32..36].copy_from_slice(&((aud_per_seg * 2) as u32).to_le_bytes());
        let mut a_strf = [0u8; 30];
        a_strf[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
        a_strf[2..4].copy_from_slice(&2u16.to_le_bytes());
        a_strf[4..8].copy_from_slice(&48_000u32.to_le_bytes());
        a_strf[12..14].copy_from_slice(&1152u16.to_le_bytes());
        let mut strl = Vec::new();
        push_chunk(&mut strl, b"strh", &a_strh);
        push_chunk(&mut strl, b"strf", &a_strf);
        push_chunk(&mut strl, b"indx", &[0u8; 24 + 32]);
        strl
    };

    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&make_list(b"strl", &v_strl));
    hdrl_body.extend_from_slice(&make_list(b"strl", &make_audio_strl()));
    hdrl_body.extend_from_slice(&make_list(b"strl", &make_audio_strl()));
    let hdrl = make_list(b"hdrl", &hdrl_body);

    let mut file = Vec::with_capacity(28 * 1024 * 1024);
    let mut v_super = Vec::new();
    let mut a1_super = Vec::new();
    let mut a2_super = Vec::new();

    for seg in 0..2usize {
        let mut body = if seg == 0 { b"AVI ".to_vec() } else { b"AVIX".to_vec() };
        if seg == 0 {
            body.extend_from_slice(&hdrl);
        }
        let movi_list_pos = (file.len() + 8 + body.len()) as u64;
        let movi_body_start = movi_list_pos + 12;
        let mut movi_body = Vec::with_capacity(12 * 1024 * 1024);
        let mut v_entries = Vec::with_capacity(vid_per_seg * 8);
        let mut a1_entries = Vec::with_capacity(aud_per_seg * 8);
        let mut a2_entries = Vec::with_capacity(aud_per_seg * 8);

        // Chunks audio puis video pour que la derniere image video soit en fin de segment.
        for _ in 0..aud_per_seg {
            let rel1 = movi_body.len() as u64;
            push_chunk(&mut movi_body, b"01wb", b"ZZ");
            a1_entries.extend_from_slice(&((4 + rel1 + 8) as u32).to_le_bytes());
            a1_entries.extend_from_slice(&2u32.to_le_bytes());

            let rel2 = movi_body.len() as u64;
            push_chunk(&mut movi_body, b"02wb", b"ZZ");
            a2_entries.extend_from_slice(&((4 + rel2 + 8) as u32).to_le_bytes());
            a2_entries.extend_from_slice(&2u32.to_le_bytes());
        }
        for i in 0..vid_per_seg {
            let rel = movi_body.len() as u64;
            let frame = if i == 0 { &vop_i } else { &vop_p };
            push_chunk(&mut movi_body, b"00dc", frame);
            let dw_size = (frame.len() as u32) | if i == 0 { 0 } else { 0x8000_0000 };
            v_entries.extend_from_slice(&((4 + rel + 8) as u32).to_le_bytes());
            v_entries.extend_from_slice(&dw_size.to_le_bytes());
        }

        let ix0_abs = movi_body_start + movi_body.len() as u64;
        let mut ix0 = build_opendml_header(2, 0, 1, vid_per_seg as u32, b"00dc", movi_list_pos + 8);
        ix0.extend_from_slice(&v_entries);
        push_chunk(&mut movi_body, b"ix00", &ix0);
        v_super.extend_from_slice(&ix0_abs.to_le_bytes());
        v_super.extend_from_slice(&((ix0.len() + 8) as u32).to_le_bytes());
        v_super.extend_from_slice(&(vid_per_seg as u32).to_le_bytes());

        let ix1_abs = movi_body_start + movi_body.len() as u64;
        let mut ix1 = build_opendml_header(2, 0, 1, aud_per_seg as u32, b"01wb", movi_list_pos + 8);
        ix1.extend_from_slice(&a1_entries);
        push_chunk(&mut movi_body, b"ix01", &ix1);
        a1_super.extend_from_slice(&ix1_abs.to_le_bytes());
        a1_super.extend_from_slice(&((ix1.len() + 8) as u32).to_le_bytes());
        a1_super.extend_from_slice(&(aud_per_seg as u32).to_le_bytes());

        let ix2_abs = movi_body_start + movi_body.len() as u64;
        let mut ix2 = build_opendml_header(2, 0, 1, aud_per_seg as u32, b"02wb", movi_list_pos + 8);
        ix2.extend_from_slice(&a2_entries);
        push_chunk(&mut movi_body, b"ix02", &ix2);
        a2_super.extend_from_slice(&ix2_abs.to_le_bytes());
        a2_super.extend_from_slice(&((ix2.len() + 8) as u32).to_le_bytes());
        a2_super.extend_from_slice(&(aud_per_seg as u32).to_le_bytes());

        body.extend_from_slice(&make_list(b"movi", &movi_body));
        push_chunk(&mut file, b"RIFF", &body);
    }

    let indx_positions: Vec<usize> =
        file.windows(4).enumerate().filter(|&(_, w)| w == b"indx").map(|(i, _)| i).collect();
    assert_eq!(indx_positions.len(), 3);
    for (pos, (cid, entries)) in
        indx_positions.into_iter().zip([(b"00dc", &v_super), (b"01wb", &a1_super), (b"02wb", &a2_super)])
    {
        let mut s = build_opendml_header(4, 0, 0, 2, cid, 0);
        s.extend_from_slice(entries);
        file[pos + 8..pos + 8 + s.len()].copy_from_slice(&s);
    }

    let t0 = std::time::Instant::now();
    let info = probe(&mut Cursor::new(&file)).expect("sonde film 3h (270k video + 2x450k audio)");
    let probe_ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(info.duration_ms, 10_800_000); // 3 h exactes

    let t1 = std::time::Instant::now();
    let demux = AviDemuxer::open(Cursor::new(&file)).expect("demux film 3h (270k video)");
    let demux_ms = t1.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(demux.video_config().duration_us, 10_800_000_000);

    eprintln!(
        "MEASURE_3H_ANALYZE file_bytes={} video_entries=270000 audio_entries_per_track=450000 probe_ms={probe_ms:.2} video_demux_open_ms={demux_ms:.2}",
        file.len()
    );
}

/// Correction 2 (TDD) : segment perdu en silence :
/// - H.264 mono-segment (repli legacy `container.rs`) suivi d'un debut de `RIFF` < 12 o ou d'un `....AVIX` abime -> refuse ;
/// - H.264 mono-segment suivi d'ID3 ou de remplissage -> accepte ;
/// - `indx` visant au-dela du dernier segment reconnu (sans repli silencieux vers `idx1`/`movi`) -> refuse.
#[test]
fn c2_rejects_lost_segment_damaged_avix_truncated_riff_and_indx_beyond_segments() {
    let build_mono_h264 = |with_out_of_seg_indx: bool| -> Vec<u8> {
        let sps: &[u8] = &[0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xE0, 0x1E, 0xDA, 0x05, 0x82, 0x59];
        let pps: &[u8] = &[0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, 0x80];
        let idr: &[u8] = &[0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x00, 0x33, 0xFF];
        let mut frame = Vec::new();
        frame.extend_from_slice(sps);
        frame.extend_from_slice(pps);
        frame.extend_from_slice(idr);

        let mut avih = [0u8; 56];
        avih[0..4].copy_from_slice(&40_000u32.to_le_bytes());
        avih[16..20].copy_from_slice(&1u32.to_le_bytes());
        avih[24..28].copy_from_slice(&1u32.to_le_bytes());
        avih[32..36].copy_from_slice(&320u32.to_le_bytes());
        avih[36..40].copy_from_slice(&240u32.to_le_bytes());

        let mut strh = [0u8; 56];
        strh[0..4].copy_from_slice(b"vids");
        strh[4..8].copy_from_slice(b"H264");
        strh[20..24].copy_from_slice(&1u32.to_le_bytes());
        strh[24..28].copy_from_slice(&25u32.to_le_bytes());
        strh[32..36].copy_from_slice(&1u32.to_le_bytes());

        let mut strf = vec![0u8; 40];
        strf[0..4].copy_from_slice(&40u32.to_le_bytes());
        strf[4..8].copy_from_slice(&320i32.to_le_bytes());
        strf[8..12].copy_from_slice(&240i32.to_le_bytes());
        strf[16..20].copy_from_slice(b"H264");

        let mut strl = Vec::new();
        push_chunk(&mut strl, b"strh", &strh);
        push_chunk(&mut strl, b"strf", &strf);
        if with_out_of_seg_indx {
            push_chunk(&mut strl, b"indx", &[0u8; 24 + 16]);
        }

        let mut hdrl_body = Vec::new();
        push_chunk(&mut hdrl_body, b"avih", &avih);
        hdrl_body.extend_from_slice(&make_list(b"strl", &strl));
        let hdrl = make_list(b"hdrl", &hdrl_body);

        let mut body0 = b"AVI ".to_vec();
        body0.extend_from_slice(&hdrl);
        let mut movi_body = Vec::new();
        push_chunk(&mut movi_body, b"00dc", &frame);
        body0.extend_from_slice(&make_list(b"movi", &movi_body));

        let mut file = Vec::new();
        push_chunk(&mut file, b"RIFF", &body0);

        if with_out_of_seg_indx {
            // Octets hors RIFF (non-RIFF, non-AVIX) contenant un `ix00` au-dela du segment 0.
            let out_pos = file.len() as u64;
            let ix_payload = build_opendml_header(2, 0, 1, 0, b"00dc", 0);
            push_chunk(&mut file, b"ix00", &ix_payload);
            let mut super_idx = build_opendml_header(4, 0, 0, 1, b"00dc", 0);
            super_idx.extend_from_slice(&out_pos.to_le_bytes());
            super_idx.extend_from_slice(&((ix_payload.len() + 8) as u32).to_le_bytes());
            super_idx.extend_from_slice(&0u32.to_le_bytes());
            let indx_pos = file.windows(4).position(|w| w == b"indx").expect("indx");
            file[indx_pos + 8..indx_pos + 8 + super_idx.len()].copy_from_slice(&super_idx);
        }
        file
    };

    let h264 = build_mono_h264(false);

    // 1. Debut de RIFF < 12 octets -> refuse par sonde ET demux H.264 (pas de repli silencieux).
    for prefix in [b"R".as_slice(), b"RI".as_slice(), b"RIF".as_slice(), b"RIFF\x20\0\0\0AV".as_slice()] {
        let mut f = h264.clone();
        f.extend_from_slice(prefix);
        assert!(probe(&mut Cursor::new(&f)).is_err(), "sonde doit refuser prefix={prefix:?}");
        assert!(AviDemuxer::open(Cursor::new(&f)).is_err(), "demux H.264 doit refuser prefix={prefix:?}");
    }

    // 2. `....AVIX` avec `RIFF` abime -> refuse par sonde ET demux H.264.
    let mut damaged_avix = h264.clone();
    damaged_avix.extend_from_slice(b"XIFF\x10\0\0\0AVIX123456789012");
    assert!(probe(&mut Cursor::new(&damaged_avix)).is_err());
    assert!(AviDemuxer::open(Cursor::new(&damaged_avix)).is_err());

    // 3. ID3 et remplissage -> acceptes par sonde ET demux H.264.
    for tail in [b"TAG-ID3-FAKE-DATA".as_slice(), &[0u8; 3], &[0u8; 16]] {
        let mut f = h264.clone();
        f.extend_from_slice(tail);
        assert!(probe(&mut Cursor::new(&f)).is_ok(), "sonde doit ignorer tail={tail:?}");
        assert!(AviDemuxer::open(Cursor::new(&f)).is_ok(), "demux H.264 doit ignorer tail={tail:?}");
    }

    // 4. `indx` visant au-dela du dernier segment reconnu -> refuse par sonde ET demux H.264 (sans repli movi).
    let out_of_seg = build_mono_h264(true);
    assert!(probe(&mut Cursor::new(&out_of_seg)).is_err());
    assert!(AviDemuxer::open(Cursor::new(&out_of_seg)).is_err());
}

/// Correction 3 (TDD) : AVI OpenDML audio seul dont la derniere entree d'un `ix##` est vide (taille 0)
/// apres une trame indexee :
/// - sans chunk audio non indexe apres -> sonde accepte (comme le lecteur audio) ;
/// - avec un chunk audio non indexe apres -> sonde refuse (`CorruptMedia`).
#[test]
fn c3_probe_audio_opendml_trailing_zero_size_entry_matches_audio_reader() {
    let build = |with_unindexed_after: bool| -> Vec<u8> {
        let mut avih = [0u8; 56];
        avih[0..4].copy_from_slice(&40_000u32.to_le_bytes());
        avih[24..28].copy_from_slice(&1u32.to_le_bytes());

        let mut a_strh = [0u8; 56];
        a_strh[0..4].copy_from_slice(b"auds");
        a_strh[20..24].copy_from_slice(&1152u32.to_le_bytes());
        a_strh[24..28].copy_from_slice(&48_000u32.to_le_bytes());
        a_strh[32..36].copy_from_slice(&3u32.to_le_bytes());

        let mut a_strf = [0u8; 30];
        a_strf[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
        a_strf[2..4].copy_from_slice(&2u16.to_le_bytes());
        a_strf[4..8].copy_from_slice(&48_000u32.to_le_bytes());
        a_strf[12..14].copy_from_slice(&1152u16.to_le_bytes());

        let mut a_strl = Vec::new();
        push_chunk(&mut a_strl, b"strh", &a_strh);
        push_chunk(&mut a_strl, b"strf", &a_strf);
        push_chunk(&mut a_strl, b"indx", &[0u8; 24 + 32]);

        let mut hdrl_body = Vec::new();
        push_chunk(&mut hdrl_body, b"avih", &avih);
        hdrl_body.extend_from_slice(&make_list(b"strl", &a_strl));
        let hdrl = make_list(b"hdrl", &hdrl_body);

        let mut file = Vec::new();
        let mut super_entries = Vec::new();
        for seg in 0..2usize {
            let mut body = if seg == 0 { b"AVI ".to_vec() } else { b"AVIX".to_vec() };
            if seg == 0 {
                body.extend_from_slice(&hdrl);
            }
            let movi_list_pos = (file.len() + 8 + body.len()) as u64;
            let movi_body_start = movi_list_pos + 12;
            let mut movi_body = Vec::new();
            let mut entries = Vec::new();
            let r0 = movi_body.len() as u64;
            push_chunk(&mut movi_body, b"00wb", b"ZZ-TEST-AUDIO-FRAME");
            entries.extend_from_slice(&((4 + r0 + 8) as u32).to_le_bytes());
            entries.extend_from_slice(&(19u32).to_le_bytes());
            let mut n_entries = 1u32;
            if seg == 1 {
                // Entree vide de taille 0 en dernier dans `ix00`, apres la trame indexee.
                let r1 = movi_body.len() as u64;
                push_chunk(&mut movi_body, b"00wb", &[]);
                entries.extend_from_slice(&((4 + r1 + 8) as u32).to_le_bytes());
                entries.extend_from_slice(&0u32.to_le_bytes());
                n_entries = 2;
                if with_unindexed_after {
                    push_chunk(&mut movi_body, b"00wb", b"ZZ-UNINDEXED");
                }
            }
            let ix_abs = movi_body_start + movi_body.len() as u64;
            let mut ix = build_opendml_header(2, 0, 1, n_entries, b"00wb", movi_list_pos + 8);
            ix.extend_from_slice(&entries);
            push_chunk(&mut movi_body, b"ix00", &ix);
            super_entries.extend_from_slice(&ix_abs.to_le_bytes());
            super_entries.extend_from_slice(&((ix.len() + 8) as u32).to_le_bytes());
            super_entries.extend_from_slice(&n_entries.to_le_bytes());
            body.extend_from_slice(&make_list(b"movi", &movi_body));
            push_chunk(&mut file, b"RIFF", &body);
        }
        let mut super_idx = build_opendml_header(4, 0, 0, 2, b"00wb", 0);
        super_idx.extend_from_slice(&super_entries);
        let indx_pos = file.windows(4).position(|w| w == b"indx").expect("indx");
        file[indx_pos + 8..indx_pos + 8 + super_idx.len()].copy_from_slice(&super_idx);
        file
    };

    assert!(
        probe(&mut Cursor::new(&build(false))).is_ok(),
        "sonde doit accepter une entree vide en dernier dans ix## apres une trame indexee"
    );
    assert_eq!(
        probe(&mut Cursor::new(&build(true))).err().map(|e| e.code()),
        Some(ErrorCode::CorruptMedia),
        "sonde doit refuser un chunk audio non indexe apres l'entree vide"
    );
}

/// Correction 4 (TDD) : `avih` hors borne / absurde mais `strh` valide -> accepte avec la duree `strh`.
/// Si `strh` est absent/nul, le repli `avih` hors borne reste refuse.
#[test]
fn c4_probe_defers_avih_duration_when_strh_is_valid() {
    let build = |strh_scale: u32, strh_rate: u32, strh_length: u32| -> Vec<u8> {
        let mut avih = [0u8; 56];
        avih[0..4].copy_from_slice(&u32::MAX.to_le_bytes()); // us_per_frame absurde
        avih[16..20].copy_from_slice(&u32::MAX.to_le_bytes()); // total_frames absurde -> DurationOutOfRange
        avih[24..28].copy_from_slice(&1u32.to_le_bytes());
        avih[32..36].copy_from_slice(&320u32.to_le_bytes());
        avih[36..40].copy_from_slice(&240u32.to_le_bytes());

        let mut strh = [0u8; 56];
        strh[0..4].copy_from_slice(b"vids");
        strh[4..8].copy_from_slice(b"H264");
        strh[20..24].copy_from_slice(&strh_scale.to_le_bytes());
        strh[24..28].copy_from_slice(&strh_rate.to_le_bytes());
        strh[32..36].copy_from_slice(&strh_length.to_le_bytes());

        let mut strf = [0u8; 40];
        strf[0..4].copy_from_slice(&40u32.to_le_bytes());
        strf[4..8].copy_from_slice(&320i32.to_le_bytes());
        strf[8..12].copy_from_slice(&240i32.to_le_bytes());
        strf[16..20].copy_from_slice(b"H264");

        let mut strl = Vec::new();
        push_chunk(&mut strl, b"strh", &strh);
        push_chunk(&mut strl, b"strf", &strf);

        let mut hdrl_body = Vec::new();
        push_chunk(&mut hdrl_body, b"avih", &avih);
        hdrl_body.extend_from_slice(&make_list(b"strl", &strl));
        let hdrl = make_list(b"hdrl", &hdrl_body);

        let mut body = b"AVI ".to_vec();
        body.extend_from_slice(&hdrl);
        let mut file = Vec::new();
        push_chunk(&mut file, b"RIFF", &body);
        file
    };

    // strh valide (100 images a 25 fps = 4 000 ms) malgre avih absurde -> accepte avec duree strh.
    let info = probe(&mut Cursor::new(&build(1, 25, 100))).expect("strh valide doit primer sur avih hors borne");
    assert_eq!(info.duration_ms, 4_000);

    // strh nul -> repli avih hors borne -> refuse.
    assert!(probe(&mut Cursor::new(&build(0, 0, 0))).is_err());
}

/// Retouche finale 1 (TDD) : AVI mono-segment avec `idx1` valide et `ix00` final a cheval
/// sur la fin du RIFF (`dwSize` = charge seule sans 8 o, 8 octets derriere le RIFF) ->
/// refuse par la sonde ET le demultiplexeur video (pas de repli sur `idx1`).
#[test]
fn c5_rejects_ix_straddling_riff_end_with_valid_idx1_in_probe_and_demux() {
    let sps: &[u8] = &[0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xE0, 0x1E, 0xDA, 0x05, 0x82, 0x59];
    let pps: &[u8] = &[0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, 0x80];
    let idr: &[u8] = &[0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x00, 0x33, 0xFF];
    let mut frame = Vec::new();
    frame.extend_from_slice(sps);
    frame.extend_from_slice(pps);
    frame.extend_from_slice(idr);

    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&40_000u32.to_le_bytes());
    avih[16..20].copy_from_slice(&1u32.to_le_bytes());
    avih[24..28].copy_from_slice(&1u32.to_le_bytes());
    avih[32..36].copy_from_slice(&320u32.to_le_bytes());
    avih[36..40].copy_from_slice(&240u32.to_le_bytes());

    let mut strh = [0u8; 56];
    strh[0..4].copy_from_slice(b"vids");
    strh[4..8].copy_from_slice(b"H264");
    strh[20..24].copy_from_slice(&1u32.to_le_bytes());
    strh[24..28].copy_from_slice(&25u32.to_le_bytes());
    strh[32..36].copy_from_slice(&1u32.to_le_bytes());

    let mut strf = vec![0u8; 40];
    strf[0..4].copy_from_slice(&40u32.to_le_bytes());
    strf[4..8].copy_from_slice(&320i32.to_le_bytes());
    strf[8..12].copy_from_slice(&240i32.to_le_bytes());
    strf[16..20].copy_from_slice(b"H264");

    let mut strl = Vec::new();
    push_chunk(&mut strl, b"strh", &strh);
    push_chunk(&mut strl, b"strf", &strf);
    push_chunk(&mut strl, b"indx", &[0u8; 24 + 16]);

    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&make_list(b"strl", &strl));
    let hdrl = make_list(b"hdrl", &hdrl_body);

    let mut body = b"AVI ".to_vec();
    body.extend_from_slice(&hdrl);
    let movi_list_pos = (8 + body.len()) as u64;
    let mut movi_body = Vec::new();
    let r0 = movi_body.len() as u64;
    push_chunk(&mut movi_body, b"00dc", &frame);
    body.extend_from_slice(&make_list(b"movi", &movi_body));

    // `idx1` valide pointant vers la trame `00dc` (offset relatif a `movi`).
    let mut idx1 = Vec::new();
    idx1.extend_from_slice(b"00dc");
    idx1.extend_from_slice(&0x10u32.to_le_bytes());
    idx1.extend_from_slice(&((4 + r0) as u32).to_le_bytes());
    idx1.extend_from_slice(&(frame.len() as u32).to_le_bytes());
    push_chunk(&mut body, b"idx1", &idx1);

    // `ix00` a cheval sur la fin du RIFF : `qwOffset + dwSize == riff_end`, 8 octets derriere le RIFF.
    let mut ix_payload = build_opendml_header(2, 0, 1, 1, b"00dc", movi_list_pos + 8);
    ix_payload.extend_from_slice(&((4 + r0 + 8) as u32).to_le_bytes());
    ix_payload.extend_from_slice(&(frame.len() as u32).to_le_bytes());
    let sub_riff_size = ix_payload.len() as u32;
    let mut ix_full = Vec::with_capacity(8 + ix_payload.len());
    ix_full.extend_from_slice(b"ix00");
    ix_full.extend_from_slice(&sub_riff_size.to_le_bytes());
    ix_full.extend_from_slice(&ix_payload);

    let qw_offset = (8 + body.len() + 8) as u64;
    push_chunk(&mut body, b"JUNK", &ix_full[..ix_payload.len()]);

    let mut file = Vec::new();
    push_chunk(&mut file, b"RIFF", &body);
    assert_eq!(qw_offset + u64::from(sub_riff_size), file.len() as u64);
    file.extend_from_slice(&ix_full[ix_payload.len()..]);

    let mut super_idx = build_opendml_header(4, 0, 0, 1, b"00dc", 0);
    super_idx.extend_from_slice(&qw_offset.to_le_bytes());
    super_idx.extend_from_slice(&sub_riff_size.to_le_bytes());
    super_idx.extend_from_slice(&1u32.to_le_bytes());
    let indx_pos = file.windows(4).position(|w| w == b"indx").expect("indx");
    file[indx_pos + 8..indx_pos + 8 + super_idx.len()].copy_from_slice(&super_idx);

    assert!(probe(&mut Cursor::new(&file)).is_err(), "sonde doit refuser ix00 a cheval sur la fin du RIFF");
    assert!(
        AviDemuxer::open(Cursor::new(&file)).is_err(),
        "demux video doit refuser ix00 a cheval sur la fin du RIFF sans repli sur idx1"
    );
}
