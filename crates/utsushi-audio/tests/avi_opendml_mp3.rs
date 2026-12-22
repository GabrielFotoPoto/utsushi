//! Tests d'integration AVI OpenDML audio MP3 (`RIFF AVI ` + `RIFF AVIX`, `indx` + `ix01`).
//! Couvre les criteres 1, 2, 4 et 5 pour `utsushi-audio` (donnees fictives generees uniquement).

use utsushi_audio::AudioDecoderSession;
use utsushi_ipc::ErrorCode;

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

fn make_mp3_frame_48k_stereo(bitrate_idx: u8) -> Vec<u8> {
    const BITRATES_KBPS: [u32; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
    let kbps = BITRATES_KBPS[usize::from(bitrate_idx)];
    let frame_len = (144 * kbps * 1000 / 48_000) as usize;
    let mut frame = vec![0u8; frame_len];
    frame[0] = 0xFF;
    frame[1] = 0xFB;
    frame[2] = (bitrate_idx << 4) | 0x04;
    frame[3] = 0x04;
    frame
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

/// Construit un AVI OpenDML 2+ segments avec piste video `00dc` minimale et piste audio MP3 `01wb` (`indx` + `ix01`).
fn build_opendml_avi_mp3(segments: &[Vec<Vec<u8>>]) -> Vec<u8> {
    let total_chunks: u32 = segments.iter().map(|s| s.len() as u32).sum();

    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&40_000u32.to_le_bytes());
    avih[16..20].copy_from_slice(&(segments.first().map_or(0, Vec::len) as u32).to_le_bytes());
    avih[24..28].copy_from_slice(&2u32.to_le_bytes());
    avih[32..36].copy_from_slice(&320u32.to_le_bytes());
    avih[36..40].copy_from_slice(&240u32.to_le_bytes());

    let mut v_strh = [0u8; 56];
    v_strh[0..4].copy_from_slice(b"vids");
    v_strh[4..8].copy_from_slice(b"XVID");
    v_strh[20..24].copy_from_slice(&1u32.to_le_bytes());
    v_strh[24..28].copy_from_slice(&25u32.to_le_bytes());
    let mut v_strf = [0u8; 40];
    v_strf[0..4].copy_from_slice(&40u32.to_le_bytes());
    v_strf[4..8].copy_from_slice(&320i32.to_le_bytes());
    v_strf[8..12].copy_from_slice(&240i32.to_le_bytes());
    v_strf[16..20].copy_from_slice(b"XVID");
    let mut v_strl = Vec::new();
    push_chunk(&mut v_strl, b"strh", &v_strh);
    push_chunk(&mut v_strl, b"strf", &v_strf);

    let mut a_strh = [0u8; 56];
    a_strh[0..4].copy_from_slice(b"auds");
    a_strh[20..24].copy_from_slice(&1152u32.to_le_bytes());
    a_strh[24..28].copy_from_slice(&48_000u32.to_le_bytes());
    a_strh[32..36].copy_from_slice(&total_chunks.to_le_bytes());
    let mut a_strf = [0u8; 30];
    a_strf[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
    a_strf[2..4].copy_from_slice(&2u16.to_le_bytes());
    a_strf[4..8].copy_from_slice(&48_000u32.to_le_bytes());
    a_strf[8..12].copy_from_slice(&16_000u32.to_le_bytes());
    a_strf[12..14].copy_from_slice(&1152u16.to_le_bytes());
    a_strf[16..18].copy_from_slice(&12u16.to_le_bytes());
    a_strf[18..20].copy_from_slice(&1u16.to_le_bytes());

    let super_len = 24 + segments.len() * 16;
    let indx_placeholder = vec![0u8; super_len];

    let mut a_strl = Vec::new();
    push_chunk(&mut a_strl, b"strh", &a_strh);
    push_chunk(&mut a_strl, b"strf", &a_strf);
    push_chunk(&mut a_strl, b"indx", &indx_placeholder);

    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&make_list(b"strl", &v_strl));
    hdrl_body.extend_from_slice(&make_list(b"strl", &a_strl));
    let hdrl = make_list(b"hdrl", &hdrl_body);

    let mut file = Vec::new();
    let mut super_entries = Vec::new();
    for (seg_idx, chunks) in segments.iter().enumerate() {
        let form = if seg_idx == 0 { b"AVI " } else { b"AVIX" };
        let mut body = form.to_vec();
        if seg_idx == 0 {
            body.extend_from_slice(&hdrl);
        }
        let movi_list_pos = (file.len() + 8 + body.len()) as u64;
        let movi_body_start = movi_list_pos + 12;
        let mut movi_body = Vec::new();
        let mut std_entries = Vec::new();
        for audio_chunk in chunks {
            push_chunk(&mut movi_body, b"00dc", b"ZZ-TEST-vid");
            let chunk_rel = movi_body.len() as u64;
            push_chunk(&mut movi_body, b"01wb", audio_chunk);
            let data_rel = (4 + chunk_rel + 8) as u32;
            std_entries.extend_from_slice(&data_rel.to_le_bytes());
            std_entries.extend_from_slice(&(audio_chunk.len() as u32).to_le_bytes());
        }
        let ix_abs_pos = movi_body_start + movi_body.len() as u64;
        let mut ix_payload = build_opendml_header(2, 0, 1, chunks.len() as u32, b"01wb", movi_list_pos + 8);
        ix_payload.extend_from_slice(&std_entries);
        push_chunk(&mut movi_body, b"ix01", &ix_payload);

        super_entries.extend_from_slice(&ix_abs_pos.to_le_bytes());
        super_entries.extend_from_slice(&((ix_payload.len() + 8) as u32).to_le_bytes());
        super_entries.extend_from_slice(&(chunks.len() as u32).to_le_bytes());

        body.extend_from_slice(&make_list(b"movi", &movi_body));
        push_chunk(&mut file, b"RIFF", &body);
    }

    let mut super_index = build_opendml_header(4, 0, 0, segments.len() as u32, b"01wb", 0);
    super_index.extend_from_slice(&super_entries);
    let indx_pos = file.windows(4).position(|w| w == b"indx").expect("indx present");
    let start = indx_pos + 8;
    file[start..start + super_index.len()].copy_from_slice(&super_index);
    file
}

/// Critere 1 & 2 audio : lecture continue sur 2 segments (5 + 5 trames = 10 trames = 11 520 echantillons)
/// puis seek dans le 2e segment (144 ms -> trame 6) et retour dans le 1er segment (24 ms -> trame 1).
#[test]
fn t2_c1_c2_opendml_audio_mp3_reads_across_segments_and_seeks_both_ways() {
    let seg0: Vec<Vec<u8>> = (0..5).map(|_| make_mp3_frame_48k_stereo(9)).collect();
    let seg1: Vec<Vec<u8>> = (0..5).map(|_| make_mp3_frame_48k_stereo(9)).collect();
    let avi = build_opendml_avi_mp3(&[seg0, seg1]);

    let mut session = AudioDecoderSession::open_bytes(avi, Some("avi")).expect("ouverture OpenDML audio MP3");
    let mut buf = Vec::new();
    let mut total_frames = 0u64;
    while let Some((frames, _pts_us)) = session.next_block(&mut buf).expect("decodage continu") {
        total_frames += u64::from(frames);
    }
    // 10 trames * 1152 = 11 520 echantillons (240 ms a 48 kHz).
    assert_eq!(total_frames, 10 * 1152);

    // Seek dans le 2e segment (144 ms = 6 * 24 ms).
    session.seek(144_000).expect("seek dans 2e segment");
    let mut rem_seg1 = 0u64;
    let mut first_pts_seg1 = None;
    while let Some((frames, pts_us)) = session.next_block(&mut buf).expect("lecture apres seek seg1") {
        if first_pts_seg1.is_none() {
            first_pts_seg1 = Some(pts_us);
        }
        rem_seg1 += u64::from(frames);
    }
    assert!(first_pts_seg1.is_some_and(|p| (120_000..=168_000).contains(&p)), "first_pts_seg1={first_pts_seg1:?}");
    assert!(rem_seg1 >= 3 * 1152, "doit lire les trames restantes du 2e segment: {rem_seg1}");

    // Retour dans le 1er segment (24 ms = 1 * 24 ms).
    session.seek(24_000).expect("seek retour 1er segment");
    let mut rem_seg0 = 0u64;
    let mut first_pts_seg0 = None;
    while let Some((frames, pts_us)) = session.next_block(&mut buf).expect("lecture apres seek seg0") {
        if first_pts_seg0.is_none() {
            first_pts_seg0 = Some(pts_us);
        }
        rem_seg0 += u64::from(frames);
    }
    assert!(first_pts_seg0.is_some_and(|p| p <= 48_000), "first_pts_seg0={first_pts_seg0:?}");
    assert!(rem_seg0 >= 8 * 1152, "doit relire seg0 + seg1: {rem_seg0}");
}

/// Critere 5 audio : fichier tronque dans le 2e segment ou AVIX non couvert par `indx` -> refus explicite.
#[test]
fn t2_c5_opendml_audio_truncated_or_uncovered_avix_is_rejected() {
    let seg0 = vec![make_mp3_frame_48k_stereo(9)];
    let seg1 = vec![make_mp3_frame_48k_stereo(9)];
    let avi = build_opendml_avi_mp3(&[seg0, seg1]);

    // 1. Troncature dans le 2e segment
    let truncated = avi[..avi.len() - 10].to_vec();
    assert_eq!(AudioDecoderSession::open_bytes(truncated, Some("avi")).err(), Some(ErrorCode::CorruptMedia));

    // 2. Segment AVIX non couvert par `indx` (`nEntriesInUse = 1` sur 2 segments)
    let mut uncovered = avi.clone();
    let indx_pos = uncovered.windows(4).position(|w| w == b"indx").expect("indx");
    uncovered[indx_pos + 12..indx_pos + 16].copy_from_slice(&1u32.to_le_bytes());
    assert_eq!(AudioDecoderSession::open_bytes(uncovered, Some("avi")).err(), Some(ErrorCode::CorruptMedia));

    // 3. Critere 4 audio : boucle de sous-index + debordement 64 bits + trop de segments
    let e0 = indx_pos + 8 + 24;
    let e1 = e0 + 16;
    let mut loop_idx = avi.clone();
    let entry0 = loop_idx[e0..e0 + 16].to_vec();
    loop_idx[e1..e1 + 16].copy_from_slice(&entry0);
    assert_eq!(AudioDecoderSession::open_bytes(loop_idx, Some("avi")).err(), Some(ErrorCode::CorruptMedia));

    let mut ovf = avi.clone();
    ovf[e0..e0 + 8].copy_from_slice(&(u64::MAX - 4).to_le_bytes());
    assert_eq!(AudioDecoderSession::open_bytes(ovf, Some("avi")).err(), Some(ErrorCode::CorruptMedia));

    // Precision 2 : depassement du budget de 500 000 entrees dans `ix01` -> LimitExceeded explicite.
    let mut over_500k = avi.clone();
    let qw0 = u64::from_le_bytes(over_500k[e0..e0 + 8].try_into().unwrap()) as usize;
    over_500k[qw0 + 8 + 4..qw0 + 8 + 8].copy_from_slice(&500_001u32.to_le_bytes());
    assert_eq!(AudioDecoderSession::open_bytes(over_500k, Some("avi")).err(), Some(ErrorCode::LimitExceeded));

    let mut too_many = avi;
    let mut avix_body = b"AVIX".to_vec();
    avix_body.extend_from_slice(&make_list(b"movi", &[]));
    let mut empty_avix = Vec::new();
    push_chunk(&mut empty_avix, b"RIFF", &avix_body);
    for _ in 0..64 {
        too_many.extend_from_slice(&empty_avix);
    }
    assert_eq!(AudioDecoderSession::open_bytes(too_many, Some("avi")).err(), Some(ErrorCode::LimitExceeded));
}

/// Critere 6 audio (manuel `--ignored`) : mesure d'ouverture audio MP3 sur un AVI OpenDML fictif > 1 Gio
/// indique par `UTSUSHI_TEST_LARGE_AVI` + seek dans le 2e segment puis retour dans le 1er.
#[test]
#[ignore]
fn t2_c6_large_opendml_over_1gib_audio_mp3() {
    let path = std::env::var("UTSUSHI_TEST_LARGE_AVI").expect("definir UTSUSHI_TEST_LARGE_AVI");
    let file = std::fs::File::open(&path).expect("ouverture fichier temporaire");
    let file_len = file.metadata().expect("metadata").len();
    assert!(file_len > 1024 * 1024 * 1024, "fichier trop petit: {file_len}");

    let t0 = std::time::Instant::now();
    let mut session = AudioDecoderSession::open(file, 0).expect("ouverture audio OpenDML > 1 Gio");
    let audio_open_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let mut buf = Vec::new();
    let first = session.next_block(&mut buf).expect("1er bloc audio");
    assert!(first.is_some());

    // Seek a 9 s (2e segment) puis retour a 1 s (1er segment).
    session.seek(9_000_000).expect("seek 9 s");
    let late = session.next_block(&mut buf).expect("bloc 2e segment");
    assert!(late.is_some_and(|(_, pts)| pts >= 8_000_000), "late={late:?}");

    session.seek(1_000_000).expect("seek 1 s");
    let early = session.next_block(&mut buf).expect("bloc 1er segment");
    assert!(early.is_some_and(|(_, pts)| pts <= 2_000_000), "early={early:?}");

    eprintln!("C6_AUDIO size_bytes={file_len} audio_open_ms={audio_open_ms:.2}");
}
