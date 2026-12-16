//! Sonde bornee des conteneurs MPEG-TS (paquets 188 octets) et M2TS (paquets 192 octets, prefixe 4 octets).
//!
//! Sous-lot F.6b : 0 `unsafe`, aucune allocation guidee par le fichier (tampons de taille fixe),
//! resynchronisation `0x47` bornee a 1 Mio (CF6-3), lecture PAT/PMT bornee et extraction des dimensions
//! H.264 depuis le SPS (avec controle 8 bits 4:2:0 via `utsushi_ipc::h264::sps_format`) et duree PTS.

#![deny(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects
)]

use std::io::{Read, Seek, SeekFrom};

use utsushi_ipc::h264::sps_format;
use utsushi_ipc::limits::{MAX_DIMENSION, MAX_DURATION_MS, MAX_TRACKS};
use utsushi_ipc::{Codec, Container, PixelFormat, ProbeInfo, Rotation, Title, TrackInfo, TrackKind, VideoInfo};

use crate::error::ProbeError;

type Result<T> = std::result::Result<T, ProbeError>;

const SYNC_BYTE: u8 = 0x47;
const TS_PACKET_LEN: usize = 188;
const M2TS_PACKET_LEN: usize = 192;
/// Fenetre maximale de resynchronisation et d'analyse initiale (1 Mio, CF6-3).
const MAX_TS_SCAN_BYTES: u64 = 1024 * 1024;
/// Fenetre en fin de fichier pour relever le dernier PTS (64 Kio).
const TAIL_SCAN_BYTES: u64 = 64 * 1024;
/// Nombre maximal de paquets examines dans la fenetre initiale (~1 Mio / 188).
const MAX_TS_PACKETS: u32 = 5_600;
/// Tampon d'accumulation pour localiser un SPS Annex-B dans les paquets video (4 Kio).
const SPS_ACCUM_CAP: usize = 4096;
/// Taille d'un bloc de lecture sur la pile pour la resynchronisation.
const SCAN_CHUNK: usize = 8192;
/// Chevauchement entre blocs de resynchronisation (4 paquets M2TS = 768 octets).
const SCAN_OVERLAP: usize = M2TS_PACKET_LEN * 4;

fn read_chunk<R: Read + Seek>(reader: &mut R, offset: u64, buf: &mut [u8]) -> Result<usize> {
    reader.seek(SeekFrom::Start(offset)).map_err(|e| ProbeError::Io(e.kind()))?;
    let mut total = 0usize;
    while total < buf.len() {
        let Some(slice) = buf.get_mut(total..) else {
            break;
        };
        let n = reader.read(slice).map_err(|e| ProbeError::Io(e.kind()))?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n);
    }
    Ok(total)
}

fn check_sync_cadence(buf: &[u8], off: usize, stride: usize, sync_in_pkt: usize, min_packets: usize) -> bool {
    let mut count = 0usize;
    let mut pos = off.saturating_add(sync_in_pkt);
    while count < min_packets {
        let Some(&b) = buf.get(pos) else {
            return false;
        };
        if b != SYNC_BYTE {
            return false;
        }
        count = count.saturating_add(1);
        pos = pos.saturating_add(stride);
    }
    true
}

/// Recherche un motif de synchronisation `0x47` (TS 188 ou M2TS 192) dans les 1 Mio initiaux (CF6-3).
/// Retourne `Some((offset_debut_paquet, stride))`.
fn find_ts_sync<R: Read + Seek>(reader: &mut R, file_len: u64) -> Result<Option<(u64, usize)>> {
    if file_len < (TS_PACKET_LEN as u64).saturating_mul(2) {
        return Ok(None);
    }

    // Verification rapide a l'offset 0 (compatibilite F.1 : 2 paquets M2TS ou 2-3 paquets TS).
    let mut head = [0u8; M2TS_PACKET_LEN * 3];
    let head_n = read_chunk(reader, 0, &mut head)?;
    let head_slice = head.get(..head_n).unwrap_or(&[]);

    if head_n >= TS_PACKET_LEN.saturating_mul(2) {
        let need = if head_n >= TS_PACKET_LEN.saturating_mul(3) { 3 } else { 2 };
        if check_sync_cadence(head_slice, 0, TS_PACKET_LEN, 0, need) {
            return Ok(Some((0, TS_PACKET_LEN)));
        }
    }
    if head_n >= M2TS_PACKET_LEN.saturating_mul(2) {
        let need = if head_n >= M2TS_PACKET_LEN.saturating_mul(3) { 3 } else { 2 };
        if check_sync_cadence(head_slice, 0, M2TS_PACKET_LEN, 4, need) {
            return Ok(Some((0, M2TS_PACKET_LEN)));
        }
    }

    // Resynchronisation bornee a 1 Mio : exige 4 octets `0x47` consecutifs (ou 3 si fin de fichier proche)
    // pour eviter tout faux positif sur du bruit aleatoire.
    let limit = file_len.min(MAX_TS_SCAN_BYTES);
    let mut buf = [0u8; SCAN_CHUNK];
    let mut base: u64 = 0;

    while base < limit {
        let to_read = usize::try_from(limit.saturating_sub(base)).unwrap_or(SCAN_CHUNK).min(SCAN_CHUNK);
        let Some(dst) = buf.get_mut(..to_read) else {
            break;
        };
        let n = read_chunk(reader, base, dst)?;
        if n < TS_PACKET_LEN.saturating_mul(3) {
            break;
        }
        let window = buf.get(..n).unwrap_or(&[]);
        let max_off = n.saturating_sub(TS_PACKET_LEN.saturating_mul(3));
        let mut off = 0usize;
        while off <= max_off {
            if window.get(off).copied() == Some(SYNC_BYTE) {
                let need = if off.saturating_add(TS_PACKET_LEN.saturating_mul(4)) <= n { 4 } else { 3 };
                if check_sync_cadence(window, off, TS_PACKET_LEN, 0, need) {
                    return Ok(Some((base.saturating_add(off as u64), TS_PACKET_LEN)));
                }
            }
            if window.get(off.saturating_add(4)).copied() == Some(SYNC_BYTE)
                && off.saturating_add(M2TS_PACKET_LEN.saturating_mul(3)) <= n
            {
                let need = if off.saturating_add(M2TS_PACKET_LEN.saturating_mul(4)) <= n { 4 } else { 3 };
                if check_sync_cadence(window, off, M2TS_PACKET_LEN, 4, need) {
                    return Ok(Some((base.saturating_add(off as u64), M2TS_PACKET_LEN)));
                }
            }
            off = off.saturating_add(1);
        }

        if n < SCAN_CHUNK || base.saturating_add(n as u64) >= limit {
            break;
        }
        let step = n.saturating_sub(SCAN_OVERLAP).max(1);
        base = base.saturating_add(step as u64);
    }

    Ok(None)
}

fn packet_payload(pkt: &[u8]) -> Result<Option<&[u8]>> {
    if pkt.len() < TS_PACKET_LEN || pkt.first().copied() != Some(SYNC_BYTE) {
        return Ok(None);
    }
    let afc = (pkt.get(3).copied().unwrap_or(0) >> 4) & 0x03;
    match afc {
        0 | 2 => Ok(None),
        1 => Ok(pkt.get(4..)),
        3 => {
            let af_len = usize::from(pkt.get(4).copied().unwrap_or(0));
            let start = 5usize.saturating_add(af_len);
            if start > TS_PACKET_LEN {
                return Err(ProbeError::InvalidBoxSize);
            }
            Ok(pkt.get(start..))
        }
        _ => Ok(None),
    }
}

fn parse_pat(payload: &[u8]) -> Result<Option<u16>> {
    let pointer = usize::from(*payload.first().ok_or(ProbeError::InvalidBoxSize)?);
    let sec_start = 1usize.saturating_add(pointer);
    let sec = payload.get(sec_start..).ok_or(ProbeError::InvalidBoxSize)?;
    if sec.len() < 8 {
        return Ok(None);
    }
    if sec.first().copied() != Some(0x00) {
        return Ok(None);
    }
    let b1 = sec.get(1).copied().unwrap_or(0);
    let b2 = sec.get(2).copied().unwrap_or(0);
    let section_len = (usize::from(b1 & 0x0F) << 8) | usize::from(b2);
    let total = 3usize.saturating_add(section_len);
    if section_len < 9 || total > sec.len() {
        return Err(ProbeError::InvalidBoxSize);
    }
    let entries_end = total.saturating_sub(4);
    let mut pos = 8usize;
    while pos.saturating_add(4) <= entries_end {
        let prog_hi = u16::from(sec.get(pos).copied().unwrap_or(0));
        let prog_lo = u16::from(sec.get(pos.saturating_add(1)).copied().unwrap_or(0));
        let program_number = (prog_hi << 8) | prog_lo;
        let pid_hi = u16::from(sec.get(pos.saturating_add(2)).copied().unwrap_or(0) & 0x1F);
        let pid_lo = u16::from(sec.get(pos.saturating_add(3)).copied().unwrap_or(0));
        let pid = (pid_hi << 8) | pid_lo;
        if program_number != 0 && pid != 0 {
            return Ok(Some(pid));
        }
        pos = pos.saturating_add(4);
    }
    Ok(None)
}

fn map_stream_type(stream_type: u8) -> Option<(TrackKind, Codec)> {
    match stream_type {
        0x1B => Some((TrackKind::Video, Codec::H264)),
        0x24 => Some((TrackKind::Video, Codec::Hevc)),
        0x01 | 0x02 => Some((TrackKind::Video, Codec::Mpeg2)),
        0x0F | 0x11 => Some((TrackKind::Audio, Codec::Aac)),
        0x03 | 0x04 => Some((TrackKind::Audio, Codec::Mp3)),
        0x81 => Some((TrackKind::Audio, Codec::Ac3)),
        0x87 => Some((TrackKind::Audio, Codec::Eac3)),
        _ => None,
    }
}

struct PmtResult {
    tracks: Vec<TrackInfo>,
    video_pid: Option<u16>,
    video_codec: Option<Codec>,
}

fn parse_pmt(payload: &[u8]) -> Result<Option<PmtResult>> {
    let pointer = usize::from(*payload.first().ok_or(ProbeError::InvalidBoxSize)?);
    let sec_start = 1usize.saturating_add(pointer);
    let sec = payload.get(sec_start..).ok_or(ProbeError::InvalidBoxSize)?;
    if sec.len() < 12 {
        return Err(ProbeError::InvalidBoxSize);
    }
    if sec.first().copied() != Some(0x02) {
        return Ok(None);
    }
    let b1 = sec.get(1).copied().unwrap_or(0);
    let b2 = sec.get(2).copied().unwrap_or(0);
    let section_len = (usize::from(b1 & 0x0F) << 8) | usize::from(b2);
    let total = 3usize.saturating_add(section_len);
    if section_len < 13 || total > sec.len() {
        return Err(ProbeError::InvalidBoxSize);
    }
    let end = total.saturating_sub(4);
    let prog_info_hi = usize::from(sec.get(10).copied().unwrap_or(0) & 0x0F);
    let prog_info_lo = usize::from(sec.get(11).copied().unwrap_or(0));
    let prog_info_len = (prog_info_hi << 8) | prog_info_lo;
    let mut pos = 12usize.saturating_add(prog_info_len);
    if pos > end {
        return Err(ProbeError::InvalidBoxSize);
    }

    let mut tracks = Vec::new();
    let mut video_pid = None;
    let mut video_codec = None;

    while pos < end {
        if pos.saturating_add(5) > end {
            return Err(ProbeError::InvalidBoxSize);
        }
        let stream_type = sec.get(pos).copied().unwrap_or(0);
        let pid_hi = u16::from(sec.get(pos.saturating_add(1)).copied().unwrap_or(0) & 0x1F);
        let pid_lo = u16::from(sec.get(pos.saturating_add(2)).copied().unwrap_or(0));
        let elem_pid = (pid_hi << 8) | pid_lo;
        let es_len_hi = usize::from(sec.get(pos.saturating_add(3)).copied().unwrap_or(0) & 0x0F);
        let es_len_lo = usize::from(sec.get(pos.saturating_add(4)).copied().unwrap_or(0));
        let es_info_len = (es_len_hi << 8) | es_len_lo;

        let next_pos = pos.saturating_add(5).saturating_add(es_info_len);
        if next_pos > end {
            return Err(ProbeError::InvalidBoxSize);
        }

        if let Some((kind, codec)) = map_stream_type(stream_type) {
            if tracks.len() >= usize::from(MAX_TRACKS) {
                return Err(ProbeError::TooManyTracks);
            }
            if kind == TrackKind::Video && video_pid.is_none() {
                video_pid = Some(elem_pid);
                video_codec = Some(codec);
            }
            tracks.push(TrackInfo {
                kind,
                language: None,
                title: Title::sanitized(""),
                codec,
                channels: 0,
                sample_rate: 0,
                default: false,
            });
        }
        pos = next_pos;
    }

    Ok(Some(PmtResult { tracks, video_pid, video_codec }))
}

/// Parse un en-tete PES video (`00 00 01 E0..EF`) et renvoie `(Option<pts_90khz>, es_payload)`.
fn parse_pes_header(payload: &[u8]) -> Option<(Option<u64>, &[u8])> {
    if payload.len() < 9 {
        return None;
    }
    if payload.first().copied() != Some(0x00)
        || payload.get(1).copied() != Some(0x00)
        || payload.get(2).copied() != Some(0x01)
    {
        return None;
    }
    let stream_id = payload.get(3).copied().unwrap_or(0);
    if !(0xE0..=0xEF).contains(&stream_id) {
        return None;
    }
    let flags = payload.get(7).copied().unwrap_or(0);
    let header_data_len = usize::from(payload.get(8).copied().unwrap_or(0));
    let es_start = 9usize.saturating_add(header_data_len);
    let pts = if (flags & 0x80) != 0 && header_data_len >= 5 && payload.len() >= 14 {
        decode_pts(payload.get(9..14)?)
    } else {
        None
    };
    let es = payload.get(es_start..).unwrap_or(&[]);
    Some((pts, es))
}

fn decode_pts(b: &[u8]) -> Option<u64> {
    let b0 = u64::from(*b.first()?);
    let b1 = u64::from(*b.get(1)?);
    let b2 = u64::from(*b.get(2)?);
    let b3 = u64::from(*b.get(3)?);
    let b4 = u64::from(*b.get(4)?);
    // Bits marqueurs obligatoires (LSB de b0, b2, b4 = 1).
    if (b0 & 1) == 0 || (b2 & 1) == 0 || (b4 & 1) == 0 {
        return None;
    }
    let pts = ((b0 & 0x0E) << 29) | (b1 << 22) | ((b2 & 0xFE) << 14) | (b3 << 7) | (b4 >> 1);
    Some(pts)
}

/// Lecteur de bits borne sur une RBSP H.264 (0 `unsafe`, 0 panique).
struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn read_bit(&mut self) -> Option<u32> {
        let byte_idx = self.bit_pos / 8;
        let bit_idx = 7usize.saturating_sub(self.bit_pos % 8);
        let byte = *self.data.get(byte_idx)?;
        self.bit_pos = self.bit_pos.checked_add(1)?;
        Some(u32::from((byte >> bit_idx) & 1))
    }

    fn read_bits(&mut self, count: u32) -> Option<u32> {
        if count > 32 {
            return None;
        }
        let mut val = 0u32;
        let mut i = 0u32;
        while i < count {
            val = (val << 1) | self.read_bit()?;
            i = i.saturating_add(1);
        }
        Some(val)
    }

    fn read_ue(&mut self) -> Option<u32> {
        let mut zeros = 0u32;
        while self.read_bit()? == 0 {
            zeros = zeros.saturating_add(1);
            if zeros > 31 {
                return None;
            }
        }
        if zeros == 0 {
            return Some(0);
        }
        let suffix = self.read_bits(zeros)?;
        let base = 1u32.checked_shl(zeros)?;
        base.checked_sub(1)?.checked_add(suffix)
    }

    fn read_se(&mut self) -> Option<i32> {
        let code = self.read_ue()?;
        let mag = i32::try_from(code.saturating_add(1) / 2).ok()?;
        if code & 1 == 1 { Some(mag) } else { Some(mag.saturating_neg()) }
    }
}

fn unescape_rbsp(src: &[u8], dst: &mut [u8; 512]) -> usize {
    let mut out_len = 0usize;
    let mut zeros = 0u32;
    for &b in src {
        if zeros >= 2 && b == 0x03 {
            zeros = 0;
            continue;
        }
        if let Some(slot) = dst.get_mut(out_len) {
            *slot = b;
            out_len = out_len.saturating_add(1);
        } else {
            break;
        }
        if b == 0x00 {
            zeros = zeros.saturating_add(1);
        } else {
            zeros = 0;
        }
    }
    out_len
}

fn skip_scaling_list(br: &mut BitReader<'_>, size: usize) -> Option<()> {
    let mut last_scale = 8i32;
    let mut next_scale = 8i32;
    let mut j = 0usize;
    while j < size {
        if next_scale != 0 {
            let delta = br.read_se()?;
            next_scale = last_scale.saturating_add(delta).rem_euclid(256);
        }
        if next_scale != 0 {
            last_scale = next_scale;
        }
        j = j.saturating_add(1);
    }
    Some(())
}

/// Extrait `(width, height, pixel_format)` d'une unite NAL SPS H.264 complete (octet d'en-tete inclus).
fn parse_h264_sps_info(nal: &[u8]) -> Result<(u32, u32, PixelFormat)> {
    let fmt = sps_format(nal).map_err(|_| ProbeError::InvalidCodecConfig)?;
    let pixel_format = if fmt.is_nv12() {
        PixelFormat::Nv12
    } else if fmt.is_high_bit_depth() {
        PixelFormat::P010
    } else {
        return Err(ProbeError::UnsupportedChroma);
    };

    let payload = nal.get(1..).ok_or(ProbeError::InvalidCodecConfig)?;
    let mut rbsp_buf = [0u8; 512];
    let rbsp_len = unescape_rbsp(payload, &mut rbsp_buf);
    let rbsp = rbsp_buf.get(..rbsp_len).ok_or(ProbeError::InvalidCodecConfig)?;
    let mut br = BitReader::new(rbsp);

    let profile_idc = br.read_bits(8).ok_or(ProbeError::InvalidCodecConfig)?;
    let _constraints_and_level = br.read_bits(16).ok_or(ProbeError::InvalidCodecConfig)?;
    let _sps_id = br.read_ue().ok_or(ProbeError::InvalidCodecConfig)?;

    let mut chroma_format_idc = 1u32;
    let mut separate_colour_plane_flag = 0u32;
    if matches!(profile_idc, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134) {
        chroma_format_idc = br.read_ue().ok_or(ProbeError::InvalidCodecConfig)?;
        if chroma_format_idc == 3 {
            separate_colour_plane_flag = br.read_bit().ok_or(ProbeError::InvalidCodecConfig)?;
        }
        let _luma_m8 = br.read_ue().ok_or(ProbeError::InvalidCodecConfig)?;
        let _chroma_m8 = br.read_ue().ok_or(ProbeError::InvalidCodecConfig)?;
        let _qpprime = br.read_bit().ok_or(ProbeError::InvalidCodecConfig)?;
        let scaling_present = br.read_bit().ok_or(ProbeError::InvalidCodecConfig)?;
        if scaling_present == 1 {
            let count = if chroma_format_idc != 3 { 8usize } else { 12usize };
            let mut i = 0usize;
            while i < count {
                if br.read_bit().ok_or(ProbeError::InvalidCodecConfig)? == 1 {
                    let list_size = if i < 6 { 16 } else { 64 };
                    skip_scaling_list(&mut br, list_size).ok_or(ProbeError::InvalidCodecConfig)?;
                }
                i = i.saturating_add(1);
            }
        }
    }

    let _log2_max_frame_num_m4 = br.read_ue().ok_or(ProbeError::InvalidCodecConfig)?;
    let poc_type = br.read_ue().ok_or(ProbeError::InvalidCodecConfig)?;
    if poc_type == 0 {
        let _log2_max_poc_m4 = br.read_ue().ok_or(ProbeError::InvalidCodecConfig)?;
    } else if poc_type == 1 {
        let _delta_always_zero = br.read_bit().ok_or(ProbeError::InvalidCodecConfig)?;
        let _off_non_ref = br.read_se().ok_or(ProbeError::InvalidCodecConfig)?;
        let _off_top_bottom = br.read_se().ok_or(ProbeError::InvalidCodecConfig)?;
        let num_ref = br.read_ue().ok_or(ProbeError::InvalidCodecConfig)?;
        if num_ref > 256 {
            return Err(ProbeError::InvalidCodecConfig);
        }
        let mut i = 0u32;
        while i < num_ref {
            let _off = br.read_se().ok_or(ProbeError::InvalidCodecConfig)?;
            i = i.saturating_add(1);
        }
    } else if poc_type > 2 {
        return Err(ProbeError::InvalidCodecConfig);
    }

    let _max_num_ref_frames = br.read_ue().ok_or(ProbeError::InvalidCodecConfig)?;
    let _gaps = br.read_bit().ok_or(ProbeError::InvalidCodecConfig)?;
    let pic_width_in_mbs_m1 = br.read_ue().ok_or(ProbeError::InvalidCodecConfig)?;
    let pic_height_in_map_units_m1 = br.read_ue().ok_or(ProbeError::InvalidCodecConfig)?;
    let frame_mbs_only = br.read_bit().ok_or(ProbeError::InvalidCodecConfig)?;
    if frame_mbs_only == 0 {
        let _mb_adaptive = br.read_bit().ok_or(ProbeError::InvalidCodecConfig)?;
    }
    let _direct_8x8 = br.read_bit().ok_or(ProbeError::InvalidCodecConfig)?;
    let cropping = br.read_bit().ok_or(ProbeError::InvalidCodecConfig)?;

    let (crop_l, crop_r, crop_t, crop_b) = if cropping == 1 {
        (
            br.read_ue().ok_or(ProbeError::InvalidCodecConfig)?,
            br.read_ue().ok_or(ProbeError::InvalidCodecConfig)?,
            br.read_ue().ok_or(ProbeError::InvalidCodecConfig)?,
            br.read_ue().ok_or(ProbeError::InvalidCodecConfig)?,
        )
    } else {
        (0, 0, 0, 0)
    };

    let raw_w =
        pic_width_in_mbs_m1.checked_add(1).and_then(|v| v.checked_mul(16)).ok_or(ProbeError::DimensionOutOfRange)?;
    let height_mult = if frame_mbs_only == 1 { 16u32 } else { 32u32 };
    let raw_h = pic_height_in_map_units_m1
        .checked_add(1)
        .and_then(|v| v.checked_mul(height_mult))
        .ok_or(ProbeError::DimensionOutOfRange)?;

    let (crop_unit_x, crop_unit_y) = if separate_colour_plane_flag == 1 || chroma_format_idc == 0 {
        (1u32, 2u32.saturating_sub(frame_mbs_only))
    } else {
        let sub_w = if chroma_format_idc == 3 { 1u32 } else { 2u32 };
        let sub_h = if chroma_format_idc == 1 { 2u32 } else { 1u32 };
        (sub_w, sub_h.saturating_mul(2u32.saturating_sub(frame_mbs_only)))
    };

    let dx = crop_l.saturating_add(crop_r).saturating_mul(crop_unit_x);
    let dy = crop_t.saturating_add(crop_b).saturating_mul(crop_unit_y);
    let width = raw_w.checked_sub(dx).ok_or(ProbeError::InvalidDimensions)?;
    let height = raw_h.checked_sub(dy).ok_or(ProbeError::InvalidDimensions)?;

    if width == 0 || height == 0 {
        return Err(ProbeError::InvalidDimensions);
    }
    if width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(ProbeError::DimensionOutOfRange);
    }
    Ok((width, height, pixel_format))
}

/// Cherche la premiere unite NAL SPS (type 7) dans un tampon Annex-B borne.
fn find_sps_in_annexb(buf: &[u8]) -> Option<&[u8]> {
    let mut i = 0usize;
    let mut sps_start: Option<usize> = None;
    while i < buf.len() {
        let is_sc3 = buf.get(i..i.saturating_add(3)) == Some(&[0x00, 0x00, 0x01]);
        let is_sc4 = buf.get(i..i.saturating_add(4)) == Some(&[0x00, 0x00, 0x00, 0x01]);
        if is_sc4 || is_sc3 {
            if let Some(start) = sps_start {
                return buf.get(start..i);
            }
            let sc_len = if is_sc4 { 4usize } else { 3usize };
            let nal_pos = i.saturating_add(sc_len);
            if let Some(&hdr) = buf.get(nal_pos)
                && (hdr & 0x80) == 0
                && (hdr & 0x1F) == 7
            {
                sps_start = Some(nal_pos);
            }
            i = nal_pos;
        } else {
            i = i.saturating_add(1);
        }
    }
    if let Some(start) = sps_start {
        return buf.get(start..);
    }
    None
}

fn scan_tail_last_pts<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    sync_offset: u64,
    stride: usize,
    video_pid: u16,
) -> Result<Option<u64>> {
    let stride_u64 = stride as u64;
    let raw_start = file_len.saturating_sub(TAIL_SCAN_BYTES).max(sync_offset);
    let delta = raw_start.saturating_sub(sync_offset);
    let aligned_delta = delta.checked_div(stride_u64).unwrap_or(0).saturating_mul(stride_u64);
    let mut pos = sync_offset.saturating_add(aligned_delta);

    let mut chunk = [0u8; M2TS_PACKET_LEN * 32];
    let read_size = stride.saturating_mul(32);
    let mut last_pts = None;
    let sync_in_pkt = if stride == M2TS_PACKET_LEN { 4usize } else { 0usize };

    while pos.saturating_add(stride_u64) <= file_len {
        let Some(dst) = chunk.get_mut(..read_size) else {
            break;
        };
        let n = read_chunk(reader, pos, dst)?;
        if n < stride {
            break;
        }
        let mut off = 0usize;
        while off.saturating_add(stride) <= n {
            if let Some(pkt) = chunk.get(off.saturating_add(sync_in_pkt)..off.saturating_add(stride))
                && pkt.first().copied() == Some(SYNC_BYTE)
            {
                let pusi = (pkt.get(1).copied().unwrap_or(0) & 0x40) != 0;
                let pid = (u16::from(pkt.get(1).copied().unwrap_or(0) & 0x1F) << 8)
                    | u16::from(pkt.get(2).copied().unwrap_or(0));
                if pid == video_pid
                    && pusi
                    && let Ok(Some(payload)) = packet_payload(pkt)
                    && let Some((Some(pts), _)) = parse_pes_header(payload)
                {
                    last_pts = Some(pts);
                }
            }
            off = off.saturating_add(stride);
        }
        pos = pos.saturating_add(n as u64);
    }

    Ok(last_pts)
}

/// Sonde bornee MPEG-TS / M2TS. Retourne `Ok(None)` si aucune synchro `0x47` valide n'est trouvee dans 1 Mio.
pub(crate) fn probe_mpeg_ts<R: Read + Seek>(reader: &mut R, file_len: u64) -> Result<Option<ProbeInfo>> {
    let Some((sync_offset, stride)) = find_ts_sync(reader, file_len)? else {
        return Ok(None);
    };

    let sync_in_pkt = if stride == M2TS_PACKET_LEN { 4usize } else { 0usize };
    let scan_end = file_len.min(sync_offset.saturating_add(MAX_TS_SCAN_BYTES));
    let mut pos = sync_offset;
    let mut packets_seen = 0u32;

    let mut pmt_pid: Option<u16> = None;
    let mut pmt_result: Option<PmtResult> = None;
    let mut first_pts: Option<u64> = None;
    let mut last_pts: Option<u64> = None;
    let mut sps_buf = [0u8; SPS_ACCUM_CAP];
    let mut sps_len = 0usize;
    let mut sps_info: Option<(u32, u32, PixelFormat)> = None;

    let mut chunk = [0u8; M2TS_PACKET_LEN * 32];
    let read_size = stride.saturating_mul(32);

    while pos < scan_end && packets_seen < MAX_TS_PACKETS {
        let remain = usize::try_from(scan_end.saturating_sub(pos)).unwrap_or(read_size).min(read_size);
        let Some(dst) = chunk.get_mut(..remain) else {
            break;
        };
        let n = read_chunk(reader, pos, dst)?;
        if n < stride {
            break;
        }
        let mut off = 0usize;
        while off.saturating_add(stride) <= n && packets_seen < MAX_TS_PACKETS {
            packets_seen = packets_seen.saturating_add(1);
            if let Some(pkt) = chunk.get(off.saturating_add(sync_in_pkt)..off.saturating_add(stride))
                && pkt.first().copied() == Some(SYNC_BYTE)
            {
                let pusi = (pkt.get(1).copied().unwrap_or(0) & 0x40) != 0;
                let pid = (u16::from(pkt.get(1).copied().unwrap_or(0) & 0x1F) << 8)
                    | u16::from(pkt.get(2).copied().unwrap_or(0));

                if pid == 0x0000 && pusi && pmt_pid.is_none() {
                    if let Some(payload) = packet_payload(pkt)? {
                        pmt_pid = parse_pat(payload)?;
                    }
                } else if pmt_pid == Some(pid) && pusi && pmt_result.is_none() {
                    if let Some(payload) = packet_payload(pkt)? {
                        pmt_result = parse_pmt(payload)?;
                    }
                } else if let Some(ref pmt) = pmt_result
                    && pmt.video_pid == Some(pid)
                    && let Some(payload) = packet_payload(pkt)?
                {
                    let es_bytes = if pusi {
                        if let Some((pts, es)) = parse_pes_header(payload) {
                            if let Some(p) = pts {
                                if first_pts.is_none() {
                                    first_pts = Some(p);
                                }
                                last_pts = Some(p);
                            }
                            es
                        } else {
                            &[]
                        }
                    } else {
                        payload
                    };

                    if pmt.video_codec == Some(Codec::H264) && sps_info.is_none() && !es_bytes.is_empty() {
                        let space = SPS_ACCUM_CAP.saturating_sub(sps_len);
                        let copy_n = es_bytes.len().min(space);
                        if let (Some(src), Some(dst_sps)) =
                            (es_bytes.get(..copy_n), sps_buf.get_mut(sps_len..sps_len.saturating_add(copy_n)))
                        {
                            dst_sps.copy_from_slice(src);
                            sps_len = sps_len.saturating_add(copy_n);
                        }
                        if let Some(accum) = sps_buf.get(..sps_len)
                            && let Some(sps_nal) = find_sps_in_annexb(accum)
                        {
                            // Attend un second code de depart si possible, ou parse des que complet.
                            if let Ok(parsed) = parse_h264_sps_info(sps_nal) {
                                sps_info = Some(parsed);
                            } else if sps_len >= SPS_ACCUM_CAP {
                                return Err(parse_h264_sps_info(sps_nal)
                                    .err()
                                    .unwrap_or(ProbeError::InvalidCodecConfig));
                            }
                        }
                    }
                }
            }
            off = off.saturating_add(stride);
        }
        pos = pos.saturating_add(n as u64);
    }

    let Some(pmt) = pmt_result else {
        // Signature TS/M2TS valide sans PAT/PMT (ex. fixture minimale F.1).
        return Ok(Some(ProbeInfo {
            container: Container::MpegTs,
            duration_ms: 0,
            video: None,
            tracks: Vec::new(),
            chapters: Vec::new(),
        }));
    };

    if pmt.video_codec == Some(Codec::H264) && sps_info.is_none() {
        if let Some(accum) = sps_buf.get(..sps_len)
            && let Some(sps_nal) = find_sps_in_annexb(accum)
        {
            sps_info = Some(parse_h264_sps_info(sps_nal)?);
        } else {
            return Err(ProbeError::MissingSampleEntry);
        }
    }

    if file_len > scan_end
        && let Some(vid_pid) = pmt.video_pid
        && let Some(tail_pts) = scan_tail_last_pts(reader, file_len, sync_offset, stride, vid_pid)?
    {
        last_pts = Some(tail_pts);
    }

    let duration_ms = match (first_pts, last_pts) {
        (Some(start), Some(end)) if end > start => {
            let ms = end.saturating_sub(start) / 90;
            if ms > MAX_DURATION_MS {
                return Err(ProbeError::DurationOutOfRange);
            }
            ms
        }
        _ => 0,
    };

    let video = match (pmt.video_codec, sps_info) {
        (Some(Codec::H264), Some((width, height, pixel_format))) => {
            Some(VideoInfo { width, height, codec: Codec::H264, pixel_format, sar: None, rotation: Rotation::Deg0 })
        }
        _ => None,
    };

    Ok(Some(ProbeInfo { container: Container::MpegTs, duration_ms, video, tracks: pmt.tracks, chapters: Vec::new() }))
}
