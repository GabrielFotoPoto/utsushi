//! Demultiplexeur AVI audio borne (lot F.6b.1, MP3 `0x0055` CBR/ABR/VBR, 0 `unsafe`).
//!
//! Implemente `symphonia::core::formats::FormatReader` pour alimenter directement le decodeur MP3
//! Symphonia existant dans `AudioDecoderSession`, sans nouvelle dependance Cargo ni changement IPC.

#![forbid(unsafe_code)]
#![deny(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects
)]

use std::io::{self, Read, Seek, SeekFrom};

use symphonia::core::audio::Channels;
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::AudioCodecParameters;
use symphonia::core::codecs::audio::well_known::CODEC_ID_MP3;
use symphonia::core::common::FourCc;
use symphonia::core::errors::{Error as SymphoniaError, Result as SymphoniaResult, SeekErrorKind};
use symphonia::core::formats::{FormatId, FormatInfo, FormatReader, MediaInfo, SeekMode, SeekTo, SeekedTo, Track};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::{Metadata, MetadataLog};
use symphonia::core::packet::Packet;
use symphonia::core::units::{Duration as SymphoniaDuration, TimeBase, Timestamp};
use utsushi_ipc::ErrorCode;
use utsushi_ipc::limits::{MAX_AUDIO_SAMPLE_RATE, MAX_TRACKS, MIN_AUDIO_SAMPLE_RATE};

/// Profondeur maximale d'imbrication de listes `LIST`.
const MAX_BOX_DEPTH: usize = 32;
/// Nombre maximal de chunks d'en-tete inspectes dans `RIFF` / `hdrl`.
const MAX_HEADER_CHUNKS: u32 = 4_096;
/// Taille maximale d'un chunk `strf` audio (`WAVEFORMATEX`, 64 Kio).
const MAX_AUDIO_STRF_BYTES: u64 = 64 * 1024;
/// Taille maximale acceptee pour l'index `idx1` (16 Mio -> 1 048 576 entrees de 16 octets).
const MAX_IDX1_BYTES: u64 = 16 * 1024 * 1024;
/// Nombre maximal de chunks audio retenus pour une piste.
const MAX_AUDIO_CHUNKS: usize = 500_000;
/// Taille maximale d'un chunk audio individuel (2 Mio, aligne sur `MAX_PACKET_BYTES`).
const MAX_CHUNK_BYTES: u32 = 2 * 1024 * 1024;
/// Nombre maximal de chunks inspectes dans `movi` lors du repli sans `idx1`.
const MAX_MOVI_CHUNKS: u32 = 2_000_000;
/// Taille maximale du tampon de reassemblage de trames MP3 inter-chunks (64 Kio).
const MAX_RESYNC_BYTES: usize = 64 * 1024;
/// Nombre maximal d'octets ignores consecutivement lors d'une recherche de syncword MP3.
const MAX_SYNC_SKIP_BYTES: usize = 64 * 1024;

const FORMAT_INFO_AVI: FormatInfo = FormatInfo {
    format: FormatId::new(FourCc::new(*b"AVI ")),
    short_name: "avi",
    long_name: "Audio Video Interleave (MP3)",
};

/// Detecte un en-tete RIFF AVI (`RIFF....AVI `) dans les 12 premiers octets.
pub fn is_avi_header(head: &[u8]) -> bool {
    let Some(magic) = head.get(0..4) else { return false };
    let Some(form) = head.get(8..12) else { return false };
    magic == b"RIFF" && form == b"AVI "
}

#[derive(Clone, Copy)]
struct RiffChunk {
    id: [u8; 4],
    payload_start: u64,
    payload_len: u64,
    next_pos: u64,
}

#[derive(Clone, Copy)]
struct AudioChunk {
    data_offset: u64,
    size: u32,
}

#[derive(Clone, Copy)]
struct AviAudioStream {
    track_id: u32,
    chunk_id: [u8; 4],
    format_tag: u16,
    channels: u8,
    sample_rate: u32,
}

#[derive(Clone, Copy)]
struct Mp3FrameInfo {
    frame_len: usize,
    samples: u64,
}

/// Snapshot leger de la position dans le flux de chunks pour le pre-roll au `seek`.
#[derive(Clone, Copy)]
struct StreamPos {
    chunk_idx: usize,
    chunk_offset: usize,
    sample_ts: u64,
}

/// Demultiplexeur AVI audio borne implementant `FormatReader` (Symphonia 0.6).
pub struct AviAudioReader {
    source: Box<dyn MediaSource>,
    tracks: Vec<Track>,
    media_info: MediaInfo,
    metadata: MetadataLog,
    track_id: u32,
    sample_rate: u32,
    chunks: Vec<AudioChunk>,
    /// Index du prochain chunk a lire (ou en cours de lecture partielle).
    chunk_idx: usize,
    /// Octets deja consommes dans `chunks[chunk_idx]`.
    chunk_offset: usize,
    /// Tampon de reassemblage inter-chunks pour trames MP3 a cheval sur deux `01wb`.
    buf: Vec<u8>,
    buf_pos: usize,
    /// Horodatage courant en echantillons (base `1 / sample_rate`).
    current_sample: u64,
    /// Position du debut de `buf[buf_pos..]` dans les chunks (pour calcul exact au seek).
    buf_chunks: Vec<(usize, usize, usize)>,
}

impl AviAudioReader {
    /// Ouvre et valide le conteneur AVI, puis indexe les chunks de la piste audio MP3 choisie.
    pub fn open(mut source: Box<dyn MediaSource>, wanted_track: Option<u32>) -> Result<Self, ErrorCode> {
        let file_len = source.seek(SeekFrom::End(0)).map_err(|_| ErrorCode::OpenFailed)?;
        if file_len < 12 {
            return Err(ErrorCode::CorruptMedia);
        }

        let head = read_exact_at(&mut *source, 0, file_len, 12)?;
        if !is_avi_header(&head) {
            return Err(ErrorCode::CorruptMedia);
        }
        let riff_size = u64::from(u32_le_at(&head, 4)?);
        if riff_size < 4 {
            return Err(ErrorCode::CorruptMedia);
        }
        let riff_end = 8u64.checked_add(riff_size).ok_or(ErrorCode::CorruptMedia)?;
        if riff_end > file_len {
            return Err(ErrorCode::CorruptMedia);
        }

        let mut header_chunks = 0u32;
        let mut streams: Vec<AviAudioStream> = Vec::new();
        let mut total_streams = 0usize;
        let mut movi_type_offset: Option<u64> = None;
        let mut movi_end: u64 = 0;
        let mut idx1_span: Option<(u64, u64)> = None;

        let mut pos = 12u64;
        while let Some(chunk) =
            next_chunk(&mut *source, pos, riff_end, file_len, &mut header_chunks, MAX_HEADER_CHUNKS)?
        {
            if chunk.id == [0, 0, 0, 0] && chunk.payload_len == 0 {
                break;
            }
            if chunk.id == *b"LIST" {
                if chunk.payload_len < 4 {
                    return Err(ErrorCode::CorruptMedia);
                }
                let list_type = read_4_at(&mut *source, chunk.payload_start, file_len)?;
                let body_start = chunk.payload_start.checked_add(4).ok_or(ErrorCode::CorruptMedia)?;
                let body_end = chunk.payload_start.checked_add(chunk.payload_len).ok_or(ErrorCode::CorruptMedia)?;
                if list_type == *b"hdrl" {
                    walk_hdrl(
                        &mut *source,
                        body_start,
                        body_end,
                        file_len,
                        1,
                        &mut header_chunks,
                        &mut total_streams,
                        &mut streams,
                    )?;
                } else if list_type == *b"movi" && movi_type_offset.is_none() {
                    movi_type_offset = Some(chunk.payload_start);
                    movi_end = body_end;
                }
            } else if chunk.id == *b"idx1" && idx1_span.is_none() {
                if !chunk.payload_len.is_multiple_of(16) {
                    return Err(ErrorCode::CorruptMedia);
                }
                if chunk.payload_len > MAX_IDX1_BYTES {
                    return Err(ErrorCode::LimitExceeded);
                }
                idx1_span = Some((chunk.payload_start, chunk.payload_len));
            }
            pos = chunk.next_pos;
        }

        let Some(movi_base) = movi_type_offset else {
            return Err(ErrorCode::CorruptMedia);
        };

        let chosen = select_audio_stream(&streams, wanted_track)?;
        if chosen.format_tag != 0x0055 {
            return Err(ErrorCode::UnsupportedAudio);
        }

        let chunks = if let Some((idx_start, idx_len)) = idx1_span {
            parse_idx1(&mut *source, idx_start, idx_len, movi_base, movi_end, file_len, chosen.chunk_id)?
        } else {
            let movi_body_start = movi_base.checked_add(4).ok_or(ErrorCode::CorruptMedia)?;
            scan_movi(&mut *source, movi_body_start, movi_end, file_len, chosen.chunk_id)?
        };

        if chunks.is_empty() {
            return Err(ErrorCode::CorruptMedia);
        }

        let tracks: Vec<Track> =
            streams.iter().copied().filter(|s| s.format_tag == 0x0055).map(build_mp3_track).collect();
        Ok(Self {
            source,
            tracks,
            media_info: MediaInfo::default(),
            metadata: MetadataLog::default(),
            track_id: chosen.track_id,
            sample_rate: chosen.sample_rate,
            chunks,
            chunk_idx: 0,
            chunk_offset: 0,
            buf: Vec::new(),
            buf_pos: 0,
            current_sample: 0,
            buf_chunks: Vec::new(),
        })
    }

    fn reset_stream(&mut self) {
        self.chunk_idx = 0;
        self.chunk_offset = 0;
        self.buf.clear();
        self.buf_pos = 0;
        self.current_sample = 0;
        self.buf_chunks.clear();
    }

    fn seek_to_pos(&mut self, pos: StreamPos) {
        self.chunk_idx = pos.chunk_idx;
        self.chunk_offset = pos.chunk_offset;
        self.buf.clear();
        self.buf_pos = 0;
        self.current_sample = pos.sample_ts;
        self.buf_chunks.clear();
    }

    /// Position (chunk_idx, chunk_offset) correspondant a l'octet `buf_pos` dans `self.buf`.
    fn current_chunk_pos(&self) -> (usize, usize) {
        for &(buf_end, c_idx, c_end) in &self.buf_chunks {
            if self.buf_pos < buf_end {
                let rem_in_segment = buf_end.saturating_sub(self.buf_pos);
                let c_off = c_end.saturating_sub(rem_in_segment);
                return (c_idx, c_off);
            }
        }
        (self.chunk_idx, self.chunk_offset)
    }

    /// Charge des octets depuis les chunks audio dans `self.buf` jusqu'a avoir au moins `min_avail` octets
    /// disponibles, ou jusqu'a EOF. Renvoie `Ok(true)` si au moins un octet a ete ajoute.
    fn fill_buf(&mut self, min_avail: usize) -> SymphoniaResult<bool> {
        // Compacter le tampon si le prefixe consomme est important.
        if self.buf_pos > 0 && (self.buf_pos >= 4096 || self.buf_pos >= self.buf.len()) {
            let drained = self.buf_pos;
            self.buf.drain(..drained);
            self.buf_pos = 0;
            self.buf_chunks.retain_mut(|(end, _, _)| {
                if *end <= drained {
                    false
                } else {
                    *end = end.saturating_sub(drained);
                    true
                }
            });
        }

        let mut loaded = false;
        while self.buf.len().saturating_sub(self.buf_pos) < min_avail {
            let Some(&chunk) = self.chunks.get(self.chunk_idx) else {
                break;
            };
            let chunk_size = usize::try_from(chunk.size).map_err(|_| corrupt_io())?;
            if self.chunk_offset >= chunk_size {
                self.chunk_idx = self.chunk_idx.saturating_add(1);
                self.chunk_offset = 0;
                continue;
            }
            let avail_space = MAX_RESYNC_BYTES.saturating_sub(self.buf.len());
            if avail_space == 0 {
                return Err(SymphoniaError::DecodeError("avi mp3 resync buffer full"));
            }
            let remaining = chunk_size.saturating_sub(self.chunk_offset);
            let to_read = remaining.min(avail_space);
            let read_off = chunk
                .data_offset
                .checked_add(u64::try_from(self.chunk_offset).map_err(|_| corrupt_io())?)
                .ok_or_else(corrupt_io)?;
            self.source.seek(SeekFrom::Start(read_off))?;
            let old_len = self.buf.len();
            self.buf.resize(old_len.saturating_add(to_read), 0);
            let dst = self.buf.get_mut(old_len..).ok_or_else(corrupt_io)?;
            self.source.read_exact(dst)?;
            self.chunk_offset = self.chunk_offset.saturating_add(to_read);
            self.buf_chunks.push((self.buf.len(), self.chunk_idx, self.chunk_offset));
            if self.chunk_offset >= chunk_size {
                self.chunk_idx = self.chunk_idx.saturating_add(1);
                self.chunk_offset = 0;
            }
            loaded = true;
        }
        Ok(loaded)
    }

    /// Extrait la prochaine trame MP3 valide (et sa position d'origine dans les chunks).
    fn read_next_mp3_frame(&mut self) -> SymphoniaResult<Option<(StreamPos, Mp3FrameInfo, Vec<u8>)>> {
        let mut skipped = 0usize;
        loop {
            let avail = self.buf.len().saturating_sub(self.buf_pos);
            if avail < 4 && (!self.fill_buf(4)? || self.buf.len().saturating_sub(self.buf_pos) < 4) {
                return Ok(None);
            }
            let hdr_slice = self.buf.get(self.buf_pos..self.buf_pos.saturating_add(4)).ok_or_else(corrupt_io)?;
            let hdr = [
                *hdr_slice.first().ok_or_else(corrupt_io)?,
                *hdr_slice.get(1).ok_or_else(corrupt_io)?,
                *hdr_slice.get(2).ok_or_else(corrupt_io)?,
                *hdr_slice.get(3).ok_or_else(corrupt_io)?,
            ];
            if let Some(info) = parse_mp3_header(hdr) {
                if self.buf.len().saturating_sub(self.buf_pos) < info.frame_len {
                    self.fill_buf(info.frame_len)?;
                    if self.buf.len().saturating_sub(self.buf_pos) < info.frame_len {
                        // Trame finale tronquee a EOF : fin propre.
                        return Ok(None);
                    }
                }
                let (c_idx, c_off) = self.current_chunk_pos();
                let start_pos = StreamPos { chunk_idx: c_idx, chunk_offset: c_off, sample_ts: self.current_sample };
                let end = self.buf_pos.checked_add(info.frame_len).ok_or_else(corrupt_io)?;
                let data = self.buf.get(self.buf_pos..end).ok_or_else(corrupt_io)?.to_vec();
                self.buf_pos = end;
                self.current_sample = self.current_sample.saturating_add(info.samples);
                return Ok(Some((start_pos, info, data)));
            }
            // Resynchronisation octet par octet (ex. tag ID3 ou padding entre trames).
            self.buf_pos = self.buf_pos.saturating_add(1);
            skipped = skipped.saturating_add(1);
            if skipped > MAX_SYNC_SKIP_BYTES {
                return Err(SymphoniaError::DecodeError("avi mp3 syncword introuvable"));
            }
        }
    }
}

impl FormatReader for AviAudioReader {
    fn format_info(&self) -> &FormatInfo {
        &FORMAT_INFO_AVI
    }

    fn media_info(&self) -> &MediaInfo {
        &self.media_info
    }

    fn metadata(&mut self) -> Metadata<'_> {
        self.metadata.metadata()
    }

    fn seek(&mut self, _mode: SeekMode, to: SeekTo) -> SymphoniaResult<SeekedTo> {
        let target_sample: u64 = match to {
            SeekTo::Time { time, .. } => {
                let ns = time.as_nanos().max(0);
                let sr = i128::from(self.sample_rate);
                let samples = ns
                    .checked_mul(sr)
                    .and_then(|v| v.checked_add(500_000_000))
                    .and_then(|v| v.checked_div(1_000_000_000))
                    .ok_or_else(corrupt_io)?;
                u64::try_from(samples).unwrap_or(u64::MAX)
            }
            SeekTo::Timestamp { ts, .. } => u64::try_from(ts.get().max(0)).unwrap_or(0),
        };

        self.reset_stream();
        if target_sample == 0 {
            let zero = Timestamp::try_from(0u64).map_err(|_| corrupt_io())?;
            return Ok(SeekedTo { track_id: self.track_id, required_ts: zero, actual_ts: zero });
        }

        let mut prev_pos: Option<StreamPos> = None;
        while let Some((frame_pos, info, _)) = self.read_next_mp3_frame()? {
            let frame_end = frame_pos.sample_ts.saturating_add(info.samples);
            if frame_end > target_sample {
                // Pre-roll d'une trame precedente pour amorcer le bit reservoir MP3 sans perdre de signal.
                let landing = prev_pos.unwrap_or(frame_pos);
                self.seek_to_pos(landing);
                let req_ts = Timestamp::try_from(target_sample).map_err(|_| corrupt_io())?;
                let act_ts = Timestamp::try_from(landing.sample_ts).map_err(|_| corrupt_io())?;
                return Ok(SeekedTo { track_id: self.track_id, required_ts: req_ts, actual_ts: act_ts });
            }
            prev_pos = Some(frame_pos);
        }

        Err(SymphoniaError::SeekError(SeekErrorKind::OutOfRange))
    }

    fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    fn next_packet(&mut self) -> SymphoniaResult<Option<Packet>> {
        let Some((pos, info, data)) = self.read_next_mp3_frame()? else {
            return Ok(None);
        };
        let pts = Timestamp::try_from(pos.sample_ts).map_err(|_| corrupt_io())?;
        let dur = SymphoniaDuration::from(info.samples);
        Ok(Some(Packet::new(self.track_id, pts, dur, data)))
    }

    fn into_inner<'s>(self: Box<Self>) -> MediaSourceStream<'s>
    where
        Self: 's,
    {
        MediaSourceStream::new(self.source, Default::default())
    }
}

fn build_mp3_track(stream: AviAudioStream) -> Track {
    let mut params = AudioCodecParameters::new();
    params.for_codec(CODEC_ID_MP3).with_sample_rate(stream.sample_rate);
    let channels = if stream.channels == 1 {
        Channels::Positioned(symphonia::core::audio::Position::FRONT_LEFT)
    } else {
        Channels::Positioned(
            symphonia::core::audio::Position::FRONT_LEFT | symphonia::core::audio::Position::FRONT_RIGHT,
        )
    };
    params.with_channels(channels);

    let mut track = Track::new(stream.track_id);
    track.with_codec_params(CodecParameters::Audio(params));
    if let Some(tb) = TimeBase::try_from_recip(stream.sample_rate) {
        track.with_time_base(tb);
    }
    track
}

fn select_audio_stream(streams: &[AviAudioStream], wanted_track: Option<u32>) -> Result<AviAudioStream, ErrorCode> {
    match wanted_track {
        Some(id) => streams.iter().copied().find(|s| s.track_id == id).ok_or(ErrorCode::UnsupportedAudio),
        None => streams
            .iter()
            .copied()
            .find(|s| s.format_tag == 0x0055)
            .or_else(|| streams.first().copied())
            .ok_or(ErrorCode::UnsupportedAudio),
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_hdrl(
    source: &mut dyn MediaSource,
    mut pos: u64,
    end: u64,
    file_len: u64,
    depth: usize,
    chunk_count: &mut u32,
    total_streams: &mut usize,
    streams: &mut Vec<AviAudioStream>,
) -> Result<(), ErrorCode> {
    if depth > MAX_BOX_DEPTH {
        return Err(ErrorCode::LimitExceeded);
    }
    while let Some(chunk) = next_chunk(source, pos, end, file_len, chunk_count, MAX_HEADER_CHUNKS)? {
        if chunk.id == *b"LIST" {
            if chunk.payload_len < 4 {
                return Err(ErrorCode::CorruptMedia);
            }
            let list_type = read_4_at(source, chunk.payload_start, file_len)?;
            let sub_start = chunk.payload_start.checked_add(4).ok_or(ErrorCode::CorruptMedia)?;
            let sub_end = chunk.payload_start.checked_add(chunk.payload_len).ok_or(ErrorCode::CorruptMedia)?;
            let next_depth = depth.saturating_add(1);
            if list_type == *b"strl" {
                if *total_streams >= usize::from(MAX_TRACKS) {
                    return Err(ErrorCode::LimitExceeded);
                }
                let stream_idx = *total_streams;
                *total_streams = total_streams.saturating_add(1);
                if let Some(aud) = parse_audio_strl(source, sub_start, sub_end, file_len, stream_idx, chunk_count)? {
                    streams.push(aud);
                }
            } else {
                walk_hdrl(source, sub_start, sub_end, file_len, next_depth, chunk_count, total_streams, streams)?;
            }
        }
        pos = chunk.next_pos;
    }
    Ok(())
}

fn parse_audio_strl(
    source: &mut dyn MediaSource,
    mut pos: u64,
    end: u64,
    file_len: u64,
    stream_index: usize,
    chunk_count: &mut u32,
) -> Result<Option<AviAudioStream>, ErrorCode> {
    let mut is_audio = false;
    let mut parsed_strf: Option<(u16, u8, u32)> = None;

    while let Some(chunk) = next_chunk(source, pos, end, file_len, chunk_count, MAX_HEADER_CHUNKS)? {
        if chunk.id == *b"strh" {
            if chunk.payload_len < 48 {
                return Err(ErrorCode::CorruptMedia);
            }
            let buf = read_exact_at(source, chunk.payload_start, file_len, 48)?;
            let fcc_type = four_bytes_at(&buf, 0)?;
            if fcc_type == *b"auds" {
                is_audio = true;
                let scale = u32_le_at(&buf, 20)?;
                let rate = u32_le_at(&buf, 24)?;
                if scale == 0 || rate == 0 {
                    return Err(ErrorCode::CorruptMedia);
                }
            }
        } else if chunk.id == *b"strf" && is_audio {
            if chunk.payload_len > MAX_AUDIO_STRF_BYTES {
                return Err(ErrorCode::LimitExceeded);
            }
            if chunk.payload_len < 16 {
                return Err(ErrorCode::CorruptMedia);
            }
            let buf = read_exact_at(source, chunk.payload_start, file_len, 16)?;
            let format_tag = u16_le_at(&buf, 0)?;
            let n_channels = u16_le_at(&buf, 2)?;
            let sample_rate = u32_le_at(&buf, 4)?;
            if chunk.payload_len >= 18 {
                let cb_off = chunk.payload_start.checked_add(16).ok_or(ErrorCode::CorruptMedia)?;
                let cb_buf = read_exact_at(source, cb_off, file_len, 2)?;
                let cb_size = u16_le_at(&cb_buf, 0)?;
                let declared = 18u64.checked_add(u64::from(cb_size)).ok_or(ErrorCode::CorruptMedia)?;
                if declared > chunk.payload_len {
                    return Err(ErrorCode::CorruptMedia);
                }
            }
            if format_tag == 0x0055 {
                if chunk.payload_len < 18 {
                    return Err(ErrorCode::CorruptMedia);
                }
                if !(1..=2).contains(&n_channels) {
                    return Err(ErrorCode::CorruptMedia);
                }
                if !(MIN_AUDIO_SAMPLE_RATE..=MAX_AUDIO_SAMPLE_RATE).contains(&sample_rate) {
                    return Err(ErrorCode::CorruptMedia);
                }
            }
            parsed_strf = Some((format_tag, u8::try_from(n_channels).unwrap_or(0), sample_rate));
        }
        pos = chunk.next_pos;
    }

    if !is_audio {
        return Ok(None);
    }
    let Some((format_tag, channels, sample_rate)) = parsed_strf else {
        return Err(ErrorCode::CorruptMedia);
    };
    let chunk_id = stream_chunk_id(stream_index, b"wb")?;
    let track_id = u32::try_from(stream_index.saturating_add(1)).map_err(|_| ErrorCode::LimitExceeded)?;
    Ok(Some(AviAudioStream { track_id, chunk_id, format_tag, channels, sample_rate }))
}

fn stream_chunk_id(stream_index: usize, suffix: &[u8; 2]) -> Result<[u8; 4], ErrorCode> {
    if stream_index > 99 {
        return Err(ErrorCode::LimitExceeded);
    }
    let tens = u8::try_from(stream_index / 10).map_err(|_| ErrorCode::LimitExceeded)?;
    let ones = u8::try_from(stream_index % 10).map_err(|_| ErrorCode::LimitExceeded)?;
    Ok([b'0'.saturating_add(tens), b'0'.saturating_add(ones), suffix[0], suffix[1]])
}

fn parse_idx1(
    source: &mut dyn MediaSource,
    idx_start: u64,
    idx_len: u64,
    movi_base: u64,
    movi_end: u64,
    file_len: u64,
    wanted_id: [u8; 4],
) -> Result<Vec<AudioChunk>, ErrorCode> {
    let mut chunks = Vec::new();
    let mut base_resolved: Option<u64> = None;
    let mut offset = 0u64;
    let mut block = [0u8; 4096];

    while offset < idx_len {
        let to_read =
            usize::try_from((idx_len.saturating_sub(offset)).min(4096)).map_err(|_| ErrorCode::CorruptMedia)?;
        let read_pos = idx_start.checked_add(offset).ok_or(ErrorCode::CorruptMedia)?;
        source.seek(SeekFrom::Start(read_pos)).map_err(|_| ErrorCode::CorruptMedia)?;
        let slice = block.get_mut(..to_read).ok_or(ErrorCode::CorruptMedia)?;
        source.read_exact(slice).map_err(|_| ErrorCode::CorruptMedia)?;

        let mut i = 0usize;
        while i.saturating_add(16) <= to_read {
            let entry_id = four_bytes_at(slice, i)?;
            if entry_id == wanted_id {
                let raw_off = u64::from(u32_le_at(slice, i.saturating_add(8))?);
                let size = u32_le_at(slice, i.saturating_add(12))?;
                if size > MAX_CHUNK_BYTES {
                    return Err(ErrorCode::LimitExceeded);
                }
                let base = match base_resolved {
                    Some(b) => b,
                    None => {
                        let resolved = resolve_idx1_base(source, movi_base, raw_off, file_len, wanted_id)?;
                        base_resolved = Some(resolved);
                        resolved
                    }
                };
                let chunk_pos = base.checked_add(raw_off).ok_or(ErrorCode::CorruptMedia)?;
                let data_offset = chunk_pos.checked_add(8).ok_or(ErrorCode::CorruptMedia)?;
                let data_end = data_offset.checked_add(u64::from(size)).ok_or(ErrorCode::CorruptMedia)?;
                if data_end > movi_end.min(file_len) {
                    return Err(ErrorCode::CorruptMedia);
                }
                if chunks.len() >= MAX_AUDIO_CHUNKS {
                    return Err(ErrorCode::LimitExceeded);
                }
                if size > 0 {
                    chunks.push(AudioChunk { data_offset, size });
                }
            }
            i = i.saturating_add(16);
        }
        offset = offset.saturating_add(u64::try_from(to_read).map_err(|_| ErrorCode::CorruptMedia)?);
    }

    Ok(chunks)
}

fn resolve_idx1_base(
    source: &mut dyn MediaSource,
    movi_base: u64,
    raw_off: u64,
    file_len: u64,
    wanted_id: [u8; 4],
) -> Result<u64, ErrorCode> {
    if let Some(rel_pos) = movi_base.checked_add(raw_off)
        && rel_pos.checked_add(8).is_some_and(|e| e <= file_len)
        && read_4_at(source, rel_pos, file_len).is_ok_and(|id| id == wanted_id)
    {
        return Ok(movi_base);
    }
    if raw_off.checked_add(8).is_some_and(|e| e <= file_len)
        && read_4_at(source, raw_off, file_len).is_ok_and(|id| id == wanted_id)
    {
        return Ok(0);
    }
    Err(ErrorCode::CorruptMedia)
}

fn scan_movi(
    source: &mut dyn MediaSource,
    start: u64,
    end: u64,
    file_len: u64,
    wanted_id: [u8; 4],
) -> Result<Vec<AudioChunk>, ErrorCode> {
    let mut chunks = Vec::new();
    let mut count = 0u32;
    walk_movi(source, start, end, file_len, 1, &mut count, wanted_id, &mut chunks)?;
    Ok(chunks)
}

#[allow(clippy::too_many_arguments)]
fn walk_movi(
    source: &mut dyn MediaSource,
    mut pos: u64,
    end: u64,
    file_len: u64,
    depth: usize,
    count: &mut u32,
    wanted_id: [u8; 4],
    out: &mut Vec<AudioChunk>,
) -> Result<(), ErrorCode> {
    if depth > MAX_BOX_DEPTH {
        return Err(ErrorCode::LimitExceeded);
    }
    while let Some(chunk) = next_chunk(source, pos, end, file_len, count, MAX_MOVI_CHUNKS)? {
        if chunk.id == *b"LIST" {
            if chunk.payload_len < 4 {
                return Err(ErrorCode::CorruptMedia);
            }
            let list_type = read_4_at(source, chunk.payload_start, file_len)?;
            if list_type == *b"rec " {
                let sub_start = chunk.payload_start.checked_add(4).ok_or(ErrorCode::CorruptMedia)?;
                let sub_end = chunk.payload_start.checked_add(chunk.payload_len).ok_or(ErrorCode::CorruptMedia)?;
                walk_movi(source, sub_start, sub_end, file_len, depth.saturating_add(1), count, wanted_id, out)?;
            }
        } else if chunk.id == wanted_id {
            let size = u32::try_from(chunk.payload_len).map_err(|_| ErrorCode::LimitExceeded)?;
            if size > MAX_CHUNK_BYTES {
                return Err(ErrorCode::LimitExceeded);
            }
            if out.len() >= MAX_AUDIO_CHUNKS {
                return Err(ErrorCode::LimitExceeded);
            }
            if size > 0 {
                out.push(AudioChunk { data_offset: chunk.payload_start, size });
            }
        }
        pos = chunk.next_pos;
    }
    Ok(())
}

/// Analyse un en-tete MPEG Audio Layer III de 4 octets (MPEG-1, MPEG-2, MPEG-2.5).
fn parse_mp3_header(hdr: [u8; 4]) -> Option<Mp3FrameInfo> {
    if hdr[0] != 0xFF || (hdr[1] & 0xE0) != 0xE0 {
        return None;
    }
    let version = (hdr[1] >> 3) & 0x03;
    let layer = (hdr[1] >> 1) & 0x03;
    // Version 01 reservee ; Layer III uniquement (01).
    if version == 0x01 || layer != 0x01 {
        return None;
    }
    let bitrate_idx = usize::from((hdr[2] >> 4) & 0x0F);
    let sr_idx = usize::from((hdr[2] >> 2) & 0x03);
    let padding = u32::from((hdr[2] >> 1) & 0x01);
    if bitrate_idx == 0 || bitrate_idx == 15 || sr_idx == 3 {
        return None;
    }

    const BITRATES_V1: [u32; 16] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0];
    const BITRATES_V2: [u32; 16] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0];
    const SR_V1: [u32; 3] = [44_100, 48_000, 32_000];
    const SR_V2: [u32; 3] = [22_050, 24_000, 16_000];
    const SR_V25: [u32; 3] = [11_025, 12_000, 8_000];

    let is_v1 = version == 0x03;
    let kbps = if is_v1 { *BITRATES_V1.get(bitrate_idx)? } else { *BITRATES_V2.get(bitrate_idx)? };
    let sample_rate = match version {
        0x03 => *SR_V1.get(sr_idx)?,
        0x02 => *SR_V2.get(sr_idx)?,
        0x00 => *SR_V25.get(sr_idx)?,
        _ => return None,
    };
    if kbps == 0 || sample_rate == 0 {
        return None;
    }
    let coef: u32 = if is_v1 { 144 } else { 72 };
    let samples: u64 = if is_v1 { 1152 } else { 576 };
    let frame_len = coef.checked_mul(kbps)?.checked_mul(1000)?.checked_div(sample_rate)?.checked_add(padding)?;
    let frame_len_usize = usize::try_from(frame_len).ok()?;
    if frame_len_usize < 4 {
        return None;
    }
    Some(Mp3FrameInfo { frame_len: frame_len_usize, samples })
}

fn next_chunk(
    source: &mut dyn MediaSource,
    pos: u64,
    end: u64,
    file_len: u64,
    count: &mut u32,
    max_chunks: u32,
) -> Result<Option<RiffChunk>, ErrorCode> {
    if pos >= end {
        return Ok(None);
    }
    let header_end = pos.checked_add(8).ok_or(ErrorCode::CorruptMedia)?;
    if header_end > end {
        return Err(ErrorCode::CorruptMedia);
    }
    *count = count.saturating_add(1);
    if *count > max_chunks {
        return Err(ErrorCode::LimitExceeded);
    }
    let head = read_exact_at(source, pos, file_len, 8)?;
    let id = four_bytes_at(&head, 0)?;
    let size = u64::from(u32_le_at(&head, 4)?);
    let payload_end = header_end.checked_add(size).ok_or(ErrorCode::CorruptMedia)?;
    if payload_end > end {
        return Err(ErrorCode::CorruptMedia);
    }
    let padded_end = if !size.is_multiple_of(2) && payload_end < end {
        payload_end.checked_add(1).ok_or(ErrorCode::CorruptMedia)?
    } else {
        payload_end
    };
    Ok(Some(RiffChunk { id, payload_start: header_end, payload_len: size, next_pos: padded_end }))
}

fn read_exact_at(source: &mut dyn MediaSource, offset: u64, file_len: u64, len: usize) -> Result<Vec<u8>, ErrorCode> {
    let len_u64 = u64::try_from(len).map_err(|_| ErrorCode::LimitExceeded)?;
    let end = offset.checked_add(len_u64).ok_or(ErrorCode::CorruptMedia)?;
    if end > file_len {
        return Err(ErrorCode::CorruptMedia);
    }
    source.seek(SeekFrom::Start(offset)).map_err(|_| ErrorCode::CorruptMedia)?;
    let mut buf = vec![0u8; len];
    source.read_exact(&mut buf).map_err(|_| ErrorCode::CorruptMedia)?;
    Ok(buf)
}

fn read_4_at(source: &mut dyn MediaSource, offset: u64, file_len: u64) -> Result<[u8; 4], ErrorCode> {
    let buf = read_exact_at(source, offset, file_len, 4)?;
    four_bytes_at(&buf, 0)
}

fn four_bytes_at(buf: &[u8], offset: usize) -> Result<[u8; 4], ErrorCode> {
    let end = offset.checked_add(4).ok_or(ErrorCode::CorruptMedia)?;
    let slice = buf.get(offset..end).ok_or(ErrorCode::CorruptMedia)?;
    slice.try_into().map_err(|_| ErrorCode::CorruptMedia)
}

fn u16_le_at(buf: &[u8], offset: usize) -> Result<u16, ErrorCode> {
    let end = offset.checked_add(2).ok_or(ErrorCode::CorruptMedia)?;
    let slice = buf.get(offset..end).ok_or(ErrorCode::CorruptMedia)?;
    let arr: [u8; 2] = slice.try_into().map_err(|_| ErrorCode::CorruptMedia)?;
    Ok(u16::from_le_bytes(arr))
}

fn u32_le_at(buf: &[u8], offset: usize) -> Result<u32, ErrorCode> {
    Ok(u32::from_le_bytes(four_bytes_at(buf, offset)?))
}

fn corrupt_io() -> SymphoniaError {
    SymphoniaError::IoError(io::Error::new(io::ErrorKind::InvalidData, "avi audio corrupt"))
}
