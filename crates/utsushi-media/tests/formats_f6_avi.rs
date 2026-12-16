//! Tests TDD du sous-lot F.6a dans `utsushi-media` :
//! - CF6-1 : lecture AVI H.264 dans `utsushi-decode` confine (AppContainer D10), sortie GPU NV12, seek et 0 fuite.
//! - CF6-3 : AVI corrompu/tronque -> erreur typee, 0 plantage, 0 fuite.
//! - CF6-4 : AVI DivX/Xvid (MPEG-4 Part 2) -> `UnsupportedFormat`, sans MFT tierce ni DirectShow.
//! - CF6-5 : liste blanche MFT sur `IMFSourceReader`.

mod commun;

use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use commun::{Outcome, Player, ProcessStats, Step, default_luid, run_to_outcome, video};
use utsushi_analyze::MovDemuxer;
use utsushi_ipc::{Codec, ErrorCode};
use utsushi_media::annexb::{packet_to_annexb, parse_avcc};
use utsushi_media::mft::{
    ALLOWED_H264_MFT, ALLOWED_H264_MFT_CLSID, ALLOWED_HEVC_MFT, ALLOWED_HEVC_MFT_CLSID, MftDescriptor, MftIdentity,
    verify_pre_activation_descriptors,
};
use utsushi_media::source::{fourcc_guid, is_allowed_source_decoder_mft, is_excluded_video_subtype};
use utsushi_media::synth::{Spec, VideoCodec};
use utsushi_process::Timeouts;
use windows::core::GUID;

fn quick() -> Timeouts {
    Timeouts {
        handshake: Duration::from_secs(10),
        probe: Duration::from_secs(10),
        frame: Duration::from_secs(10),
        fence: Duration::from_secs(5),
    }
}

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

/// Construit un conteneur RIFF/AVI minimal valide avec index `idx1` a partir de paquets video bruts.
fn mux_avi(width: u32, height: u32, fps: u32, fourcc: &[u8; 4], frames: &[(Vec<u8>, bool)]) -> Vec<u8> {
    let us_per_frame = 1_000_000 / fps;
    let total_frames = frames.len() as u32;

    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&us_per_frame.to_le_bytes());
    avih[12..16].copy_from_slice(&0x0000_0010u32.to_le_bytes()); // AVIF_HASINDEX
    avih[16..20].copy_from_slice(&total_frames.to_le_bytes());
    avih[24..28].copy_from_slice(&1u32.to_le_bytes()); // 1 stream
    avih[32..36].copy_from_slice(&width.to_le_bytes());
    avih[36..40].copy_from_slice(&height.to_le_bytes());

    let mut strh = [0u8; 56];
    strh[0..4].copy_from_slice(b"vids");
    strh[4..8].copy_from_slice(fourcc);
    strh[20..24].copy_from_slice(&1u32.to_le_bytes()); // scale
    strh[24..28].copy_from_slice(&fps.to_le_bytes()); // rate
    strh[32..36].copy_from_slice(&total_frames.to_le_bytes());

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

    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&make_list(b"strl", &strl_body));
    let hdrl = make_list(b"hdrl", &hdrl_body);

    let mut movi_body = Vec::new();
    let mut idx1_body = Vec::new();
    for (data, is_keyframe) in frames {
        // Offset relatif au debut de la charge `movi` (4 octets "movi" inclus).
        let rel_offset = (4 + movi_body.len()) as u32;
        push_chunk(&mut movi_body, b"00dc", data);
        idx1_body.extend_from_slice(b"00dc");
        let flags: u32 = if *is_keyframe { 0x0000_0010 } else { 0 };
        idx1_body.extend_from_slice(&flags.to_le_bytes());
        idx1_body.extend_from_slice(&rel_offset.to_le_bytes());
        idx1_body.extend_from_slice(&(data.len() as u32).to_le_bytes());
    }
    let movi = make_list(b"movi", &movi_body);

    let mut riff_payload = Vec::new();
    riff_payload.extend_from_slice(b"AVI ");
    riff_payload.extend_from_slice(&hdrl);
    riff_payload.extend_from_slice(&movi);
    push_chunk(&mut riff_payload, b"idx1", &idx1_body);

    let mut file = Vec::new();
    file.extend_from_slice(b"RIFF");
    file.extend_from_slice(&(riff_payload.len() as u32).to_le_bytes());
    file.extend_from_slice(&riff_payload);
    file
}

fn temp_avi_path(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("utsushi-f6-avi-tests");
    fs::create_dir_all(&dir).expect("creation dossier temporaire");
    dir.join(format!("{name}-{}.avi", std::process::id()))
}

// --- Tests CI (sans GPU) : CF6-4 et CF6-5 ---------------------------------------------------------

#[test]
fn cf6_4_given_excluded_mpeg4_part2_fourccs_when_checked_then_refused() {
    for fourcc in [b"DIVX", b"divx", b"DX50", b"XVID", b"xvid", b"MP4V", b"FMP4", b"3IV2", b"MP43"] {
        let guid = fourcc_guid(*fourcc);
        assert!(is_excluded_video_subtype(&guid), "FourCC {:?} doit etre refuse", fourcc);
    }
    for allowed in [b"H264", b"AVC1", b"HEVC", b"NV12"] {
        let guid = fourcc_guid(*allowed);
        assert!(!is_excluded_video_subtype(&guid), "FourCC {:?} ne doit pas etre exclu", allowed);
    }
}

#[test]
fn cf6_5_given_mft_whitelist_when_checked_then_only_microsoft_mfts_allowed() {
    let ms_h264_dll = std::path::Path::new(r"C:\Windows\System32\msmpeg2vdec.dll");
    let rogue_dll = std::path::Path::new(r"C:\Users\Public\LAVVideo.ax");
    let evil_suffix_sys32 = std::path::Path::new(r"C:\evil\windows\system32\msmpeg2vdec.dll");
    let evil_suffix_apps = std::path::Path::new(
        r"C:\evil\program files\windowsapps\microsoft.hevcvideoextension_2.5.25.0_x64__8wekyb3d8bbwe\x64\hevcdecoder_store.dll",
    );
    let traversal_sys32 = std::path::Path::new(r"C:\Windows\System32\..\evil\msmpeg2vdec.dll");
    let spoofed_apps_dll = std::path::Path::new(
        r"C:\Program Files\WindowsApps\Evil.HEVCVideoExtension_1.0.0.0_x64__0000000000000\evil.dll",
    );

    assert!(is_allowed_source_decoder_mft(ALLOWED_H264_MFT, Some(ALLOWED_H264_MFT_CLSID), Some(ms_h264_dll)));
    assert!(is_allowed_source_decoder_mft("", None, Some(ms_h264_dll)));

    // MFT tierces, chemins malveillants par suffixe/traversee, ou chemin None (fail-closed, menace 6)
    let rogue_clsid = GUID::from_u128(0x11111111_2222_3333_4444_555555555555);
    assert!(!is_allowed_source_decoder_mft("LAV Video Decoder", None, Some(rogue_dll)));
    assert!(!is_allowed_source_decoder_mft(ALLOWED_H264_MFT, None, Some(rogue_dll)));
    assert!(!is_allowed_source_decoder_mft(ALLOWED_H264_MFT, Some(ALLOWED_H264_MFT_CLSID), Some(evil_suffix_sys32)));
    assert!(!is_allowed_source_decoder_mft(ALLOWED_HEVC_MFT, Some(ALLOWED_HEVC_MFT_CLSID), Some(evil_suffix_apps)));
    assert!(!is_allowed_source_decoder_mft(ALLOWED_H264_MFT, Some(ALLOWED_H264_MFT_CLSID), Some(traversal_sys32)));
    assert!(!is_allowed_source_decoder_mft("", None, Some(spoofed_apps_dll)));
    assert!(!is_allowed_source_decoder_mft(ALLOWED_H264_MFT, Some(ALLOWED_H264_MFT_CLSID), None));
    assert!(!is_allowed_source_decoder_mft(ALLOWED_HEVC_MFT, Some(ALLOWED_HEVC_MFT_CLSID), None));
    assert!(!is_allowed_source_decoder_mft("ffdshow Video Decoder", None, None));
    assert!(!is_allowed_source_decoder_mft("DivX Decoder Filter", None, None));
    assert!(!is_allowed_source_decoder_mft(ALLOWED_H264_MFT, Some(rogue_clsid), Some(ms_h264_dll)));
    assert!(!is_allowed_source_decoder_mft("", None, None));

    // Pre-verification avant activation (CF6-5) : si une MFT tierce est prioritaire (index 0) ou si
    // la liste est vide, on refuse avant tout `SetCurrentMediaType`.
    let ms_h264_desc = MftDescriptor {
        identity: MftIdentity { clsid: Some(ALLOWED_H264_MFT_CLSID), ..Default::default() },
        friendly_name: ALLOWED_H264_MFT.to_string(),
    };
    let rogue_desc = MftDescriptor {
        identity: MftIdentity { clsid: Some(rogue_clsid), ..Default::default() },
        friendly_name: "LAV Video Decoder".to_string(),
    };
    assert!(verify_pre_activation_descriptors(Codec::H264, std::slice::from_ref(&ms_h264_desc)).is_ok());
    assert_eq!(
        verify_pre_activation_descriptors(Codec::H264, &[rogue_desc, ms_h264_desc]).unwrap_err().code,
        ErrorCode::UnsupportedFormat
    );
    assert_eq!(verify_pre_activation_descriptors(Codec::H264, &[]).unwrap_err().code, ErrorCode::UnsupportedFormat);
    assert_eq!(
        verify_pre_activation_descriptors(Codec::Hevc, &[]).unwrap_err().code,
        ErrorCode::SystemExtensionMissing
    );
}

// --- Tests locaux GPU (AppContainer D10) : CF6-1, CF6-3, CF6-4, CF6-5 -----------------------------

#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn cf6_1_cf6_5_given_h264_avi_when_decoded_in_confined_child_then_gpu_frames_seek_and_zero_handle_leak() {
    // 1. Generer un MP4 H.264 synthetique et remuxer ses paquets Annex B dans un vrai AVI.
    let spec = Spec::new(VideoCodec::H264, 320, 240, 30, 60);
    let mp4_path = video(spec);
    let mp4_file = File::open(&mp4_path).expect("ouverture mp4 de synthese");
    let mut demux = MovDemuxer::open(mp4_file).expect("demux mp4");
    let track = demux.track().clone();
    let config = parse_avcc(&track.codec_private).expect("parse avcC");
    let mut frames = Vec::new();
    while let Some(pkt) = demux.next_packet().expect("paquet mp4") {
        let annexb = packet_to_annexb(&config, &pkt.data, pkt.keyframe).expect("conversion avcC -> Annex B");
        frames.push((annexb, pkt.keyframe));
    }
    assert!(!frames.is_empty(), "au moins une image H.264 attendue");

    let avi_bytes = mux_avi(spec.width, spec.height, spec.fps, b"H264", &frames);
    let avi_path = temp_avi_path("ZZ-TEST-clip");
    fs::write(&avi_path, &avi_bytes).expect("ecriture ZZ-TEST-clip.avi");

    {
        let mut player = Player::open(&avi_path, default_luid(), 0, quick());
        let pool = player.expect_pool();
        assert_eq!((pool.width, pool.height), (spec.width, spec.height));
        assert_eq!(pool.handles.len(), 5);

        let mut count = 0usize;
        let mut last_pts = i64::MIN;
        loop {
            match player.step() {
                Step::Frame { epoch, slot, fence_val, pts_us } => {
                    assert!(pts_us >= last_pts, "PTS non monotone : {pts_us} < {last_pts}");
                    last_pts = pts_us;
                    count += 1;
                    player.release(epoch, slot, fence_val);
                }
                Step::Eos { .. } => break,
                other => panic!("lecture AVI interrompue : {other:?}"),
            }
        }
        assert!(count >= 30, "trop peu d'images decodees dans l'AVI : {count}");

        // Seek precis a 1 s + verification de stabilite des poignees dans le fils confine.
        let child_pid = player.child.pid();
        let mut handles_after_first_seek = 0u32;
        for (cycle, epoch_target) in (0..6u32).zip(2u32..) {
            let target_us = if cycle % 2 == 0 { 1_000_000 } else { 500_000 };
            player.seek(target_us).expect("seek AVI");
            let mut seek_pts = None;
            loop {
                match player.step() {
                    Step::Frame { epoch, slot, fence_val, pts_us } if epoch == epoch_target => {
                        seek_pts = Some(pts_us);
                        player.release(epoch, slot, fence_val);
                        break;
                    }
                    Step::Frame { epoch, slot, fence_val, .. } => player.release(epoch, slot, fence_val),
                    Step::Eos { epoch } if epoch == epoch_target => break,
                    Step::Eos { .. } => {}
                    other => panic!("seek AVI interrompu : {other:?}"),
                }
            }
            let pts = seek_pts.expect("image attendue apres Seek AVI");
            assert!(pts >= target_us, "PTS apres seek precis doit etre >= {target_us} : {pts}");
            if cycle == 0 {
                handles_after_first_seek = ProcessStats::of(child_pid).handles;
            }
        }
        let handles_after_seeks = ProcessStats::of(child_pid).handles;
        assert!(
            handles_after_seeks <= handles_after_first_seek + 4,
            "fuite de poignees dans utsushi-decode sur seeks AVI : debut={handles_after_first_seek}, fin={handles_after_seeks}"
        );
    }
    let _ = fs::remove_file(&avi_path);
}

#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn cf6_4_given_divx_avi_when_opened_in_confined_child_then_unsupported_format_without_crash() {
    let avi_bytes = mux_avi(320, 240, 25, b"DIVX", &[(vec![0u8; 64], true)]);
    let avi_path = temp_avi_path("ZZ-TEST-divx");
    fs::write(&avi_path, &avi_bytes).expect("ecriture ZZ-TEST-divx.avi");

    let outcome = run_to_outcome(&avi_path, default_luid(), quick());
    let _ = fs::remove_file(&avi_path);
    assert_eq!(outcome, Outcome::Reported(ErrorCode::UnsupportedFormat), "DivX doit renvoyer UnsupportedFormat");
}

#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn cf6_3_given_corrupt_avi_when_opened_in_confined_child_then_typed_error_without_crash() {
    let avi_path = temp_avi_path("ZZ-TEST-corrompu");
    let mut f = File::create(&avi_path).expect("creation ZZ-TEST-corrompu.avi");
    f.write_all(b"RIFF\xFF\x00\x00\x00AVI LIST\x80\x00\x00\x00hdrl").expect("ecriture");
    drop(f);

    let outcome = run_to_outcome(&avi_path, default_luid(), quick());
    let _ = fs::remove_file(&avi_path);
    assert_eq!(
        outcome,
        Outcome::Reported(ErrorCode::CorruptMedia),
        "AVI corrompu doit renvoyer CorruptMedia : {outcome:?}"
    );
}
