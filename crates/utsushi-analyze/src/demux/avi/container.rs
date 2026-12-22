//! Lecture bornée des blocs RIFF d'un AVI : en-tête, index et images.

#![deny(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects
)]

use std::io::{Read, Seek, SeekFrom};

use utsushi_ipc::Codec;
use utsushi_ipc::limits::{MAX_DIMENSION, MAX_TRACKS};
use utsushi_ipc::mpeg4::{MAX_VOL_SCAN_BYTES, VolError, VolReject, find_and_parse_vol};
use utsushi_riff::{
    AVIIF_KEYFRAME, IndexedChunk, MAX_OPENDML_INDEX_ENTRIES, MAX_RIFF_SEGMENTS, MAX_TAIL_SCAN_CHUNKS, OpenDmlIndex,
    RiffError, RiffSegment,
};

use super::nal::{NAL_IDR, NAL_PPS, NAL_SPS, NalFormat, annexb_nals, is_parameter_set, nal_type};
use super::{DemuxError, FILLER_BYTES, Result};
use crate::avi::video_codec_from_fourcc;
use crate::limits::{
    MAX_AVI_CHUNKS, MAX_BOX_DEPTH, MAX_CODEC_PRIVATE_BYTES, MAX_LONG_INDEX_ENTRIES, MAX_VIDEO_PACKET_BYTES,
};

/// Début d'une image lu sans la lire en entier : de quoi atteindre sa première tranche derrière un SEI ordinaire.
const HEAD_BYTES: usize = 1024;
const INDEX_ENTRY_BYTES: usize = 16;
/// Images où chercher les paramètres absents de l'en-tête, et octets lus dans chacune.
const PARAMETER_SEARCH: u32 = 300;
const PARAMETER_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy)]
pub(super) struct Chunk {
    id: [u8; 4],
    start: u64,
    pub(super) size: u32,
    /// Position du bloc suivant.
    next: u64,
}

impl Chunk {
    fn end(&self) -> Result<u64> {
        self.start.checked_add(u64::from(self.size)).ok_or(DemuxError::MalformedData)
    }
}

/// Une image du fichier. Une taille nulle est une image répétée : elle compte dans le temps, sans paquet.
#[derive(Debug, Clone, Copy)]
pub(super) struct Sample {
    pub(super) chunk_id: [u8; 4],
    pub(super) offset: u64,
    pub(super) size: u32,
    pub(super) keyframe: bool,
    pub(super) keyframe_verified: bool,
}

impl Sample {
    /// Une image d'où le décodage peut partir.
    pub(super) fn is_entry_point(&self) -> bool {
        self.keyframe && self.size > 0
    }

    fn end(&self) -> u64 {
        self.offset.saturating_add(self.size.into())
    }

    fn chunk_pos(&self) -> u64 {
        self.offset.saturating_sub(8)
    }
}

pub(super) struct Stream {
    pub(super) codec: Codec,
    pub(super) number: usize,
    /// Durée d'une image : `scale / rate` seconde.
    pub(super) scale: u32,
    pub(super) rate: u32,
    pub(super) strh_length: u32,
    pub(super) strh_sample_size: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    /// Ce qui suit l'en-tête d'image dans `strf` : `avcC`, Annex B, VOL MPEG-4, ou rien.
    pub(super) extra: Vec<u8>,
    /// Index OpenDML.
    index: Option<Chunk>,
}

#[derive(Default)]
pub(super) struct Layout {
    pub(super) video: Option<Stream>,
    /// Une liste `movi` par segment : début (après le type) et fin.
    pub(super) data: Vec<(u64, u64)>,
    /// Segments RIFF top-level valides (pour controler l'appartenance des sous-index `ix##`).
    pub(super) riff_segments: Vec<RiffSegment>,
    index: Option<Chunk>,
    segments: usize,
    /// Indique la presence d'un segment OpenDML `RIFF....AVIX`.
    pub(super) has_avix: bool,
}

/// Lecture bornée du fichier, bloc par bloc.
pub(super) struct Source<R> {
    pub(super) reader: R,
    pub(super) len: u64,
    pub(super) chunks: u32,
}

impl<R: Read + Seek> Source<R> {
    fn read_exact_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.reader.seek(SeekFrom::Start(offset))?;
        self.reader.read_exact(buf)?;
        Ok(())
    }

    fn read_at<const N: usize>(&mut self, offset: u64) -> Result<[u8; N]> {
        let mut buf = [0; N];
        self.read_exact_at(offset, &mut buf)?;
        Ok(buf)
    }

    fn read_vec(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        let end = offset.checked_add(u64::try_from(len).map_err(|_| DemuxError::LimitExceeded)?);
        if end.is_none_or(|end| end > self.len) {
            return Err(DemuxError::Truncated);
        }
        let mut buf = vec![0; len];
        self.read_exact_at(offset, &mut buf)?;
        Ok(buf)
    }

    /// Le bloc à `pos`, ou `None` à la fin. Un reste de moins de 8 octets est du remplissage.
    fn chunk(&mut self, pos: u64, end: u64) -> Result<Option<Chunk>> {
        let start = pos.checked_add(8).ok_or(DemuxError::MalformedData)?;
        if start > end {
            return Ok(None);
        }
        self.chunks = self.chunks.saturating_add(1);
        if self.chunks > MAX_AVI_CHUNKS {
            return Err(DemuxError::LimitExceeded);
        }
        let [a, b, c, d, s0, s1, s2, s3] = self.read_at::<8>(pos)?;
        let size = u32::from_le_bytes([s0, s1, s2, s3]);
        let chunk_end = start.checked_add(u64::from(size)).ok_or(DemuxError::MalformedData)?;
        if chunk_end > end {
            return Err(DemuxError::Truncated);
        }
        let next = chunk_end.saturating_add(u64::from(size & 1));
        Ok(Some(Chunk { id: [a, b, c, d], start, size, next }))
    }

    /// Le type d'une liste, et le début de son contenu.
    fn list(&mut self, chunk: &Chunk) -> Result<([u8; 4], u64)> {
        if chunk.size < 4 {
            return Err(DemuxError::MalformedData);
        }
        Ok((self.read_at::<4>(chunk.start)?, chunk.start.saturating_add(4)))
    }

    pub(super) fn layout(&mut self) -> Result<Layout> {
        match utsushi_riff::parse_riff_segments(&mut self.reader, self.len, MAX_RIFF_SEGMENTS) {
            Ok(segments) => {
                let mut layout = Layout {
                    video: None,
                    data: Vec::with_capacity(segments.len()),
                    riff_segments: segments.clone(),
                    index: None,
                    segments: segments.len(),
                    has_avix: segments.len() > 1,
                };
                if let Some(seg0) = segments.first() {
                    let seg0_chunk = Chunk {
                        id: *b"RIFF",
                        start: seg0.riff_start.saturating_add(8),
                        size: u32::try_from(seg0.riff_end.saturating_sub(seg0.riff_start.saturating_add(8)))
                            .map_err(|_| DemuxError::MalformedData)?,
                        next: seg0.riff_end,
                    };
                    self.segment_header_and_idx1(&seg0_chunk, &mut layout)?;
                }
                for seg in &segments {
                    if let Some(movi) = seg.movi {
                        layout.data.push(movi);
                    } else if layout.has_avix {
                        return Err(DemuxError::Truncated);
                    }
                }
                Ok(layout)
            }
            Err(RiffError::LimitExceeded) => Err(DemuxError::LimitExceeded),
            Err(err) => {
                // Repli compatible M.5a uniquement pour un AVI mono-segment H.264 suivi d'octets hors RIFF (ex. TAG)
                // ou d'octets incoherents apres `movi` ; jamais pour `AVIX` ni MPEG-4 Part 2.
                if let Ok(legacy) = self.layout_legacy_mono_h264()
                    && !legacy.has_avix
                    && legacy.segments == 1
                    && legacy.video.as_ref().is_some_and(|v| v.codec == Codec::H264)
                {
                    return Ok(legacy);
                }
                if err == RiffError::Truncated && self.len < 12 {
                    return Err(DemuxError::UnsupportedContainer);
                }
                if err == RiffError::MalformedData && self.len >= 12 {
                    let head = self.read_at::<12>(0).unwrap_or([0; 12]);
                    if head.get(0..4) != Some(b"RIFF".as_slice()) || head.get(8..12) != Some(b"AVI ".as_slice()) {
                        return Err(DemuxError::UnsupportedContainer);
                    }
                }
                Err(map_riff_error(err))
            }
        }
    }

    /// Parcourt les chunks de niveau 1 du premier segment `RIFF AVI ` pour relever `hdrl` et `idx1`
    /// (la plage `movi` est deja connue via `utsushi_riff::parse_riff_segments`).
    fn segment_header_and_idx1(&mut self, riff: &Chunk, layout: &mut Layout) -> Result<()> {
        let end = riff.end()?;
        let mut pos = riff.start.saturating_add(4);
        while let Some(chunk) = self.chunk(pos, end)? {
            if chunk.id == [0, 0, 0, 0] && chunk.size == 0 {
                break;
            }
            if chunk.id == *b"LIST" {
                let (kind, start) = self.list(&chunk)?;
                if kind == *b"hdrl" && layout.video.is_none() {
                    layout.video = self.header(start, chunk.end()?)?;
                }
            } else if chunk.id == *b"idx1" {
                layout.index = Some(chunk);
            }
            pos = chunk.next;
        }
        Ok(())
    }

    /// Lecture tolerante M.5a pour AVI mono-segment H.264 avec octets parasites apres `RIFF AVI ` ou `movi`.
    fn layout_legacy_mono_h264(&mut self) -> Result<Layout> {
        let mut layout = Layout::default();
        let Some(riff) = self.chunk(0, self.len)? else {
            return Err(DemuxError::UnsupportedContainer);
        };
        if riff.id != *b"RIFF" || self.list(&riff)?.0 != *b"AVI " {
            return Err(DemuxError::UnsupportedContainer);
        }
        // Si des octets suivent `RIFF AVI `, refuser tout debut de `RIFF` < 12 o, tout `RIFF` suivant
        // ou tout `....AVIX` meme avec `RIFF` abime (ID3 et remplissage restent ignores).
        let rem = self.len.saturating_sub(riff.next);
        if rem > 0 {
            if rem < 4 {
                let tail = self.read_vec(riff.next, usize::try_from(rem).map_err(|_| DemuxError::MalformedData)?)?;
                if b"RIFF".starts_with(&tail) {
                    return Err(DemuxError::Truncated);
                }
            } else if rem < 12 {
                if self.read_at::<4>(riff.next)? == *b"RIFF" {
                    return Err(DemuxError::Truncated);
                }
            } else {
                let head = self.read_at::<12>(riff.next)?;
                if head.get(0..4) == Some(b"RIFF".as_slice()) {
                    return Err(if head.get(8..12) == Some(b"AVIX".as_slice()) {
                        DemuxError::Truncated
                    } else {
                        DemuxError::MalformedData
                    });
                }
                if head.get(8..12) == Some(b"AVIX".as_slice()) {
                    return Err(DemuxError::MalformedData);
                }
            }
        }
        layout.segments = 1;
        let end = riff.end()?;
        let mut pos = riff.start.saturating_add(4);
        loop {
            let chunk = match self.chunk(pos, end) {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(DemuxError::Truncated) if layout.video.is_some() && !layout.data.is_empty() => break,
                Err(error) => return Err(error),
            };
            if chunk.id == *b"LIST" {
                match self.list(&chunk)? {
                    (kind, start) if kind == *b"hdrl" && layout.video.is_none() => {
                        layout.video = self.header(start, chunk.end()?)?;
                    }
                    (kind, start) if kind == *b"movi" => layout.data.push((start, chunk.end()?)),
                    _ => {}
                }
            } else if chunk.id == *b"idx1" {
                layout.index = Some(chunk);
            }
            pos = chunk.next;
        }
        Ok(layout)
    }

    /// La première piste vidéo de `hdrl`, la même que celle de la sonde.
    fn header(&mut self, mut pos: u64, end: u64) -> Result<Option<Stream>> {
        let mut size = (0, 0);
        let mut number = 0usize;
        while let Some(chunk) = self.chunk(pos, end)? {
            if chunk.id == *b"avih" && chunk.size >= 40 {
                let [w0, w1, w2, w3, h0, h1, h2, h3] = self.read_at::<8>(chunk.start.saturating_add(32))?;
                size = (u32::from_le_bytes([w0, w1, w2, w3]), u32::from_le_bytes([h0, h1, h2, h3]));
            } else if chunk.id == *b"LIST"
                && let (kind, start) = self.list(&chunk)?
                && kind == *b"strl"
            {
                if number >= usize::from(MAX_TRACKS) {
                    return Err(DemuxError::TooManyTracks);
                }
                if let Some(stream) = self.stream(start, chunk.end()?, number, size)? {
                    return Ok(Some(stream));
                }
                number = number.saturating_add(1);
            }
            pos = chunk.next;
        }
        Ok(None)
    }

    /// `None` si la piste n'est pas une vidéo.
    fn stream(&mut self, mut pos: u64, end: u64, number: usize, main: (u32, u32)) -> Result<Option<Stream>> {
        let mut timing = None;
        let mut strh_length = 0u32;
        let mut strh_sample_size = 0u32;
        let mut handler = [0; 4];
        let mut found: Option<Stream> = None;
        while let Some(chunk) = self.chunk(pos, end)? {
            if chunk.id == *b"strh" {
                if chunk.size < 28 {
                    return Err(DemuxError::MalformedData);
                }
                if self.read_at::<4>(chunk.start)? != *b"vids" {
                    return Ok(None);
                }
                handler = self.read_at::<4>(chunk.start.saturating_add(4))?;
                let [s0, s1, s2, s3, r0, r1, r2, r3] = self.read_at::<8>(chunk.start.saturating_add(20))?;
                timing = Some((u32::from_le_bytes([s0, s1, s2, s3]), u32::from_le_bytes([r0, r1, r2, r3])));
                if chunk.size >= 36 {
                    strh_length = u32::from_le_bytes(self.read_at::<4>(chunk.start.saturating_add(32))?);
                }
                if chunk.size >= 48 {
                    strh_sample_size = u32::from_le_bytes(self.read_at::<4>(chunk.start.saturating_add(44))?);
                }
            } else if chunk.id == *b"strf"
                && found.is_none()
                && let Some((scale, rate)) = timing
            {
                if chunk.size < 40 {
                    return Err(DemuxError::MalformedData);
                }
                if scale == 0 || rate == 0 {
                    return Err(DemuxError::InvalidTimestamp);
                }
                let [w0, w1, w2, w3, h0, h1, h2, h3] = self.read_at::<8>(chunk.start.saturating_add(4))?;
                let format = self.read_at::<4>(chunk.start.saturating_add(16))?;
                let codec = if format == [0; 4] {
                    demux_video_codec_from_fourcc(handler)
                } else {
                    demux_video_codec_from_fourcc(format)
                }
                .ok_or(DemuxError::UnsupportedCodec)?;
                let or_main = |value: i32, main: u32| if value == 0 { main } else { value.unsigned_abs() };
                let width = or_main(i32::from_le_bytes([w0, w1, w2, w3]), main.0);
                let height = or_main(i32::from_le_bytes([h0, h1, h2, h3]), main.1);
                if codec == Codec::Mpeg4Part2 {
                    if width > MAX_DIMENSION || height > MAX_DIMENSION {
                        return Err(DemuxError::LimitExceeded);
                    }
                    if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
                        return Err(DemuxError::InvalidDimensions);
                    }
                } else if [width, height].iter().any(|side| *side == 0 || *side > MAX_DIMENSION) {
                    return Err(DemuxError::InvalidDimensions);
                }
                let extra = usize::try_from(chunk.size.saturating_sub(40)).map_err(|_| DemuxError::LimitExceeded)?;
                if extra > MAX_CODEC_PRIVATE_BYTES {
                    return Err(DemuxError::CodecPrivateTooLarge);
                }
                let extra = self.read_vec(chunk.start.saturating_add(40), extra)?;
                found = Some(Stream {
                    codec,
                    number,
                    scale,
                    rate,
                    strh_length,
                    strh_sample_size,
                    width,
                    height,
                    extra,
                    index: None,
                });
            } else if chunk.id == *b"indx"
                && let Some(stream) = &mut found
            {
                stream.index = Some(chunk);
            }
            pos = chunk.next;
        }
        if timing.is_some() && found.is_none() { Err(DemuxError::MalformedData) } else { Ok(found) }
    }

    /// Les images d'après `idx1`, ou `None` si cet index est vide ou ne désigne pas les données.
    fn indexed(&mut self, index: &Chunk, data: (u64, u64), stream: usize) -> Result<Option<Vec<Sample>>> {
        let count = usize::try_from(index.size).unwrap_or(0).checked_div(INDEX_ENTRY_BYTES).unwrap_or(0);
        if count > MAX_AVI_CHUNKS as usize {
            return Err(DemuxError::IndexTooLarge);
        }
        // Les positions partent du mot `movi`, ou du début du fichier selon le logiciel : la première tranche.
        let list_type = data.0.saturating_sub(4);
        let mut base = None;
        let mut samples = Vec::new();
        let mut pos = index.start;
        let mut left = count;
        while left > 0 {
            let batch = left.min(4096);
            let bytes = self.read_vec(pos, batch.saturating_mul(INDEX_ENTRY_BYTES))?;
            for entry in bytes.as_chunks::<INDEX_ENTRY_BYTES>().0 {
                let [i0, i1, i2, i3, f0, f1, f2, f3, o0, o1, o2, o3, s0, s1, s2, s3] = *entry;
                if !is_video_chunk([i0, i1, i2, i3], stream) {
                    continue;
                }
                let offset = u64::from(u32::from_le_bytes([o0, o1, o2, o3]));
                let base = match base {
                    Some(base) => base,
                    None => {
                        let mut found = None;
                        for candidate in [list_type, 0] {
                            let at = offset.saturating_add(candidate);
                            let inside = at >= data.0 && at.saturating_add(8) <= data.1;
                            if inside && self.read_at::<4>(at)? == [i0, i1, i2, i3] {
                                found = Some(candidate);
                                break;
                            }
                        }
                        let Some(found) = found else { return Ok(None) };
                        base = Some(found);
                        found
                    }
                };
                let sample = Sample {
                    chunk_id: [i0, i1, i2, i3],
                    offset: offset.saturating_add(base).saturating_add(8),
                    size: u32::from_le_bytes([s0, s1, s2, s3]),
                    keyframe: u32::from_le_bytes([f0, f1, f2, f3]) & AVIIF_KEYFRAME != 0,
                    keyframe_verified: false,
                };
                push_sample(&mut samples, sample)?;
            }
            pos = pos.saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
            left = left.saturating_sub(batch);
        }
        Ok((!samples.is_empty()).then_some(samples))
    }

    /// Analyse l'index OpenDML (`indx` + `ix##`) via `utsushi_riff::parse_opendml_index`
    /// (budget strict de 500 000 entrees : depassement -> `IndexTooLarge` explicite).
    fn open_dml(
        &mut self,
        index: &Chunk,
        segments: &[RiffSegment],
        stream: usize,
    ) -> std::result::Result<OpenDmlIndex, RiffError> {
        utsushi_riff::parse_opendml_index(
            &mut self.reader,
            self.len,
            index.start,
            u64::from(index.size),
            segments,
            |id| is_video_chunk(id, stream),
            MAX_OPENDML_INDEX_ENTRIES,
            u32::try_from(MAX_VIDEO_PACKET_BYTES).unwrap_or(u32::MAX),
            false,
        )
    }

    /// Un index est bon s'il ne désigne que des données, commence sur un bloc vidéo, marque une image clé et n'oublie
    /// aucune image à la fin.
    fn covers(&mut self, samples: &[Sample], data: &[(u64, u64)], stream: usize) -> Result<bool> {
        let (Some(first), Some(last)) = (samples.first(), samples.last()) else { return Ok(false) };
        let inside = |sample: &Sample| {
            let part = data.partition_point(|(start, _)| *start <= sample.offset).checked_sub(1);
            part.and_then(|part| data.get(part)).is_some_and(|(_, end)| sample.end() <= *end)
        };
        if !samples.iter().all(inside) || !samples.iter().any(Sample::is_entry_point) {
            return Ok(false);
        }
        if !is_video_chunk(self.read_at(first.offset.saturating_sub(8))?, stream) {
            return Ok(false);
        }
        let after = last.end().saturating_add(u64::from(last.size & 1));
        let mut complete = true;
        for (start, end) in data.iter().filter(|(_, end)| *end > after) {
            self.walk((after.max(*start), *end), stream, &mut |_, _| {
                complete = false;
                Ok(false)
            })?;
        }
        Ok(complete)
    }

    /// Présente à `visit` chaque bloc vidéo d'un segment, jusqu'à ce qu'elle rende `false`. Un bloc qui déborde du
    /// segment arrête le parcours.
    fn walk(&mut self, (mut pos, segment_end): (u64, u64), stream: usize, visit: &mut Visit<'_, R>) -> Result<()> {
        let mut end = segment_end;
        // Où reprendre après la liste `rec ` en cours, même si elle finit par des octets qui ne sont pas un bloc.
        let mut after_record = None;
        loop {
            let chunk = match self.chunk(pos, end) {
                Ok(Some(chunk)) => chunk,
                Ok(None) | Err(DemuxError::Truncated) => {
                    let Some(next) = after_record.take() else { return Ok(()) };
                    (pos, end) = (next, segment_end);
                    continue;
                }
                Err(error) => return Err(error),
            };
            if chunk.id == *b"LIST" && self.list(&chunk)?.0 == *b"rec " {
                if after_record.is_none() {
                    after_record = Some(chunk.next);
                    end = chunk.end()?;
                }
                pos = chunk.start.saturating_add(4);
                continue;
            }
            if is_video_chunk(chunk.id, stream) && !visit(self, &chunk)? {
                return Ok(());
            }
            pos = chunk.next;
        }
    }

    /// Le contenu de la première image, trop grande pour être du bourrage.
    pub(super) fn first_image(&mut self, data: &[(u64, u64)], stream: usize) -> Result<Option<Vec<u8>>> {
        let mut found = None;
        for part in data {
            self.walk(*part, stream, &mut |source, chunk| {
                if chunk.size as usize > FILLER_BYTES {
                    found = Some(source.sample(Sample {
                        chunk_id: chunk.id,
                        offset: chunk.start,
                        size: chunk.size,
                        keyframe: true,
                        keyframe_verified: false,
                    })?);
                }
                Ok(found.is_none())
            })?;
            if found.is_some() {
                break;
            }
        }
        Ok(found)
    }

    /// `sets`, complété par les paramètres des premières images jusqu'à avoir un SPS et un PPS, en Annex B.
    pub(super) fn parameter_sets(&mut self, data: &[(u64, u64)], stream: usize, mut sets: Vec<u8>) -> Result<Vec<u8>> {
        let is_complete = |sets: &[u8]| {
            let nals = annexb_nals(sets);
            [NAL_SPS, NAL_PPS].iter().all(|kind| nals.iter().any(|nal| nal_type(nal) == *kind && is_parameter_set(nal)))
        };
        let mut left = PARAMETER_SEARCH;
        for part in data {
            self.walk(*part, stream, &mut |source, chunk| {
                if left == 0 || is_complete(&sets) {
                    return Ok(false);
                }
                left = left.saturating_sub(1);
                let start = source.read_vec(chunk.start, (chunk.size as usize).min(PARAMETER_BYTES))?;
                for nal in annexb_nals(&start).into_iter().filter(|nal| is_parameter_set(nal)) {
                    // Bornés : `sets` est relu à chaque image, et un fichier hostile peut n'être fait que de paramètres.
                    if sets.len().saturating_add(nal.len()) <= MAX_CODEC_PRIVATE_BYTES {
                        sets.extend_from_slice(&[0, 0, 1]);
                        sets.extend_from_slice(nal);
                    }
                }
                Ok(true)
            })?;
        }
        Ok(sets)
    }

    /// Les images trouvées en parcourant les données.
    fn scanned(&mut self, data: &[(u64, u64)], stream: usize, format: NalFormat) -> Result<Vec<Sample>> {
        let mut samples = Vec::new();
        for part in data {
            self.walk(*part, stream, &mut |source, chunk| {
                let sample = Sample {
                    chunk_id: chunk.id,
                    offset: chunk.start,
                    size: chunk.size,
                    keyframe: false,
                    keyframe_verified: false,
                };
                let head = source.head(sample)?;
                let keyframe = format.nals(&head).iter().any(|nal| matches!(nal_type(nal), NAL_IDR | NAL_SPS));
                push_sample(&mut samples, Sample { keyframe, ..sample })?;
                Ok(true)
            })?;
        }
        Ok(samples)
    }

    pub(super) fn samples(&mut self, layout: &Layout, stream: &Stream, format: NalFormat) -> Result<Vec<Sample>> {
        let data = layout.data.as_slice();
        if layout.has_avix || data.len() > 1 {
            // Multi-segment OpenDML : interdiction totale de repli sur `idx1` ou `movi`.
            let Some(index) = &stream.index else {
                return Err(DemuxError::UnsupportedContainer);
            };
            let dml = self.open_dml(index, &layout.riff_segments, stream.number).map_err(map_riff_error)?;
            if dml.chunks.is_empty() {
                return Err(DemuxError::MalformedData);
            }
            let indexed_chunks = u64::try_from(dml.chunks.len()).unwrap_or(u64::MAX);
            let indexed_bytes = dml.chunks.iter().fold(0u64, |acc, c| acc.saturating_add(u64::from(c.size)));
            let accept_on_limit = utsushi_riff::index_covers_strh_length(
                indexed_chunks,
                Some(indexed_bytes),
                stream.strh_length,
                stream.strh_sample_size,
            );
            utsushi_riff::verify_movi_tails(
                &mut self.reader,
                data,
                &dml.last_end_per_segment,
                MAX_TAIL_SCAN_CHUNKS,
                MAX_BOX_DEPTH,
                accept_on_limit,
                |id, _| is_video_chunk(id, stream.number),
            )
            .map_err(map_riff_error)?;
            let samples = convert_riff_entries(dml.chunks)?;
            if !samples.iter().any(Sample::is_entry_point) {
                return Err(DemuxError::MalformedData);
            }
            return Ok(samples);
        }
        if let Some(index) = &stream.index {
            match self.open_dml(index, &layout.riff_segments, stream.number) {
                Ok(dml) if !dml.chunks.is_empty() => {
                    let indexed_chunks = u64::try_from(dml.chunks.len()).unwrap_or(u64::MAX);
                    let indexed_bytes = dml.chunks.iter().fold(0u64, |acc, c| acc.saturating_add(u64::from(c.size)));
                    let accept_on_limit = utsushi_riff::index_covers_strh_length(
                        indexed_chunks,
                        Some(indexed_bytes),
                        stream.strh_length,
                        stream.strh_sample_size,
                    );
                    match utsushi_riff::verify_movi_tails(
                        &mut self.reader,
                        data,
                        &dml.last_end_per_segment,
                        MAX_TAIL_SCAN_CHUNKS,
                        MAX_BOX_DEPTH,
                        accept_on_limit,
                        |id, _| is_video_chunk(id, stream.number),
                    ) {
                        Ok(()) => {
                            let samples = convert_riff_entries(dml.chunks)?;
                            if samples.iter().any(Sample::is_entry_point) {
                                return Ok(samples);
                            }
                        }
                        Err(RiffError::LimitExceeded) => return Err(DemuxError::LimitExceeded),
                        Err(_) => {}
                    }
                }
                Err(RiffError::OutOfSegments | RiffError::Truncated) => {
                    return Err(DemuxError::MalformedData);
                }
                Ok(_) | Err(RiffError::MalformedData | RiffError::HeaderMismatch) => {}
                Err(err) => return Err(map_riff_error(err)),
            }
        }
        if let (Some(index), [part]) = (&layout.index, data) {
            let indexed = self.indexed(index, *part, stream.number);
            if let Some(samples) = usable(Some(indexed))?
                && self.covers(&samples, data, stream.number)?
            {
                return Ok(samples);
            }
        }
        self.scanned(data, stream.number, format)
    }

    pub(super) fn sample(&mut self, sample: Sample) -> Result<Vec<u8>> {
        let size = usize::try_from(sample.size).ok().filter(|size| *size <= MAX_VIDEO_PACKET_BYTES);
        self.read_vec(sample.offset, size.ok_or(DemuxError::PacketTooLarge)?)
    }

    pub(super) fn head(&mut self, sample: Sample) -> Result<Vec<u8>> {
        self.read_vec(sample.offset, usize::try_from(sample.size).unwrap_or(HEAD_BYTES).min(HEAD_BYTES))
    }

    /// Lit l'en-tete RIFF reel (8 octets) et la charge utile d'un paquet MPEG-4 Part 2 en une seule operation,
    /// puis controle FourCC et taille contre l'index (`CorruptMedia` exact en cas d'ecart, sans repli).
    pub(super) fn verified_sample(&mut self, sample: Sample) -> Result<Vec<u8>> {
        utsushi_riff::read_verified_chunk(
            &mut self.reader,
            sample.chunk_pos(),
            sample.chunk_id,
            sample.size,
            MAX_VIDEO_PACKET_BYTES,
        )
        .map_err(map_riff_error)
    }

    /// Lit le debut d'un paquet MPEG-4 Part 2 (borne a `MAX_VOL_SCAN_BYTES`) en verifiant son en-tete RIFF reel.
    pub(super) fn head_for_vop(&mut self, sample: Sample) -> Result<Vec<u8>> {
        utsushi_riff::read_verified_chunk_head(
            &mut self.reader,
            sample.chunk_pos(),
            sample.chunk_id,
            sample.size,
            MAX_VOL_SCAN_BYTES,
        )
        .map_err(map_riff_error)
    }

    /// Extrait les echantillons video MPEG-4 Part 2 :
    /// - En multi-segments OpenDML (`has_avix`), exige un index `indx` valide et un controle borne de fin
    ///   de chaque segment `movi` (jamais de repli silencieux sur `idx1` ou `movi`).
    /// - En mono-segment, utilise `indx` si present (budget depasse = refus dans tous les cas),
    ///   sinon `utsushi_riff::parse_idx1` (avec repli borne `scan_movi` a l'ouverture).
    ///
    /// Renvoie `(samples, used_movi_scan)`.
    pub(super) fn mpeg4_samples(&mut self, layout: &Layout, stream: &Stream) -> Result<(Vec<Sample>, bool)> {
        if layout.has_avix || layout.data.len() > 1 {
            let Some(index) = &stream.index else {
                return Err(DemuxError::UnsupportedContainer);
            };
            let dml = self.open_dml(index, &layout.riff_segments, stream.number).map_err(map_riff_error)?;
            if dml.chunks.is_empty() {
                return Err(DemuxError::MalformedData);
            }
            let indexed_chunks = u64::try_from(dml.chunks.len()).unwrap_or(u64::MAX);
            let indexed_bytes = dml.chunks.iter().fold(0u64, |acc, c| acc.saturating_add(u64::from(c.size)));
            let accept_on_limit = utsushi_riff::index_covers_strh_length(
                indexed_chunks,
                Some(indexed_bytes),
                stream.strh_length,
                stream.strh_sample_size,
            );
            utsushi_riff::verify_movi_tails(
                &mut self.reader,
                &layout.data,
                &dml.last_end_per_segment,
                MAX_TAIL_SCAN_CHUNKS,
                MAX_BOX_DEPTH,
                accept_on_limit,
                |id, _| is_video_chunk(id, stream.number),
            )
            .map_err(map_riff_error)?;
            let samples = convert_riff_entries(dml.chunks)?;
            return Ok((samples, false));
        }
        let Some(&part) = layout.data.first() else {
            return Err(DemuxError::MalformedData);
        };
        if let Some(index) = &stream.index {
            match self.open_dml(index, &layout.riff_segments, stream.number) {
                Ok(dml) if !dml.chunks.is_empty() => {
                    let indexed_chunks = u64::try_from(dml.chunks.len()).unwrap_or(u64::MAX);
                    let indexed_bytes = dml.chunks.iter().fold(0u64, |acc, c| acc.saturating_add(u64::from(c.size)));
                    let accept_on_limit = utsushi_riff::index_covers_strh_length(
                        indexed_chunks,
                        Some(indexed_bytes),
                        stream.strh_length,
                        stream.strh_sample_size,
                    );
                    match utsushi_riff::verify_movi_tails(
                        &mut self.reader,
                        &layout.data,
                        &dml.last_end_per_segment,
                        MAX_TAIL_SCAN_CHUNKS,
                        MAX_BOX_DEPTH,
                        accept_on_limit,
                        |id, _| is_video_chunk(id, stream.number),
                    ) {
                        Ok(()) => {
                            let samples = convert_riff_entries(dml.chunks)?;
                            return Ok((samples, false));
                        }
                        Err(RiffError::LimitExceeded) => return Err(DemuxError::LimitExceeded),
                        Err(_) => {}
                    }
                }
                Err(RiffError::OutOfSegments | RiffError::Truncated) => {
                    return Err(DemuxError::MalformedData);
                }
                Ok(_) | Err(RiffError::MalformedData | RiffError::HeaderMismatch) => {}
                Err(err) => return Err(map_riff_error(err)),
            }
        }
        if let Some(index) = &layout.index {
            let indexed = utsushi_riff::parse_idx1(
                &mut self.reader,
                index.start,
                u64::from(index.size),
                part.0,
                part.1,
                MAX_AVI_CHUNKS,
                MAX_LONG_INDEX_ENTRIES as usize,
                MAX_AVI_CHUNKS,
                |id| is_video_chunk(id, stream.number),
            )
            .map_err(map_riff_error);
            if let Some(entries) = usable_riff(Some(indexed))? {
                let samples = convert_riff_entries(entries)?;
                return Ok((samples, false));
            }
        }
        let entries = utsushi_riff::scan_movi(
            &mut self.reader,
            part.0,
            part.1,
            MAX_AVI_CHUNKS,
            MAX_LONG_INDEX_ENTRIES as usize,
            MAX_BOX_DEPTH,
            |id| is_video_chunk(id, stream.number),
        )
        .map_err(map_riff_error)?;
        let samples = convert_riff_entries(entries)?;
        Ok((samples, true))
    }

    /// Recherche les octets bruts de l'en-tete VOL MPEG-4 Part 2 dans `strf` extradata ou les premiers chunks video.
    pub(super) fn find_mpeg4_vol_bytes(&mut self, samples: &[Sample], extra: &[u8]) -> Result<Vec<u8>> {
        if !extra.is_empty() {
            match find_and_parse_vol(extra) {
                Ok(_) => return Ok(extract_vol_prefix(extra)),
                Err(VolError::NotFound) => {}
                Err(err) => return Err(map_vol_error(err)),
            }
        }
        let mut checked = 0u32;
        for &sample in samples {
            if sample.size == 0 {
                continue;
            }
            if checked >= PARAMETER_SEARCH {
                break;
            }
            checked = checked.saturating_add(1);
            let buf = self.head_for_vop(sample)?;
            match find_and_parse_vol(&buf) {
                Ok(_) => return Ok(extract_vol_prefix(&buf)),
                Err(VolError::NotFound) => {}
                Err(err) => return Err(map_vol_error(err)),
            }
        }
        Err(DemuxError::MalformedData)
    }
}

fn convert_riff_entries(entries: Vec<IndexedChunk>) -> Result<Vec<Sample>> {
    let mut samples = Vec::with_capacity(entries.len().min(MAX_LONG_INDEX_ENTRIES as usize));
    for entry in entries {
        push_sample(
            &mut samples,
            Sample {
                chunk_id: entry.id,
                offset: entry.data_offset,
                size: entry.size,
                keyframe: entry.flags & AVIIF_KEYFRAME != 0,
                keyframe_verified: false,
            },
        )?;
    }
    Ok(samples)
}

fn usable_riff(index: Option<Result<Option<Vec<IndexedChunk>>>>) -> Result<Option<Vec<IndexedChunk>>> {
    match index {
        Some(Err(DemuxError::Truncated | DemuxError::MalformedData | DemuxError::PacketTooLarge)) | None => Ok(None),
        Some(index) => index,
    }
}

fn map_riff_error(err: RiffError) -> DemuxError {
    match err {
        RiffError::Io(kind) => DemuxError::Io(kind),
        RiffError::Truncated => DemuxError::Truncated,
        RiffError::MalformedData | RiffError::HeaderMismatch | RiffError::OutOfSegments => DemuxError::MalformedData,
        RiffError::IndexTooLarge => DemuxError::IndexTooLarge,
        RiffError::LimitExceeded | RiffError::ReadBudgetExceeded => DemuxError::LimitExceeded,
        RiffError::NestingTooDeep => DemuxError::NestingTooDeep,
    }
}

/// Coupe `data` juste avant le premier code de debut VOP (`00 00 01 B6`) et dans la borne `MAX_CODEC_PRIVATE_BYTES`.
fn extract_vol_prefix(data: &[u8]) -> Vec<u8> {
    let limit = data.len().min(MAX_CODEC_PRIVATE_BYTES);
    let slice = data.get(..limit).unwrap_or_default();
    let vop_pos = slice.windows(4).position(|w| w == [0x00, 0x00, 0x01, 0xB6]);
    let end = vop_pos.unwrap_or(slice.len());
    slice.get(..end).unwrap_or_default().to_vec()
}

pub(super) fn map_vol_reject(reject: VolReject) -> DemuxError {
    match reject {
        VolReject::DimensionsTooLarge => DemuxError::LimitExceeded,
        VolReject::InvalidDimensions => DemuxError::InvalidDimensions,
        VolReject::UnsupportedShape
        | VolReject::UnsupportedChroma
        | VolReject::UnsupportedBitDepth
        | VolReject::UnsupportedInterlaced
        | VolReject::UnsupportedQpel
        | VolReject::UnsupportedGmc => DemuxError::UnsupportedProfile,
    }
}

pub(super) fn map_vol_error(err: VolError) -> DemuxError {
    match err {
        VolError::Rejected(reject) => map_vol_reject(reject),
        VolError::NotFound | VolError::Truncated | VolError::Malformed | VolError::Changed => DemuxError::MalformedData,
    }
}

/// Codecs video reconnus par `AviDemuxer` : H.264 (M.5a) et MPEG-4 Part 2 Xvid/DivX (F.6b.2).
/// Les codecs voisins MSMPEG4v1/v2/v3 (`DIV3`, `DIV4`, `DIV5`, `MP42`, `MP43`, `MPG4`) restent refuses.
fn demux_video_codec_from_fourcc(fourcc: [u8; 4]) -> Option<Codec> {
    if let Some(Codec::H264) = video_codec_from_fourcc(fourcc) {
        return Some(Codec::H264);
    }
    let upper = [
        fourcc.first().copied().unwrap_or(0).to_ascii_uppercase(),
        fourcc.get(1).copied().unwrap_or(0).to_ascii_uppercase(),
        fourcc.get(2).copied().unwrap_or(0).to_ascii_uppercase(),
        fourcc.get(3).copied().unwrap_or(0).to_ascii_uppercase(),
    ];
    match &upper {
        b"XVID" | b"DIVX" | b"DX50" | b"MP4V" | b"FMP4" => Some(Codec::Mpeg4Part2),
        _ => None,
    }
}

pub(super) type Visit<'a, R> = dyn FnMut(&mut Source<R>, &Chunk) -> Result<bool> + 'a;

/// Un index incohérent n'est pas une erreur du fichier : les données se parcourent sans lui.
pub(super) fn usable(index: Option<Result<Option<Vec<Sample>>>>) -> Result<Option<Vec<Sample>>> {
    match index {
        Some(Err(DemuxError::Truncated | DemuxError::MalformedData | DemuxError::PacketTooLarge)) | None => Ok(None),
        Some(index) => index,
    }
}

pub(super) fn push_sample(samples: &mut Vec<Sample>, sample: Sample) -> Result<()> {
    if samples.len() >= MAX_LONG_INDEX_ENTRIES as usize {
        return Err(DemuxError::IndexTooLarge);
    }
    if usize::try_from(sample.size).map_or(true, |size| size > MAX_VIDEO_PACKET_BYTES) {
        return Err(DemuxError::PacketTooLarge);
    }
    samples.push(sample);
    Ok(())
}

/// Bloc vidéo de la piste `stream` : son numéro sur deux chiffres hexadécimaux, puis `dc` ou `db`.
pub(super) fn is_video_chunk([high, low, d, kind]: [u8; 4], stream: usize) -> bool {
    let digit = |byte: u8| char::from(byte).to_digit(16);
    let number = digit(high).zip(digit(low)).map(|(high, low)| high.saturating_mul(16).saturating_add(low));
    number.and_then(|number| usize::try_from(number).ok()) == Some(stream) && d == b'd' && matches!(kind, b'c' | b'b')
}
