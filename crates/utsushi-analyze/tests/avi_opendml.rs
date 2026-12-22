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
