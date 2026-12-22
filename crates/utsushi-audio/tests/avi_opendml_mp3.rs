//! Tests d'integration AVI OpenDML audio MP3 (`RIFF AVI ` + `RIFF AVIX`, `indx` + `ix01`).
//! Couvre les criteres 1, 2, 4 et 5 pour `utsushi-audio` (donnees fictives generees uniquement).

use std::io::Cursor;

use symphonia::core::formats::{FormatReader, SeekMode, SeekTo};
use symphonia::core::units::{Time, Timestamp};
use utsushi_audio::AudioDecoderSession;
use utsushi_audio::avi::AviAudioReader;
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

/// Critere 1 & 2 audio : lecture continue sur 2 segments avec trames MP3 distinctes (bitrates distincts
/// par trame, verifies a l'octet pres) puis seek dans le 2e segment et retour dans le 1er avec PTS exacts.
#[test]
fn t2_c1_c2_opendml_audio_mp3_reads_across_segments_and_seeks_both_ways() {
    // Bitrates distincts pour chaque trame (indices 5..14 -> 64..320 kbps) :
    // permet de prouver que le seek lit la bonne trame dans le bon segment et non une trame identique.
    let seg0_rates: [u8; 5] = [5, 6, 7, 8, 9];
    let seg1_rates: [u8; 5] = [10, 11, 12, 13, 14];
    let seg0: Vec<Vec<u8>> = seg0_rates.iter().map(|&r| make_mp3_frame_48k_stereo(r)).collect();
    let seg1: Vec<Vec<u8>> = seg1_rates.iter().map(|&r| make_mp3_frame_48k_stereo(r)).collect();
    let all_frames: Vec<Vec<u8>> = seg0.iter().chain(seg1.iter()).cloned().collect();
    let avi = build_opendml_avi_mp3(&[seg0, seg1]);

    // 1. Verification directe au niveau paquet (trames distinctes + PTS exacts en echantillons).
    let mut reader = AviAudioReader::open(Box::new(Cursor::new(avi.clone())), None).expect("ouverture AviAudioReader");
    for (i, expected) in all_frames.iter().enumerate() {
        let pkt = reader.next_packet().expect("paquet continu").expect("paquet present");
        assert_eq!(pkt.pts, Timestamp::from((i as i64) * 1152), "PTS continu trame {i}");
        assert_eq!(pkt.data.as_ref(), expected.as_slice(), "payload/bitrate trame {i}");
    }

    // Seek dans le 2e segment a 144 ms (trame 6 -> 6 * 1152 = 6 912 echantillons, bitrate_idx 11).
    // `AviAudioReader::seek` applique un pre-roll pour le reservoir de bits MP3 (<= target), puis les paquets
    // lus atteignent exactement la trame 6..9 avec leurs payloads/bitrates distincts et PTS exacts.
    let seek1 = reader
        .seek(SeekMode::Accurate, SeekTo::Time { time: Time::from_ss(0, 144_000_000).unwrap(), track_id: None })
        .expect("seek 2e segment");
    assert!(seek1.actual_ts <= Timestamp::from(6 * 1152), "pre-roll <= cible (actual={:?})", seek1.actual_ts);
    let mut seen_seg1 = Vec::new();
    while let Some(pkt) = reader.next_packet().expect("paquet apres seek 2e segment") {
        let idx = (pkt.pts.get() / 1152) as usize;
        assert_eq!(pkt.pts, Timestamp::from((idx as i64) * 1152), "PTS exact trame {idx}");
        assert_eq!(pkt.data.as_ref(), all_frames[idx].as_slice(), "payload/bitrate distinct trame {idx}");
        seen_seg1.push(idx);
    }
    assert!(seen_seg1.contains(&6) && seen_seg1.ends_with(&[6, 7, 8, 9]), "seen_seg1={seen_seg1:?}");

    // Retour dans le 1er segment a 24 ms (trame 1 -> 1 * 1152 = 1 152 echantillons, bitrate_idx 6).
    let seek0 = reader
        .seek(SeekMode::Accurate, SeekTo::Time { time: Time::from_ss(0, 24_000_000).unwrap(), track_id: None })
        .expect("seek retour 1er segment");
    assert!(seek0.actual_ts <= Timestamp::from(1152), "pre-roll <= cible (actual={:?})", seek0.actual_ts);
    let mut seen_seg0 = Vec::new();
    while let Some(pkt) = reader.next_packet().expect("paquet apres seek retour 1er segment") {
        let idx = (pkt.pts.get() / 1152) as usize;
        assert_eq!(pkt.pts, Timestamp::from((idx as i64) * 1152), "PTS exact trame {idx}");
        assert_eq!(pkt.data.as_ref(), all_frames[idx].as_slice(), "payload/bitrate distinct trame {idx}");
        seen_seg0.push(idx);
    }
    assert!(seen_seg0.contains(&1) && seen_seg0.ends_with(&[1, 2, 3, 4, 5, 6, 7, 8, 9]), "seen_seg0={seen_seg0:?}");

    // 2. Verification bout en bout via `AudioDecoderSession` (10 trames = 11 520 echantillons).
    let mut session = AudioDecoderSession::open_bytes(avi, Some("avi")).expect("ouverture OpenDML audio MP3");
    let mut buf = Vec::new();
    let mut total_frames = 0u64;
    while let Some((frames, _pts_us)) = session.next_block(&mut buf).expect("decodage continu") {
        total_frames += u64::from(frames);
    }
    assert_eq!(total_frames, 10 * 1152);

    session.seek(144_000).expect("seek session 2e segment");
    let mut first_pts_seg1 = None;
    let mut rem_seg1 = 0u64;
    while let Some((frames, pts_us)) = session.next_block(&mut buf).expect("lecture apres seek seg1") {
        if first_pts_seg1.is_none() {
            first_pts_seg1 = Some(pts_us);
        }
        rem_seg1 += u64::from(frames);
    }
    assert_eq!(first_pts_seg1, Some(144_000), "PTS exact au demarrage du 2e segment");
    assert!(rem_seg1 >= 3 * 1152, "rem_seg1={rem_seg1}");

    session.seek(24_000).expect("seek session retour 1er segment");
    let mut first_pts_seg0 = None;
    let mut rem_seg0 = 0u64;
    while let Some((frames, pts_us)) = session.next_block(&mut buf).expect("lecture apres seek seg0") {
        if first_pts_seg0.is_none() {
            first_pts_seg0 = Some(pts_us);
        }
        rem_seg0 += u64::from(frames);
    }
    assert_eq!(first_pts_seg0, Some(24_000), "PTS exact au retour dans le 1er segment");
    assert!(rem_seg0 >= 8 * 1152, "rem_seg0={rem_seg0}");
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

/// Point 1 (MP3) : mono-segment avec `indx` ET `idx1` :
/// - lit `indx` en priorite (si `indx` depasse 500 000 entrees, refuse `LimitExceeded` meme si `idx1` est valide) ;
/// - si `indx` et `idx1` sont valides, accepte ;
/// + Point 5 : octets residuels en fin de fichier (ID3 / remplissage) acceptes en mono et multi-segment.
#[test]
fn p1_p5_mp3_mono_indx_and_idx1_and_trailing_bytes() {
    let frames = vec![make_mp3_frame_48k_stereo(9), make_mp3_frame_48k_stereo(10)];
    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&40_000u32.to_le_bytes());
    avih[24..28].copy_from_slice(&1u32.to_le_bytes());
    let mut a_strh = [0u8; 56];
    a_strh[0..4].copy_from_slice(b"auds");
    a_strh[20..24].copy_from_slice(&1152u32.to_le_bytes());
    a_strh[24..28].copy_from_slice(&48_000u32.to_le_bytes());
    a_strh[32..36].copy_from_slice(&2u32.to_le_bytes());
    let mut a_strf = [0u8; 30];
    a_strf[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
    a_strf[2..4].copy_from_slice(&2u16.to_le_bytes());
    a_strf[4..8].copy_from_slice(&48_000u32.to_le_bytes());
    a_strf[12..14].copy_from_slice(&1152u16.to_le_bytes());
    let mut a_strl = Vec::new();
    push_chunk(&mut a_strl, b"strh", &a_strh);
    push_chunk(&mut a_strl, b"strf", &a_strf);
    push_chunk(&mut a_strl, b"indx", &[0u8; 24 + 16]);
    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&make_list(b"strl", &a_strl));
    let hdrl = make_list(b"hdrl", &hdrl_body);

    let mut body = b"AVI ".to_vec();
    body.extend_from_slice(&hdrl);
    let movi_list_pos = (8 + body.len()) as u64;
    let movi_body_start = movi_list_pos + 12;
    let mut movi_body = Vec::new();
    let mut std_entries = Vec::new();
    let mut idx1_entries = Vec::new();
    for f in &frames {
        let rel = movi_body.len() as u64;
        push_chunk(&mut movi_body, b"00wb", f);
        std_entries.extend_from_slice(&((4 + rel + 8) as u32).to_le_bytes());
        std_entries.extend_from_slice(&(f.len() as u32).to_le_bytes());
        idx1_entries.extend_from_slice(b"00wb");
        idx1_entries.extend_from_slice(&0x10u32.to_le_bytes());
        idx1_entries.extend_from_slice(&((4 + rel) as u32).to_le_bytes());
        idx1_entries.extend_from_slice(&(f.len() as u32).to_le_bytes());
    }
    let ix_abs = movi_body_start + movi_body.len() as u64;
    let mut ix = build_opendml_header(2, 0, 1, 2, b"00wb", movi_list_pos + 8);
    ix.extend_from_slice(&std_entries);
    push_chunk(&mut movi_body, b"ix00", &ix);
    body.extend_from_slice(&make_list(b"movi", &movi_body));
    push_chunk(&mut body, b"idx1", &idx1_entries);
    let mut mono = Vec::new();
    push_chunk(&mut mono, b"RIFF", &body);
    let mut super_idx = build_opendml_header(4, 0, 0, 1, b"00wb", 0);
    super_idx.extend_from_slice(&ix_abs.to_le_bytes());
    super_idx.extend_from_slice(&((ix.len() + 8) as u32).to_le_bytes());
    super_idx.extend_from_slice(&2u32.to_le_bytes());
    let indx_pos = mono.windows(4).position(|w| w == b"indx").expect("indx");
    mono[indx_pos + 8..indx_pos + 8 + super_idx.len()].copy_from_slice(&super_idx);

    // 1. Mono-segment valide avec `indx` ET `idx1` + octets ID3 en fin de fichier -> accepte.
    let mut mono_id3 = mono.clone();
    mono_id3.extend_from_slice(b"TAGZZ-TEST-mp3-id3");
    assert!(AudioDecoderSession::open_bytes(mono_id3, Some("avi")).is_ok());

    // 2. `indx` depassant 500 000 entrees malgre un `idx1` valide -> LimitExceeded (ne saute pas `indx`).
    let mut over = mono;
    let qw0 = u64::from_le_bytes(over[indx_pos + 8 + 24..indx_pos + 8 + 32].try_into().unwrap()) as usize;
    over[qw0 + 8 + 4..qw0 + 8 + 8].copy_from_slice(&500_001u32.to_le_bytes());
    assert_eq!(AudioDecoderSession::open_bytes(over, Some("avi")).err(), Some(ErrorCode::LimitExceeded));

    // 3. Multi-segment avec octets ID3 en fin de fichier -> accepte ; `RIFF AVIX` tronque -> CorruptMedia.
    let multi = build_opendml_avi_mp3(&[vec![make_mp3_frame_48k_stereo(9)], vec![make_mp3_frame_48k_stereo(10)]]);
    let mut multi_id3 = multi.clone();
    multi_id3.extend_from_slice(b"TAGZZ-TEST-multi-id3");
    assert!(AudioDecoderSession::open_bytes(multi_id3, Some("avi")).is_ok());

    let mut multi_trunc = multi;
    multi_trunc.extend_from_slice(b"RIFF\x30\0\0\0AVIX");
    assert_eq!(AudioDecoderSession::open_bytes(multi_trunc, Some("avi")).err(), Some(ErrorCode::CorruptMedia));
}

/// Point 3 : Cote son, un son qui finit avant le dernier `AVIX` (segment `AVIX` sans chunk audio)
/// et une seconde piste audio incomplete ne doivent PAS faire refuser la piste choisie.
#[test]
fn p3_audio_ending_before_last_avix_and_incomplete_other_track_are_accepted() {
    let f0 = make_mp3_frame_48k_stereo(9);
    let f1 = make_mp3_frame_48k_stereo(10);

    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&40_000u32.to_le_bytes());
    avih[24..28].copy_from_slice(&2u32.to_le_bytes());

    let make_aud_strl = |dw_length: u32, super_entries_count: usize| {
        let mut a_strh = [0u8; 56];
        a_strh[0..4].copy_from_slice(b"auds");
        a_strh[20..24].copy_from_slice(&1152u32.to_le_bytes());
        a_strh[24..28].copy_from_slice(&48_000u32.to_le_bytes());
        a_strh[32..36].copy_from_slice(&dw_length.to_le_bytes());
        let mut a_strf = [0u8; 30];
        a_strf[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
        a_strf[2..4].copy_from_slice(&2u16.to_le_bytes());
        a_strf[4..8].copy_from_slice(&48_000u32.to_le_bytes());
        a_strf[12..14].copy_from_slice(&1152u16.to_le_bytes());
        let mut s = Vec::new();
        push_chunk(&mut s, b"strh", &a_strh);
        push_chunk(&mut s, b"strf", &a_strf);
        push_chunk(&mut s, b"indx", &vec![0u8; 24 + super_entries_count * 16]);
        make_list(b"strl", &s)
    };

    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    // Piste 1 (`00wb`) : 2 trames en seg 0, finit avant seg 1 (`AVIX`).
    hdrl_body.extend_from_slice(&make_aud_strl(2, 1));
    // Piste 2 (`01wb`) : incomplete (1 trame indexee en seg 0 + 1 trame NON indexee en seg 1).
    hdrl_body.extend_from_slice(&make_aud_strl(2, 1));
    let hdrl = make_list(b"hdrl", &hdrl_body);

    let mut file = Vec::new();
    // Seg 0 : 2 trames `00wb` (piste 1) + 1 trame `01wb` (piste 2).
    let mut body0 = b"AVI ".to_vec();
    body0.extend_from_slice(&hdrl);
    let movi0_pos = (file.len() + 8 + body0.len()) as u64;
    let movi0_body_start = movi0_pos + 12;
    let mut movi0 = Vec::new();
    let r0 = movi0.len() as u64;
    push_chunk(&mut movi0, b"00wb", &f0);
    let r1 = movi0.len() as u64;
    push_chunk(&mut movi0, b"00wb", &f1);
    let r2 = movi0.len() as u64;
    push_chunk(&mut movi0, b"01wb", &f0);

    let ix0_abs = movi0_body_start + movi0.len() as u64;
    let mut ix0 = build_opendml_header(2, 0, 1, 2, b"00wb", movi0_pos + 8);
    ix0.extend_from_slice(&((4 + r0 + 8) as u32).to_le_bytes());
    ix0.extend_from_slice(&(f0.len() as u32).to_le_bytes());
    ix0.extend_from_slice(&((4 + r1 + 8) as u32).to_le_bytes());
    ix0.extend_from_slice(&(f1.len() as u32).to_le_bytes());
    push_chunk(&mut movi0, b"ix00", &ix0);

    let ix1_abs = movi0_body_start + movi0.len() as u64;
    let mut ix1 = build_opendml_header(2, 0, 1, 1, b"01wb", movi0_pos + 8);
    ix1.extend_from_slice(&((4 + r2 + 8) as u32).to_le_bytes());
    ix1.extend_from_slice(&(f0.len() as u32).to_le_bytes());
    push_chunk(&mut movi0, b"ix01", &ix1);

    body0.extend_from_slice(&make_list(b"movi", &movi0));
    push_chunk(&mut file, b"RIFF", &body0);

    // Seg 1 (`AVIX`) : aucun `00wb`, mais un `01wb` NON INDEXE (piste 2 incomplete).
    let mut body1 = b"AVIX".to_vec();
    let mut movi1 = Vec::new();
    push_chunk(&mut movi1, b"01wb", &f1);
    body1.extend_from_slice(&make_list(b"movi", &movi1));
    push_chunk(&mut file, b"RIFF", &body1);

    let indx_positions: Vec<usize> =
        file.windows(4).enumerate().filter(|&(_, w)| w == b"indx").map(|(i, _)| i).collect();
    assert_eq!(indx_positions.len(), 2);
    let mut s0 = build_opendml_header(4, 0, 0, 1, b"00wb", 0);
    s0.extend_from_slice(&ix0_abs.to_le_bytes());
    s0.extend_from_slice(&((ix0.len() + 8) as u32).to_le_bytes());
    s0.extend_from_slice(&2u32.to_le_bytes());
    file[indx_positions[0] + 8..indx_positions[0] + 8 + s0.len()].copy_from_slice(&s0);

    let mut s1 = build_opendml_header(4, 0, 0, 1, b"01wb", 0);
    s1.extend_from_slice(&ix1_abs.to_le_bytes());
    s1.extend_from_slice(&((ix1.len() + 8) as u32).to_le_bytes());
    s1.extend_from_slice(&1u32.to_le_bytes());
    file[indx_positions[1] + 8..indx_positions[1] + 8 + s1.len()].copy_from_slice(&s1);

    // Piste 1 choisie : acceptee malgre la piste 2 incomplete et l'absence de `00wb` en seg 1.
    let mut session = AudioDecoderSession::open_bytes(file.clone(), Some("avi"))
        .expect("piste 1 courte doit etre acceptee malgre piste 2 incomplete");
    let mut buf = Vec::new();
    let mut total = 0u64;
    while let Some((frames, _)) = session.next_block(&mut buf).expect("decodage") {
        total += u64::from(frames);
    }
    assert_eq!(total, 2 * 1152);

    // Piste 2 choisie explicitement : refusee (chunk `01wb` non indexe en seg 1).
    assert_eq!(AviAudioReader::open(Box::new(Cursor::new(file)), Some(2)).err(), Some(ErrorCode::CorruptMedia));
}

/// Point 7 / Correction 3 : Entree audio de taille 0 placee en DERNIER dans un `ix##`, apres une trame indexee :
/// - sans chunk audio non indexe apres -> accepte (la trame precedente reste la borne valide) ;
/// - suivie d'un chunk audio non-vide non indexe -> refuse (`CorruptMedia`).
#[test]
fn p7_zero_size_audio_entry_never_proves_segment_coverage() {
    let f0 = make_mp3_frame_48k_stereo(9);
    let f1 = make_mp3_frame_48k_stereo(10);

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
            let frame = if seg == 0 { &f0 } else { &f1 };
            push_chunk(&mut movi_body, b"00wb", frame);
            entries.extend_from_slice(&((4 + r0 + 8) as u32).to_le_bytes());
            entries.extend_from_slice(&(frame.len() as u32).to_le_bytes());
            let mut n_entries = 1u32;
            if seg == 1 {
                // Entree vide de taille 0 en DERNIER dans `ix00`, apres la trame indexee.
                let r1 = movi_body.len() as u64;
                push_chunk(&mut movi_body, b"00wb", &[]);
                entries.extend_from_slice(&((4 + r1 + 8) as u32).to_le_bytes());
                entries.extend_from_slice(&0u32.to_le_bytes());
                n_entries = 2;
                if with_unindexed_after {
                    push_chunk(&mut movi_body, b"00wb", &f0);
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

    // Sans chunk non indexe apres l'entree vide -> accepte et decode les 2 trames.
    let mut session = AudioDecoderSession::open_bytes(build(false), Some("avi"))
        .expect("entree vide en dernier apres une trame indexee doit etre acceptee");
    let mut buf = Vec::new();
    let mut total = 0u64;
    while let Some((frames, _)) = session.next_block(&mut buf).expect("decodage") {
        total += u64::from(frames);
    }
    assert_eq!(total, 2 * 1152);

    // Avec chunk audio non-vide non indexe apres l'entree vide -> CorruptMedia.
    assert_eq!(AudioDecoderSession::open_bytes(build(true), Some("avi")).err(), Some(ErrorCode::CorruptMedia));
}

/// Construit un AVI OpenDML 2 segments avec 2 pistes MP3 (`00wb` et `01wb`) contenant chacune
/// `entries_per_track` entrees (reparties moitie/moitie sur les 2 segments).
fn build_two_track_large_mp3_avi(entries_per_track: usize) -> Vec<u8> {
    let per_seg = entries_per_track / 2;
    let first_frame = make_mp3_frame_48k_stereo(1); // 32 kbps = 96 octets (1re trame MP3 valide)

    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&40_000u32.to_le_bytes());
    avih[24..28].copy_from_slice(&2u32.to_le_bytes());

    let make_strl = || {
        let mut a_strh = [0u8; 56];
        a_strh[0..4].copy_from_slice(b"auds");
        a_strh[20..24].copy_from_slice(&1152u32.to_le_bytes());
        a_strh[24..28].copy_from_slice(&48_000u32.to_le_bytes());
        a_strh[32..36].copy_from_slice(&(entries_per_track as u32).to_le_bytes());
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
    hdrl_body.extend_from_slice(&make_list(b"strl", &make_strl()));
    hdrl_body.extend_from_slice(&make_list(b"strl", &make_strl()));
    let hdrl = make_list(b"hdrl", &hdrl_body);

    let mut file = Vec::with_capacity(entries_per_track * 28);
    let mut super0 = Vec::new();
    let mut super1 = Vec::new();

    for seg in 0..2usize {
        let mut body = if seg == 0 { b"AVI ".to_vec() } else { b"AVIX".to_vec() };
        if seg == 0 {
            body.extend_from_slice(&hdrl);
        }
        let movi_list_pos = (file.len() + 8 + body.len()) as u64;
        let movi_body_start = movi_list_pos + 12;
        let mut movi_body = Vec::with_capacity(per_seg * 28);
        let mut e0 = Vec::with_capacity(per_seg * 8);
        let mut e1 = Vec::with_capacity(per_seg * 8);

        for i in 0..per_seg {
            let p: &[u8] = if seg == 0 && i == 0 { &first_frame } else { b"ZZ" };
            let r0 = movi_body.len() as u64;
            push_chunk(&mut movi_body, b"00wb", p);
            e0.extend_from_slice(&((4 + r0 + 8) as u32).to_le_bytes());
            e0.extend_from_slice(&(p.len() as u32).to_le_bytes());

            let r1 = movi_body.len() as u64;
            push_chunk(&mut movi_body, b"01wb", p);
            e1.extend_from_slice(&((4 + r1 + 8) as u32).to_le_bytes());
            e1.extend_from_slice(&(p.len() as u32).to_le_bytes());
        }

        let ix0_abs = movi_body_start + movi_body.len() as u64;
        let mut ix0 = build_opendml_header(2, 0, 1, per_seg as u32, b"00wb", movi_list_pos + 8);
        ix0.extend_from_slice(&e0);
        push_chunk(&mut movi_body, b"ix00", &ix0);
        super0.extend_from_slice(&ix0_abs.to_le_bytes());
        super0.extend_from_slice(&((ix0.len() + 8) as u32).to_le_bytes());
        super0.extend_from_slice(&(per_seg as u32).to_le_bytes());

        let ix1_abs = movi_body_start + movi_body.len() as u64;
        let mut ix1 = build_opendml_header(2, 0, 1, per_seg as u32, b"01wb", movi_list_pos + 8);
        ix1.extend_from_slice(&e1);
        push_chunk(&mut movi_body, b"ix01", &ix1);
        super1.extend_from_slice(&ix1_abs.to_le_bytes());
        super1.extend_from_slice(&((ix1.len() + 8) as u32).to_le_bytes());
        super1.extend_from_slice(&(per_seg as u32).to_le_bytes());

        body.extend_from_slice(&make_list(b"movi", &movi_body));
        push_chunk(&mut file, b"RIFF", &body);
    }

    let indx_positions: Vec<usize> =
        file.windows(4).enumerate().filter(|&(_, w)| w == b"indx").map(|(i, _)| i).collect();
    assert_eq!(indx_positions.len(), 2);
    for (pos, (cid, entries)) in indx_positions.into_iter().zip([(b"00wb", &super0), (b"01wb", &super1)]) {
        let mut s = build_opendml_header(4, 0, 0, 2, cid, 0);
        s.extend_from_slice(entries);
        file[pos + 8..pos + 8 + s.len()].copy_from_slice(&s);
    }
    file
}

/// Point 4 : Deux pistes de 300 000 entrees chacune -> accepte, avec UNE SEULE table en memoire
/// (verifie explicitement avant et apres changement de piste).
#[test]
fn p4_two_tracks_300k_entries_keeps_single_table_in_memory() {
    let avi = build_two_track_large_mp3_avi(300_000);
    let reader1 = AviAudioReader::open(Box::new(Cursor::new(avi.clone())), Some(1)).expect("piste 1 (300k)");
    let idx = reader1.index();
    assert_eq!(idx.cached_track_id(), 1);
    assert_eq!(idx.cached_chunk_count(), 300_000);
    drop(reader1);

    // Changement vers la piste 2 : remplace la table sans conserver celle de la piste 1.
    let reader2 = AviAudioReader::open_with_index(Box::new(Cursor::new(avi)), std::sync::Arc::clone(&idx), Some(2))
        .expect("piste 2 (300k)");
    assert_eq!(idx.cached_track_id(), 2);
    assert_eq!(idx.cached_chunk_count(), 300_000);
    drop(reader2);
}

/// Point 4 (film de 3 h cote audio MP3) : deux pistes MP3 de 450 000 entrees chacune ->
/// accepte par `AviAudioReader` avec mesure exacte du temps d'ouverture.
#[test]
fn p4_three_hour_film_450k_mp3_entries_accepted_and_measured() {
    let avi = build_two_track_large_mp3_avi(450_000);
    let t0 = std::time::Instant::now();
    let reader = AviAudioReader::open(Box::new(Cursor::new(avi)), Some(1)).expect("piste MP3 450k entrees");
    let open_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let idx = reader.index();
    assert_eq!(idx.cached_chunk_count(), 450_000);
    eprintln!("MEASURE_3H_AUDIO audio_entries_per_track=450000 audio_open_ms={open_ms:.2}");
}

/// Correction 1 (TDD) : deux segments OpenDML, son arrete tot (2 trames en seg 0), suivi de > 8 192 images
/// video (`00dc`) en seg 1 :
/// - `strh.dwLength == 2` (couvert par l'index) -> accepte ;
/// - meme fichier avec `strh.dwLength == 3` (> index) -> refuse (`LimitExceeded`) ;
/// - meme fichier avec `strh.dwLength == 2` et un chunk `01wb` non indexe avant la borne -> refuse (`CorruptMedia`).
#[test]
fn c1_short_audio_with_over_8192_video_chunks_uses_strh_length() {
    let build_short_audio = |dw_length: u32, unindexed_audio_at: Option<usize>| -> Vec<u8> {
        let f0 = make_mp3_frame_48k_stereo(9);
        let f1 = make_mp3_frame_48k_stereo(10);
        let mut avih = [0u8; 56];
        avih[0..4].copy_from_slice(&40_000u32.to_le_bytes());
        avih[16..20].copy_from_slice(&8_195u32.to_le_bytes());
        avih[24..28].copy_from_slice(&2u32.to_le_bytes());
        avih[32..36].copy_from_slice(&64u32.to_le_bytes());
        avih[36..40].copy_from_slice(&64u32.to_le_bytes());

        let mut v_strh = [0u8; 56];
        v_strh[0..4].copy_from_slice(b"vids");
        v_strh[4..8].copy_from_slice(b"XVID");
        v_strh[20..24].copy_from_slice(&1u32.to_le_bytes());
        v_strh[24..28].copy_from_slice(&25u32.to_le_bytes());
        v_strh[32..36].copy_from_slice(&8_195u32.to_le_bytes());
        let mut v_strf = [0u8; 40];
        v_strf[0..4].copy_from_slice(&40u32.to_le_bytes());
        v_strf[4..8].copy_from_slice(&64i32.to_le_bytes());
        v_strf[8..12].copy_from_slice(&64i32.to_le_bytes());
        v_strf[16..20].copy_from_slice(b"XVID");
        let mut v_strl = Vec::new();
        push_chunk(&mut v_strl, b"strh", &v_strh);
        push_chunk(&mut v_strl, b"strf", &v_strf);

        let mut a_strh = [0u8; 56];
        a_strh[0..4].copy_from_slice(b"auds");
        a_strh[20..24].copy_from_slice(&1152u32.to_le_bytes());
        a_strh[24..28].copy_from_slice(&48_000u32.to_le_bytes());
        a_strh[32..36].copy_from_slice(&dw_length.to_le_bytes());
        let mut a_strf = [0u8; 30];
        a_strf[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
        a_strf[2..4].copy_from_slice(&2u16.to_le_bytes());
        a_strf[4..8].copy_from_slice(&48_000u32.to_le_bytes());
        a_strf[12..14].copy_from_slice(&1152u16.to_le_bytes());
        let mut a_strl = Vec::new();
        push_chunk(&mut a_strl, b"strh", &a_strh);
        push_chunk(&mut a_strl, b"strf", &a_strf);
        push_chunk(&mut a_strl, b"indx", &[0u8; 24 + 16]);

        let mut hdrl_body = Vec::new();
        push_chunk(&mut hdrl_body, b"avih", &avih);
        hdrl_body.extend_from_slice(&make_list(b"strl", &v_strl));
        hdrl_body.extend_from_slice(&make_list(b"strl", &a_strl));
        let hdrl = make_list(b"hdrl", &hdrl_body);

        let mut file = Vec::new();
        // Segment 0 : 2 trames audio `01wb` indexees + 1 image video.
        let mut body0 = b"AVI ".to_vec();
        body0.extend_from_slice(&hdrl);
        let movi0_pos = (file.len() + 8 + body0.len()) as u64;
        let movi0_body_start = movi0_pos + 12;
        let mut movi0 = Vec::new();
        push_chunk(&mut movi0, b"00dc", b"ZZ");
        let r0 = movi0.len() as u64;
        push_chunk(&mut movi0, b"01wb", &f0);
        let r1 = movi0.len() as u64;
        push_chunk(&mut movi0, b"01wb", &f1);
        let ix0_abs = movi0_body_start + movi0.len() as u64;
        let mut ix0 = build_opendml_header(2, 0, 1, 2, b"01wb", movi0_pos + 8);
        ix0.extend_from_slice(&((4 + r0 + 8) as u32).to_le_bytes());
        ix0.extend_from_slice(&(f0.len() as u32).to_le_bytes());
        ix0.extend_from_slice(&((4 + r1 + 8) as u32).to_le_bytes());
        ix0.extend_from_slice(&(f1.len() as u32).to_le_bytes());
        push_chunk(&mut movi0, b"ix01", &ix0);
        body0.extend_from_slice(&make_list(b"movi", &movi0));
        push_chunk(&mut file, b"RIFF", &body0);

        // Segment 1 (`AVIX`) : 8 195 images video `00dc`, aucun audio indexe.
        let mut body1 = b"AVIX".to_vec();
        let mut movi1 = Vec::new();
        for i in 0..8_195usize {
            if unindexed_audio_at == Some(i) {
                push_chunk(&mut movi1, b"01wb", &f0);
            }
            push_chunk(&mut movi1, b"00dc", b"ZZ");
        }
        body1.extend_from_slice(&make_list(b"movi", &movi1));
        push_chunk(&mut file, b"RIFF", &body1);

        let mut super_idx = build_opendml_header(4, 0, 0, 1, b"01wb", 0);
        super_idx.extend_from_slice(&ix0_abs.to_le_bytes());
        super_idx.extend_from_slice(&((ix0.len() + 8) as u32).to_le_bytes());
        super_idx.extend_from_slice(&2u32.to_le_bytes());
        let indx_pos = file.windows(4).position(|w| w == b"indx").expect("indx");
        file[indx_pos + 8..indx_pos + 8 + super_idx.len()].copy_from_slice(&super_idx);
        file
    };

    // 1. dwLength == 2 (couvert par les 2 trames indexees) -> accepte malgre 8 195 images video ensuite.
    let ok_avi = build_short_audio(2, None);
    let mut session = AudioDecoderSession::open_bytes(ok_avi, Some("avi"))
        .expect("son court couvert par strh.dwLength doit etre accepte");
    let mut buf = Vec::new();
    let mut total = 0u64;
    while let Some((frames, _)) = session.next_block(&mut buf).expect("decodage") {
        total += u64::from(frames);
    }
    assert_eq!(total, 2 * 1152);

    // 2. Meme fichier avec dwLength == 3 (> 2 trames indexees) -> refuse (LimitExceeded).
    let short_idx_avi = build_short_audio(3, None);
    assert_eq!(AudioDecoderSession::open_bytes(short_idx_avi, Some("avi")).err(), Some(ErrorCode::LimitExceeded));

    // 3. Bloc audio non indexe trouve AVANT la borne 8 192 -> toujours refuse (CorruptMedia).
    let unindexed_avi = build_short_audio(2, Some(10));
    assert_eq!(AudioDecoderSession::open_bytes(unindexed_avi, Some("avi")).err(), Some(ErrorCode::CorruptMedia));
}

/// Retouche finale 1 (TDD, MP3) : AVI mono-segment avec `idx1` valide et `ix00` final a cheval
/// sur la fin du RIFF (`dwSize` = charge seule sans 8 o, 8 octets derriere le RIFF) ->
/// refuse par le lecteur MP3 sans repli sur `idx1`.
#[test]
fn c5_mp3_rejects_ix_straddling_riff_end_with_valid_idx1() {
    let f0 = make_mp3_frame_48k_stereo(9);

    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&40_000u32.to_le_bytes());
    avih[16..20].copy_from_slice(&1u32.to_le_bytes());
    avih[24..28].copy_from_slice(&1u32.to_le_bytes());

    let mut a_strh = [0u8; 56];
    a_strh[0..4].copy_from_slice(b"auds");
    a_strh[20..24].copy_from_slice(&1152u32.to_le_bytes());
    a_strh[24..28].copy_from_slice(&48_000u32.to_le_bytes());
    a_strh[32..36].copy_from_slice(&1u32.to_le_bytes());

    let mut a_strf = [0u8; 30];
    a_strf[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
    a_strf[2..4].copy_from_slice(&2u16.to_le_bytes());
    a_strf[4..8].copy_from_slice(&48_000u32.to_le_bytes());
    a_strf[12..14].copy_from_slice(&1152u16.to_le_bytes());

    let mut a_strl = Vec::new();
    push_chunk(&mut a_strl, b"strh", &a_strh);
    push_chunk(&mut a_strl, b"strf", &a_strf);
    push_chunk(&mut a_strl, b"indx", &[0u8; 24 + 16]);

    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&make_list(b"strl", &a_strl));
    let hdrl = make_list(b"hdrl", &hdrl_body);

    let mut body = b"AVI ".to_vec();
    body.extend_from_slice(&hdrl);
    let movi_list_pos = (8 + body.len()) as u64;
    let mut movi_body = Vec::new();
    let r0 = movi_body.len() as u64;
    push_chunk(&mut movi_body, b"00wb", &f0);
    body.extend_from_slice(&make_list(b"movi", &movi_body));

    // `idx1` valide pointant vers la trame MP3 `00wb`.
    let mut idx1 = Vec::new();
    idx1.extend_from_slice(b"00wb");
    idx1.extend_from_slice(&0x10u32.to_le_bytes());
    idx1.extend_from_slice(&((4 + r0) as u32).to_le_bytes());
    idx1.extend_from_slice(&(f0.len() as u32).to_le_bytes());
    push_chunk(&mut body, b"idx1", &idx1);

    // `ix00` a cheval sur la fin du RIFF : `qwOffset + dwSize == riff_end`, 8 octets derriere le RIFF.
    let mut ix_payload = build_opendml_header(2, 0, 1, 1, b"00wb", movi_list_pos + 8);
    ix_payload.extend_from_slice(&((4 + r0 + 8) as u32).to_le_bytes());
    ix_payload.extend_from_slice(&(f0.len() as u32).to_le_bytes());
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

    let mut super_idx = build_opendml_header(4, 0, 0, 1, b"00wb", 0);
    super_idx.extend_from_slice(&qw_offset.to_le_bytes());
    super_idx.extend_from_slice(&sub_riff_size.to_le_bytes());
    super_idx.extend_from_slice(&1u32.to_le_bytes());
    let indx_pos = file.windows(4).position(|w| w == b"indx").expect("indx");
    file[indx_pos + 8..indx_pos + 8 + super_idx.len()].copy_from_slice(&super_idx);

    assert_eq!(
        AudioDecoderSession::open_bytes(file, Some("avi")).err(),
        Some(ErrorCode::CorruptMedia),
        "lecteur MP3 doit refuser ix00 a cheval sur la fin du RIFF sans repli sur idx1"
    );
}
