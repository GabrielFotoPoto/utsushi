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

/// CF6-4 : un AVI DivX / Xvid (MPEG-4 Part 2) n'est jamais classe comme H.264 (Codec::Unknown -> refuse par map).
#[test]
fn cf6_4_given_a_divx_or_xvid_avi_when_probed_then_codec_is_unknown() {
    for fourcc in [b"DIVX", b"DX50", b"XVID", b"MP4V", b"xvid"] {
        let bytes = build_avi(640, 360, 25, 50, fourcc, false);
        let info = probe(&mut Cursor::new(&bytes)).expect("sonde AVI DivX");
        assert_eq!(info.container, Container::Avi);
        let video = info.video.expect("piste video presente");
        assert_eq!(video.codec, Codec::Unknown, "fourcc {:?} doit etre refuse (Unknown)", fourcc);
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
