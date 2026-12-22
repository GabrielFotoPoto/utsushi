//! Sonde RIFF/AVI bornee (sous-lot F.6a, 0 `unsafe`).
//!
//! Lit uniquement l'en-tete RIFF et la liste `hdrl` (`avih` + `strl`/`strh`/`strf`) sans jamais parcourir `movi`.
//! Budgets stricts : profondeur <= `MAX_BOX_DEPTH` (32), chunks <= `MAX_BOXES`, octets lus <= `MAX_BYTES_READ`,
//! pistes <= `MAX_TRACKS` (64). Un fichier minimal sans `hdrl` (ex. signature seule F.1) renvoie `container_only`.

#![deny(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects
)]

use std::io::{Read, Seek, SeekFrom};

use utsushi_ipc::limits::{
    MAX_AUDIO_CHANNELS, MAX_AUDIO_SAMPLE_RATE, MAX_DIMENSION, MAX_DURATION_MS, MAX_TRACKS, MIN_AUDIO_SAMPLE_RATE,
};
use utsushi_ipc::{
    Codec, Container, Message, PixelFormat, ProbeInfo, Rotation, Title, TrackInfo, TrackKind, VideoInfo,
};

use crate::error::ProbeError;
use crate::limits::{MAX_BOX_DEPTH, MAX_BOXES, MAX_BYTES_READ};

/// Taille maximale acceptee pour un chunk `strf` audio (`WAVEFORMATEX`, 64 Kio).
const MAX_AUDIO_STRF_BYTES: u64 = 64 * 1024;

type Result<T> = std::result::Result<T, ProbeError>;

fn two_bytes_at(buf: &[u8], offset: usize) -> Result<[u8; 2]> {
    let end = offset.checked_add(2).ok_or(ProbeError::BoxTooShort)?;
    let slice = buf.get(offset..end).ok_or(ProbeError::BoxTooShort)?;
    let arr: [u8; 2] = slice.try_into().map_err(|_| ProbeError::BoxTooShort)?;
    Ok(arr)
}

fn u16_le_at(buf: &[u8], offset: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(two_bytes_at(buf, offset)?))
}

fn four_bytes_at(buf: &[u8], offset: usize) -> Result<[u8; 4]> {
    let end = offset.checked_add(4).ok_or(ProbeError::BoxTooShort)?;
    let slice = buf.get(offset..end).ok_or(ProbeError::BoxTooShort)?;
    let arr: [u8; 4] = slice.try_into().map_err(|_| ProbeError::BoxTooShort)?;
    Ok(arr)
}

fn u32_le_at(buf: &[u8], offset: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(four_bytes_at(buf, offset)?))
}

fn i32_le_at(buf: &[u8], offset: usize) -> Result<i32> {
    Ok(i32::from_le_bytes(four_bytes_at(buf, offset)?))
}

struct AviReader<'a, R> {
    reader: &'a mut R,
    len: u64,
    bytes_read: &'a mut u64,
    chunks: u32,
}

struct RiffChunk {
    id: [u8; 4],
    payload_start: u64,
    payload_len: u64,
    next_pos: u64,
}

impl<R: Read + Seek> AviReader<'_, R> {
    fn read_at<const N: usize>(&mut self, offset: u64) -> Result<[u8; N]> {
        let count = u64::try_from(N).map_err(|_| ProbeError::ReadBudgetExceeded)?;
        let end = offset.checked_add(count).ok_or(ProbeError::Truncated)?;
        if end > self.len {
            return Err(ProbeError::Truncated);
        }
        *self.bytes_read = self.bytes_read.saturating_add(count);
        if *self.bytes_read > MAX_BYTES_READ {
            return Err(ProbeError::ReadBudgetExceeded);
        }
        self.reader.seek(SeekFrom::Start(offset)).map_err(|e| ProbeError::Io(e.kind()))?;
        let mut buf = [0u8; N];
        self.reader.read_exact(&mut buf).map_err(|e| match e.kind() {
            std::io::ErrorKind::UnexpectedEof => ProbeError::Truncated,
            kind => ProbeError::Io(kind),
        })?;
        Ok(buf)
    }

    fn count_chunk(&mut self) -> Result<()> {
        self.chunks = self.chunks.saturating_add(1);
        if self.chunks > MAX_BOXES {
            return Err(ProbeError::TooManyBoxes);
        }
        Ok(())
    }

    /// Lit un en-tete de chunk RIFF (4 octets ID + 4 octets taille LE).
    fn next_chunk(&mut self, pos: u64, end: u64) -> Result<Option<RiffChunk>> {
        if pos >= end {
            return Ok(None);
        }
        let header_end = pos.checked_add(8).ok_or(ProbeError::BoxOverflow)?;
        if header_end > end {
            return Err(ProbeError::Truncated);
        }
        self.count_chunk()?;
        let head = self.read_at::<8>(pos)?;
        let id = four_bytes_at(&head, 0)?;
        let size = u64::from(u32_le_at(&head, 4)?);
        let payload_end = header_end.checked_add(size).ok_or(ProbeError::BoxOverflow)?;
        if payload_end > end {
            return Err(ProbeError::Truncated);
        }
        // Padding RIFF sur 2 octets (un octet nul si taille impaire, borne a `end`).
        let padded_end = if !size.is_multiple_of(2) && payload_end < end {
            payload_end.checked_add(1).ok_or(ProbeError::BoxOverflow)?
        } else {
            payload_end
        };
        Ok(Some(RiffChunk { id, payload_start: header_end, payload_len: size, next_pos: padded_end }))
    }
}

struct ParsedHdrl {
    avih_width: u32,
    avih_height: u32,
    duration_ms: u64,
    video: Option<VideoInfo>,
    tracks: Vec<TrackInfo>,
    stream_count: usize,
}

/// Sonde un conteneur RIFF dont l'en-tete `RIFF....AVI ` (12 octets) a deja ete verifie.
pub(crate) fn probe_avi<R: Read + Seek>(reader: &mut R, len: u64, bytes_read: &mut u64) -> Result<ProbeInfo> {
    let mut avi = AviReader { reader, len, bytes_read, chunks: 0 };
    let riff_size_bytes = avi.read_at::<4>(4)?;
    let riff_size = u64::from(u32::from_le_bytes(riff_size_bytes));
    if riff_size < 4 {
        return Err(ProbeError::InvalidBoxSize);
    }
    let riff_end = 8u64.checked_add(riff_size).ok_or(ProbeError::BoxOverflow)?;
    if riff_end > len {
        return Err(ProbeError::Truncated);
    }
    // Detecte un second segment RIFF `AVIX` (OpenDML) et refuse proprement sans ignorer la suite.
    let next_riff_pos = if !riff_size.is_multiple_of(2) && riff_end < len {
        riff_end.checked_add(1).ok_or(ProbeError::BoxOverflow)?
    } else {
        riff_end
    };
    if next_riff_pos.checked_add(12).is_some_and(|e| e <= len) {
        let next_head = avi.read_at::<12>(next_riff_pos)?;
        if next_head.get(0..4) == Some(b"RIFF".as_slice()) && next_head.get(8..12) == Some(b"AVIX".as_slice()) {
            return Err(ProbeError::UnsupportedContainer);
        }
    }

    let mut pos = 12u64;
    while let Some(RiffChunk { id, payload_start, payload_len, next_pos }) = avi.next_chunk(pos, riff_end)? {
        // Fichier minimal de signature seule (ex. F.1 `RIFF\x24\0\0\0AVI ` suivi de zeros).
        if id == [0, 0, 0, 0] && payload_len == 0 {
            break;
        }
        if id == *b"LIST" {
            if payload_len < 4 {
                return Err(ProbeError::BoxTooShort);
            }
            let list_type = avi.read_at::<4>(payload_start)?;
            if list_type == *b"hdrl" {
                let list_start = payload_start.checked_add(4).ok_or(ProbeError::BoxOverflow)?;
                let list_end = payload_start.checked_add(payload_len).ok_or(ProbeError::BoxOverflow)?;
                let parsed = parse_hdrl(&mut avi, list_start, list_end)?;
                return build_probe_info(parsed);
            }
        }
        pos = next_pos;
    }

    let info =
        ProbeInfo { container: Container::Avi, duration_ms: 0, video: None, tracks: Vec::new(), chapters: Vec::new() };
    debug_assert!(Message::Probe(info.clone()).validate().is_ok());
    Ok(info)
}

fn parse_hdrl<R: Read + Seek>(avi: &mut AviReader<'_, R>, start: u64, end: u64) -> Result<ParsedHdrl> {
    let mut parsed =
        ParsedHdrl { avih_width: 0, avih_height: 0, duration_ms: 0, video: None, tracks: Vec::new(), stream_count: 0 };
    walk_hdrl(avi, start, end, 1, &mut parsed)?;
    Ok(parsed)
}

fn walk_hdrl<R: Read + Seek>(
    avi: &mut AviReader<'_, R>,
    mut pos: u64,
    end: u64,
    depth: usize,
    out: &mut ParsedHdrl,
) -> Result<()> {
    if depth > MAX_BOX_DEPTH {
        return Err(ProbeError::NestingTooDeep);
    }
    while let Some(RiffChunk { id, payload_start, payload_len, next_pos }) = avi.next_chunk(pos, end)? {
        if id == *b"avih" {
            if payload_len < 56 {
                return Err(ProbeError::BoxTooShort);
            }
            let buf = avi.read_at::<56>(payload_start)?;
            let us_per_frame = u32_le_at(&buf, 0)?;
            let total_frames = u32_le_at(&buf, 16)?;
            out.avih_width = u32_le_at(&buf, 32)?;
            out.avih_height = u32_le_at(&buf, 36)?;
            if us_per_frame > 0 && total_frames > 0 {
                let total_us = u128::from(us_per_frame)
                    .checked_mul(u128::from(total_frames))
                    .ok_or(ProbeError::DurationOutOfRange)?;
                let ms_u128 = total_us.checked_div(1000).ok_or(ProbeError::DurationOutOfRange)?;
                let ms = u64::try_from(ms_u128).map_err(|_| ProbeError::DurationOutOfRange)?;
                if ms > MAX_DURATION_MS {
                    return Err(ProbeError::DurationOutOfRange);
                }
                out.duration_ms = ms;
            }
        } else if id == *b"LIST" {
            if payload_len < 4 {
                return Err(ProbeError::BoxTooShort);
            }
            let list_type = avi.read_at::<4>(payload_start)?;
            let sub_start = payload_start.checked_add(4).ok_or(ProbeError::BoxOverflow)?;
            let sub_end = payload_start.checked_add(payload_len).ok_or(ProbeError::BoxOverflow)?;
            let next_depth = depth.saturating_add(1);
            if list_type == *b"strl" {
                parse_strl(avi, sub_start, sub_end, next_depth, out)?;
            } else {
                // Sous-liste imbriquee dans `hdrl` : verifie la profondeur bornee (CF6-3).
                walk_hdrl(avi, sub_start, sub_end, next_depth, out)?;
            }
        }
        pos = next_pos;
    }
    Ok(())
}

fn parse_strl<R: Read + Seek>(
    avi: &mut AviReader<'_, R>,
    mut pos: u64,
    end: u64,
    depth: usize,
    out: &mut ParsedHdrl,
) -> Result<()> {
    if depth > MAX_BOX_DEPTH {
        return Err(ProbeError::NestingTooDeep);
    }
    if out.stream_count >= usize::from(MAX_TRACKS) {
        return Err(ProbeError::TooManyTracks);
    }
    // Regle unifiee avec AviAudioReader et AviDemuxer : chaque LIST `strl` occupe un slot 0-based (track_id = slot + 1).
    let stream_index = out.stream_count;
    out.stream_count = out.stream_count.saturating_add(1);

    let mut kind: Option<TrackKind> = None;
    let mut handler_fourcc = [0u8; 4];
    let mut format_fourcc = [0u8; 4];
    let mut width = 0u32;
    let mut height = 0u32;
    let mut stream_duration_ms = 0u64;
    let mut strh_sample_size = 0u32;
    let mut strh_dw_start = 0u32;
    let mut strh_scale = 0u32;
    let mut strh_rate = 0u32;
    let mut audio_codec = Codec::Unknown;
    let mut audio_channels = 0u8;
    let mut audio_sample_rate = 0u32;
    let mut audio_block_align = 0u16;
    let mut audio_is_mp3_0055 = false;

    while let Some(RiffChunk { id, payload_start, payload_len, next_pos }) = avi.next_chunk(pos, end)? {
        if id == *b"strh" {
            if payload_len < 48 {
                return Err(ProbeError::BoxTooShort);
            }
            let buf = avi.read_at::<48>(payload_start)?;
            let fcc_type = four_bytes_at(&buf, 0)?;
            handler_fourcc = four_bytes_at(&buf, 4)?;
            let scale = u32_le_at(&buf, 20)?;
            let rate = u32_le_at(&buf, 24)?;
            strh_dw_start = u32_le_at(&buf, 28)?;
            strh_scale = scale;
            strh_rate = rate;
            let length = u32_le_at(&buf, 32)?;
            strh_sample_size = u32_le_at(&buf, 44)?;
            kind = Some(match &fcc_type {
                b"vids" => TrackKind::Video,
                b"auds" => TrackKind::Audio,
                b"txts" => TrackKind::Subtitle,
                _ => TrackKind::Other,
            });
            if rate > 0 && scale > 0 && length > 0 {
                let num = u128::from(length)
                    .checked_mul(u128::from(scale))
                    .and_then(|v| v.checked_mul(1000))
                    .ok_or(ProbeError::DurationOutOfRange)?;
                let ms_u128 = num.checked_div(u128::from(rate)).ok_or(ProbeError::DurationOutOfRange)?;
                let ms = u64::try_from(ms_u128).map_err(|_| ProbeError::DurationOutOfRange)?;
                if ms > MAX_DURATION_MS {
                    return Err(ProbeError::DurationOutOfRange);
                }
                stream_duration_ms = ms;
            }
        } else if id == *b"strf" && kind == Some(TrackKind::Video) {
            if payload_len < 40 {
                return Err(ProbeError::BoxTooShort);
            }
            // BITMAPINFOHEADER (40 octets)
            let buf = avi.read_at::<40>(payload_start)?;
            let bi_w = i32_le_at(&buf, 4)?;
            let bi_h = i32_le_at(&buf, 8)?;
            if bi_w > 0 {
                width = bi_w.unsigned_abs();
            }
            if bi_h != 0 {
                height = bi_h.unsigned_abs();
            }
            format_fourcc = four_bytes_at(&buf, 16)?;
        } else if id == *b"strf" && kind == Some(TrackKind::Audio) {
            let (codec, ch, sr, block_align, is_mp3_0055) = parse_waveformatex(avi, payload_start, payload_len)?;
            audio_codec = codec;
            audio_channels = ch;
            audio_sample_rate = sr;
            audio_block_align = block_align;
            audio_is_mp3_0055 = is_mp3_0055;
        }
        pos = next_pos;
    }

    let Some(track_kind) = kind else {
        return Ok(());
    };
    if track_kind == TrackKind::Audio
        && (strh_dw_start != 0
            || (audio_is_mp3_0055
                && (strh_scale == 0
                    || strh_rate == 0
                    || (strh_sample_size != 0 && strh_sample_size != u32::from(audio_block_align)))))
    {
        // Defaut limite a cette piste son : marquee non lisible sans rejeter le fichier entier.
        audio_codec = Codec::Unknown;
        audio_channels = 0;
        audio_sample_rate = 0;
    }
    let mut track_info = TrackInfo::basic(track_kind, None, Title::default());
    track_info.track_id = u32::try_from(stream_index.saturating_add(1)).unwrap_or(0);
    if track_kind == TrackKind::Audio {
        track_info.codec = audio_codec;
        track_info.channels = audio_channels;
        track_info.sample_rate = audio_sample_rate;
    }
    out.tracks.push(track_info);

    if out.duration_ms == 0 && stream_duration_ms > 0 {
        out.duration_ms = stream_duration_ms;
    }

    if track_kind == TrackKind::Video && out.video.is_none() {
        let w = if width > 0 { width } else { out.avih_width };
        let h = if height > 0 { height } else { out.avih_height };
        if w > MAX_DIMENSION || h > MAX_DIMENSION {
            return Err(ProbeError::DimensionOutOfRange);
        }
        if (w == 0) != (h == 0) {
            return Err(ProbeError::InvalidDimensions);
        }
        if w > 0 && h > 0 {
            let codec = if format_fourcc == [0; 4] {
                video_codec_from_fourcc(handler_fourcc)
            } else {
                video_codec_from_fourcc(format_fourcc)
            }
            .unwrap_or(Codec::Unknown);
            out.video = Some(VideoInfo {
                width: w,
                height: h,
                codec,
                pixel_format: PixelFormat::Unknown,
                sar: None,
                rotation: Rotation::Deg0,
            });
        }
    }

    Ok(())
}

fn parse_waveformatex<R: Read + Seek>(
    avi: &mut AviReader<'_, R>,
    payload_start: u64,
    payload_len: u64,
) -> Result<(Codec, u8, u32, u16, bool)> {
    const UNREADABLE: (Codec, u8, u32, u16, bool) = (Codec::Unknown, 0, 0, 0, false);

    if payload_len > MAX_AUDIO_STRF_BYTES {
        return Err(ProbeError::ElementTooLarge);
    }
    if payload_len < 16 {
        return Ok(UNREADABLE);
    }
    let buf = avi.read_at::<16>(payload_start)?;
    let format_tag = u16_le_at(&buf, 0)?;
    let n_channels = u16_le_at(&buf, 2)?;
    let sample_rate = u32_le_at(&buf, 4)?;
    let n_block_align = u16_le_at(&buf, 12)?;

    let mut cb_size = 0u16;
    if payload_len >= 18 {
        let cb_off = payload_start.checked_add(16).ok_or(ProbeError::BoxOverflow)?;
        let cb_bytes = avi.read_at::<2>(cb_off)?;
        cb_size = u16::from_le_bytes(cb_bytes);
        let declared = 18u64.checked_add(u64::from(cb_size)).ok_or(ProbeError::BoxOverflow)?;
        if declared > payload_len {
            return Ok(UNREADABLE);
        }
    }

    if format_tag == 0x0055 {
        if payload_len < 18
            || !(1..=2).contains(&n_channels)
            || !(MIN_AUDIO_SAMPLE_RATE..=MAX_AUDIO_SAMPLE_RATE).contains(&sample_rate)
            || n_block_align == 0
            || (cb_size != 0 && cb_size < 12)
        {
            return Ok(UNREADABLE);
        }
        if cb_size >= 12 {
            let ext_off = payload_start.checked_add(18).ok_or(ProbeError::BoxOverflow)?;
            let ext = avi.read_at::<12>(ext_off)?;
            let w_id = u16_le_at(&ext, 0)?;
            let fdw_flags = u32_le_at(&ext, 2)?;
            if w_id > 2 || fdw_flags > 2 {
                return Ok(UNREADABLE);
            }
        }
        return Ok((Codec::Mp3, n_channels as u8, sample_rate, n_block_align, true));
    }

    let codec = match format_tag {
        0x0001 | 0x0003 => Codec::Pcm,
        0x0050 => Codec::Mp3,
        0x2000 => Codec::Ac3,
        0x00FF => Codec::Aac,
        _ => Codec::Unknown,
    };
    let channels = if n_channels <= u16::from(MAX_AUDIO_CHANNELS) { n_channels as u8 } else { 0 };
    let sr = if (MIN_AUDIO_SAMPLE_RATE..=MAX_AUDIO_SAMPLE_RATE).contains(&sample_rate) { sample_rate } else { 0 };
    Ok((codec, channels, sr, n_block_align, false))
}

pub(crate) fn video_codec_from_fourcc(fourcc: [u8; 4]) -> Option<Codec> {
    let upper = [
        fourcc.first().copied().unwrap_or(0).to_ascii_uppercase(),
        fourcc.get(1).copied().unwrap_or(0).to_ascii_uppercase(),
        fourcc.get(2).copied().unwrap_or(0).to_ascii_uppercase(),
        fourcc.get(3).copied().unwrap_or(0).to_ascii_uppercase(),
    ];
    match &upper {
        b"H264" | b"AVC1" | b"X264" | b"DAVC" | b"VSSH" => Some(Codec::H264),
        b"HEVC" | b"HVC1" | b"H265" => Some(Codec::Hevc),
        b"MPG2" | b"MPEG" => Some(Codec::Mpeg2),
        b"XVID" | b"DIVX" | b"DX50" | b"MP4V" | b"FMP4" => Some(Codec::Mpeg4Part2),
        _ => None,
    }
}

fn build_probe_info(parsed: ParsedHdrl) -> Result<ProbeInfo> {
    let info = ProbeInfo {
        container: Container::Avi,
        duration_ms: parsed.duration_ms,
        video: parsed.video,
        tracks: parsed.tracks,
        chapters: Vec::new(),
    };
    debug_assert!(Message::Probe(info.clone()).validate().is_ok());
    Ok(info)
}
