//! Tests TDD du lot F.6b.1 : demultiplexage audio AVI MP3 (CBR, ABR, VBR) et decodage Symphonia.
//!
//! Donnees fictives et generees uniquement (`ZZ-TEST-*`), 0 `unsafe`, aucune dependance nouvelle.

use std::path::Path;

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

/// Construit une trame MPEG-1 Layer III (MP3) valide (silence propre, 1152 echantillons, 48 kHz stereo)
/// au debit donne (indices officiels MPEG-1 Layer III : 7=96, 9=128, 10=160, 11=192 kbps).
fn make_mp3_frame_48k_stereo(bitrate_idx: u8) -> Vec<u8> {
    const BITRATES_KBPS: [u32; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
    let kbps = BITRATES_KBPS[usize::from(bitrate_idx)];
    let frame_len = (144 * kbps * 1000 / 48_000) as usize;
    let mut frame = vec![0u8; frame_len];
    // Sync 0xFF, MPEG-1 (11), Layer III (01), no CRC (1) => 0xFB
    frame[0] = 0xFF;
    frame[1] = 0xFB;
    // bitrate_idx << 4 | sample_rate_idx (48kHz = 01 -> 0x04) | padding (0) | private (0)
    frame[2] = (bitrate_idx << 4) | 0x04;
    // stereo (00) | mode_ext (00) | copyright (0) | original (1) | emphasis (00)
    frame[3] = 0x04;
    frame
}

struct AviAudioSpec<'a> {
    format_tag: u16,
    channels: u16,
    sample_rate: u32,
    avg_bytes_per_sec: u32,
    block_align: u16,
    scale: u32,
    rate: u32,
    sample_size: u32,
    chunks: &'a [Vec<u8>],
    with_idx1: bool,
}

/// Construit un AVI de synthese (`00dc` video minimal + `01wb` audio MP3 + `idx1` optionnel).
fn build_avi_with_mp3(spec: &AviAudioSpec<'_>) -> Vec<u8> {
    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&33_333u32.to_le_bytes());
    avih[16..20].copy_from_slice(&1u32.to_le_bytes());
    avih[24..28].copy_from_slice(&2u32.to_le_bytes());
    avih[32..36].copy_from_slice(&320u32.to_le_bytes());
    avih[36..40].copy_from_slice(&240u32.to_le_bytes());

    // Flux 0 : video minimal
    let mut vid_strh = [0u8; 56];
    vid_strh[0..4].copy_from_slice(b"vids");
    vid_strh[4..8].copy_from_slice(b"XVID");
    vid_strh[20..24].copy_from_slice(&1u32.to_le_bytes());
    vid_strh[24..28].copy_from_slice(&30u32.to_le_bytes());
    vid_strh[32..36].copy_from_slice(&1u32.to_le_bytes());
    let mut vid_strf = [0u8; 40];
    vid_strf[0..4].copy_from_slice(&40u32.to_le_bytes());
    vid_strf[4..8].copy_from_slice(&320i32.to_le_bytes());
    vid_strf[8..12].copy_from_slice(&240i32.to_le_bytes());
    vid_strf[12..14].copy_from_slice(&1u16.to_le_bytes());
    vid_strf[14..16].copy_from_slice(&24u16.to_le_bytes());
    vid_strf[16..20].copy_from_slice(b"XVID");
    let mut vid_strl = Vec::new();
    push_chunk(&mut vid_strl, b"strh", &vid_strh);
    push_chunk(&mut vid_strl, b"strf", &vid_strf);

    // Flux 1 : audio
    let mut aud_strh = [0u8; 56];
    aud_strh[0..4].copy_from_slice(b"auds");
    aud_strh[20..24].copy_from_slice(&spec.scale.to_le_bytes());
    aud_strh[24..28].copy_from_slice(&spec.rate.to_le_bytes());
    aud_strh[32..36].copy_from_slice(&u32::try_from(spec.chunks.len()).unwrap().to_le_bytes());
    aud_strh[44..48].copy_from_slice(&spec.sample_size.to_le_bytes());

    let mut aud_strf = [0u8; 30];
    aud_strf[0..2].copy_from_slice(&spec.format_tag.to_le_bytes());
    aud_strf[2..4].copy_from_slice(&spec.channels.to_le_bytes());
    aud_strf[4..8].copy_from_slice(&spec.sample_rate.to_le_bytes());
    aud_strf[8..12].copy_from_slice(&spec.avg_bytes_per_sec.to_le_bytes());
    aud_strf[12..14].copy_from_slice(&spec.block_align.to_le_bytes());
    aud_strf[16..18].copy_from_slice(&12u16.to_le_bytes()); // cbSize = 12 (MPEGLAYER3WAVEFORMAT)

    let mut aud_strl = Vec::new();
    push_chunk(&mut aud_strl, b"strh", &aud_strh);
    push_chunk(&mut aud_strl, b"strf", &aud_strf);

    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&make_list(b"strl", &vid_strl));
    hdrl_body.extend_from_slice(&make_list(b"strl", &aud_strl));

    let mut movi_body = Vec::new();
    let mut idx1_body = Vec::new();
    // Un chunk video 00dc au debut
    let vid_off = 4u32 + u32::try_from(movi_body.len()).unwrap();
    let dummy_vid = b"ZZ-TEST-V";
    push_chunk(&mut movi_body, b"00dc", dummy_vid);
    idx1_body.extend_from_slice(b"00dc");
    idx1_body.extend_from_slice(&0x10u32.to_le_bytes());
    idx1_body.extend_from_slice(&vid_off.to_le_bytes());
    idx1_body.extend_from_slice(&u32::try_from(dummy_vid.len()).unwrap().to_le_bytes());

    for chunk in spec.chunks {
        let off = 4u32 + u32::try_from(movi_body.len()).unwrap();
        push_chunk(&mut movi_body, b"01wb", chunk);
        idx1_body.extend_from_slice(b"01wb");
        idx1_body.extend_from_slice(&0x10u32.to_le_bytes());
        idx1_body.extend_from_slice(&off.to_le_bytes());
        idx1_body.extend_from_slice(&u32::try_from(chunk.len()).unwrap().to_le_bytes());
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

fn drain_all(session: &mut AudioDecoderSession) -> (u64, Vec<i64>, f32) {
    let mut buf = Vec::new();
    let mut total_frames = 0u64;
    let mut pts_list = Vec::new();
    let mut max_abs = 0.0f32;
    while let Some((frames, pts_us)) = session.next_block(&mut buf).expect("decodage PCM") {
        total_frames += u64::from(frames);
        pts_list.push(pts_us);
        for &s in &buf {
            max_abs = max_abs.max(s.abs());
        }
    }
    (total_frames, pts_list, max_abs)
}

/// F.6b.1 : GIVEN un AVI de synthese avec MP3 ABR WHEN on le lit THEN le son est decode en entier et les
/// horodatages suivent la duree reelle, y compris apres un deplacement (seek).
#[test]
fn f6b1_given_avi_mp3_abr_when_decoded_and_seeked_then_full_audio_and_accurate_timestamps() {
    // 50 trames MP3 ABR a 48 kHz (alternance 96, 128, 160, 192 kbps) = 50 * 1152 = 57 600 echantillons = 1,2 s.
    let bitrates = [7u8, 9, 10, 11];
    let chunks: Vec<Vec<u8>> = (0..50).map(|i| make_mp3_frame_48k_stereo(bitrates[i % bitrates.len()])).collect();
    let avi = build_avi_with_mp3(&AviAudioSpec {
        format_tag: 0x0055,
        channels: 2,
        sample_rate: 48_000,
        avg_bytes_per_sec: 16_000,
        block_align: 1152,
        scale: 1152,
        rate: 48_000,
        sample_size: 0,
        chunks: &chunks,
        with_idx1: true,
    });

    let mut session = AudioDecoderSession::open_bytes(avi, Some("avi")).expect("ouverture AVI MP3 ABR");
    assert_eq!(session.sample_rate(), 48_000);
    assert_eq!(session.channels(), 2);
    assert_eq!(session.decoder_name(), "symphonia-mp3");

    let (total_frames, pts_list, _) = drain_all(&mut session);
    assert_eq!(total_frames, 50 * 1152, "toutes les trames ABR doivent etre decodees");
    assert_eq!(pts_list.first().copied(), Some(0));
    assert!(pts_list.windows(2).all(|w| w[1] > w[0]), "PTS strictement croissants");
    let expected_end_us = (50i64 * 1152 * 1_000_000) / 48_000;
    assert_eq!(session.position_us(), expected_end_us, "duree reelle apres lecture complete");

    // Seek au milieu (600 ms = 28 800 echantillons) puis lecture jusqu'a Eos.
    session.seek(600_000).expect("seek 600 ms");
    let (seek_frames, seek_pts, _) = drain_all(&mut session);
    assert_eq!(seek_pts.first().copied(), Some(600_000), "premier PTS apres seek == cible");
    assert!(seek_pts.windows(2).all(|w| w[1] > w[0]));
    assert_eq!(seek_frames, 28_800, "exactement la seconde moitie decodee");
    assert_eq!(session.position_us(), expected_end_us);

    // Seek hors plage -> Eos propre, puis seek arriere.
    session.seek(5_000_000).expect("seek hors plage -> Eos propre");
    let mut out = Vec::new();
    assert_eq!(session.next_block(&mut out).expect("Eos apres seek hors plage"), None);
    session.seek(240_000).expect("seek arriere 240 ms");
    let (frames, pts) = session.next_block(&mut out).expect("reprise").expect("bloc PCM");
    assert!(frames > 0);
    assert_eq!(pts, 240_000);
}

/// F.6b.1 : GIVEN un AVI MP3 CBR decoupe arbitrairement sur plusieurs chunks `01wb` (y compris a cheval
/// entre deux chunks) WHEN on le lit THEN tout le signal sinusoidal est decode sans perte.
#[test]
fn f6b1_given_avi_mp3_cbr_split_across_chunks_when_decoded_then_signal_is_intact() {
    let mp3_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("ZZ-TEST-s2-sine.mp3");
    let raw_mp3 = std::fs::read(&mp3_path).expect("fixture ZZ-TEST-s2-sine.mp3");
    // Decoupe en chunks de 500 octets (coupe volontairement au milieu des trames MP3).
    let chunks: Vec<Vec<u8>> = raw_mp3.chunks(500).map(|c| c.to_vec()).collect();
    let avi = build_avi_with_mp3(&AviAudioSpec {
        format_tag: 0x0055,
        channels: 2,
        sample_rate: 44_100,
        avg_bytes_per_sec: 16_000,
        block_align: 1,
        scale: 1,
        rate: 16_000,
        sample_size: 1,
        chunks: &chunks,
        with_idx1: true,
    });

    let mut session = AudioDecoderSession::open_bytes(avi, Some("avi")).expect("ouverture AVI MP3 CBR");
    let (frames, pts_list, max_abs) = drain_all(&mut session);
    assert!(frames >= 4_000, "trop peu d'echantillons decodes : {frames}");
    assert!(max_abs > 0.1, "le signal sinusoidal decode ne doit pas etre muet (max={max_abs})");
    assert!(pts_list.windows(2).all(|w| w[1] > w[0]));

    // Seek a 100 ms puis reprise non muette.
    session.seek(100_000).expect("seek CBR 100 ms");
    let mut out = Vec::new();
    let (f, pts) = session.next_block(&mut out).expect("reprise CBR").expect("bloc PCM");
    assert!(f > 0);
    assert_eq!(pts, 100_000);
    assert!(out.iter().any(|s| s.abs() > 0.05), "signal non muet apres seek CBR");
}

/// F.6b.1 : GIVEN un AVI MP3 VBR sans index `idx1` WHEN on le lit THEN le parcours borne de `movi`
/// decode tout le flux et supporte le seek.
#[test]
fn f6b1_given_avi_mp3_vbr_without_idx1_when_decoded_then_movi_fallback_succeeds() {
    let chunks: Vec<Vec<u8>> =
        [5u8, 12, 8, 14, 6, 11, 9, 13, 7, 10].iter().map(|&idx| make_mp3_frame_48k_stereo(idx)).collect();
    let avi = build_avi_with_mp3(&AviAudioSpec {
        format_tag: 0x0055,
        channels: 2,
        sample_rate: 48_000,
        avg_bytes_per_sec: 20_000,
        block_align: 1152,
        scale: 1152,
        rate: 48_000,
        sample_size: 0,
        chunks: &chunks,
        with_idx1: false,
    });

    let mut session = AudioDecoderSession::open_bytes(avi, Some("avi")).expect("AVI VBR sans idx1");
    let (frames, _, _) = drain_all(&mut session);
    assert_eq!(frames, 10 * 1152);
    session.seek(120_000).expect("seek sans idx1");
    let (after_seek, pts, _) = drain_all(&mut session);
    assert_eq!(pts.first().copied(), Some(120_000));
    assert_eq!(after_seek, 5 * 1152);
}

/// F.6b.1 : GIVEN une taille de bloc, un index ou un en-tete falsifie WHEN on l'analyse/demultiplexe
/// THEN erreur typee, sans panique ni allocation non bornee.
#[test]
fn f6b1_given_falsified_header_index_or_chunk_size_when_opened_then_typed_error_no_panic() {
    let one_frame = vec![make_mp3_frame_48k_stereo(9)];
    let base = |scale: u32, rate: u32, format_tag: u16| {
        build_avi_with_mp3(&AviAudioSpec {
            format_tag,
            channels: 2,
            sample_rate: 48_000,
            avg_bytes_per_sec: 16_000,
            block_align: 1152,
            scale,
            rate,
            sample_size: 0,
            chunks: &one_frame,
            with_idx1: true,
        })
    };

    // 1. dwScale == 0 ou dwRate == 0
    assert_eq!(AudioDecoderSession::open_bytes(base(0, 48_000, 0x0055), None).err(), Some(ErrorCode::CorruptMedia));
    assert_eq!(AudioDecoderSession::open_bytes(base(1152, 0, 0x0055), None).err(), Some(ErrorCode::CorruptMedia));

    // 2. wFormatTag non supporte dans AVI audio
    assert_eq!(
        AudioDecoderSession::open_bytes(base(1152, 48_000, 0x9999), None).err(),
        Some(ErrorCode::UnsupportedAudio)
    );

    // 3. idx1 falsifie : offset hors fichier
    let mut bad_idx_offset = base(1152, 48_000, 0x0055);
    let idx_pos = bad_idx_offset.windows(4).rposition(|w| w == b"01wb").unwrap();
    // offset = 0x00FF_FFFF (hors fichier)
    bad_idx_offset[idx_pos + 8..idx_pos + 12].copy_from_slice(&0x00FF_FFFFu32.to_le_bytes());
    assert_eq!(AudioDecoderSession::open_bytes(bad_idx_offset, None).err(), Some(ErrorCode::CorruptMedia));

    // 4. idx1 falsifie : taille de bloc depassant le fichier / MAX_PACKET_BYTES
    let mut bad_idx_size = base(1152, 48_000, 0x0055);
    let idx_pos = bad_idx_size.windows(4).rposition(|w| w == b"01wb").unwrap();
    bad_idx_size[idx_pos + 12..idx_pos + 16].copy_from_slice(&0x7FFF_FFFFu32.to_le_bytes());
    let err = AudioDecoderSession::open_bytes(bad_idx_size, None).err();
    assert!(matches!(err, Some(ErrorCode::CorruptMedia | ErrorCode::LimitExceeded)), "err={err:?}");

    // 5. idx1 tronque (taille non multiple de 16)
    let mut bad_idx_len = base(1152, 48_000, 0x0055);
    let idx1_tag = bad_idx_len.windows(4).rposition(|w| w == b"idx1").unwrap();
    bad_idx_len[idx1_tag + 4..idx1_tag + 8].copy_from_slice(&10u32.to_le_bytes());
    assert_eq!(AudioDecoderSession::open_bytes(bad_idx_len, None).err(), Some(ErrorCode::CorruptMedia));

    // 6. Taille de chunk 01wb dans movi depassant le fichier (0x7FFF_FFFF), sans idx1 -> pas d'OOM
    let mut bad_chunk = build_avi_with_mp3(&AviAudioSpec {
        format_tag: 0x0055,
        channels: 2,
        sample_rate: 48_000,
        avg_bytes_per_sec: 16_000,
        block_align: 1152,
        scale: 1152,
        rate: 48_000,
        sample_size: 0,
        chunks: &one_frame,
        with_idx1: false,
    });
    let wb_pos = bad_chunk.windows(4).position(|w| w == b"01wb").unwrap();
    bad_chunk[wb_pos + 4..wb_pos + 8].copy_from_slice(&0x7FFF_FFFFu32.to_le_bytes());
    assert_eq!(AudioDecoderSession::open_bytes(bad_chunk, None).err(), Some(ErrorCode::CorruptMedia));
}
