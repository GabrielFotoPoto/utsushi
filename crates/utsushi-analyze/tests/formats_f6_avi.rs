//! Tests TDD du sous-lot F.6a (sonde RIFF/AVI bornee dans `utsushi-analyze`).
//!
//! Couvre les criteres CF6-1 (identification AVI + codec H.264), CF6-3 (AVI corrompu/tronque/bornes en <= 100 ms)
//! et CF6-4 (DivX/Xvid FourCC non classe comme H.264). Donnees fictives uniquement (`ZZ-TEST-*`), 0 `unsafe`.

use std::io::Cursor;
use std::time::Instant;

use utsushi_analyze::probe;
use utsushi_ipc::{Codec, Container, ErrorCode, TrackKind};

fn push_chunk(dst: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) {
    dst.extend_from_slice(id);
    dst.extend_from_slice(&(payload.len() as u32).to_le_bytes());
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

fn build_avi(width: u32, height: u32, fps: u32, frames: u32, fourcc: &[u8; 4], with_audio: bool) -> Vec<u8> {
    let us_per_frame = 1_000_000u32.checked_div(fps).unwrap_or(0);
    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&us_per_frame.to_le_bytes());
    avih[16..20].copy_from_slice(&frames.to_le_bytes());
    avih[24..28].copy_from_slice(&(if with_audio { 2u32 } else { 1u32 }).to_le_bytes());
    avih[32..36].copy_from_slice(&width.to_le_bytes());
    avih[36..40].copy_from_slice(&height.to_le_bytes());

    // Piste video strh (56 octets) + strf (BITMAPINFOHEADER 40 octets)
    let mut strh = [0u8; 56];
    strh[0..4].copy_from_slice(b"vids");
    strh[4..8].copy_from_slice(fourcc);
    strh[20..24].copy_from_slice(&1u32.to_le_bytes()); // scale
    strh[24..28].copy_from_slice(&fps.to_le_bytes()); // rate
    strh[32..36].copy_from_slice(&frames.to_le_bytes()); // length

    let mut strf = [0u8; 40];
    strf[0..4].copy_from_slice(&40u32.to_le_bytes());
    strf[4..8].copy_from_slice(&(width as i32).to_le_bytes());
    strf[8..12].copy_from_slice(&(height as i32).to_le_bytes());
    strf[12..14].copy_from_slice(&1u16.to_le_bytes());
    strf[14..16].copy_from_slice(&24u16.to_le_bytes());
    strf[16..20].copy_from_slice(fourcc);

    let mut strl_body = Vec::new();
    push_chunk(&mut strl_body, b"strh", &strh);
    push_chunk(&mut strl_body, b"strf", &strf);
    let strl_video = make_list(b"strl", &strl_body);

    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&strl_video);

    if with_audio {
        let mut aud_strh = [0u8; 56];
        aud_strh[0..4].copy_from_slice(b"auds");
        let mut aud_strf = [0u8; 18];
        aud_strf[0..2].copy_from_slice(&0x0001u16.to_le_bytes()); // PCM
        let mut aud_body = Vec::new();
        push_chunk(&mut aud_body, b"strh", &aud_strh);
        push_chunk(&mut aud_body, b"strf", &aud_strf);
        hdrl_body.extend_from_slice(&make_list(b"strl", &aud_body));
    }

    let hdrl = make_list(b"hdrl", &hdrl_body);
    let movi = make_list(b"movi", &[]);

    let mut riff_payload = Vec::new();
    riff_payload.extend_from_slice(b"AVI ");
    riff_payload.extend_from_slice(&hdrl);
    riff_payload.extend_from_slice(&movi);

    let mut file = Vec::new();
    file.extend_from_slice(b"RIFF");
    file.extend_from_slice(&(riff_payload.len() as u32).to_le_bytes());
    file.extend_from_slice(&riff_payload);
    file
}

/// CF6-1 : un AVI H.264 valide est sonde avec Container::Avi, Codec::H264, dimensions, duree et pistes.
#[test]
fn cf6_1_given_a_valid_h264_avi_when_probed_then_container_codec_dimensions_and_duration_are_extracted() {
    for fourcc in [b"H264", b"h264", b"AVC1", b"avc1", b"X264"] {
        let bytes = build_avi(640, 360, 30, 60, fourcc, true);
        let info = probe(&mut Cursor::new(&bytes)).expect("sonde AVI H.264");
        assert_eq!(info.container, Container::Avi);
        let video = info.video.expect("piste video attendue");
        assert_eq!(video.codec, Codec::H264, "fourcc {:?}", fourcc);
        assert_eq!((video.width, video.height), (640, 360));
        // 60 images a 30 fps -> ~2000 ms (us_per_frame = 33333 -> 1999 ms)
        assert!((1990..=2010).contains(&info.duration_ms), "duree inattendue : {}", info.duration_ms);
        assert_eq!(info.tracks.len(), 2);
        assert_eq!(info.tracks[0].kind, TrackKind::Video);
        assert_eq!(info.tracks[1].kind, TrackKind::Audio);
    }
}

/// F.6b.4 (CF6b-1 / CF6b-5) : un AVI MPEG-4 Part 2 autorise (`XVID`, `DIVX`, `DX50`, `MP4V`, `FMP4`) est sonde
/// en `Codec::Mpeg4Part2` ; les codecs voisins MSMPEG4 (`DIV3`, `DIV4`, `DIV5`, `MP42`, `MP43`, `MPG4`) restent
/// `Codec::Unknown` (et un `strf` refuse ne retombe jamais sur le `strh` handler).
#[test]
fn f6b4_given_mpeg4_part2_or_msmpeg4_avi_when_probed_then_only_contract_fourccs_are_mpeg4_part2() {
    for fourcc in [b"XVID", b"xvid", b"DIVX", b"divx", b"DX50", b"MP4V", b"FMP4"] {
        let bytes = build_avi(640, 360, 25, 50, fourcc, false);
        let info = probe(&mut Cursor::new(&bytes)).expect("sonde AVI MPEG-4 Part 2");
        assert_eq!(info.container, Container::Avi);
        let video = info.video.expect("piste video presente");
        assert_eq!(video.codec, Codec::Mpeg4Part2, "fourcc {:?} doit etre Mpeg4Part2", fourcc);
    }
    for fourcc in [b"DIV3", b"DIV4", b"DIV5", b"MP42", b"MP43", b"MPG4"] {
        let bytes = build_avi(640, 360, 25, 50, fourcc, false);
        let info = probe(&mut Cursor::new(&bytes)).expect("sonde AVI MSMPEG4");
        assert_eq!(info.container, Container::Avi);
        let video = info.video.expect("piste video presente");
        assert_eq!(video.codec, Codec::Unknown, "fourcc {:?} doit rester refuse (Unknown)", fourcc);
    }
}

/// CF6-3 : un AVI tronque ou dont la taille RIFF/chunk depasse le fichier renvoie CorruptMedia en <= 100 ms.
#[test]
fn cf6_3_given_a_truncated_or_corrupt_avi_when_probed_then_corrupt_media_under_100ms() {
    let valid = build_avi(640, 360, 30, 60, b"H264", false);
    // Tronque au milieu de hdrl
    let truncated = &valid[..48];
    let t0 = Instant::now();
    let err = probe(&mut Cursor::new(truncated)).expect_err("AVI tronque doit echouer");
    assert!(t0.elapsed().as_millis() <= 100, "sonde trop lente : {:?}", t0.elapsed());
    assert_eq!(err.code(), ErrorCode::CorruptMedia, "{err:?}");

    // avih trop court (12 octets au lieu de 56)
    let mut bad_hdrl = Vec::new();
    push_chunk(&mut bad_hdrl, b"avih", &[0u8; 12]);
    let mut payload = b"AVI ".to_vec();
    payload.extend_from_slice(&make_list(b"hdrl", &bad_hdrl));
    let mut bad_avi = b"RIFF".to_vec();
    bad_avi.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    bad_avi.extend_from_slice(&payload);
    let err = probe(&mut Cursor::new(&bad_avi)).expect_err("avih trop court");
    assert_eq!(err.code(), ErrorCode::CorruptMedia, "{err:?}");
}

/// CF6-3 : un AVI avec profondeur LIST > 32 ou > 64 pistes renvoie LimitExceeded en <= 100 ms.
#[test]
fn cf6_3_given_hostile_avi_nesting_or_tracks_when_probed_then_limit_exceeded_under_100ms() {
    // 40 LIST imbriques dans hdrl -> depasse MAX_BOX_DEPTH (32)
    let mut nested = Vec::new();
    for _ in 0..40 {
        nested = make_list(b"JUNK", &nested);
    }
    let mut payload = b"AVI ".to_vec();
    payload.extend_from_slice(&make_list(b"hdrl", &nested));
    let mut deep_avi = b"RIFF".to_vec();
    deep_avi.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    deep_avi.extend_from_slice(&payload);
    let t0 = Instant::now();
    let err = probe(&mut Cursor::new(&deep_avi)).expect_err("profondeur > 32");
    assert!(t0.elapsed().as_millis() <= 100);
    assert_eq!(err.code(), ErrorCode::LimitExceeded, "{err:?}");

    // 70 pistes strl -> depasse MAX_TRACKS (64)
    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &[0u8; 56]);
    for _ in 0..70 {
        let mut strh = [0u8; 56];
        strh[0..4].copy_from_slice(b"auds");
        let mut strl_body = Vec::new();
        push_chunk(&mut strl_body, b"strh", &strh);
        hdrl_body.extend_from_slice(&make_list(b"strl", &strl_body));
    }
    let mut payload = b"AVI ".to_vec();
    payload.extend_from_slice(&make_list(b"hdrl", &hdrl_body));
    let mut many_tracks = b"RIFF".to_vec();
    many_tracks.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    many_tracks.extend_from_slice(&payload);
    let err = probe(&mut Cursor::new(&many_tracks)).expect_err("> 64 pistes");
    assert_eq!(err.code(), ErrorCode::LimitExceeded, "{err:?}");
}

/// CF6-3 : un chunk `strf` video trop court (< 40 octets) est refuse (CorruptMedia), jamais ignore.
#[test]
fn cf6_3_given_short_video_strf_when_probed_then_corrupt_media() {
    let mut avih = [0u8; 56];
    avih[32..36].copy_from_slice(&640u32.to_le_bytes());
    avih[36..40].copy_from_slice(&360u32.to_le_bytes());
    let mut strh = [0u8; 56];
    strh[0..4].copy_from_slice(b"vids");
    strh[4..8].copy_from_slice(b"H264");
    let mut strl_body = Vec::new();
    push_chunk(&mut strl_body, b"strh", &strh);
    push_chunk(&mut strl_body, b"strf", &[0u8; 16]); // < 40 octets BITMAPINFOHEADER
    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&make_list(b"strl", &strl_body));
    let mut payload = b"AVI ".to_vec();
    payload.extend_from_slice(&make_list(b"hdrl", &hdrl_body));
    let mut file = b"RIFF".to_vec();
    file.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    file.extend_from_slice(&payload);

    let err = probe(&mut Cursor::new(&file)).expect_err("strf video < 40 octets doit etre refuse");
    assert_eq!(err.code(), ErrorCode::CorruptMedia, "{err:?}");
}

/// CF6-3 : une duree `strh` depassant `MAX_DURATION_MS` renvoie `LimitExceeded` (DurationOutOfRange).
#[test]
fn cf6_3_given_strh_duration_over_max_when_probed_then_duration_out_of_range() {
    let mut avih = [0u8; 56];
    avih[32..36].copy_from_slice(&640u32.to_le_bytes());
    avih[36..40].copy_from_slice(&360u32.to_le_bytes());
    let mut strh = [0u8; 56];
    strh[0..4].copy_from_slice(b"vids");
    strh[4..8].copy_from_slice(b"H264");
    strh[20..24].copy_from_slice(&1000u32.to_le_bytes()); // scale = 1000
    strh[24..28].copy_from_slice(&1u32.to_le_bytes()); // rate = 1
    strh[32..36].copy_from_slice(&1_000_000u32.to_le_bytes()); // 1e9 s >> MAX_DURATION_MS (7 jours)
    let mut strf = [0u8; 40];
    strf[0..4].copy_from_slice(&40u32.to_le_bytes());
    strf[4..8].copy_from_slice(&640i32.to_le_bytes());
    strf[8..12].copy_from_slice(&360i32.to_le_bytes());
    strf[16..20].copy_from_slice(b"H264");
    let mut strl_body = Vec::new();
    push_chunk(&mut strl_body, b"strh", &strh);
    push_chunk(&mut strl_body, b"strf", &strf);
    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&make_list(b"strl", &strl_body));
    let mut payload = b"AVI ".to_vec();
    payload.extend_from_slice(&make_list(b"hdrl", &hdrl_body));
    let mut file = b"RIFF".to_vec();
    file.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    file.extend_from_slice(&payload);

    let err = probe(&mut Cursor::new(&file)).expect_err("duree strh > MAX_DURATION_MS doit etre refusee");
    assert_eq!(err.code(), ErrorCode::LimitExceeded, "{err:?}");
}

fn build_avi_with_audio_strf(aud_strf: &[u8]) -> Vec<u8> {
    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&33_333u32.to_le_bytes());
    avih[16..20].copy_from_slice(&30u32.to_le_bytes());
    avih[24..28].copy_from_slice(&2u32.to_le_bytes());
    avih[32..36].copy_from_slice(&640u32.to_le_bytes());
    avih[36..40].copy_from_slice(&360u32.to_le_bytes());

    let mut vid_strh = [0u8; 56];
    vid_strh[0..4].copy_from_slice(b"vids");
    vid_strh[4..8].copy_from_slice(b"H264");
    vid_strh[20..24].copy_from_slice(&1u32.to_le_bytes());
    vid_strh[24..28].copy_from_slice(&30u32.to_le_bytes());
    vid_strh[32..36].copy_from_slice(&30u32.to_le_bytes());
    let mut vid_strf = [0u8; 40];
    vid_strf[0..4].copy_from_slice(&40u32.to_le_bytes());
    vid_strf[4..8].copy_from_slice(&640i32.to_le_bytes());
    vid_strf[8..12].copy_from_slice(&360i32.to_le_bytes());
    vid_strf[16..20].copy_from_slice(b"H264");
    let mut vid_body = Vec::new();
    push_chunk(&mut vid_body, b"strh", &vid_strh);
    push_chunk(&mut vid_body, b"strf", &vid_strf);

    let mut aud_strh = [0u8; 56];
    aud_strh[0..4].copy_from_slice(b"auds");
    aud_strh[20..24].copy_from_slice(&1152u32.to_le_bytes());
    aud_strh[24..28].copy_from_slice(&48_000u32.to_le_bytes());
    let mut aud_body = Vec::new();
    push_chunk(&mut aud_body, b"strh", &aud_strh);
    push_chunk(&mut aud_body, b"strf", aud_strf);

    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&make_list(b"strl", &vid_body));
    hdrl_body.extend_from_slice(&make_list(b"strl", &aud_body));

    let mut payload = b"AVI ".to_vec();
    payload.extend_from_slice(&make_list(b"hdrl", &hdrl_body));
    payload.extend_from_slice(&make_list(b"movi", &[]));
    let mut file = b"RIFF".to_vec();
    file.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    file.extend_from_slice(&payload);
    file
}

/// F.6b.1 : GIVEN un AVI avec piste audio WAVEFORMATEX 0x0055 (MP3) WHEN on le sonde
/// THEN la piste audio expose Codec::Mp3, les canaux, la frequence et son track_id.
#[test]
fn f6b1_given_avi_with_mp3_waveformatex_when_probed_then_audio_track_exposes_mp3() {
    let mut mp3_strf = [0u8; 30];
    mp3_strf[0..2].copy_from_slice(&0x0055u16.to_le_bytes()); // WAVE_FORMAT_MPEGLAYER3
    mp3_strf[2..4].copy_from_slice(&2u16.to_le_bytes()); // stereo
    mp3_strf[4..8].copy_from_slice(&48_000u32.to_le_bytes()); // 48 kHz
    mp3_strf[8..12].copy_from_slice(&16_000u32.to_le_bytes()); // 128 kbps
    mp3_strf[12..14].copy_from_slice(&1152u16.to_le_bytes()); // nBlockAlign
    mp3_strf[16..18].copy_from_slice(&12u16.to_le_bytes()); // cbSize = 12

    let bytes = build_avi_with_audio_strf(&mp3_strf);
    let info = probe(&mut Cursor::new(&bytes)).expect("sonde AVI MP3");
    assert_eq!(info.container, Container::Avi);
    assert_eq!(info.tracks.len(), 2);
    let aud = &info.tracks[1];
    assert_eq!(aud.kind, TrackKind::Audio);
    assert_eq!(aud.codec, Codec::Mp3);
    assert_eq!(aud.channels, 2);
    assert_eq!(aud.sample_rate, 48_000);
    assert_eq!(aud.track_id, 2);
}

/// F.6b.1 : GIVEN un en-tete WAVEFORMATEX falsifie (tronque, cbSize hors bornes, canaux/frequence invalides)
/// WHEN on le sonde THEN la piste son est marquee non lisible (`Codec::Unknown`) sans rejeter la video,
/// tandis qu'un chunk `strf` depassant 64 Kio reste refuse en `LimitExceeded`.
#[test]
fn f6b1_given_falsified_audio_strf_when_probed_then_typed_error() {
    let assert_audio_unreadable_video_ok = |strf: &[u8], label: &str| {
        let info = probe(&mut Cursor::new(build_avi_with_audio_strf(strf))).expect(label);
        let vid = info.video.expect("video valide preservee");
        assert_eq!((vid.width, vid.height, vid.codec), (640, 360, Codec::H264), "{label}");
        assert_eq!(info.tracks[1].kind, TrackKind::Audio, "{label}");
        assert_eq!(info.tracks[1].codec, Codec::Unknown, "{label}");
        assert_eq!(info.tracks[1].channels, 0, "{label}");
        assert_eq!(info.tracks[1].sample_rate, 0, "{label}");
    };

    // 1. strf audio < 16 octets -> piste son non lisible, video preservee
    assert_audio_unreadable_video_ok(&[0u8; 10], "strf < 16");

    // 2. MP3 0x0055 avec seulement 16 octets (sans cbSize) -> piste son non lisible
    let mut short_mp3 = [0u8; 16];
    short_mp3[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
    short_mp3[2..4].copy_from_slice(&2u16.to_le_bytes());
    short_mp3[4..8].copy_from_slice(&48_000u32.to_le_bytes());
    assert_audio_unreadable_video_ok(&short_mp3, "MP3 < 18");

    // 3. cbSize depasse la taille du chunk strf -> piste son non lisible
    let mut bad_cb = [0u8; 18];
    bad_cb[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
    bad_cb[2..4].copy_from_slice(&2u16.to_le_bytes());
    bad_cb[4..8].copy_from_slice(&48_000u32.to_le_bytes());
    bad_cb[16..18].copy_from_slice(&500u16.to_le_bytes());
    assert_audio_unreadable_video_ok(&bad_cb, "cbSize hors chunk");

    // 4. MP3 avec nChannels = 6 -> piste son non lisible
    let mut bad_ch = [0u8; 18];
    bad_ch[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
    bad_ch[2..4].copy_from_slice(&6u16.to_le_bytes());
    bad_ch[4..8].copy_from_slice(&48_000u32.to_le_bytes());
    assert_audio_unreadable_video_ok(&bad_ch, "MP3 6 canaux");

    // 5. MP3 avec nSamplesPerSec = 0 -> piste son non lisible
    let mut bad_sr = [0u8; 18];
    bad_sr[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
    bad_sr[2..4].copy_from_slice(&2u16.to_le_bytes());
    assert_audio_unreadable_video_ok(&bad_sr, "MP3 0 Hz");

    // 6. strf audio geant (> 64 Kio) -> LimitExceeded (budget conteneur)
    let huge = vec![0u8; 70 * 1024];
    let err = probe(&mut Cursor::new(build_avi_with_audio_strf(&huge))).expect_err("strf > 64 Kio");
    assert_eq!(err.code(), ErrorCode::LimitExceeded);

    // 7. MP3 0x0055 avec cbSize incoherent (4 < 12 et != 0) -> piste son non lisible
    let mut bad_cb_val = [0u8; 30];
    bad_cb_val[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
    bad_cb_val[2..4].copy_from_slice(&2u16.to_le_bytes());
    bad_cb_val[4..8].copy_from_slice(&48_000u32.to_le_bytes());
    bad_cb_val[12..14].copy_from_slice(&1152u16.to_le_bytes());
    bad_cb_val[16..18].copy_from_slice(&4u16.to_le_bytes());
    assert_audio_unreadable_video_ok(&bad_cb_val, "cbSize=4");

    // 8. MP3 0x0055 avec nBlockAlign == 0 -> piste son non lisible
    let mut zero_align = [0u8; 30];
    zero_align[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
    zero_align[2..4].copy_from_slice(&2u16.to_le_bytes());
    zero_align[4..8].copy_from_slice(&48_000u32.to_le_bytes());
    zero_align[12..14].copy_from_slice(&0u16.to_le_bytes());
    zero_align[16..18].copy_from_slice(&12u16.to_le_bytes());
    assert_audio_unreadable_video_ok(&zero_align, "nBlockAlign=0");

    // 9. MP3 0x0055 avec cbSize == 12 mais wID invalide (> 2) -> piste son non lisible
    let mut bad_wid = [0u8; 30];
    bad_wid[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
    bad_wid[2..4].copy_from_slice(&2u16.to_le_bytes());
    bad_wid[4..8].copy_from_slice(&48_000u32.to_le_bytes());
    bad_wid[12..14].copy_from_slice(&1152u16.to_le_bytes());
    bad_wid[16..18].copy_from_slice(&12u16.to_le_bytes());
    bad_wid[18..20].copy_from_slice(&9u16.to_le_bytes());
    assert_audio_unreadable_video_ok(&bad_wid, "wID=9");
}

/// Point 2 (OpenDML) : un AVI suivi d'un second segment RIFF `AVIX` est refuse avec UnsupportedFormat.
#[test]
fn f6b1_given_opendml_avix_avi_when_probed_then_unsupported_format() {
    let mut bytes = build_avi(640, 360, 30, 60, b"H264", true);
    let avix_body = make_list(b"movi", &[]);
    let mut avix_payload = b"AVIX".to_vec();
    avix_payload.extend_from_slice(&avix_body);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(avix_payload.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&avix_payload);

    let err = probe(&mut Cursor::new(&bytes)).expect_err("OpenDML AVIX doit etre refuse");
    assert_eq!(err.code(), ErrorCode::UnsupportedFormat, "{err:?}");
}

/// Point 7 : numerotation unifiee des `strl` (piste 0 `00wb`, piste 2 `02wb`, et `strl` sans `strh`).
#[test]
fn f6b1_given_audio_slots_and_strl_without_strh_when_probed_then_track_id_matches_slot() {
    let make_avi = |slots: &[Option<&[u8; 4]>]| -> Vec<u8> {
        let mut avih = [0u8; 56];
        avih[24..28].copy_from_slice(&(slots.len() as u32).to_le_bytes());
        let mut hdrl_body = Vec::new();
        push_chunk(&mut hdrl_body, b"avih", &avih);
        for slot in slots {
            match slot {
                None => {
                    let mut empty = Vec::new();
                    push_chunk(&mut empty, b"JUNK", &[0u8; 8]);
                    hdrl_body.extend_from_slice(&make_list(b"strl", &empty));
                }
                Some(b"auds") => {
                    let mut strh = [0u8; 56];
                    strh[0..4].copy_from_slice(b"auds");
                    strh[20..24].copy_from_slice(&1152u32.to_le_bytes());
                    strh[24..28].copy_from_slice(&48_000u32.to_le_bytes());
                    let mut strf = [0u8; 30];
                    strf[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
                    strf[2..4].copy_from_slice(&2u16.to_le_bytes());
                    strf[4..8].copy_from_slice(&48_000u32.to_le_bytes());
                    strf[12..14].copy_from_slice(&1152u16.to_le_bytes());
                    strf[16..18].copy_from_slice(&12u16.to_le_bytes());
                    strf[18..20].copy_from_slice(&1u16.to_le_bytes());
                    let mut body = Vec::new();
                    push_chunk(&mut body, b"strh", &strh);
                    push_chunk(&mut body, b"strf", &strf);
                    hdrl_body.extend_from_slice(&make_list(b"strl", &body));
                }
                Some(fcc) => {
                    let mut strh = [0u8; 56];
                    strh[0..4].copy_from_slice(*fcc);
                    let mut body = Vec::new();
                    push_chunk(&mut body, b"strh", &strh);
                    hdrl_body.extend_from_slice(&make_list(b"strl", &body));
                }
            }
        }
        let mut payload = b"AVI ".to_vec();
        payload.extend_from_slice(&make_list(b"hdrl", &hdrl_body));
        payload.extend_from_slice(&make_list(b"movi", &[]));
        let mut file = b"RIFF".to_vec();
        file.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        file.extend_from_slice(&payload);
        file
    };

    // Audio en piste 0 (`00wb`) -> track_id == 1.
    let info0 = probe(&mut Cursor::new(make_avi(&[Some(b"auds")]))).expect("sonde 00wb");
    assert_eq!(info0.tracks.len(), 1);
    assert_eq!(info0.tracks[0].track_id, 1);

    // Audio en piste 2 (`02wb`) -> track_id == 3.
    let info2 = probe(&mut Cursor::new(make_avi(&[Some(b"vids"), Some(b"txts"), Some(b"auds")]))).expect("sonde 02wb");
    assert_eq!(info2.tracks.len(), 3);
    assert_eq!(info2.tracks[2].track_id, 3);

    // strl #0 sans strh + audio en strl #1 (`01wb`) -> track_id == 2 (aligne sur AviAudioReader).
    let info_skip = probe(&mut Cursor::new(make_avi(&[None, Some(b"auds")]))).expect("sonde apres strl sans strh");
    assert_eq!(info_skip.tracks.len(), 1);
    assert_eq!(info_skip.tracks[0].track_id, 2);
}

/// Astra #2 : un defaut limite a une piste son (cbSize invalide, dwStart != 0, frequence/canaux invalides,
/// nBlockAlign == 0, wID invalide) ne refuse que cette piste (Codec::Unknown, 0, 0) : l'image et les autres
/// pistes audio restent lisibles.
#[test]
fn f6b1_given_refused_audio_track_when_probed_then_video_and_other_audio_remain_readable() {
    let make_valid_mp3_strf = || {
        let mut s = [0u8; 30];
        s[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
        s[2..4].copy_from_slice(&2u16.to_le_bytes());
        s[4..8].copy_from_slice(&48_000u32.to_le_bytes());
        s[12..14].copy_from_slice(&1152u16.to_le_bytes());
        s[16..18].copy_from_slice(&12u16.to_le_bytes());
        s
    };

    let build_video_and_audios = |audios: &[(u32, Vec<u8>)]| -> Vec<u8> {
        let mut avih = [0u8; 56];
        avih[0..4].copy_from_slice(&33_333u32.to_le_bytes());
        avih[16..20].copy_from_slice(&30u32.to_le_bytes());
        avih[24..28].copy_from_slice(&((1 + audios.len()) as u32).to_le_bytes());
        avih[32..36].copy_from_slice(&640u32.to_le_bytes());
        avih[36..40].copy_from_slice(&360u32.to_le_bytes());

        let mut vid_strh = [0u8; 56];
        vid_strh[0..4].copy_from_slice(b"vids");
        vid_strh[4..8].copy_from_slice(b"H264");
        vid_strh[20..24].copy_from_slice(&1u32.to_le_bytes());
        vid_strh[24..28].copy_from_slice(&30u32.to_le_bytes());
        vid_strh[32..36].copy_from_slice(&30u32.to_le_bytes());
        let mut vid_strf = [0u8; 40];
        vid_strf[0..4].copy_from_slice(&40u32.to_le_bytes());
        vid_strf[4..8].copy_from_slice(&640i32.to_le_bytes());
        vid_strf[8..12].copy_from_slice(&360i32.to_le_bytes());
        vid_strf[16..20].copy_from_slice(b"H264");
        let mut vid_body = Vec::new();
        push_chunk(&mut vid_body, b"strh", &vid_strh);
        push_chunk(&mut vid_body, b"strf", &vid_strf);

        let mut hdrl_body = Vec::new();
        push_chunk(&mut hdrl_body, b"avih", &avih);
        hdrl_body.extend_from_slice(&make_list(b"strl", &vid_body));
        for (dw_start, strf) in audios {
            let mut aud_strh = [0u8; 56];
            aud_strh[0..4].copy_from_slice(b"auds");
            aud_strh[20..24].copy_from_slice(&1152u32.to_le_bytes());
            aud_strh[24..28].copy_from_slice(&48_000u32.to_le_bytes());
            aud_strh[28..32].copy_from_slice(&dw_start.to_le_bytes());
            let mut aud_body = Vec::new();
            push_chunk(&mut aud_body, b"strh", &aud_strh);
            push_chunk(&mut aud_body, b"strf", strf);
            hdrl_body.extend_from_slice(&make_list(b"strl", &aud_body));
        }

        let mut payload = b"AVI ".to_vec();
        payload.extend_from_slice(&make_list(b"hdrl", &hdrl_body));
        payload.extend_from_slice(&make_list(b"movi", &[]));
        let mut file = b"RIFF".to_vec();
        file.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        file.extend_from_slice(&payload);
        file
    };

    // (a) AVI avec une piste son refusee (dwStart != 0, cbSize=4, 6 canaux, 0 Hz) et image H.264 valide.
    let mut bad_cb = make_valid_mp3_strf();
    bad_cb[16..18].copy_from_slice(&4u16.to_le_bytes());
    let mut bad_ch = make_valid_mp3_strf();
    bad_ch[2..4].copy_from_slice(&6u16.to_le_bytes());
    let mut bad_sr = make_valid_mp3_strf();
    bad_sr[4..8].copy_from_slice(&0u32.to_le_bytes());

    for (dw_start, strf) in
        [(5u32, make_valid_mp3_strf().to_vec()), (0, bad_cb.to_vec()), (0, bad_ch.to_vec()), (0, bad_sr.to_vec())]
    {
        let bytes = build_video_and_audios(&[(dw_start, strf)]);
        let info = probe(&mut Cursor::new(&bytes)).expect("la video doit rester lisible malgre une piste son refusee");
        let vid = info.video.expect("video presente");
        assert_eq!((vid.width, vid.height, vid.codec), (640, 360, Codec::H264));
        assert_eq!(info.tracks.len(), 2);
        assert_eq!(info.tracks[1].kind, TrackKind::Audio);
        assert_eq!(info.tracks[1].codec, Codec::Unknown);
        assert_eq!(info.tracks[1].channels, 0);
        assert_eq!(info.tracks[1].sample_rate, 0);
    }

    // (b) AVI avec deux pistes audio dont une seule refusee -> la seconde reste lisible (Codec::Mp3).
    let bytes = build_video_and_audios(&[(5, make_valid_mp3_strf().to_vec()), (0, make_valid_mp3_strf().to_vec())]);
    let info = probe(&mut Cursor::new(&bytes)).expect("piste 2 valide malgre piste 1 refusee");
    assert_eq!(info.tracks.len(), 3);
    assert_eq!(info.tracks[1].codec, Codec::Unknown);
    assert_eq!(info.tracks[1].track_id, 2);
    assert_eq!(info.tracks[2].codec, Codec::Mp3);
    assert_eq!(info.tracks[2].channels, 2);
    assert_eq!(info.tracks[2].sample_rate, 48_000);
    assert_eq!(info.tracks[2].track_id, 3);
}

/// Astra #3 : `cbSize >= 12` (excedent ignore apres controle longueur `strf`) et `cbSize == 0` acceptes.
#[test]
fn f6b1_given_cbsize_ge_12_and_cbsize_0_when_probed_then_mp3_accepted() {
    let mut strf_gt12 = [0u8; 36];
    strf_gt12[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
    strf_gt12[2..4].copy_from_slice(&2u16.to_le_bytes());
    strf_gt12[4..8].copy_from_slice(&48_000u32.to_le_bytes());
    strf_gt12[12..14].copy_from_slice(&1152u16.to_le_bytes());
    strf_gt12[16..18].copy_from_slice(&18u16.to_le_bytes());
    strf_gt12[18..20].copy_from_slice(&1u16.to_le_bytes());
    strf_gt12[30..36].copy_from_slice(b"ZZ-EXT");

    let info = probe(&mut Cursor::new(build_avi_with_audio_strf(&strf_gt12))).expect("cbSize=18 accepte");
    assert_eq!(info.tracks[1].codec, Codec::Mp3);
    assert_eq!(info.tracks[1].channels, 2);
    assert_eq!(info.tracks[1].sample_rate, 48_000);

    let mut strf_0 = [0u8; 18];
    strf_0[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
    strf_0[2..4].copy_from_slice(&2u16.to_le_bytes());
    strf_0[4..8].copy_from_slice(&48_000u32.to_le_bytes());
    strf_0[12..14].copy_from_slice(&1152u16.to_le_bytes());
    strf_0[16..18].copy_from_slice(&0u16.to_le_bytes());
    let info0 = probe(&mut Cursor::new(build_avi_with_audio_strf(&strf_0))).expect("cbSize=0 tolere");
    assert_eq!(info0.tracks[1].codec, Codec::Mp3);
}

fn build_avi_with_handler_and_strf(handler_fourcc: &[u8; 4], strf_fourcc: &[u8; 4]) -> Vec<u8> {
    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&40_000u32.to_le_bytes());
    avih[16..20].copy_from_slice(&25u32.to_le_bytes());
    avih[24..28].copy_from_slice(&1u32.to_le_bytes());
    avih[32..36].copy_from_slice(&640u32.to_le_bytes());
    avih[36..40].copy_from_slice(&360u32.to_le_bytes());

    let mut strh = [0u8; 56];
    strh[0..4].copy_from_slice(b"vids");
    strh[4..8].copy_from_slice(handler_fourcc);
    strh[20..24].copy_from_slice(&1u32.to_le_bytes());
    strh[24..28].copy_from_slice(&25u32.to_le_bytes());
    strh[32..36].copy_from_slice(&25u32.to_le_bytes());

    let mut strf = [0u8; 40];
    strf[0..4].copy_from_slice(&40u32.to_le_bytes());
    strf[4..8].copy_from_slice(&640i32.to_le_bytes());
    strf[8..12].copy_from_slice(&360i32.to_le_bytes());
    strf[12..14].copy_from_slice(&1u16.to_le_bytes());
    strf[14..16].copy_from_slice(&24u16.to_le_bytes());
    strf[16..20].copy_from_slice(strf_fourcc);

    let mut strl_body = Vec::new();
    push_chunk(&mut strl_body, b"strh", &strh);
    push_chunk(&mut strl_body, b"strf", &strf);

    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&make_list(b"strl", &strl_body));

    let mut riff_payload = b"AVI ".to_vec();
    riff_payload.extend_from_slice(&make_list(b"hdrl", &hdrl_body));
    riff_payload.extend_from_slice(&make_list(b"movi", &[]));

    let mut file = b"RIFF".to_vec();
    file.extend_from_slice(&(riff_payload.len() as u32).to_le_bytes());
    file.extend_from_slice(&riff_payload);
    file
}

/// F.6b.4 : un AVI avec `strf` = `DIV3`, `MP43` ou `MPG4` et `fccHandler` = `XVID` ne doit jamais
/// se replier sur le handler `XVID` : il reste refuse (`Codec::Unknown`).
#[test]
fn f6b4_given_refused_strf_and_xvid_handler_when_probed_then_does_not_fallback_to_handler() {
    for refused in [b"DIV3", b"MP43", b"MPG4"] {
        let bytes = build_avi_with_handler_and_strf(b"XVID", refused);
        let info = probe(&mut Cursor::new(&bytes)).expect("sonde AVI avec strf refuse");
        assert_eq!(info.container, Container::Avi);
        let video = info.video.expect("piste video presente");
        assert_eq!(
            video.codec,
            Codec::Unknown,
            "strf {:?} avec fccHandler XVID ne doit pas se replier sur Mpeg4Part2",
            refused
        );
    }
}
