//! Tests TDD du sous-lot F.6b (sonde MPEG-TS / M2TS bornee dans `utsushi-analyze`).
//!
//! Couvre les criteres CF6-1 (identification TS/M2TS + PAT/PMT + H.264 + dimensions + duree),
//! CF6-3 (resynchronisation 0x47 bornee a 1 Mio, bruit > 1 Mio, flux corrompu/tronque en <= 100 ms).
//! Donnees fictives uniquement (`ZZ-TEST-*`), 0 `unsafe`.

use std::io::Cursor;
use std::time::Instant;

use utsushi_analyze::probe;
use utsushi_ipc::{Codec, Container, ErrorCode, PixelFormat, TrackKind};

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

struct BitWriter {
    bytes: Vec<u8>,
    cur: u8,
    bits: u8,
}

impl BitWriter {
    fn new() -> Self {
        Self { bytes: Vec::new(), cur: 0, bits: 0 }
    }

    fn push_bit(&mut self, bit: u8) {
        self.cur = (self.cur << 1) | (bit & 1);
        self.bits += 1;
        if self.bits == 8 {
            self.bytes.push(self.cur);
            self.cur = 0;
            self.bits = 0;
        }
    }

    fn push_bits(&mut self, val: u32, count: u8) {
        for i in (0..count).rev() {
            self.push_bit(((val >> i) & 1) as u8);
        }
    }

    fn push_ue(&mut self, val: u32) {
        let code_num = val + 1;
        let bit_len = 32 - code_num.leading_zeros();
        for _ in 0..(bit_len - 1) {
            self.push_bit(0);
        }
        self.push_bits(code_num, bit_len as u8);
    }

    fn finish(mut self) -> Vec<u8> {
        self.push_bit(1); // rbsp_stop_one_bit
        while self.bits != 0 {
            self.push_bit(0);
        }
        self.bytes
    }
}

/// Construit une unite NAL SPS H.264 Baseline 8 bits 4:2:0 pour `(width, height)` (multiples de 2).
fn build_h264_sps(width: u32, height: u32) -> Vec<u8> {
    let mb_w = width.div_ceil(16);
    let mb_h = height.div_ceil(16);
    let crop_right = (mb_w * 16 - width) / 2;
    let crop_bottom = (mb_h * 16 - height) / 2;

    let mut bw = BitWriter::new();
    bw.push_bits(66, 8); // profile_idc = Baseline
    bw.push_bits(0xE0, 8); // constraint flags
    bw.push_bits(30, 8); // level_idc = 3.0
    bw.push_ue(0); // seq_parameter_set_id
    bw.push_ue(0); // log2_max_frame_num_minus4
    bw.push_ue(2); // pic_order_cnt_type
    bw.push_ue(1); // max_num_ref_frames
    bw.push_bit(0); // gaps_in_frame_num_value_allowed_flag
    bw.push_ue(mb_w - 1); // pic_width_in_mbs_minus1
    bw.push_ue(mb_h - 1); // pic_height_in_map_units_minus1
    bw.push_bit(1); // frame_mbs_only_flag
    bw.push_bit(1); // direct_8x8_inference_flag
    if crop_right > 0 || crop_bottom > 0 {
        bw.push_bit(1); // frame_cropping_flag
        bw.push_ue(0); // left
        bw.push_ue(crop_right);
        bw.push_ue(0); // top
        bw.push_ue(crop_bottom);
    } else {
        bw.push_bit(0);
    }
    bw.push_bit(0); // vui_parameters_present_flag

    let rbsp = bw.finish();
    let mut nal = Vec::with_capacity(1 + rbsp.len());
    nal.push(0x67); // NAL SPS
    nal.extend_from_slice(&rbsp);
    nal
}

fn make_ts_packet(pid: u16, pusi: bool, cc: u8, payload: &[u8]) -> [u8; 188] {
    let mut pkt = [0xFFu8; 188];
    pkt[0] = 0x47;
    pkt[1] = (if pusi { 0x40 } else { 0x00 }) | (((pid >> 8) as u8) & 0x1F);
    pkt[2] = (pid & 0xFF) as u8;
    pkt[3] = 0x10 | (cc & 0x0F); // payload only
    let copy_len = payload.len().min(184);
    pkt[4..4 + copy_len].copy_from_slice(&payload[..copy_len]);
    pkt
}

fn build_pat_section(pmt_pid: u16) -> Vec<u8> {
    let mut sec = vec![
        0x00, // pointer_field
        0x00, // table_id = PAT
        0xB0, // section_syntax_indicator=1, section_length hi
        0x0D, // section_length = 13 (5 header + 4 program + 4 CRC)
        0x00,
        0x01, // transport_stream_id
        0xC1, // version=0, current_next=1
        0x00, // section_number
        0x00, // last_section_number
        0x00,
        0x01, // program_number = 1
        0xE0 | (((pmt_pid >> 8) as u8) & 0x1F),
        (pmt_pid & 0xFF) as u8,
    ];
    let crc = crc32_mpeg2(&sec[1..]);
    sec.extend_from_slice(&crc.to_be_bytes());
    sec
}

fn build_pmt_section(pcr_pid: u16, streams: &[(u8, u16)]) -> Vec<u8> {
    let section_len = 9 + streams.len() * 5 + 4;
    let mut sec = vec![
        0x00, // pointer_field
        0x02, // table_id = PMT
        0xB0 | (((section_len >> 8) as u8) & 0x0F),
        (section_len & 0xFF) as u8,
        0x00,
        0x01, // program_number = 1
        0xC1, // version=0, current_next=1
        0x00, // section_number
        0x00, // last_section_number
        0xE0 | (((pcr_pid >> 8) as u8) & 0x1F),
        (pcr_pid & 0xFF) as u8,
        0xF0,
        0x00, // program_info_length = 0
    ];
    for &(stream_type, pid) in streams {
        sec.push(stream_type);
        sec.push(0xE0 | (((pid >> 8) as u8) & 0x1F));
        sec.push((pid & 0xFF) as u8);
        sec.push(0xF0);
        sec.push(0x00); // ES_info_length = 0
    }
    let crc = crc32_mpeg2(&sec[1..]);
    sec.extend_from_slice(&crc.to_be_bytes());
    sec
}

fn encode_pts(pts_90khz: u64) -> [u8; 5] {
    [
        0x21 | ((((pts_90khz >> 30) & 0x07) as u8) << 1),
        ((pts_90khz >> 22) & 0xFF) as u8,
        0x01 | ((((pts_90khz >> 15) & 0x7F) as u8) << 1),
        ((pts_90khz >> 7) & 0xFF) as u8,
        0x01 | (((pts_90khz & 0x7F) as u8) << 1),
    ]
}

fn build_pes_video(pts_90khz: u64, payload: &[u8]) -> Vec<u8> {
    let mut pes = vec![
        0x00, 0x00, 0x01, 0xE0, // PES start code + video stream_id
        0x00, 0x00, // PES_packet_length = 0 (unbounded video)
        0x80, // marker bits
        0x80, // PTS present
        0x05, // PES_header_data_length = 5
    ];
    pes.extend_from_slice(&encode_pts(pts_90khz));
    pes.extend_from_slice(payload);
    pes
}

fn build_ts_stream(m2ts: bool, width: u32, height: u32, with_audio: bool) -> Vec<u8> {
    let pmt_pid = 0x1000u16;
    let video_pid = 0x0100u16;
    let audio_pid = 0x0101u16;
    let mut streams = vec![(0x1Bu8, video_pid)];
    if with_audio {
        streams.push((0x0Fu8, audio_pid));
    }

    let pat = make_ts_packet(0x0000, true, 0, &build_pat_section(pmt_pid));
    let pmt = make_ts_packet(pmt_pid, true, 0, &build_pmt_section(video_pid, &streams));

    let sps = build_h264_sps(width, height);
    let mut annexb = vec![0x00, 0x00, 0x00, 0x01];
    annexb.extend_from_slice(&sps);
    // Ajoute un code de debut PPS minimal apres le SPS pour borner la NAL SPS.
    annexb.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, 0x80]);

    let pes1 = build_pes_video(90_000, &annexb); // 1.0 s
    let pes2 = build_pes_video(270_000, &[0x00, 0x00, 0x00, 0x01, 0x65, 0x88]); // 3.0 s

    let pkt_v1 = make_ts_packet(video_pid, true, 0, &pes1);
    let pkt_v2 = make_ts_packet(video_pid, true, 1, &pes2);

    let packets = [pat, pmt, pkt_v1, pkt_v2];
    let mut out = Vec::new();
    for (i, pkt) in packets.iter().enumerate() {
        if m2ts {
            out.extend_from_slice(&(i as u32 * 1000).to_be_bytes());
        }
        out.extend_from_slice(pkt);
    }
    out
}

/// CF6-1 : un MPEG-TS H.264 valide est sonde avec Container::MpegTs, Codec::H264, dimensions, duree et pistes.
#[test]
fn cf6_1_given_a_valid_h264_ts_when_probed_then_container_codec_dimensions_duration_and_tracks_are_extracted() {
    let bytes = build_ts_stream(false, 640, 360, true);
    let info = probe(&mut Cursor::new(&bytes)).expect("sonde MPEG-TS H.264");
    assert_eq!(info.container, Container::MpegTs);
    let video = info.video.expect("piste video attendue");
    assert_eq!(video.codec, Codec::H264);
    assert_eq!((video.width, video.height), (640, 360));
    assert_eq!(video.pixel_format, PixelFormat::Nv12);
    assert_eq!(info.duration_ms, 2000);
    assert_eq!(info.tracks.len(), 2);
    assert_eq!(info.tracks[0].kind, TrackKind::Video);
    assert_eq!(info.tracks[0].codec, Codec::H264);
    assert_eq!(info.tracks[1].kind, TrackKind::Audio);
    assert_eq!(info.tracks[1].codec, Codec::Aac);
}

/// CF6-1 : un M2TS (paquets 192 octets) H.264 valide est sonde avec Container::MpegTs, Codec::H264, dimensions et duree.
#[test]
fn cf6_1_given_a_valid_h264_m2ts_when_probed_then_container_codec_dimensions_and_duration_are_extracted() {
    let bytes = build_ts_stream(true, 640, 360, false);
    let info = probe(&mut Cursor::new(&bytes)).expect("sonde M2TS H.264");
    assert_eq!(info.container, Container::MpegTs);
    let video = info.video.expect("piste video attendue");
    assert_eq!(video.codec, Codec::H264);
    assert_eq!((video.width, video.height), (640, 360));
    assert_eq!(info.duration_ms, 2000);
    assert_eq!(info.tracks.len(), 1);
}

/// CF6-1 / CF6-3 : un flux TS precedee de bruit (< 1 Mio) resynchronise sur 0x47.
#[test]
fn cf6_1_given_ts_with_leading_garbage_under_1mib_when_probed_then_resyncs_on_0x47() {
    let mut bytes = vec![0xAAu8; 1234];
    bytes.extend_from_slice(&build_ts_stream(false, 640, 360, false));
    let info = probe(&mut Cursor::new(&bytes)).expect("resynchronisation TS");
    assert_eq!(info.container, Container::MpegTs);
    let video = info.video.expect("piste video attendue");
    assert_eq!(video.codec, Codec::H264);
    assert_eq!((video.width, video.height), (640, 360));
}

/// CF6-3 : un fichier bruit > 1 Mio sans synchro 0x47 valide est refuse en <= 100 ms sans panique.
#[test]
fn cf6_3_given_noise_over_1mib_without_0x47_sync_when_probed_then_refused_within_100ms() {
    let mut state: u64 = 0xF6B0_CF63_0001;
    let mut noise = vec![0u8; 2 * 1024 * 1024];
    for b in &mut noise {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut v = (state >> 56) as u8;
        if v == 0x47 {
            v = 0x46;
        }
        *b = v;
    }
    let start = Instant::now();
    let err = probe(&mut Cursor::new(&noise)).expect_err("bruit 2 Mio sans 0x47 doit etre refuse");
    let elapsed = start.elapsed();
    assert!(elapsed.as_millis() <= 100, "sonde trop lente sur bruit 2 Mio : {elapsed:?}");
    assert!(
        matches!(err.code(), ErrorCode::UnsupportedFormat | ErrorCode::CorruptMedia | ErrorCode::LimitExceeded),
        "code inattendu : {:?}",
        err.code()
    );
}

/// CF6-3 : un TS tronque ou dont la PMT depasse le paquet ou declare trop de pistes renvoie une erreur typee en <= 100 ms.
#[test]
fn cf6_3_given_corrupt_or_truncated_ts_when_probed_then_typed_error_without_panic() {
    // 1. TS tronque a 100 octets commencant par 0x47
    let mut truncated = vec![0u8; 100];
    truncated[0] = 0x47;
    let start = Instant::now();
    let err = probe(&mut Cursor::new(&truncated)).expect_err("TS tronque");
    assert!(start.elapsed().as_millis() <= 100);
    assert!(matches!(err.code(), ErrorCode::UnsupportedFormat | ErrorCode::CorruptMedia), "{:?}", err.code());

    // 2. PMT avec section_length qui deborde largement le paquet (0x0FFF)
    let pat = make_ts_packet(0x0000, true, 0, &build_pat_section(0x1000));
    let bad_pmt = make_ts_packet(0x1000, true, 0, &[0x00, 0x02, 0xBF, 0xFF, 0x00, 0x01, 0xC1, 0x00, 0x00]);
    let pad = make_ts_packet(0x1FFF, false, 0, &[]);
    let mut bad_bytes = Vec::new();
    bad_bytes.extend_from_slice(&pat);
    bad_bytes.extend_from_slice(&bad_pmt);
    bad_bytes.extend_from_slice(&pad);
    let start = Instant::now();
    let err = probe(&mut Cursor::new(&bad_bytes)).expect_err("PMT debordante doit echouer");
    assert!(start.elapsed().as_millis() <= 100);
    assert_eq!(err.code(), ErrorCode::CorruptMedia);
}
