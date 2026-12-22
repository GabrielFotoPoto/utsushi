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

    // 3. idx1 falsifie (offset hors fichier) avec movi intact -> repli borne movi OK
    let mut bad_idx_offset = base(1152, 48_000, 0x0055);
    let idx_pos = bad_idx_offset.windows(4).rposition(|w| w == b"01wb").unwrap();
    bad_idx_offset[idx_pos + 8..idx_pos + 12].copy_from_slice(&0x00FF_FFFFu32.to_le_bytes());
    assert!(AudioDecoderSession::open_bytes(bad_idx_offset, None).is_ok());

    // 4. idx1 falsifie : taille de bloc depassant MAX_CHUNK_BYTES -> LimitExceeded exact
    let mut bad_idx_size = base(1152, 48_000, 0x0055);
    let idx_pos = bad_idx_size.windows(4).rposition(|w| w == b"01wb").unwrap();
    bad_idx_size[idx_pos + 12..idx_pos + 16].copy_from_slice(&0x7FFF_FFFFu32.to_le_bytes());
    assert_eq!(AudioDecoderSession::open_bytes(bad_idx_size, None).err(), Some(ErrorCode::LimitExceeded));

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

/// Construit une trame MPEG-1 Layer III (MP3) silence valide avec frequence et mode de canaux choisis.
fn make_mp3_frame_custom(bitrate_idx: u8, sr_idx: u8, mono: bool) -> Vec<u8> {
    const BITRATES_KBPS: [u32; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
    const SAMPLE_RATES: [u32; 3] = [44_100, 48_000, 32_000];
    let kbps = BITRATES_KBPS[usize::from(bitrate_idx)];
    let sr = SAMPLE_RATES[usize::from(sr_idx)];
    let frame_len = (144 * kbps * 1000 / sr) as usize;
    let mut frame = vec![0u8; frame_len];
    frame[0] = 0xFF;
    frame[1] = 0xFB;
    frame[2] = (bitrate_idx << 4) | (sr_idx << 2);
    frame[3] = if mono { 0xC4 } else { 0x04 };
    frame
}

fn drain_all_samples(session: &mut AudioDecoderSession) -> Vec<f32> {
    let mut buf = Vec::new();
    let mut all = Vec::new();
    while let Some((_frames, _pts_us)) = session.next_block(&mut buf).expect("decodage PCM") {
        all.extend_from_slice(&buf);
    }
    all
}

/// Point 1 : `idx1` avec entree fausse (FourCC ou taille), en double ou en desordre -> repli borne `movi`,
/// et erreur typee si `movi` echoue aussi.
#[test]
fn f6b1_idx1_false_duplicate_or_out_of_order_falls_back_to_movi_or_errors() {
    let chunks: Vec<Vec<u8>> = (0..6).map(|_| make_mp3_frame_48k_stereo(9)).collect();
    let base_avi = build_avi_with_mp3(&AviAudioSpec {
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
    let idx1_tag = base_avi.windows(4).rposition(|w| w == b"idx1").unwrap();
    let entries_start = idx1_tag + 8;
    // Entree 0 = 00dc (16 octets), entrees 1..=6 = 01wb
    let e0_audio = entries_start + 16;
    let e1_audio = entries_start + 32;

    // 1a. Entree fausse (taille dans idx1 differente de l'en-tete reel dans movi) -> repli movi OK.
    let mut wrong_size = base_avi.clone();
    wrong_size[e1_audio + 12..e1_audio + 16].copy_from_slice(&120u32.to_le_bytes());
    let mut s = AudioDecoderSession::open_bytes(wrong_size, Some("avi")).expect("repli movi sur taille fausse");
    assert_eq!(drain_all(&mut s).0, 6 * 1152);

    // 1b. Entree fausse (pointe sur le chunk video 00dc mais declaree 01wb) -> repli movi OK.
    let mut wrong_fourcc = base_avi.clone();
    let vid_off = wrong_fourcc[entries_start + 8..entries_start + 12].to_vec();
    let vid_len = wrong_fourcc[entries_start + 12..entries_start + 16].to_vec();
    wrong_fourcc[e1_audio + 8..e1_audio + 12].copy_from_slice(&vid_off);
    wrong_fourcc[e1_audio + 12..e1_audio + 16].copy_from_slice(&vid_len);
    let mut s = AudioDecoderSession::open_bytes(wrong_fourcc, Some("avi")).expect("repli movi sur FourCC faux");
    assert_eq!(drain_all(&mut s).0, 6 * 1152);

    // 1c. Entree en double dans idx1 -> repli movi OK (exactement 6 trames, pas de doublon).
    let mut duplicate = base_avi.clone();
    let first_entry = duplicate[e0_audio..e0_audio + 16].to_vec();
    duplicate[e1_audio..e1_audio + 16].copy_from_slice(&first_entry);
    let mut s = AudioDecoderSession::open_bytes(duplicate, Some("avi")).expect("repli movi sur doublon");
    assert_eq!(drain_all(&mut s).0, 6 * 1152);

    // 1d. Entrees en desordre dans idx1 (e0 et e1 permutees) -> repli movi OK.
    let mut out_of_order = base_avi.clone();
    let a = out_of_order[e0_audio..e0_audio + 16].to_vec();
    let b = out_of_order[e1_audio..e1_audio + 16].to_vec();
    out_of_order[e0_audio..e0_audio + 16].copy_from_slice(&b);
    out_of_order[e1_audio..e1_audio + 16].copy_from_slice(&a);
    let mut s = AudioDecoderSession::open_bytes(out_of_order, Some("avi")).expect("repli movi sur desordre");
    assert_eq!(drain_all(&mut s).0, 6 * 1152);

    // 1e. idx1 faux + movi egalement corrompu -> erreur typee CorruptMedia.
    let mut both_broken = base_avi.clone();
    both_broken[e1_audio + 12..e1_audio + 16].copy_from_slice(&120u32.to_le_bytes());
    let wb_pos = both_broken.windows(4).position(|w| w == b"01wb").unwrap();
    both_broken[wb_pos + 4..wb_pos + 8].copy_from_slice(&0x00FF_FFFFu32.to_le_bytes());
    assert_eq!(AudioDecoderSession::open_bytes(both_broken, Some("avi")).err(), Some(ErrorCode::CorruptMedia));
}

/// Point 2 : un AVI suivi d'un second segment RIFF `AVIX` (OpenDML) est refuse avec UnsupportedFormat.
#[test]
fn f6b1_opendml_avix_second_segment_is_rejected() {
    let chunks = vec![make_mp3_frame_48k_stereo(9)];
    let mut avi = build_avi_with_mp3(&AviAudioSpec {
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
    // Ajout d'un second segment RIFF AVIX OpenDML minimal.
    let avix_body = make_list(b"movi", &[]);
    let mut avix_payload = b"AVIX".to_vec();
    avix_payload.extend_from_slice(&avix_body);
    avi.extend_from_slice(b"RIFF");
    avi.extend_from_slice(&u32::try_from(avix_payload.len()).unwrap().to_le_bytes());
    avi.extend_from_slice(&avix_payload);

    assert_eq!(AudioDecoderSession::open_bytes(avi, Some("avi")).err(), Some(ErrorCode::UnsupportedFormat));
}

/// Point 3 : seek a debit faible (32 kbps, reservoir de 511 octets couvrant plusieurs trames + 1 trame MDCT)
/// produit exactement le meme PCM que la lecture continue a la meme position.
#[test]
fn f6b1_seek_matches_continuous_pcm_at_low_bitrate_32kbps() {
    let mp3_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("ZZ-TEST-f6b1-32k.mp3");
    let raw_mp3 = std::fs::read(&mp3_path).expect("fixture ZZ-TEST-f6b1-32k.mp3");
    let chunks: Vec<Vec<u8>> = raw_mp3.chunks(96).map(|c| c.to_vec()).collect();
    let avi = build_avi_with_mp3(&AviAudioSpec {
        format_tag: 0x0055,
        channels: 2,
        sample_rate: 48_000,
        avg_bytes_per_sec: 4_000,
        block_align: 96,
        scale: 1152,
        rate: 48_000,
        sample_size: 0,
        chunks: &chunks,
        with_idx1: true,
    });

    let mut continuous = AudioDecoderSession::open_bytes(avi.clone(), Some("avi")).expect("ouverture continue");
    let ref_pcm = drain_all_samples(&mut continuous);
    assert!(ref_pcm.len() > 48_000 * 2, "flux 32 kbps trop court");

    let mut seeked = AudioDecoderSession::open_bytes(avi, Some("avi")).expect("ouverture seek");
    for target_us in [480_000i64, 720_000, 960_000] {
        seeked.seek(target_us).expect("seek 32 kbps");
        let after_pcm = drain_all_samples(&mut seeked);
        let start_frame = ((target_us as u64) * 48_000 / 1_000_000) as usize;
        let start_sample = start_frame * 2;
        assert!(start_sample < ref_pcm.len());
        let expected = &ref_pcm[start_sample..];
        assert_eq!(after_pcm.len(), expected.len(), "longueur PCM apres seek a {target_us} us");
        let max_diff = after_pcm.iter().zip(expected.iter()).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(
            max_diff < 1e-4,
            "ecart PCM trop grand apres seek a {target_us} us : max_diff={max_diff} (reservoir / MDCT insuffisant)"
        );
    }
}

/// Point 4 : controle de `cbSize`, extension MP3 12 octets, `nBlockAlign`, `dwSampleSize` et refus `dwStart != 0`.
#[test]
fn f6b1_waveformatex_mp3_extension_and_dw_start_validation() {
    let chunks = vec![make_mp3_frame_48k_stereo(9)];
    let base_avi = build_avi_with_mp3(&AviAudioSpec {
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

    // Trouver le chunk strf audio (celui qui contient 0x0055 juste apres l'en-tete 8 octets de strf).
    let strf_payload_pos =
        base_avi.windows(10).position(|w| &w[0..4] == b"strf" && w[8..10] == 0x0055u16.to_le_bytes()).unwrap() + 8;

    // 4a. cbSize incoherent (ex. 4 au lieu de 0 ou 12) -> CorruptMedia
    let mut bad_cb = base_avi.clone();
    bad_cb[strf_payload_pos + 16..strf_payload_pos + 18].copy_from_slice(&4u16.to_le_bytes());
    assert_eq!(AudioDecoderSession::open_bytes(bad_cb, Some("avi")).err(), Some(ErrorCode::CorruptMedia));

    // 4b. cbSize == 12 avec wID invalide (> 2) -> CorruptMedia
    let mut bad_wid = base_avi.clone();
    bad_wid[strf_payload_pos + 18..strf_payload_pos + 20].copy_from_slice(&9u16.to_le_bytes());
    assert_eq!(AudioDecoderSession::open_bytes(bad_wid, Some("avi")).err(), Some(ErrorCode::CorruptMedia));

    // 4c. cbSize == 12 avec fdwFlags invalide (> 2) -> CorruptMedia
    let mut bad_flags = base_avi.clone();
    bad_flags[strf_payload_pos + 20..strf_payload_pos + 24].copy_from_slice(&0xFFu32.to_le_bytes());
    assert_eq!(AudioDecoderSession::open_bytes(bad_flags, Some("avi")).err(), Some(ErrorCode::CorruptMedia));

    // 4d. nBlockAlign == 0 -> CorruptMedia
    let bad_align = build_avi_with_mp3(&AviAudioSpec {
        format_tag: 0x0055,
        channels: 2,
        sample_rate: 48_000,
        avg_bytes_per_sec: 16_000,
        block_align: 0,
        scale: 1152,
        rate: 48_000,
        sample_size: 0,
        chunks: &chunks,
        with_idx1: true,
    });
    assert_eq!(AudioDecoderSession::open_bytes(bad_align, Some("avi")).err(), Some(ErrorCode::CorruptMedia));

    // 4e. dwSampleSize non nul et incoherent avec nBlockAlign -> CorruptMedia
    let bad_sample_size = build_avi_with_mp3(&AviAudioSpec {
        format_tag: 0x0055,
        channels: 2,
        sample_rate: 48_000,
        avg_bytes_per_sec: 16_000,
        block_align: 1152,
        scale: 1152,
        rate: 48_000,
        sample_size: 16,
        chunks: &chunks,
        with_idx1: true,
    });
    assert_eq!(AudioDecoderSession::open_bytes(bad_sample_size, Some("avi")).err(), Some(ErrorCode::CorruptMedia));

    // 4f. dwStart != 0 -> refus explicite UnsupportedAudio
    let mut nonzero_start = base_avi.clone();
    let aud_strh_payload =
        nonzero_start.windows(12).position(|w| &w[0..4] == b"strh" && &w[8..12] == b"auds").unwrap() + 8;
    nonzero_start[aud_strh_payload + 28..aud_strh_payload + 32].copy_from_slice(&5u32.to_le_bytes());
    assert_eq!(AudioDecoderSession::open_bytes(nonzero_start, Some("avi")).err(), Some(ErrorCode::UnsupportedAudio));
}

/// Point 5 : la premiere trame MP3 fait foi si WAVEFORMATEX diverge ; changement en cours de flux -> erreur.
#[test]
fn f6b1_mp3_header_authoritative_and_mid_stream_change_rejected() {
    // 5a. WAVEFORMATEX declare 44 100 Hz mono, mais les trames MP3 sont 48 000 Hz stereo.
    let chunks: Vec<Vec<u8>> = (0..10).map(|_| make_mp3_frame_48k_stereo(9)).collect();
    let avi = build_avi_with_mp3(&AviAudioSpec {
        format_tag: 0x0055,
        channels: 1,
        sample_rate: 44_100,
        avg_bytes_per_sec: 16_000,
        block_align: 1152,
        scale: 1152,
        rate: 44_100,
        sample_size: 0,
        chunks: &chunks,
        with_idx1: true,
    });
    let mut session = AudioDecoderSession::open_bytes(avi, Some("avi")).expect("ouverture divergence WAVEFORMATEX");
    assert_eq!(session.sample_rate(), 48_000, "la frequence de la trame MP3 doit faire foi");
    assert_eq!(session.channels(), 2, "les canaux de la trame MP3 doivent faire foi");
    let (frames, _, _) = drain_all(&mut session);
    assert_eq!(frames, 10 * 1152);
    assert_eq!(session.position_us(), (10i64 * 1152 * 1_000_000) / 48_000);

    // 5b. Changement de frequence en cours de flux (48 kHz -> 44.1 kHz) -> CorruptMedia.
    let mut sr_change: Vec<Vec<u8>> = (0..5).map(|_| make_mp3_frame_custom(9, 1, false)).collect();
    sr_change.extend((0..5).map(|_| make_mp3_frame_custom(9, 0, false)));
    let avi_sr = build_avi_with_mp3(&AviAudioSpec {
        format_tag: 0x0055,
        channels: 2,
        sample_rate: 48_000,
        avg_bytes_per_sec: 16_000,
        block_align: 1152,
        scale: 1152,
        rate: 48_000,
        sample_size: 0,
        chunks: &sr_change,
        with_idx1: true,
    });
    let mut s_sr = AudioDecoderSession::open_bytes(avi_sr, Some("avi")).expect("ouverture avant changement sr");
    let mut buf = Vec::new();
    let mut err = None;
    loop {
        match s_sr.next_block(&mut buf) {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(e) => {
                err = Some(e);
                break;
            }
        }
    }
    assert_eq!(err, Some(ErrorCode::CorruptMedia), "changement de frequence en cours de flux doit echouer");

    // 5c. Changement de canaux en cours de flux (stereo -> mono) -> CorruptMedia.
    let mut ch_change: Vec<Vec<u8>> = (0..5).map(|_| make_mp3_frame_custom(9, 1, false)).collect();
    ch_change.extend((0..5).map(|_| make_mp3_frame_custom(9, 1, true)));
    let avi_ch = build_avi_with_mp3(&AviAudioSpec {
        format_tag: 0x0055,
        channels: 2,
        sample_rate: 48_000,
        avg_bytes_per_sec: 16_000,
        block_align: 1152,
        scale: 1152,
        rate: 48_000,
        sample_size: 0,
        chunks: &ch_change,
        with_idx1: true,
    });
    let mut s_ch = AudioDecoderSession::open_bytes(avi_ch, Some("avi")).expect("ouverture avant changement ch");
    let mut err = None;
    loop {
        match s_ch.next_block(&mut buf) {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(e) => {
                err = Some(e);
                break;
            }
        }
    }
    assert_eq!(err, Some(ErrorCode::CorruptMedia), "changement de canaux en cours de flux doit echouer");
}

/// Point 6 : trame finale tronquee a EOF reel -> fin propre ; trame tronquee ou corrompue au milieu -> CorruptMedia.
#[test]
fn f6b1_truncated_final_frame_eof_vs_mid_stream_corruption() {
    // 6a. 6 trames valides + 7e trame tronquee en toute fin de fichier (EOF reel) -> fin propre.
    let mut eof_trunc: Vec<Vec<u8>> = (0..6).map(|_| make_mp3_frame_48k_stereo(9)).collect();
    let mut partial = make_mp3_frame_48k_stereo(9);
    partial.truncate(100);
    eof_trunc.push(partial);
    let avi_eof = build_avi_with_mp3(&AviAudioSpec {
        format_tag: 0x0055,
        channels: 2,
        sample_rate: 48_000,
        avg_bytes_per_sec: 16_000,
        block_align: 1152,
        scale: 1152,
        rate: 48_000,
        sample_size: 0,
        chunks: &eof_trunc,
        with_idx1: true,
    });
    let mut s_eof = AudioDecoderSession::open_bytes(avi_eof, Some("avi")).expect("ouverture trame finale tronquee");
    let (frames, _, _) = drain_all(&mut s_eof);
    assert_eq!(frames, 6 * 1152);

    // 6b. Trame tronquee AU MILIEU du flux (suivie de trames valides) -> reprise bornee avec silence
    // et poursuite de la lecture jusqu'a la fin (contrat `fix/avi-mp3-trame-abimee`).
    let mut mid_trunc: Vec<Vec<u8>> = (0..5).map(|_| make_mp3_frame_48k_stereo(9)).collect();
    let mut partial = make_mp3_frame_48k_stereo(9);
    partial.truncate(100);
    mid_trunc.push(partial);
    mid_trunc.extend((0..4).map(|_| make_mp3_frame_48k_stereo(9)));
    let avi_mid = build_avi_with_mp3(&AviAudioSpec {
        format_tag: 0x0055,
        channels: 2,
        sample_rate: 48_000,
        avg_bytes_per_sec: 16_000,
        block_align: 1152,
        scale: 1152,
        rate: 48_000,
        sample_size: 0,
        chunks: &mid_trunc,
        with_idx1: true,
    });
    let mut s_mid = AudioDecoderSession::open_bytes(avi_mid, Some("avi")).expect("ouverture avant troncature milieu");
    let (mid_frames, _, _) = drain_all(&mut s_mid);
    assert!(mid_frames >= 9 * 1152, "reprise apres trame tronquee au milieu attendue (frames={mid_frames})");

    // 6c. Octets corrompus (0xAA) en fin de flux apres 5 trames -> CorruptMedia (jamais EOF normal).
    let mut buf = Vec::new();
    let mut mid_garbage: Vec<Vec<u8>> = (0..5).map(|_| make_mp3_frame_48k_stereo(9)).collect();
    mid_garbage.push(vec![0xAA; 512]);
    let avi_garbage = build_avi_with_mp3(&AviAudioSpec {
        format_tag: 0x0055,
        channels: 2,
        sample_rate: 48_000,
        avg_bytes_per_sec: 16_000,
        block_align: 1152,
        scale: 1152,
        rate: 48_000,
        sample_size: 0,
        chunks: &mid_garbage,
        with_idx1: true,
    });
    let mut s_g = AudioDecoderSession::open_bytes(avi_garbage, Some("avi")).expect("ouverture avant corruption");
    let mut err = None;
    loop {
        match s_g.next_block(&mut buf) {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(e) => {
                err = Some(e);
                break;
            }
        }
    }
    assert_eq!(err, Some(ErrorCode::CorruptMedia), "octets corrompus ne doivent pas finir en EOF normal");
}

/// Construit un AVI avec une liste personnalisee de `strl` (Some(fourcc) = strh valide, None = strl sans strh)
/// et une piste audio MP3 placee a l'indice `audio_slot` (`00wb`, `01wb`, `02wb`...).
fn build_avi_custom_slots(slots: &[Option<&[u8; 4]>], chunks: &[Vec<u8>]) -> Vec<u8> {
    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&33_333u32.to_le_bytes());
    avih[16..20].copy_from_slice(&1u32.to_le_bytes());
    avih[24..28].copy_from_slice(&u32::try_from(slots.len()).unwrap().to_le_bytes());
    avih[32..36].copy_from_slice(&320u32.to_le_bytes());
    avih[36..40].copy_from_slice(&240u32.to_le_bytes());

    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    let mut audio_slot = 0usize;

    for (idx, slot) in slots.iter().enumerate() {
        match slot {
            None => {
                // strl sans strh (ex. JUNK seul).
                let mut empty_strl = Vec::new();
                push_chunk(&mut empty_strl, b"JUNK", &[0u8; 8]);
                hdrl_body.extend_from_slice(&make_list(b"strl", &empty_strl));
            }
            Some(b"auds") => {
                audio_slot = idx;
                let mut aud_strh = [0u8; 56];
                aud_strh[0..4].copy_from_slice(b"auds");
                aud_strh[20..24].copy_from_slice(&1152u32.to_le_bytes());
                aud_strh[24..28].copy_from_slice(&48_000u32.to_le_bytes());
                aud_strh[32..36].copy_from_slice(&u32::try_from(chunks.len()).unwrap().to_le_bytes());
                let mut aud_strf = [0u8; 30];
                aud_strf[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
                aud_strf[2..4].copy_from_slice(&2u16.to_le_bytes());
                aud_strf[4..8].copy_from_slice(&48_000u32.to_le_bytes());
                aud_strf[8..12].copy_from_slice(&16_000u32.to_le_bytes());
                aud_strf[12..14].copy_from_slice(&1152u16.to_le_bytes());
                aud_strf[16..18].copy_from_slice(&12u16.to_le_bytes());
                aud_strf[18..20].copy_from_slice(&1u16.to_le_bytes()); // MPEGLAYER3_ID_MPEG
                let mut aud_strl = Vec::new();
                push_chunk(&mut aud_strl, b"strh", &aud_strh);
                push_chunk(&mut aud_strl, b"strf", &aud_strf);
                hdrl_body.extend_from_slice(&make_list(b"strl", &aud_strl));
            }
            Some(fcc) => {
                let mut strh = [0u8; 56];
                strh[0..4].copy_from_slice(*fcc);
                strh[4..8].copy_from_slice(b"XVID");
                strh[20..24].copy_from_slice(&1u32.to_le_bytes());
                strh[24..28].copy_from_slice(&30u32.to_le_bytes());
                let mut strl = Vec::new();
                push_chunk(&mut strl, b"strh", &strh);
                if *fcc == b"vids" {
                    let mut strf = [0u8; 40];
                    strf[0..4].copy_from_slice(&40u32.to_le_bytes());
                    strf[4..8].copy_from_slice(&320i32.to_le_bytes());
                    strf[8..12].copy_from_slice(&240i32.to_le_bytes());
                    strf[16..20].copy_from_slice(b"XVID");
                    push_chunk(&mut strl, b"strf", &strf);
                }
                hdrl_body.extend_from_slice(&make_list(b"strl", &strl));
            }
        }
    }

    let chunk_id = [b'0' + (audio_slot / 10) as u8, b'0' + (audio_slot % 10) as u8, b'w', b'b'];
    let mut movi_body = Vec::new();
    for chunk in chunks {
        push_chunk(&mut movi_body, &chunk_id, chunk);
    }

    let mut riff_payload = b"AVI ".to_vec();
    riff_payload.extend_from_slice(&make_list(b"hdrl", &hdrl_body));
    riff_payload.extend_from_slice(&make_list(b"movi", &movi_body));

    let mut avi = b"RIFF".to_vec();
    avi.extend_from_slice(&u32::try_from(riff_payload.len()).unwrap().to_le_bytes());
    avi.extend_from_slice(&riff_payload);
    avi
}

/// Point 7 : numerotation des pistes `00wb` (piste 0), `02wb` (piste 2) et `strl` sans `strh`.
#[test]
fn f6b1_track_numbering_00wb_02wb_and_strl_without_strh() {
    let chunks: Vec<Vec<u8>> = (0..4).map(|_| make_mp3_frame_48k_stereo(9)).collect();

    // Audio en piste 0 (`00wb`) -> track_id == 1.
    let avi_00 = build_avi_custom_slots(&[Some(b"auds")], &chunks);
    let mut s0 = AudioDecoderSession::open_bytes(avi_00, Some("avi")).expect("ouverture 00wb");
    assert_eq!(s0.track_id(), 1);
    assert_eq!(drain_all(&mut s0).0, 4 * 1152);

    // Audio en piste 2 (`02wb`) -> track_id == 3.
    let avi_02 = build_avi_custom_slots(&[Some(b"vids"), Some(b"txts"), Some(b"auds")], &chunks);
    let mut s2 = AudioDecoderSession::open_bytes(avi_02, Some("avi")).expect("ouverture 02wb");
    assert_eq!(s2.track_id(), 3);
    assert_eq!(drain_all(&mut s2).0, 4 * 1152);

    // strl #0 sans strh, audio en strl #1 (`01wb`) -> track_id == 2.
    let avi_no_strh = build_avi_custom_slots(&[None, Some(b"auds")], &chunks);
    let mut s1 = AudioDecoderSession::open_bytes(avi_no_strh, Some("avi")).expect("ouverture apres strl sans strh");
    assert_eq!(s1.track_id(), 2);
    assert_eq!(drain_all(&mut s1).0, 4 * 1152);
}

/// Point 9 : test de derive d'horodatage sur 90 minutes (5 400 s) sans gros fichier.
#[test]
fn f6b1_no_timestamp_drift_over_90_minutes() {
    use symphonia::core::units::{TimeBase, Timestamp};

    const DURATION_SECS: u64 = 5_400; // 90 minutes

    for &(sample_rate, samples_per_frame) in &[(48_000u32, 1152u64), (44_100u32, 1152u64), (32_000u32, 1152u64)] {
        let tb = TimeBase::try_from_recip(sample_rate).expect("timebase");
        let target_samples = DURATION_SECS * u64::from(sample_rate);
        let frames_count = target_samples.div_ceil(samples_per_frame);

        // Accumulation exacte en echantillons (comme AviAudioReader::current_sample).
        let mut current_sample = 0u64;
        for _ in 0..frames_count {
            current_sample = current_sample.checked_add(samples_per_frame).expect("no overflow");
        }
        assert_eq!(current_sample, frames_count * samples_per_frame);

        let ts = Timestamp::try_from(current_sample).expect("timestamp");
        let symphonia_time = tb.calc_time(ts).expect("calc_time");
        let symphonia_us = (symphonia_time.as_nanos() + 500) / 1_000;

        // Formule d'AudioDecoderSession::position_us().
        let session_us = (i128::from(current_sample) * 1_000_000) / i128::from(sample_rate);
        // Valeur exacte attendue (arrondie a la microseconde).
        let exact_us = (i128::from(current_sample) * 1_000_000 + i128::from(sample_rate) / 2) / i128::from(sample_rate);

        assert!(
            (symphonia_us - exact_us).abs() <= 1,
            "derive TimeBase a 90 min ({sample_rate} Hz) : symphonia={symphonia_us} vs exact={exact_us}"
        );
        assert!(
            (session_us - exact_us).abs() <= 1,
            "derive position_us a 90 min ({sample_rate} Hz) : session={session_us} vs exact={exact_us}"
        );

        // Verification inverse (SeekTo::Time -> echantillon cible a 90 min).
        let roundtrip_samples = (symphonia_time.as_nanos() * i128::from(sample_rate) + 500_000_000) / 1_000_000_000;
        assert_eq!(
            u64::try_from(roundtrip_samples).unwrap(),
            current_sample,
            "aller-retour seek a 90 min ({sample_rate} Hz)"
        );
    }
}

/// Astra #1 : `idx1` prive d'un chunk audio au milieu ou du dernier chunk -> abandon de `idx1`,
/// repli borne sur `movi`, et PCM decode identique a celui du fichier intact.
#[test]
fn f6b1_idx1_missing_middle_or_last_audio_chunk_falls_back_to_movi_identical_pcm() {
    let mp3_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("ZZ-TEST-s2-sine.mp3");
    let raw_mp3 = std::fs::read(&mp3_path).expect("fixture ZZ-TEST-s2-sine.mp3");
    let chunk_size = (raw_mp3.len() / 6).max(256);
    let chunks: Vec<Vec<u8>> = raw_mp3.chunks(chunk_size).map(|c| c.to_vec()).collect();
    assert!(chunks.len() >= 4, "au moins 4 chunks requis");

    let intact_avi = build_avi_with_mp3(&AviAudioSpec {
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
    let mut ref_session = AudioDecoderSession::open_bytes(intact_avi.clone(), Some("avi")).expect("intact");
    let ref_pcm = drain_all_samples(&mut ref_session);
    assert!(!ref_pcm.is_empty());

    let drop_idx1_entry = |src: &[u8], entry_index: usize| -> Vec<u8> {
        let idx1_tag = src.windows(4).rposition(|w| w == b"idx1").unwrap();
        let idx1_len = u32::from_le_bytes(src[idx1_tag + 4..idx1_tag + 8].try_into().unwrap()) as usize;
        let entries_start = idx1_tag + 8;
        let entries_end = entries_start + idx1_len;
        let remove_start = entries_start + entry_index * 16;
        let remove_end = remove_start + 16;
        let mut out = Vec::with_capacity(src.len() - 16);
        out.extend_from_slice(&src[..remove_start]);
        out.extend_from_slice(&src[remove_end..entries_end]);
        out.extend_from_slice(&src[entries_end..]);
        let new_idx1_len = (idx1_len - 16) as u32;
        out[idx1_tag + 4..idx1_tag + 8].copy_from_slice(&new_idx1_len.to_le_bytes());
        let new_riff_len = (out.len() - 8) as u32;
        out[4..8].copy_from_slice(&new_riff_len.to_le_bytes());
        out
    };

    // Entree 0 = 00dc, entrees 1..=chunks.len() = 01wb.
    // 1. Prive d'un chunk audio au milieu (entree 3 = 3e chunk audio).
    let missing_mid = drop_idx1_entry(&intact_avi, 3);
    let mut s_mid = AudioDecoderSession::open_bytes(missing_mid, Some("avi")).expect("idx1 sans chunk milieu");
    let pcm_mid = drain_all_samples(&mut s_mid);
    assert_eq!(pcm_mid, ref_pcm, "PCM doit etre identique quand un chunk audio manque au milieu de idx1");

    // 2. Prive du dernier chunk audio.
    let missing_last = drop_idx1_entry(&intact_avi, chunks.len());
    let mut s_last = AudioDecoderSession::open_bytes(missing_last, Some("avi")).expect("idx1 sans dernier chunk");
    let pcm_last = drain_all_samples(&mut s_last);
    assert_eq!(pcm_last, ref_pcm, "PCM doit etre identique quand le dernier chunk audio manque dans idx1");

    // 3. Trou licite dans movi (JUNK + LIST rec non indexes dans idx1) -> decodage identique.
    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&33_333u32.to_le_bytes());
    avih[24..28].copy_from_slice(&1u32.to_le_bytes());
    let mut aud_strh = [0u8; 56];
    aud_strh[0..4].copy_from_slice(b"auds");
    aud_strh[20..24].copy_from_slice(&1u32.to_le_bytes());
    aud_strh[24..28].copy_from_slice(&16_000u32.to_le_bytes());
    aud_strh[44..48].copy_from_slice(&1u32.to_le_bytes());
    let mut aud_strf = [0u8; 30];
    aud_strf[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
    aud_strf[2..4].copy_from_slice(&2u16.to_le_bytes());
    aud_strf[4..8].copy_from_slice(&44_100u32.to_le_bytes());
    aud_strf[12..14].copy_from_slice(&1u16.to_le_bytes());
    aud_strf[16..18].copy_from_slice(&12u16.to_le_bytes());
    let mut aud_strl = Vec::new();
    push_chunk(&mut aud_strl, b"strh", &aud_strh);
    push_chunk(&mut aud_strl, b"strf", &aud_strf);
    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&make_list(b"strl", &aud_strl));

    let mut movi_body = Vec::new();
    let mut idx1_body = Vec::new();
    push_chunk(&mut movi_body, b"JUNK", b"ZZ-TEST-JUNK");
    let mut rec_body = Vec::new();
    let rec_inner_base = 4usize + movi_body.len() + 12; // apres "movi" + "LIST"<len>"rec "
    for c in &chunks {
        let off = u32::try_from(rec_inner_base + rec_body.len()).unwrap();
        push_chunk(&mut rec_body, b"00wb", c);
        idx1_body.extend_from_slice(b"00wb");
        idx1_body.extend_from_slice(&0x10u32.to_le_bytes());
        idx1_body.extend_from_slice(&off.to_le_bytes());
        idx1_body.extend_from_slice(&u32::try_from(c.len()).unwrap().to_le_bytes());
    }
    movi_body.extend_from_slice(&make_list(b"rec ", &rec_body));
    push_chunk(&mut movi_body, b"JUNK", b"ZZ-END");
    let mut riff_payload = b"AVI ".to_vec();
    riff_payload.extend_from_slice(&make_list(b"hdrl", &hdrl_body));
    riff_payload.extend_from_slice(&make_list(b"movi", &movi_body));
    push_chunk(&mut riff_payload, b"idx1", &idx1_body);
    let mut avi_junk_rec = b"RIFF".to_vec();
    avi_junk_rec.extend_from_slice(&u32::try_from(riff_payload.len()).unwrap().to_le_bytes());
    avi_junk_rec.extend_from_slice(&riff_payload);

    let mut s_jr = AudioDecoderSession::open_bytes(avi_junk_rec, Some("avi")).expect("JUNK + LIST rec acceptes");
    assert_eq!(drain_all_samples(&mut s_jr), ref_pcm);
}

/// Astra #2 : deux pistes audio dont une seule est refusee (format non supporte, cbSize invalide,
/// dwStart != 0, canaux/frequence invalides) -> l'autre piste audio reste lisible.
#[test]
fn f6b1_given_two_audio_tracks_one_refused_when_opened_then_valid_track_is_playable() {
    use std::io::Cursor;
    use utsushi_audio::avi::AviAudioReader;

    let mp3_chunks: Vec<Vec<u8>> = (0..5).map(|_| make_mp3_frame_48k_stereo(9)).collect();

    let build_two_audio = |bad_dw_start: u32, bad_strf: &[u8]| -> Vec<u8> {
        let mut avih = [0u8; 56];
        avih[0..4].copy_from_slice(&33_333u32.to_le_bytes());
        avih[16..20].copy_from_slice(&1u32.to_le_bytes());
        avih[24..28].copy_from_slice(&3u32.to_le_bytes());
        avih[32..36].copy_from_slice(&320u32.to_le_bytes());
        avih[36..40].copy_from_slice(&240u32.to_le_bytes());

        // Slot 0 : video
        let mut vid_strh = [0u8; 56];
        vid_strh[0..4].copy_from_slice(b"vids");
        vid_strh[4..8].copy_from_slice(b"XVID");
        vid_strh[20..24].copy_from_slice(&1u32.to_le_bytes());
        vid_strh[24..28].copy_from_slice(&30u32.to_le_bytes());
        let mut vid_strf = [0u8; 40];
        vid_strf[0..4].copy_from_slice(&40u32.to_le_bytes());
        vid_strf[4..8].copy_from_slice(&320i32.to_le_bytes());
        vid_strf[8..12].copy_from_slice(&240i32.to_le_bytes());
        vid_strf[16..20].copy_from_slice(b"XVID");
        let mut vid_strl = Vec::new();
        push_chunk(&mut vid_strl, b"strh", &vid_strh);
        push_chunk(&mut vid_strl, b"strf", &vid_strf);

        // Slot 1 (track_id 2, 01wb) : piste audio refusee
        let mut bad_strh = [0u8; 56];
        bad_strh[0..4].copy_from_slice(b"auds");
        bad_strh[20..24].copy_from_slice(&1152u32.to_le_bytes());
        bad_strh[24..28].copy_from_slice(&48_000u32.to_le_bytes());
        bad_strh[28..32].copy_from_slice(&bad_dw_start.to_le_bytes());
        let mut bad_strl = Vec::new();
        push_chunk(&mut bad_strl, b"strh", &bad_strh);
        push_chunk(&mut bad_strl, b"strf", bad_strf);

        // Slot 2 (track_id 3, 02wb) : piste audio MP3 valide
        let mut good_strh = [0u8; 56];
        good_strh[0..4].copy_from_slice(b"auds");
        good_strh[20..24].copy_from_slice(&1152u32.to_le_bytes());
        good_strh[24..28].copy_from_slice(&48_000u32.to_le_bytes());
        good_strh[32..36].copy_from_slice(&u32::try_from(mp3_chunks.len()).unwrap().to_le_bytes());
        let mut good_strf = [0u8; 30];
        good_strf[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
        good_strf[2..4].copy_from_slice(&2u16.to_le_bytes());
        good_strf[4..8].copy_from_slice(&48_000u32.to_le_bytes());
        good_strf[12..14].copy_from_slice(&1152u16.to_le_bytes());
        good_strf[16..18].copy_from_slice(&12u16.to_le_bytes());
        let mut good_strl = Vec::new();
        push_chunk(&mut good_strl, b"strh", &good_strh);
        push_chunk(&mut good_strl, b"strf", &good_strf);

        let mut hdrl_body = Vec::new();
        push_chunk(&mut hdrl_body, b"avih", &avih);
        hdrl_body.extend_from_slice(&make_list(b"strl", &vid_strl));
        hdrl_body.extend_from_slice(&make_list(b"strl", &bad_strl));
        hdrl_body.extend_from_slice(&make_list(b"strl", &good_strl));

        let mut movi_body = Vec::new();
        push_chunk(&mut movi_body, b"00dc", b"ZZ-TEST-V");
        push_chunk(&mut movi_body, b"01wb", b"ZZ-TEST-BAD");
        for c in &mp3_chunks {
            push_chunk(&mut movi_body, b"02wb", c);
        }

        let mut riff_payload = b"AVI ".to_vec();
        riff_payload.extend_from_slice(&make_list(b"hdrl", &hdrl_body));
        riff_payload.extend_from_slice(&make_list(b"movi", &movi_body));
        let mut avi = b"RIFF".to_vec();
        avi.extend_from_slice(&u32::try_from(riff_payload.len()).unwrap().to_le_bytes());
        avi.extend_from_slice(&riff_payload);
        avi
    };

    let mut valid_mp3_strf = [0u8; 30];
    valid_mp3_strf[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
    valid_mp3_strf[2..4].copy_from_slice(&2u16.to_le_bytes());
    valid_mp3_strf[4..8].copy_from_slice(&48_000u32.to_le_bytes());
    valid_mp3_strf[12..14].copy_from_slice(&1152u16.to_le_bytes());
    valid_mp3_strf[16..18].copy_from_slice(&12u16.to_le_bytes());

    // Cas A : piste 1 avec dwStart != 0 -> piste 2 (track_id 3) lisible.
    let avi_dw = build_two_audio(7, &valid_mp3_strf);
    let mut s = AudioDecoderSession::open_bytes(avi_dw.clone(), Some("avi"))
        .expect("piste 2 lisible malgre dwStart!=0 sur piste 1");
    assert_eq!(s.track_id(), 3);
    assert_eq!(drain_all(&mut s).0, 5 * 1152);
    assert_eq!(AviAudioReader::open(Box::new(Cursor::new(avi_dw)), Some(2)).err(), Some(ErrorCode::UnsupportedAudio));

    // Cas B : piste 1 avec cbSize invalide (4) -> piste 2 (track_id 3) lisible.
    let mut bad_cb = valid_mp3_strf;
    bad_cb[16..18].copy_from_slice(&4u16.to_le_bytes());
    let avi_cb = build_two_audio(0, &bad_cb);
    let mut s = AudioDecoderSession::open_bytes(avi_cb.clone(), Some("avi"))
        .expect("piste 2 lisible malgre cbSize=4 sur piste 1");
    assert_eq!(s.track_id(), 3);
    assert_eq!(drain_all(&mut s).0, 5 * 1152);
    assert!(AviAudioReader::open(Box::new(Cursor::new(avi_cb)), Some(2)).is_err());

    // Cas C : piste 1 avec canaux invalides (6) -> piste 2 (track_id 3) lisible.
    let mut bad_ch = valid_mp3_strf;
    bad_ch[2..4].copy_from_slice(&6u16.to_le_bytes());
    let avi_ch = build_two_audio(0, &bad_ch);
    let mut s =
        AudioDecoderSession::open_bytes(avi_ch, Some("avi")).expect("piste 2 lisible malgre 6 canaux sur piste 1");
    assert_eq!(s.track_id(), 3);
    assert_eq!(drain_all(&mut s).0, 5 * 1152);
}

/// Astra #3 : `cbSize >= 12` (excedent ignore apres controle de longueur du chunk `strf`) et `cbSize == 0` acceptes.
#[test]
fn f6b1_given_cbsize_ge_12_and_cbsize_0_when_opened_then_accepted() {
    let chunks: Vec<Vec<u8>> = (0..4).map(|_| make_mp3_frame_48k_stereo(9)).collect();

    let build_with_strf = |strf: &[u8]| -> Vec<u8> {
        let mut avih = [0u8; 56];
        avih[0..4].copy_from_slice(&33_333u32.to_le_bytes());
        avih[24..28].copy_from_slice(&1u32.to_le_bytes());
        let mut aud_strh = [0u8; 56];
        aud_strh[0..4].copy_from_slice(b"auds");
        aud_strh[20..24].copy_from_slice(&1152u32.to_le_bytes());
        aud_strh[24..28].copy_from_slice(&48_000u32.to_le_bytes());
        aud_strh[32..36].copy_from_slice(&u32::try_from(chunks.len()).unwrap().to_le_bytes());
        let mut aud_strl = Vec::new();
        push_chunk(&mut aud_strl, b"strh", &aud_strh);
        push_chunk(&mut aud_strl, b"strf", strf);
        let mut hdrl_body = Vec::new();
        push_chunk(&mut hdrl_body, b"avih", &avih);
        hdrl_body.extend_from_slice(&make_list(b"strl", &aud_strl));
        let mut movi_body = Vec::new();
        for c in &chunks {
            push_chunk(&mut movi_body, b"00wb", c);
        }
        let mut riff_payload = b"AVI ".to_vec();
        riff_payload.extend_from_slice(&make_list(b"hdrl", &hdrl_body));
        riff_payload.extend_from_slice(&make_list(b"movi", &movi_body));
        let mut avi = b"RIFF".to_vec();
        avi.extend_from_slice(&u32::try_from(riff_payload.len()).unwrap().to_le_bytes());
        avi.extend_from_slice(&riff_payload);
        avi
    };

    // cbSize = 18 avec 36 octets reels (18 + 12 + 6 octets d'excedent) -> accepte.
    let mut strf_gt12 = [0u8; 36];
    strf_gt12[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
    strf_gt12[2..4].copy_from_slice(&2u16.to_le_bytes());
    strf_gt12[4..8].copy_from_slice(&48_000u32.to_le_bytes());
    strf_gt12[12..14].copy_from_slice(&1152u16.to_le_bytes());
    strf_gt12[16..18].copy_from_slice(&18u16.to_le_bytes());
    strf_gt12[18..20].copy_from_slice(&1u16.to_le_bytes()); // MPEGLAYER3_ID_MPEG
    strf_gt12[30..36].copy_from_slice(b"ZZ-EXT");
    let mut s = AudioDecoderSession::open_bytes(build_with_strf(&strf_gt12), Some("avi")).expect("cbSize=18 accepte");
    assert_eq!(drain_all(&mut s).0, 4 * 1152);

    // cbSize = 0 avec 18 octets reels -> tolere.
    let mut strf_0 = [0u8; 18];
    strf_0[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
    strf_0[2..4].copy_from_slice(&2u16.to_le_bytes());
    strf_0[4..8].copy_from_slice(&48_000u32.to_le_bytes());
    strf_0[12..14].copy_from_slice(&1152u16.to_le_bytes());
    strf_0[16..18].copy_from_slice(&0u16.to_le_bytes());
    let mut s0 = AudioDecoderSession::open_bytes(build_with_strf(&strf_0), Some("avi")).expect("cbSize=0 tolere");
    assert_eq!(drain_all(&mut s0).0, 4 * 1152);

    // cbSize = 18 mais chunk strf trop court (30 octets < 18 + 18) -> refuse.
    assert!(AudioDecoderSession::open_bytes(build_with_strf(&strf_gt12[..30]), Some("avi")).is_err());
}

/// Construit un AVI avec 2 pistes audio MP3 distinctes (`01wb` = track_id 2, `02wb` = track_id 3)
/// et `idx1` optionnel.
fn build_avi_two_mp3_tracks(
    track1_sr: u32,
    track1_ch: u16,
    track1_chunks: &[Vec<u8>],
    track2_sr: u32,
    track2_ch: u16,
    track2_chunks: &[Vec<u8>],
    with_idx1: bool,
) -> Vec<u8> {
    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&33_333u32.to_le_bytes());
    avih[16..20].copy_from_slice(&1u32.to_le_bytes());
    avih[24..28].copy_from_slice(&3u32.to_le_bytes());
    avih[32..36].copy_from_slice(&320u32.to_le_bytes());
    avih[36..40].copy_from_slice(&240u32.to_le_bytes());

    let mut vid_strh = [0u8; 56];
    vid_strh[0..4].copy_from_slice(b"vids");
    vid_strh[4..8].copy_from_slice(b"XVID");
    vid_strh[20..24].copy_from_slice(&1u32.to_le_bytes());
    vid_strh[24..28].copy_from_slice(&30u32.to_le_bytes());
    let mut vid_strf = [0u8; 40];
    vid_strf[0..4].copy_from_slice(&40u32.to_le_bytes());
    vid_strf[4..8].copy_from_slice(&320i32.to_le_bytes());
    vid_strf[8..12].copy_from_slice(&240i32.to_le_bytes());
    vid_strf[16..20].copy_from_slice(b"XVID");
    let mut vid_strl = Vec::new();
    push_chunk(&mut vid_strl, b"strh", &vid_strh);
    push_chunk(&mut vid_strl, b"strf", &vid_strf);

    let make_aud_strl = |sr: u32, ch: u16, count: usize| -> Vec<u8> {
        let mut strh = [0u8; 56];
        strh[0..4].copy_from_slice(b"auds");
        strh[20..24].copy_from_slice(&1152u32.to_le_bytes());
        strh[24..28].copy_from_slice(&sr.to_le_bytes());
        strh[32..36].copy_from_slice(&u32::try_from(count).unwrap().to_le_bytes());
        let mut strf = [0u8; 30];
        strf[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
        strf[2..4].copy_from_slice(&ch.to_le_bytes());
        strf[4..8].copy_from_slice(&sr.to_le_bytes());
        strf[8..12].copy_from_slice(&16_000u32.to_le_bytes());
        strf[12..14].copy_from_slice(&1152u16.to_le_bytes());
        strf[16..18].copy_from_slice(&12u16.to_le_bytes());
        let mut strl = Vec::new();
        push_chunk(&mut strl, b"strh", &strh);
        push_chunk(&mut strl, b"strf", &strf);
        strl
    };

    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&make_list(b"strl", &vid_strl));
    hdrl_body.extend_from_slice(&make_list(b"strl", &make_aud_strl(track1_sr, track1_ch, track1_chunks.len())));
    hdrl_body.extend_from_slice(&make_list(b"strl", &make_aud_strl(track2_sr, track2_ch, track2_chunks.len())));

    let mut movi_body = Vec::new();
    let mut idx1_body = Vec::new();
    let mut emit = |id: &[u8; 4], payload: &[u8]| {
        let off = 4u32 + u32::try_from(movi_body.len()).unwrap();
        push_chunk(&mut movi_body, id, payload);
        idx1_body.extend_from_slice(id);
        idx1_body.extend_from_slice(&0x10u32.to_le_bytes());
        idx1_body.extend_from_slice(&off.to_le_bytes());
        idx1_body.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
    };

    emit(b"00dc", b"ZZ-TEST-V");
    let max_len = track1_chunks.len().max(track2_chunks.len());
    for i in 0..max_len {
        if let Some(c) = track1_chunks.get(i) {
            emit(b"01wb", c);
        }
        if let Some(c) = track2_chunks.get(i) {
            emit(b"02wb", c);
        }
    }

    let mut riff_payload = b"AVI ".to_vec();
    riff_payload.extend_from_slice(&make_list(b"hdrl", &hdrl_body));
    riff_payload.extend_from_slice(&make_list(b"movi", &movi_body));
    if with_idx1 {
        push_chunk(&mut riff_payload, b"idx1", &idx1_body);
    }

    let mut avi = b"RIFF".to_vec();
    avi.extend_from_slice(&u32::try_from(riff_payload.len()).unwrap().to_le_bytes());
    avi.extend_from_slice(&riff_payload);
    avi
}

/// Refactor `audio-riff` TDD (a) : GIVEN un AVI multi-pistes (avec et sans `idx1`) ouvert une premiere fois
/// WHEN on reouvre via l'index en cache (`open_with_index`) ou qu'on bascule de piste (piste 2 -> piste 3)
/// THEN aucun re-parcours de `idx1` ni de `movi` n'est effectue (comptage I/O) et chaque piste lit uniquement
/// SES propres chunks audio.
#[test]
fn audio_riff_reopen_and_track_switch_reuse_index_without_rescanning() {
    use std::io::{self, Cursor, Read, Seek, SeekFrom};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use symphonia::core::formats::FormatReader;
    use symphonia::core::io::MediaSource;
    use utsushi_audio::avi::AviAudioReader;

    struct CountingCursor {
        inner: Cursor<Vec<u8>>,
        reads: Arc<AtomicUsize>,
        seeks: Arc<AtomicUsize>,
    }

    impl Read for CountingCursor {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.inner.read(buf)
        }
    }

    impl Seek for CountingCursor {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.seeks.fetch_add(1, Ordering::SeqCst);
            self.inner.seek(pos)
        }
    }

    impl MediaSource for CountingCursor {
        fn is_seekable(&self) -> bool {
            true
        }

        fn byte_len(&self) -> Option<u64> {
            Some(self.inner.get_ref().len() as u64)
        }
    }

    // Piste 2 (01wb) : 40 trames 48 kHz stereo ; Piste 3 (02wb) : 25 trames 44.1 kHz mono.
    let t1_chunks: Vec<Vec<u8>> = (0..40).map(|_| make_mp3_frame_custom(9, 1, false)).collect();
    let t2_chunks: Vec<Vec<u8>> = (0..25).map(|_| make_mp3_frame_custom(9, 0, true)).collect();

    for with_idx1 in [true, false] {
        let avi = build_avi_two_mp3_tracks(48_000, 2, &t1_chunks, 44_100, 1, &t2_chunks, with_idx1);

        // 1re ouverture : piste 2 (par defaut).
        let r1 = Arc::new(AtomicUsize::new(0));
        let s1 = Arc::new(AtomicUsize::new(0));
        let reader1 = AviAudioReader::open(
            Box::new(CountingCursor {
                inner: Cursor::new(avi.clone()),
                reads: Arc::clone(&r1),
                seeks: Arc::clone(&s1),
            }),
            None,
        )
        .expect("1re ouverture AVI 2 pistes");
        let open_reads = r1.load(Ordering::SeqCst);
        let open_seeks = s1.load(Ordering::SeqCst);
        assert!(open_reads > 10, "la 1re ouverture doit lire l'en-tete et l'index/movi (reads={open_reads})");
        let cached_index = reader1.index();
        drop(reader1);

        // Reouverture sur la MEME piste 2 (ex. seek) avec le cache : O(1) I/O, aucun re-parcours.
        let r_same = Arc::new(AtomicUsize::new(0));
        let s_same = Arc::new(AtomicUsize::new(0));
        let reader_same = AviAudioReader::open_with_index(
            Box::new(CountingCursor {
                inner: Cursor::new(avi.clone()),
                reads: Arc::clone(&r_same),
                seeks: Arc::clone(&s_same),
            }),
            Arc::clone(&cached_index),
            Some(2),
        )
        .expect("reouverture meme piste 2 avec cache");
        assert!(
            r_same.load(Ordering::SeqCst) <= 2 && s_same.load(Ordering::SeqCst) <= 2,
            "with_idx1={with_idx1}: reopen meme piste doit rester O(1)"
        );
        assert_eq!(cached_index.cached_track_id(), 2);
        assert_eq!(cached_index.cached_chunk_count(), 40);
        drop(reader_same);

        // Changement vers la piste 3 : relecture bornee de l'index de la nouvelle piste sans re-parser `hdrl`/`RIFF`.
        let r2 = Arc::new(AtomicUsize::new(0));
        let s2 = Arc::new(AtomicUsize::new(0));
        let mut reader2 = AviAudioReader::open_with_index(
            Box::new(CountingCursor {
                inner: Cursor::new(avi.clone()),
                reads: Arc::clone(&r2),
                seeks: Arc::clone(&s2),
            }),
            Arc::clone(&cached_index),
            Some(3),
        )
        .expect("reouverture piste 3 avec cache");
        let reopen_reads = r2.load(Ordering::SeqCst);
        let reopen_seeks = s2.load(Ordering::SeqCst);
        assert!(
            reopen_reads < open_reads && reopen_seeks < open_seeks,
            "with_idx1={with_idx1}: changement de piste ne doit pas re-parser hdrl (reads={reopen_reads}/{open_reads}, seeks={reopen_seeks}/{open_seeks})"
        );
        if with_idx1 {
            assert!(
                reopen_reads <= 8 && reopen_seeks <= 8,
                "with_idx1=true: relecture index nouvelle piste doit rester bornee (reads={reopen_reads}, seeks={reopen_seeks})"
            );
        }
        assert_eq!(cached_index.cached_track_id(), 3);
        assert_eq!(cached_index.cached_chunk_count(), 25);

        // Verifier que la piste 3 lit exactement SES 25 trames (44.1 kHz mono), et pas celles de la piste 2.
        let mut count_t2 = 0usize;
        while let Some(pkt) = reader2.next_packet().expect("lecture piste 3") {
            assert_eq!(pkt.track_id, 3);
            count_t2 += 1;
        }
        assert_eq!(count_t2, 25, "la piste 3 doit lire exactement ses 25 trames");

        // Reouverture retour sur la piste 2 avec le meme cache : remplace la table (40 trames).
        let r3 = Arc::new(AtomicUsize::new(0));
        let s3 = Arc::new(AtomicUsize::new(0));
        let mut reader3 = AviAudioReader::open_with_index(
            Box::new(CountingCursor { inner: Cursor::new(avi), reads: Arc::clone(&r3), seeks: Arc::clone(&s3) }),
            Arc::clone(&cached_index),
            Some(2),
        )
        .expect("reouverture piste 2 avec cache");
        let back_reads = r3.load(Ordering::SeqCst);
        let back_seeks = s3.load(Ordering::SeqCst);
        assert!(back_reads < open_reads && back_seeks < open_seeks);
        if with_idx1 {
            assert!(
                back_reads <= 8 && back_seeks <= 8,
                "with_idx1=true: retour piste 2 doit rester borne (reads={back_reads}, seeks={back_seeks})"
            );
        }
        assert_eq!(cached_index.cached_track_id(), 2);
        assert_eq!(cached_index.cached_chunk_count(), 40);
        let mut count_t1 = 0usize;
        while let Some(pkt) = reader3.next_packet().expect("lecture piste 2") {
            assert_eq!(pkt.track_id, 2);
            count_t1 += 1;
        }
        assert_eq!(count_t1, 40, "la piste 2 doit lire exactement ses 40 trames");
    }
}

/// Refactor `audio-riff` TDD (a bis) : GIVEN un fichier AVI reel a 2 pistes audio distinctes
/// WHEN `AudioDecoderSession::select_track` bascule de piste puis revient
/// THEN chaque piste decode son propre format (48 kHz stereo vs 44.1 kHz mono) et sa propre duree.
#[test]
fn audio_riff_session_select_track_switches_between_avi_tracks_via_file() {
    let t1_chunks: Vec<Vec<u8>> = (0..20).map(|_| make_mp3_frame_custom(9, 1, false)).collect();
    let t2_chunks: Vec<Vec<u8>> = (0..12).map(|_| make_mp3_frame_custom(9, 0, true)).collect();
    let avi = build_avi_two_mp3_tracks(48_000, 2, &t1_chunks, 44_100, 1, &t2_chunks, true);

    let tmp_path = std::env::temp_dir().join(format!("ZZ-TEST-audio-riff-tracks-{}.avi", std::process::id()));
    std::fs::write(&tmp_path, &avi).expect("ecriture avi temp");
    let file = std::fs::File::open(&tmp_path).expect("ouverture avi temp");

    let mut session = AudioDecoderSession::open_track(file, 0, Some(2)).expect("ouverture piste 2");
    assert_eq!(session.track_id(), 2);
    assert_eq!(session.sample_rate(), 48_000);
    assert_eq!(session.channels(), 2);

    // Bascule vers la piste 3 (44.1 kHz mono, 12 trames).
    session.select_track(3).expect("select_track(3)");
    assert_eq!(session.track_id(), 3);
    assert_eq!(session.sample_rate(), 44_100);
    assert_eq!(session.channels(), 1);
    let (frames_t3, _, _) = drain_all(&mut session);
    assert_eq!(frames_t3, 12 * 1152);

    // Seek a 0 puis bascule retour vers la piste 2 (48 kHz stereo, 20 trames).
    session.seek(0).expect("seek(0) apres EOF");
    session.select_track(2).expect("select_track(2)");
    assert_eq!(session.track_id(), 2);
    assert_eq!(session.sample_rate(), 48_000);
    assert_eq!(session.channels(), 2);
    let (frames_t2, _, _) = drain_all(&mut session);
    assert_eq!(frames_t2, 20 * 1152);

    let _ = std::fs::remove_file(&tmp_path);
}

/// Refactor `audio-riff` TDD (b) : GIVEN un AVI avec `idx1` geometriquement continu
/// WHEN l'en-tete RIFF reel d'un chunk au milieu du flux diverge de `idx1` (FourCC ou taille)
/// THEN l'ouverture reussit (pas de sondage complet a l'ouverture) et la lecture renvoie `CorruptMedia` exact.
#[test]
fn audio_riff_mid_stream_header_mismatch_returns_corrupt_media() {
    let chunks: Vec<Vec<u8>> = (0..10).map(|_| make_mp3_frame_48k_stereo(9)).collect();
    let base_avi = build_avi_with_mp3(&AviAudioSpec {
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

    // Trouver la position du 6e chunk `01wb` dans `movi` (avant `idx1`).
    let idx1_pos = base_avi.windows(4).rposition(|w| w == b"idx1").unwrap();
    let wb_positions: Vec<usize> =
        base_avi[..idx1_pos].windows(4).enumerate().filter_map(|(i, w)| (w == b"01wb").then_some(i)).collect();
    assert_eq!(wb_positions.len(), 10);
    let mid_chunk_pos = wb_positions[5];

    // Cas 1 : FourCC reel modifie (`01wb` -> `01xx`) au milieu du flux, `idx1` inchange.
    let mut bad_fourcc = base_avi.clone();
    bad_fourcc[mid_chunk_pos..mid_chunk_pos + 4].copy_from_slice(b"01xx");
    let mut s1 = AudioDecoderSession::open_bytes(bad_fourcc, Some("avi"))
        .expect("l'ouverture ne doit pas sonder le milieu de movi");
    let mut buf = Vec::new();
    let mut err1 = None;
    loop {
        match s1.next_block(&mut buf) {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(e) => {
                err1 = Some(e);
                break;
            }
        }
    }
    assert_eq!(err1, Some(ErrorCode::CorruptMedia), "divergence FourCC au milieu du flux -> CorruptMedia exact");

    // Cas 2 : taille reelle modifiee dans l'en-tete du 6e chunk `01wb`, `idx1` inchange.
    let mut bad_size = base_avi;
    bad_size[mid_chunk_pos + 4..mid_chunk_pos + 8].copy_from_slice(&360u32.to_le_bytes());
    let mut s2 = AudioDecoderSession::open_bytes(bad_size, Some("avi"))
        .expect("l'ouverture ne doit pas sonder le milieu de movi");
    let mut err2 = None;
    loop {
        match s2.next_block(&mut buf) {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(e) => {
                err2 = Some(e);
                break;
            }
        }
    }
    assert_eq!(err2, Some(ErrorCode::CorruptMedia), "divergence taille au milieu du flux -> CorruptMedia exact");
}

/// Decoupe un flux MP3 brut (sans tag ID3) en trames individuelles (en-tete valide + donnees).
fn split_raw_mp3_frames(raw: &[u8]) -> Vec<Vec<u8>> {
    const BITRATES_V1: [u32; 16] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0];
    const SR_V1: [u32; 3] = [44_100, 48_000, 32_000];
    let mut frames = Vec::new();
    let mut pos = 0usize;
    while pos + 4 <= raw.len() {
        if raw[pos] == 0xFF && (raw[pos + 1] & 0xE6) == 0xE2 {
            let br_idx = usize::from((raw[pos + 2] >> 4) & 0x0F);
            let sr_idx = usize::from((raw[pos + 2] >> 2) & 0x03);
            let pad = u32::from((raw[pos + 2] >> 1) & 0x01);
            if br_idx > 0 && br_idx < 15 && sr_idx < 3 {
                let len = (144 * BITRATES_V1[br_idx] * 1000 / SR_V1[sr_idx] + pad) as usize;
                if pos + len <= raw.len() {
                    frames.push(raw[pos..pos + len].to_vec());
                    pos += len;
                    continue;
                }
            }
        }
        pos += 1;
    }
    frames
}

/// Corrompt le contenu d'une trame MP3 (en-tete 4 octets intact, side_info illisible par Symphonia :
/// `big_values > 288` garanti par 0xFF sur les octets 4..36).
fn corrupt_mp3_payload_keep_header(frame: &mut [u8]) {
    for b in frame.iter_mut().skip(4) {
        *b = 0xFF;
    }
}

/// Critere 1 : GIVEN un AVI dont une trame MP3 a un en-tete valide mais un contenu illisible
/// WHEN on le lit THEN cette trame devient un silence de meme duree (`1152` echantillons a 0.0 par canal),
/// le son reprend sur la trame suivante et les horodatages ne bougent pas.
#[test]
fn fix_mp3_valid_header_unreadable_payload_emits_exact_silence_and_resumes() {
    let mp3_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("ZZ-TEST-s2-sine.mp3");
    let raw_mp3 = std::fs::read(&mp3_path).expect("fixture ZZ-TEST-s2-sine.mp3");
    let ref_frames = split_raw_mp3_frames(&raw_mp3);
    assert!(ref_frames.len() >= 10, "fixture trop courte ({})", ref_frames.len());

    let ref_avi = build_avi_with_mp3(&AviAudioSpec {
        format_tag: 0x0055,
        channels: 2,
        sample_rate: 44_100,
        avg_bytes_per_sec: 16_000,
        block_align: 1152,
        scale: 1152,
        rate: 44_100,
        sample_size: 0,
        chunks: &ref_frames,
        with_idx1: true,
    });
    let mut ref_sess = AudioDecoderSession::open_bytes(ref_avi, Some("avi")).expect("ouverture ref");
    let (ref_total, ref_pts, ref_max) = drain_all(&mut ref_sess);
    assert!(ref_max > 0.1);

    let mut damaged_frames = ref_frames.clone();
    corrupt_mp3_payload_keep_header(&mut damaged_frames[4]);
    let damaged_avi = build_avi_with_mp3(&AviAudioSpec {
        format_tag: 0x0055,
        channels: 2,
        sample_rate: 44_100,
        avg_bytes_per_sec: 16_000,
        block_align: 1152,
        scale: 1152,
        rate: 44_100,
        sample_size: 0,
        chunks: &damaged_frames,
        with_idx1: true,
    });
    let mut sess = AudioDecoderSession::open_bytes(damaged_avi, Some("avi")).expect("ouverture flux abime");
    let mut buf = Vec::new();
    let mut pts_list = Vec::new();
    let mut all_samples = Vec::new();
    while let Some((_f, pts)) = sess.next_block(&mut buf).expect("reprise sans erreur") {
        pts_list.push(pts);
        all_samples.extend_from_slice(&buf);
    }
    let total_frames = (all_samples.len() / 2) as u64;
    assert_eq!(total_frames, ref_total, "la duree totale ne doit pas bouger");
    assert_eq!(pts_list, ref_pts, "les horodatages ne doivent pas bouger");
    // Trame 4 (echantillons 4*1152 .. 5*1152) doit etre du silence exact (0.0).
    let silence_slice = &all_samples[4 * 1152 * 2..5 * 1152 * 2];
    assert!(silence_slice.iter().all(|&s| s == 0.0), "la trame abimee doit produire exactement 1152 trames a 0.0");
    // Le son doit reprendre apres la trame 4 (trames 6..).
    let after_slice = &all_samples[6 * 1152 * 2..];
    let after_max = after_slice.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
    assert!(after_max > 0.05, "le son doit reprendre apres la trame abimee (max={after_max})");
}

/// Critere 2 : GIVEN un en-tete de trame abime (en VBR/ABR par chunk et en CBR decoupe arbitrairement)
/// WHEN on le lit THEN le lecteur se resynchronise sur la prochaine paire d'en-tetes valides,
/// remplace la duree perdue par du silence et le decalage mesure est strictement < 1 trame (1152 echantillons).
#[test]
fn fix_mp3_damaged_header_resyncs_confirmed_pair_and_drift_under_one_frame() {
    let mp3_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("ZZ-TEST-s2-sine.mp3");
    let raw_mp3 = std::fs::read(&mp3_path).expect("fixture ZZ-TEST-s2-sine.mp3");
    let ref_frames = split_raw_mp3_frames(&raw_mp3);
    assert!(ref_frames.len() >= 12);

    // Reference exacte
    let ref_avi = build_avi_with_mp3(&AviAudioSpec {
        format_tag: 0x0055,
        channels: 2,
        sample_rate: 44_100,
        avg_bytes_per_sec: 16_000,
        block_align: 1152,
        scale: 1152,
        rate: 44_100,
        sample_size: 0,
        chunks: &ref_frames,
        with_idx1: true,
    });
    let mut ref_sess = AudioDecoderSession::open_bytes(ref_avi, Some("avi")).expect("ref");
    let (ref_total, _, _) = drain_all(&mut ref_sess);

    // Cas A : VBR/ABR (`sample_size = 0`, 1 trame par chunk) avec en-tete de trame 4 detruit
    let mut vbr_frames = ref_frames.clone();
    vbr_frames[4][0] = 0x00;
    vbr_frames[4][1] = 0xAA;
    let avi_vbr = build_avi_with_mp3(&AviAudioSpec {
        format_tag: 0x0055,
        channels: 2,
        sample_rate: 44_100,
        avg_bytes_per_sec: 16_000,
        block_align: 1152,
        scale: 1152,
        rate: 44_100,
        sample_size: 0,
        chunks: &vbr_frames,
        with_idx1: true,
    });
    let mut s_vbr = AudioDecoderSession::open_bytes(avi_vbr, Some("avi")).expect("ouverture VBR en-tete abime");
    let (vbr_total, _, vbr_max) = drain_all(&mut s_vbr);
    let drift_vbr = vbr_total.abs_diff(ref_total);
    assert!(drift_vbr < 1152, "decalage VBR doit etre < 1 trame (ref={ref_total}, vbr={vbr_total}, drift={drift_vbr})");
    assert_eq!(drift_vbr, 0, "decalage VBR mesure doit etre 0");
    assert!(vbr_max > 0.05, "le son doit reprendre apres resync VBR");

    // Cas B : CBR decoupe arbitrairement (`sample_size = 1`, chunks de 500 octets) avec en-tete de trame 4 detruit
    let mut cbr_bytes = Vec::new();
    for (i, f) in ref_frames.iter().enumerate() {
        let mut copy = f.clone();
        if i == 4 {
            copy[0] = 0x12;
            copy[1] = 0x34;
        }
        cbr_bytes.extend_from_slice(&copy);
    }
    let cbr_chunks: Vec<Vec<u8>> = cbr_bytes.chunks(500).map(|c| c.to_vec()).collect();
    let avi_cbr = build_avi_with_mp3(&AviAudioSpec {
        format_tag: 0x0055,
        channels: 2,
        sample_rate: 44_100,
        avg_bytes_per_sec: 16_000,
        block_align: 1,
        scale: 1,
        rate: 16_000,
        sample_size: 1,
        chunks: &cbr_chunks,
        with_idx1: true,
    });
    let mut s_cbr = AudioDecoderSession::open_bytes(avi_cbr, Some("avi")).expect("ouverture CBR en-tete abime");
    let (cbr_total, _, cbr_max) = drain_all(&mut s_cbr);
    let drift_cbr = cbr_total.abs_diff(ref_total);
    assert!(drift_cbr < 1152, "decalage CBR doit etre < 1 trame (ref={ref_total}, cbr={cbr_total}, drift={drift_cbr})");
    assert_eq!(drift_cbr, 0, "decalage CBR mesure doit etre 0");
    assert!(cbr_max > 0.05, "le son doit reprendre apres resync CBR");
}

/// Critere 3 : GIVEN trop de trames abimees (consecutives ou totales) OU aucun en-tete valide
/// dans la borne `MAX_RESYNC_BYTES` WHEN on lit l'AVI THEN `ErrorCode::CorruptMedia` exact.
#[test]
fn fix_mp3_exceeding_corrupt_frame_or_resync_limits_returns_corrupt_media() {
    let ok = make_mp3_frame_48k_stereo(9);
    let mut bad_payload = ok.clone();
    corrupt_mp3_payload_keep_header(&mut bad_payload);

    // 3a. Trop de trames a contenu illisible consecutives (>= 8) -> CorruptMedia
    let mut consec = vec![ok.clone(), ok.clone()];
    for _ in 0..10 {
        consec.push(bad_payload.clone());
    }
    consec.push(ok.clone());
    consec.push(ok.clone());
    let avi_consec = build_avi_with_mp3(&AviAudioSpec {
        format_tag: 0x0055,
        channels: 2,
        sample_rate: 48_000,
        avg_bytes_per_sec: 16_000,
        block_align: 1152,
        scale: 1152,
        rate: 48_000,
        sample_size: 0,
        chunks: &consec,
        with_idx1: true,
    });
    let mut s = AudioDecoderSession::open_bytes(avi_consec, Some("avi")).expect("ouverture avant rafale");
    let mut buf = Vec::new();
    let mut err = None;
    while let Some(res) = match s.next_block(&mut buf) {
        Ok(Some(v)) => Some(v),
        Ok(None) => None,
        Err(e) => {
            err = Some(e);
            None
        }
    } {
        let _ = res;
    }
    assert_eq!(err, Some(ErrorCode::CorruptMedia), "rafale de trames abimees -> CorruptMedia");

    // 3b. Aucun en-tete valide dans MAX_RESYNC_BYTES (70 Kio de bruit entre deux trames valides) -> CorruptMedia
    let mut too_far = vec![ok.clone(), ok.clone(), vec![0x55; 70 * 1024], ok.clone(), ok];
    let avi_far = build_avi_with_mp3(&AviAudioSpec {
        format_tag: 0x0055,
        channels: 2,
        sample_rate: 48_000,
        avg_bytes_per_sec: 16_000,
        block_align: 1152,
        scale: 1152,
        rate: 48_000,
        sample_size: 0,
        chunks: &too_far,
        with_idx1: true,
    });
    too_far.clear();
    let mut s2 = AudioDecoderSession::open_bytes(avi_far, Some("avi")).expect("ouverture avant trou 70 Kio");
    let mut err2 = None;
    loop {
        match s2.next_block(&mut buf) {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(e) => {
                err2 = Some(e);
                break;
            }
        }
    }
    assert_eq!(err2, Some(ErrorCode::CorruptMedia), "trou > MAX_RESYNC_BYTES -> CorruptMedia");
}

/// Critere 4 : GIVEN un fichier hostile fait de faux en-tetes `0xFF 0xFB ...` repetes
/// qui ne menent jamais a une paire d'en-tetes coherents WHEN on le lit
/// THEN echec `CorruptMedia` en temps lineaire et memoire bornee.
#[test]
fn fix_mp3_hostile_fake_headers_linear_time_and_bounded_memory() {
    let ok = make_mp3_frame_48k_stereo(9);
    // Motif de 5 octets : faux en-tete 48kHz stereo 128kbps (`frame_len=384`) + 0xAA.
    // 384 % 5 == 4, donc a +384 on tombe toujours sur 0xAA (jamais une paire valide).
    let pattern = [0xFFu8, 0xFB, 0x94, 0x04, 0xAA];
    let mut hostile = Vec::with_capacity(128 * 1024);
    while hostile.len() < 128 * 1024 {
        hostile.extend_from_slice(&pattern);
    }
    let chunks = vec![ok.clone(), ok, hostile];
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
    let start = std::time::Instant::now();
    let mut s = AudioDecoderSession::open_bytes(avi, Some("avi")).expect("ouverture avant zone hostile");
    let mut buf = Vec::new();
    let mut err = None;
    loop {
        match s.next_block(&mut buf) {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(e) => {
                err = Some(e);
                break;
            }
        }
    }
    let elapsed = start.elapsed();
    assert_eq!(err, Some(ErrorCode::CorruptMedia), "faux en-tetes hostiles -> CorruptMedia");
    assert!(
        elapsed < std::time::Duration::from_millis(500),
        "resync hostile doit rester lineaire et rapide (ecoule={elapsed:?})"
    );
}

/// Retrait cumul 32 : GIVEN un flux long contenant 200 trames abimees isolees (100 en-tetes abimes +
/// 100 contenus illisibles, chacune suivie de 2 trames valides) WHEN on le lit jusqu'au bout
/// THEN aucune erreur `CorruptMedia`, decalage final mesure < 1 trame (0 echantillon), et le nombre total
/// d'octets lus sur la source reste borne par la taille du flux (0 relecture quadratique).
#[test]
fn fix_mp3_200_isolated_damaged_frames_play_to_end_linear_io_and_drift_under_one_frame() {
    use std::io::{Cursor, Read, Seek, SeekFrom};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use symphonia::core::formats::FormatReader;
    use symphonia::core::io::MediaSource;
    use utsushi_audio::avi::AviAudioReader;

    struct ByteCountingSource {
        inner: Cursor<Vec<u8>>,
        bytes_read: Arc<AtomicU64>,
    }
    impl Read for ByteCountingSource {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.bytes_read.fetch_add(n as u64, Ordering::Relaxed);
            Ok(n)
        }
    }
    impl Seek for ByteCountingSource {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            self.inner.seek(pos)
        }
    }
    impl MediaSource for ByteCountingSource {
        fn is_seekable(&self) -> bool {
            true
        }
        fn byte_len(&self) -> Option<u64> {
            Some(self.inner.get_ref().len() as u64)
        }
    }

    let ok = make_mp3_frame_48k_stereo(9);
    let mut bad_payload = ok.clone();
    corrupt_mp3_payload_keep_header(&mut bad_payload);
    let mut bad_hdr = ok.clone();
    bad_hdr[0] = 0x00;
    bad_hdr[1] = 0xAA;

    // 2 trames valides initiales + 200 trames abimees isolees (chacune suivie de 2 trames valides) = 602 trames.
    let mut chunks = Vec::with_capacity(602);
    chunks.push(ok.clone());
    chunks.push(ok.clone());
    for i in 0..200 {
        if i % 2 == 0 {
            chunks.push(bad_hdr.clone());
        } else {
            chunks.push(bad_payload.clone());
        }
        chunks.push(ok.clone());
        chunks.push(ok.clone());
    }
    let expected_total_frames = (chunks.len() as u64) * 1152;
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
    let avi_len = avi.len() as u64;

    // 1. Lecture complete via AudioDecoderSession : va jusqu'au bout sans CorruptMedia et decalage < 1 trame.
    let mut session = AudioDecoderSession::open_bytes(avi.clone(), Some("avi")).expect("ouverture 200 trames abimees");
    let (total_frames, pts_list, _) = drain_all(&mut session);
    let drift = total_frames.abs_diff(expected_total_frames);
    assert!(drift < 1152, "decalage final doit etre < 1 trame (mesure={drift})");
    assert_eq!(drift, 0, "decalage final attendu = 0 echantillon");
    assert!(pts_list.windows(2).all(|w| w[1] > w[0]), "PTS strictement croissants");

    // 2. Mesure exacte des octets lus sur la source : aucune relecture quadratique (<= taille du fichier + 1 chunk initial).
    let bytes_read = Arc::new(AtomicU64::new(0));
    let src = ByteCountingSource { inner: Cursor::new(avi), bytes_read: Arc::clone(&bytes_read) };
    let mut reader = AviAudioReader::open(Box::new(src), None).expect("ouverture AviAudioReader");
    while reader.next_packet().expect("lecture paquet").is_some() {}
    let total_bytes_read = bytes_read.load(Ordering::Relaxed);
    assert!(
        total_bytes_read <= avi_len + 4096,
        "aucune relecture quadratique : total_bytes_read={total_bytes_read} > avi_len+4096 ({})",
        avi_len + 4096
    );
}

/// Arbitrage Lot A (pt 1) : GIVEN un index AVI en cache calcule sur un fichier de taille T1
/// WHEN on reouvre avec `open_with_index` sur un fichier de taille T1 (inchangee) vs T2 (differente)
/// THEN le cache est reutilise pour T1 (O(1) I/O) et invalide / re-parcouru pour T2.
#[test]
fn audio_riff_index_cache_invalidated_when_file_size_changes() {
    use std::io::{self, Cursor, Read, Seek, SeekFrom};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use symphonia::core::formats::FormatReader;
    use symphonia::core::io::MediaSource;
    use utsushi_audio::avi::AviAudioReader;

    struct CountingCursor {
        inner: Cursor<Vec<u8>>,
        reads: Arc<AtomicUsize>,
        seeks: Arc<AtomicUsize>,
    }

    impl Read for CountingCursor {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.inner.read(buf)
        }
    }

    impl Seek for CountingCursor {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.seeks.fetch_add(1, Ordering::SeqCst);
            self.inner.seek(pos)
        }
    }

    impl MediaSource for CountingCursor {
        fn is_seekable(&self) -> bool {
            true
        }

        fn byte_len(&self) -> Option<u64> {
            Some(self.inner.get_ref().len() as u64)
        }
    }

    let chunks_10: Vec<Vec<u8>> = (0..10).map(|_| make_mp3_frame_custom(9, 1, false)).collect();
    let chunks_25: Vec<Vec<u8>> = (0..25).map(|_| make_mp3_frame_custom(9, 1, false)).collect();
    let avi_10 = build_avi_with_mp3(&AviAudioSpec {
        format_tag: 0x0055,
        channels: 2,
        sample_rate: 48_000,
        avg_bytes_per_sec: 16_000,
        block_align: 1,
        scale: 1,
        rate: 16_000,
        sample_size: 1,
        chunks: &chunks_10,
        with_idx1: true,
    });
    let avi_25 = build_avi_with_mp3(&AviAudioSpec {
        format_tag: 0x0055,
        channels: 2,
        sample_rate: 48_000,
        avg_bytes_per_sec: 16_000,
        block_align: 1,
        scale: 1,
        rate: 16_000,
        sample_size: 1,
        chunks: &chunks_25,
        with_idx1: true,
    });
    assert_ne!(avi_10.len(), avi_25.len());

    let reader_init = AviAudioReader::open(Box::new(Cursor::new(avi_10.clone())), None).expect("ouverture initiale");
    let cached_index = reader_init.index();
    drop(reader_init);

    // 1. Meme taille -> cache reutilise (O(1) I/O), 10 paquets lus.
    let r_same = Arc::new(AtomicUsize::new(0));
    let s_same = Arc::new(AtomicUsize::new(0));
    let mut reader_same = AviAudioReader::open_with_index(
        Box::new(CountingCursor { inner: Cursor::new(avi_10), reads: Arc::clone(&r_same), seeks: Arc::clone(&s_same) }),
        Arc::clone(&cached_index),
        None,
    )
    .expect("reouverture meme taille");
    assert!(
        r_same.load(Ordering::SeqCst) <= 2 && s_same.load(Ordering::SeqCst) <= 2,
        "meme taille doit reutiliser le cache sans re-parcourir (reads={}, seeks={})",
        r_same.load(Ordering::SeqCst),
        s_same.load(Ordering::SeqCst)
    );
    let mut count_same = 0usize;
    while reader_same.next_packet().expect("lecture meme taille").is_some() {
        count_same += 1;
    }
    assert_eq!(count_same, 10);

    // 2. Taille differente -> cache invalide, re-parcours complet, 25 paquets lus.
    let r_diff = Arc::new(AtomicUsize::new(0));
    let s_diff = Arc::new(AtomicUsize::new(0));
    let mut reader_diff = AviAudioReader::open_with_index(
        Box::new(CountingCursor { inner: Cursor::new(avi_25), reads: Arc::clone(&r_diff), seeks: Arc::clone(&s_diff) }),
        cached_index,
        None,
    )
    .expect("reouverture taille differente doit re-parcourir");
    assert!(
        r_diff.load(Ordering::SeqCst) > 5,
        "taille differente doit invalider le cache et re-parcourir l'en-tete/idx1 (reads={})",
        r_diff.load(Ordering::SeqCst)
    );
    let mut count_diff = 0usize;
    while reader_diff.next_packet().expect("lecture taille differente").is_some() {
        count_diff += 1;
    }
    assert_eq!(count_diff, 25, "le nouveau parcours doit lire les 25 trames du fichier modifie");
}

/// Arbitrage Lot B (pt 4) : GIVEN un AVI avec `dwScale` et `dwRate` hostiles (ex. 48_000_000 / 48_000 = 1000 s/chunk)
/// WHEN une trame d'en-tete abimee (384 octets) est sautee par resynchronisation
/// THEN le silence emis est plafonne a ce que representent les octets sautes au debit MP3 minimal (MPEG-1 : 32 kbps = 4000 o/s).
#[test]
fn fix_mp3_hostile_dw_scale_and_dw_rate_cap_silence_to_min_mp3_bitrate() {
    let ok = make_mp3_frame_48k_stereo(9); // 384 octets, MPEG-1 Layer III 48 kHz stereo
    let mut bad_hdr = ok.clone();
    bad_hdr[0] = 0x00;
    bad_hdr[1] = 0xAA;

    let chunks = vec![ok.clone(), ok.clone(), bad_hdr, ok.clone(), ok.clone(), ok];
    let avi = build_avi_with_mp3(&AviAudioSpec {
        format_tag: 0x0055,
        channels: 2,
        sample_rate: 48_000,
        avg_bytes_per_sec: 16_000,
        block_align: 1152,
        scale: 48_000_000, // hostile : 1000 secondes par chunk
        rate: 48_000,
        sample_size: 0,
        chunks: &chunks,
        with_idx1: true,
    });

    let mut session = AudioDecoderSession::open_bytes(avi, Some("avi")).expect("ouverture AVI dwScale hostile");
    let (total_frames, _, _) = drain_all(&mut session);
    // 5 trames valides (5 * 1152 = 5760) + au plus ceil(384 * 48_000 / 4_000) = 4608 echantillons de silence.
    let max_expected = 5 * 1152 + 4_608;
    assert!(
        total_frames <= max_expected,
        "silence doit etre borne par le debit MP3 minimal (total_frames={total_frames}, max={max_expected})"
    );
    assert!(total_frames >= 5 * 1152 + 1152, "au moins 1 trame de silence attendue (total_frames={total_frames})");
}

/// Arbitrage Lot B (pt 5) : GIVEN un AVI contenant une zone abimee (trames 2..=4, 48..120 ms)
/// WHEN on seek directement dans la zone abimee (cible 72 ms) en cours de lecture ou a l'ouverture sur fichier
/// THEN le son reprend proprement avec des PTS exacts (0 decalage A/V).
#[test]
fn fix_mp3_seek_into_damaged_zone_preserves_pts_and_av_sync() {
    let ok = make_mp3_frame_48k_stereo(9);
    let mut bad_hdr = ok.clone();
    bad_hdr[0] = 0x00;
    bad_hdr[1] = 0xAA;

    // 2 trames valides (0..48 ms) + 3 trames abimees (48..120 ms) + 5 trames valides (120..240 ms) = 10 trames.
    let chunks = vec![
        ok.clone(),
        ok.clone(),
        bad_hdr.clone(),
        bad_hdr.clone(),
        bad_hdr,
        ok.clone(),
        ok.clone(),
        ok.clone(),
        ok.clone(),
        ok,
    ];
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

    // Cas A : seek en memoire (open_bytes) dans la zone abimee (72 ms) -> reprend a 120 ms avec PTS exact.
    let mut mem_session = AudioDecoderSession::open_bytes(avi.clone(), Some("avi")).expect("ouverture memoire");
    let mut buf = Vec::new();
    let _ = mem_session.next_block(&mut buf).expect("premier bloc");
    mem_session.seek(72_000).expect("seek dans zone abimee");
    let (frames_a, pts_a, _) = drain_all(&mut mem_session);
    assert_eq!(pts_a.first().copied(), Some(120_000), "PTS du 1er bloc apres zone abimee doit etre exact (120 ms)");
    assert_eq!(frames_a, 5 * 1152, "doit emettre exactement les 5 trames restantes (120..240 ms)");

    // Cas B : ouverture directe sur fichier a `start_us = 72_000` (dans la zone abimee avant tout bloc emis)
    // -> emet le silence de 72 a 120 ms (2304 echantillons) puis les 5 trames valides (120..240 ms) sans decalage.
    let tmp = std::env::temp_dir().join(format!("ZZ-TEST-avi-seek-damaged-{}.avi", std::process::id()));
    std::fs::write(&tmp, &avi).expect("ecriture AVI temporaire");
    let file = std::fs::File::open(&tmp).expect("ouverture AVI temporaire");
    let mut file_session = AudioDecoderSession::open(file, 72_000).expect("ouverture a 72 ms dans zone abimee");
    let (frames_b, pts_b, _) = drain_all(&mut file_session);
    let _ = std::fs::remove_file(&tmp);

    assert_eq!(pts_b.first().copied(), Some(72_000), "ouverture a 72 ms doit emettre le silence depuis la cible 72 ms");
    let expected_b = 2_304 + 5 * 1152; // 48 ms de silence (72..120 ms) + 120 ms de trames valides (120..240 ms)
    assert_eq!(
        frames_b, expected_b,
        "duree totale apres ouverture a 72 ms doit couvrir exactement 72..240 ms (observe={frames_b}, attendu={expected_b})"
    );
}

/// Arbitrage Lot B (pt 6a) : GIVEN un en-tete MP3 isole (non confirme par le suivant) avec frequence ou canaux differents
/// WHEN le flux est lu
/// THEN il est traite comme une trame abimee (silence + resynchronisation), pas `CorruptMedia`.
#[test]
fn fix_mp3_isolated_rate_or_channel_header_resyncs_with_silence() {
    let ok_48k_stereo = make_mp3_frame_custom(9, 1, false);
    let iso_44k_stereo = make_mp3_frame_custom(9, 0, false);
    let iso_48k_mono = make_mp3_frame_custom(9, 1, true);

    for (label, isolated) in [("frequence 44.1 kHz isolee", iso_44k_stereo), ("canaux mono isole", iso_48k_mono)] {
        let chunks = vec![
            ok_48k_stereo.clone(),
            ok_48k_stereo.clone(),
            isolated,
            ok_48k_stereo.clone(),
            ok_48k_stereo.clone(),
            ok_48k_stereo.clone(),
        ];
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
        let mut session = AudioDecoderSession::open_bytes(avi, Some("avi")).expect(label);
        let (total_frames, pts_list, _) = drain_all(&mut session);
        assert_eq!(total_frames, 6 * 1152, "{label} : silence + reprise sans decalage");
        assert!(pts_list.windows(2).all(|w| w[1] > w[0]), "{label} : PTS strictement croissants");
    }
}

/// Arbitrage Lot B (pt 6b) : GIVEN un changement de frequence ou de canaux confirme par 2 en-tetes consecutifs
/// WHEN le flux est lu
/// THEN le flux echoue en `CorruptMedia`.
#[test]
fn fix_mp3_confirmed_two_consecutive_rate_or_channel_headers_fail_corrupt_media() {
    let ok_48k_stereo = make_mp3_frame_custom(9, 1, false);
    let f_44k_stereo = make_mp3_frame_custom(9, 0, false);
    let f_48k_mono = make_mp3_frame_custom(9, 1, true);

    for (label, changed) in [("2 trames 44.1 kHz", f_44k_stereo), ("2 trames mono", f_48k_mono)] {
        let chunks = vec![
            ok_48k_stereo.clone(),
            ok_48k_stereo.clone(),
            changed.clone(),
            changed,
            ok_48k_stereo.clone(),
            ok_48k_stereo.clone(),
        ];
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
        let mut session = AudioDecoderSession::open_bytes(avi, Some("avi")).expect(label);
        let mut buf = Vec::new();
        let mut err = None;
        loop {
            match session.next_block(&mut buf) {
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(e) => {
                    err = Some(e);
                    break;
                }
            }
        }
        assert_eq!(err, Some(ErrorCode::CorruptMedia), "{label} : changement confirme -> CorruptMedia");
    }
}
