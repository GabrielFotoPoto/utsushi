//! Sonde RIFF/AVI bornee (sous-lot F.6a, 0 `unsafe`).
//!
//! Lit uniquement l'en-tete RIFF et la liste `hdrl` (`avih` + `strl`/`strh`/`strf`) sans jamais parcourir `movi`.
//! Budgets stricts : profondeur <= `MAX_BOX_DEPTH` (32), chunks <= `MAX_BOXES`, octets lus <= `MAX_BYTES_READ`,
//! pistes <= `MAX_TRACKS` (64). Un fichier minimal sans `hdrl` (ex. signature seule F.1) renvoie `container_only`.

use std::io::{Read, Seek, SeekFrom};

use utsushi_ipc::limits::{MAX_DIMENSION, MAX_DURATION_MS, MAX_TRACKS};
use utsushi_ipc::{Codec, Container, PixelFormat, ProbeInfo, Rotation, Title, TrackInfo, TrackKind, VideoInfo};

use crate::error::ProbeError;
use crate::limits::{MAX_BOX_DEPTH, MAX_BOXES, MAX_BYTES_READ};

type Result<T> = std::result::Result<T, ProbeError>;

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
        let id = [head[0], head[1], head[2], head[3]];
        let size = u64::from(u32::from_le_bytes([head[4], head[5], head[6], head[7]]));
        let payload_end = header_end.checked_add(size).ok_or(ProbeError::BoxOverflow)?;
        if payload_end > end {
            return Err(ProbeError::Truncated);
        }
        // Padding RIFF sur 2 octets (un octet nul si taille impaire, borne a `end`).
        let padded_end = if size % 2 == 1 && payload_end < end {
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

    Ok(ProbeInfo { container: Container::Avi, duration_ms: 0, video: None, tracks: Vec::new(), chapters: Vec::new() })
}

fn parse_hdrl<R: Read + Seek>(avi: &mut AviReader<'_, R>, start: u64, end: u64) -> Result<ParsedHdrl> {
    let mut parsed = ParsedHdrl { avih_width: 0, avih_height: 0, duration_ms: 0, video: None, tracks: Vec::new() };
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
            let us_per_frame = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
            let total_frames = u32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]);
            out.avih_width = u32::from_le_bytes([buf[32], buf[33], buf[34], buf[35]]);
            out.avih_height = u32::from_le_bytes([buf[36], buf[37], buf[38], buf[39]]);
            if us_per_frame > 0 && total_frames > 0 {
                let total_us = u128::from(us_per_frame) * u128::from(total_frames);
                let ms = u64::try_from(total_us / 1000).map_err(|_| ProbeError::DurationOutOfRange)?;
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
            if list_type == *b"strl" {
                parse_strl(avi, sub_start, sub_end, depth + 1, out)?;
            } else {
                // Sous-liste imbriquee dans `hdrl` : verifie la profondeur bornee (CF6-3).
                walk_hdrl(avi, sub_start, sub_end, depth + 1, out)?;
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
    if out.tracks.len() >= usize::from(MAX_TRACKS) {
        return Err(ProbeError::TooManyTracks);
    }

    let mut kind: Option<TrackKind> = None;
    let mut handler_fourcc = [0u8; 4];
    let mut format_fourcc = [0u8; 4];
    let mut width = 0u32;
    let mut height = 0u32;
    let mut stream_duration_ms = 0u64;

    while let Some(RiffChunk { id, payload_start, payload_len, next_pos }) = avi.next_chunk(pos, end)? {
        if id == *b"strh" {
            if payload_len < 48 {
                return Err(ProbeError::BoxTooShort);
            }
            let buf = avi.read_at::<48>(payload_start)?;
            let fcc_type = [buf[0], buf[1], buf[2], buf[3]];
            handler_fourcc = [buf[4], buf[5], buf[6], buf[7]];
            let scale = u32::from_le_bytes([buf[20], buf[21], buf[22], buf[23]]);
            let rate = u32::from_le_bytes([buf[24], buf[25], buf[26], buf[27]]);
            let length = u32::from_le_bytes([buf[32], buf[33], buf[34], buf[35]]);
            kind = Some(match &fcc_type {
                b"vids" => TrackKind::Video,
                b"auds" => TrackKind::Audio,
                b"txts" => TrackKind::Subtitle,
                _ => TrackKind::Other,
            });
            if rate > 0 && scale > 0 && length > 0 {
                let ms_u128 = (u128::from(length) * u128::from(scale) * 1000) / u128::from(rate);
                if let Ok(ms) = u64::try_from(ms_u128)
                    && ms <= MAX_DURATION_MS
                {
                    stream_duration_ms = ms;
                }
            }
        } else if id == *b"strf" && kind == Some(TrackKind::Video) && payload_len >= 40 {
            // BITMAPINFOHEADER (40 octets)
            let buf = avi.read_at::<40>(payload_start)?;
            let bi_w = i32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
            let bi_h = i32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
            if bi_w > 0 {
                width = bi_w as u32;
            }
            if bi_h != 0 {
                height = bi_h.unsigned_abs();
            }
            format_fourcc = [buf[16], buf[17], buf[18], buf[19]];
        }
        pos = next_pos;
    }

    let Some(track_kind) = kind else {
        return Ok(());
    };
    out.tracks.push(TrackInfo::basic(track_kind, None, Title::default()));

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
            let codec = video_codec_from_fourcc(format_fourcc)
                .or_else(|| video_codec_from_fourcc(handler_fourcc))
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

fn video_codec_from_fourcc(fourcc: [u8; 4]) -> Option<Codec> {
    let upper = [
        fourcc[0].to_ascii_uppercase(),
        fourcc[1].to_ascii_uppercase(),
        fourcc[2].to_ascii_uppercase(),
        fourcc[3].to_ascii_uppercase(),
    ];
    match &upper {
        b"H264" | b"AVC1" | b"X264" | b"DAVC" | b"VSSH" => Some(Codec::H264),
        b"HEVC" | b"HVC1" | b"H265" => Some(Codec::Hevc),
        b"MPG2" | b"MPEG" => Some(Codec::Mpeg2),
        _ => None,
    }
}

fn build_probe_info(parsed: ParsedHdrl) -> Result<ProbeInfo> {
    Ok(ProbeInfo {
        container: Container::Avi,
        duration_ms: parsed.duration_ms,
        video: parsed.video,
        tracks: parsed.tracks,
        chapters: Vec::new(),
    })
}
