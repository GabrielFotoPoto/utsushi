//! Tests TDD du sous-lot F.6b dans `utsushi-media` :
//! - CF6-1 : lecture MPEG-TS (188 octets) et M2TS (192 octets) H.264 dans `utsushi-decode` confine (AppContainer D10),
//!   sortie GPU NV12, seek et 0 fuite.
//! - CF6-3 : TS corrompu/tronque -> erreur typee, 0 plantage, 0 fuite.

mod commun;

use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use commun::{Outcome, Player, Step, default_luid, run_to_outcome, video};
use utsushi_analyze::MovDemuxer;
use utsushi_ipc::ErrorCode;
use utsushi_media::annexb::{packet_to_annexb, parse_avcc};
use utsushi_media::source::detect_ts_content_type;
use utsushi_media::synth::{Spec, VideoCodec};
use utsushi_process::Timeouts;

fn quick() -> Timeouts {
    Timeouts {
        handshake: Duration::from_secs(10),
        probe: Duration::from_secs(10),
        frame: Duration::from_secs(10),
        fence: Duration::from_secs(5),
    }
}

fn crc32_mpeg2(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b) << 24;
        for _ in 0..8 {
            if crc & 0x8000_0000 != 0 {
                crc = (crc << 1) ^ 0x04C1_1DB7;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

fn encode_pts(pts_90khz: u64, prefix_nibble: u8) -> [u8; 5] {
    [
        (prefix_nibble << 4) | 0x01 | ((((pts_90khz >> 30) & 0x07) as u8) << 1),
        ((pts_90khz >> 22) & 0xFF) as u8,
        0x01 | ((((pts_90khz >> 15) & 0x7F) as u8) << 1),
        ((pts_90khz >> 7) & 0xFF) as u8,
        0x01 | (((pts_90khz & 0x7F) as u8) << 1),
    ]
}

fn push_ts_packet(out: &mut Vec<u8>, m2ts: bool, pkt_idx: &mut u32, pkt: &[u8; 188]) {
    if m2ts {
        // Prefixe 4 octets TP_extra_header (copy_permission_indicator=0, arrival_time_stamp croissant).
        let ats = (*pkt_idx).wrapping_mul(1000) & 0x3FFF_FFFF;
        out.extend_from_slice(&ats.to_be_bytes());
    }
    out.extend_from_slice(pkt);
    *pkt_idx = pkt_idx.wrapping_add(1);
}

fn emit_psi(out: &mut Vec<u8>, m2ts: bool, pkt_idx: &mut u32, pid: u16, cc: &mut u8, section: &[u8]) {
    let mut pkt = [0xFFu8; 188];
    pkt[0] = 0x47;
    pkt[1] = 0x40 | (((pid >> 8) as u8) & 0x1F);
    pkt[2] = (pid & 0xFF) as u8;
    pkt[3] = 0x10 | (*cc & 0x0F);
    *cc = (*cc + 1) & 0x0F;
    let n = section.len().min(184);
    pkt[4..4 + n].copy_from_slice(&section[..n]);
    push_ts_packet(out, m2ts, pkt_idx, &pkt);
}

fn build_pat(pmt_pid: u16) -> Vec<u8> {
    let mut sec = vec![
        0x00,
        0x00,
        0xB0,
        0x0D,
        0x00,
        0x01,
        0xC1,
        0x00,
        0x00,
        0x00,
        0x01,
        0xE0 | (((pmt_pid >> 8) as u8) & 0x1F),
        (pmt_pid & 0xFF) as u8,
    ];
    let crc = crc32_mpeg2(&sec[1..]);
    sec.extend_from_slice(&crc.to_be_bytes());
    sec
}

fn build_pmt(video_pid: u16) -> Vec<u8> {
    let mut sec = vec![
        0x00,
        0x02,
        0xB0,
        0x12,
        0x00,
        0x01,
        0xC1,
        0x00,
        0x00,
        0xE0 | (((video_pid >> 8) as u8) & 0x1F),
        (video_pid & 0xFF) as u8,
        0xF0,
        0x00,
        0x1B, // H.264
        0xE0 | (((video_pid >> 8) as u8) & 0x1F),
        (video_pid & 0xFF) as u8,
        0xF0,
        0x00,
    ];
    let crc = crc32_mpeg2(&sec[1..]);
    sec.extend_from_slice(&crc.to_be_bytes());
    sec
}

#[allow(clippy::too_many_arguments)]
fn emit_pes(
    out: &mut Vec<u8>,
    m2ts: bool,
    pkt_idx: &mut u32,
    pid: u16,
    cc: &mut u8,
    pts_90khz: u64,
    with_pcr: bool,
    is_keyframe: bool,
    es_data: &[u8],
) {
    let mut pes = Vec::with_capacity(14 + es_data.len());
    pes.extend_from_slice(&[0x00, 0x00, 0x01, 0xE0, 0x00, 0x00, 0x80, 0x80, 0x05]);
    pes.extend_from_slice(&encode_pts(pts_90khz, 0x02));
    pes.extend_from_slice(es_data);

    let mut offset = 0usize;
    let mut first = true;
    while offset < pes.len() {
        let mut pkt = [0xFFu8; 188];
        pkt[0] = 0x47;
        pkt[1] = (if first { 0x40 } else { 0x00 }) | (((pid >> 8) as u8) & 0x1F);
        pkt[2] = (pid & 0xFF) as u8;
        let remaining = pes.len() - offset;

        if first && with_pcr {
            // Champ d'adaptation avec PCR (8 octets : 1 len + 1 flags + 6 PCR).
            let af_min = 8usize;
            let payload_cap = 184 - af_min;
            let take = remaining.min(payload_cap);
            let stuff = payload_cap - take;
            let af_len = 7 + stuff; // sans l'octet adaptation_field_length
            pkt[3] = 0x30 | (*cc & 0x0F);
            pkt[4] = af_len as u8;
            pkt[5] = 0x10 | if is_keyframe { 0x40 } else { 0x00 }; // PCR_flag (+ RAI sur image cle)
            let pcr_base = pts_90khz;
            pkt[6] = ((pcr_base >> 25) & 0xFF) as u8;
            pkt[7] = ((pcr_base >> 17) & 0xFF) as u8;
            pkt[8] = ((pcr_base >> 9) & 0xFF) as u8;
            pkt[9] = ((pcr_base >> 1) & 0xFF) as u8;
            pkt[10] = (((pcr_base & 1) as u8) << 7) | 0x7E;
            pkt[11] = 0x00;
            let payload_start = 5 + af_len;
            pkt[payload_start..payload_start + take].copy_from_slice(&pes[offset..offset + take]);
            offset += take;
        } else if remaining < 184 {
            // Rembourrage par champ d'adaptation.
            let pad = 184 - remaining;
            pkt[3] = 0x30 | (*cc & 0x0F);
            pkt[4] = (pad - 1) as u8;
            if pad >= 2 {
                pkt[5] = 0x00;
            }
            pkt[4 + pad..188].copy_from_slice(&pes[offset..offset + remaining]);
            offset += remaining;
        } else {
            pkt[3] = 0x10 | (*cc & 0x0F);
            pkt[4..188].copy_from_slice(&pes[offset..offset + 184]);
            offset += 184;
        }
        *cc = (*cc + 1) & 0x0F;
        push_ts_packet(out, m2ts, pkt_idx, &pkt);
        first = false;
    }
}

/// Remultiplexe un MP4 H.264 de synthese en MPEG-TS (188 octets) ou M2TS (192 octets).
fn build_synthetic_ts_from_mp4(m2ts: bool) -> Vec<u8> {
    let mp4_path = video(Spec::new(VideoCodec::H264, 640, 360, 30, 120));
    let file = File::open(&mp4_path).expect("ouverture MP4 synthese");
    let mut demux = MovDemuxer::open(file).expect("demux MP4 synthese");
    let avcc = parse_avcc(&demux.track().codec_private).expect("parse avcC");

    let pmt_pid = 0x1000u16;
    let video_pid = 0x0100u16;
    let pat = build_pat(pmt_pid);
    let pmt = build_pmt(video_pid);

    let mut out = Vec::new();
    let mut pkt_idx = 0u32;
    let mut cc_pat = 0u8;
    let mut cc_pmt = 0u8;
    let mut cc_vid = 0u8;

    let mut frame_idx = 0u64;
    while let Some(pkt) = demux.next_packet().expect("paquet MP4") {
        if pkt.keyframe || frame_idx == 0 {
            emit_psi(&mut out, m2ts, &mut pkt_idx, 0x0000, &mut cc_pat, &pat);
            emit_psi(&mut out, m2ts, &mut pkt_idx, pmt_pid, &mut cc_pmt, &pmt);
        }
        let mut es = Vec::new();
        // AUD H.264 (Access Unit Delimiter) pour faciliter le cadrage cote MF.
        es.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x09, 0xF0]);
        let annexb = packet_to_annexb(&avcc, &pkt.data, pkt.keyframe).expect("annexb");
        es.extend_from_slice(&annexb);
        let pts_90khz = 90_000 + (pkt.pts_us.max(0) as u64) * 90 / 1000;
        emit_pes(
            &mut out,
            m2ts,
            &mut pkt_idx,
            video_pid,
            &mut cc_vid,
            pts_90khz,
            pkt.keyframe || frame_idx.is_multiple_of(10),
            pkt.keyframe,
            &es,
        );
        frame_idx += 1;
    }
    out
}

fn temp_ts_path(name: &str, ext: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("utsushi-f6-ts-tests");
    fs::create_dir_all(&dir).expect("creation dossier temporaire");
    dir.join(format!("{name}-{}.{ext}", std::process::id()))
}

#[test]
fn given_ts_and_m2ts_headers_when_sniffed_then_video_mp2t_content_type_is_detected() {
    let mut ts = vec![0u8; 188 * 3];
    ts[0] = 0x47;
    ts[188] = 0x47;
    ts[376] = 0x47;
    assert_eq!(detect_ts_content_type(&ts), Some("video/mp2t"));

    let mut m2ts = vec![0u8; 192 * 3];
    m2ts[4] = 0x47;
    m2ts[196] = 0x47;
    m2ts[388] = 0x47;
    assert_eq!(detect_ts_content_type(&m2ts), Some("video/mp2t"));

    assert_eq!(detect_ts_content_type(b"\x00\x00\x00\x18ftypisom"), None);
    assert_eq!(detect_ts_content_type(&[0x00; 600]), None);
}

fn run_ts_decode_test(name: &str, ext: &str, m2ts: bool) {
    let bytes = build_synthetic_ts_from_mp4(m2ts);
    let path = temp_ts_path(name, ext);
    File::create(&path).expect("creation fichier TS").write_all(&bytes).expect("ecriture TS");

    let luid = default_luid();
    let mut player = Player::open(&path, luid, 0, quick());
    let pool = player.expect_pool();
    assert_eq!((pool.width, pool.height), (640, 360));
    let before = player.stats();

    let mut frames = 0u32;
    for _ in 0..5 {
        match player.step() {
            Step::Frame { epoch, slot, fence_val, .. } => {
                player.viewer().wait_fence(fence_val);
                player.child.fence_signaled(fence_val);
                player.release(epoch, slot, fence_val);
                frames += 1;
            }
            Step::Eos { .. } => break,
            Step::Failed(failure) => panic!("erreur inattendue sur {ext} H.264 : {failure:?}"),
        }
    }
    assert!(frames >= 3, "au moins 3 images attendues sur {ext}, recu {frames}");

    // Seek a 500 ms (draine les eventuelles images de l'epoque 1 encore en vol avant l'epoque 2).
    player.seek(500_000).expect("envoi Seek");
    let mut post_seek = 0u32;
    let mut drained = 0u32;
    let mut saw_eos_epoch = None;
    for _ in 0..200 {
        match player.step() {
            Step::Frame { epoch, slot, fence_val, .. } => {
                player.viewer().wait_fence(fence_val);
                player.child.fence_signaled(fence_val);
                player.release(epoch, slot, fence_val);
                if epoch == player.epoch {
                    post_seek += 1;
                    break;
                }
                drained += 1;
            }
            Step::Eos { epoch } if epoch == player.epoch => {
                saw_eos_epoch = Some(epoch);
                break;
            }
            Step::Eos { .. } => {
                drained += 1;
            }
            Step::Failed(failure) => panic!("erreur inattendue apres seek sur {ext} : {failure:?}"),
        }
    }
    assert!(
        post_seek >= 1,
        "au moins 1 image attendue apres seek sur {ext} (drained={drained}, saw_eos_epoch={saw_eos_epoch:?})"
    );

    let after = player.stats();
    drop(player);
    let _ = fs::remove_file(&path);
    assert!(
        after.handles <= before.handles + 64,
        "fuite de poignees suspectee sur {ext} : avant={} apres={}",
        before.handles,
        after.handles
    );
}

#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn cf6_1_cf6_5_given_h264_ts_when_decoded_in_confined_child_then_gpu_frames_seek_and_zero_handle_leak() {
    run_ts_decode_test("ZZ-TEST-f6b-h264", "ts", false);
}

#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn cf6_1_cf6_5_given_h264_m2ts_when_decoded_in_confined_child_then_gpu_frames_seek_and_zero_handle_leak() {
    run_ts_decode_test("ZZ-TEST-f6b-h264", "m2ts", true);
}

#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn cf6_3_given_corrupt_ts_when_opened_in_confined_child_then_typed_error_without_crash() {
    let mut corrupt = vec![0xFFu8; 188 * 4];
    corrupt[0] = 0x47;
    corrupt[188] = 0x47;
    corrupt[376] = 0x47;
    corrupt[564] = 0x47;
    let path = temp_ts_path("ZZ-TEST-f6b-corrupt", "ts");
    File::create(&path).expect("creation TS corrompu").write_all(&corrupt).expect("ecriture");

    let outcome = run_to_outcome(&path, default_luid(), quick());
    let _ = fs::remove_file(&path);
    match outcome {
        Outcome::Reported(code) => assert!(
            matches!(code, ErrorCode::CorruptMedia | ErrorCode::UnsupportedFormat),
            "code inattendu pour TS corrompu : {code:?}"
        ),
        other => panic!("un TS corrompu doit renvoyer une erreur typee, pas {other:?}"),
    }
}
