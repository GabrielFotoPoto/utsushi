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
/// En-tête des index OpenDML.
const DML_HEADER_BYTES: u32 = 24;
const DML_ENTRY_BYTES: usize = 8;
const AVIIF_KEYFRAME: u32 = 0x10;
/// Bit de la taille d'une image dans un index OpenDML.
const NOT_KEYFRAME: u32 = 1 << 31;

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
    offset: u64,
    pub(super) size: u32,
    pub(super) keyframe: bool,
}

impl Sample {
    /// Une image d'où le décodage peut partir.
    pub(super) fn is_entry_point(&self) -> bool {
        self.keyframe && self.size > 0
    }

    fn end(&self) -> u64 {
        self.offset.saturating_add(self.size.into())
    }
}

pub(super) struct Stream {
    pub(super) codec: Codec,
    pub(super) number: usize,
    /// Durée d'une image : `scale / rate` seconde.
    pub(super) scale: u32,
    pub(super) rate: u32,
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
        let mut layout = Layout::default();
        let mut pos = 0;
        loop {
            let riff = match self.chunk(pos, self.len) {
                Ok(Some(riff)) => riff,
                Ok(None) => break,
                // Données ajoutées après l'AVI, sauf si c'est la suite du film, coupée.
                Err(DemuxError::Truncated) if layout.segments > 0 => {
                    if let Ok([b'R', b'I', b'F', b'F', _, _, _, _, b'A', b'V', b'I', b'X']) = self.read_at::<12>(pos) {
                        return Err(DemuxError::Truncated);
                    }
                    break;
                }
                Err(error) => return Err(error),
            };
            let expected = if layout.segments == 0 { b"AVI " } else { b"AVIX" };
            if riff.id != *b"RIFF" || self.list(&riff)?.0 != *expected {
                if layout.segments == 0 {
                    return Err(DemuxError::UnsupportedContainer);
                }
                break;
            }
            if layout.segments > 0 {
                layout.has_avix = true;
            }
            layout.segments = layout.segments.saturating_add(1);
            self.segment(&riff, &mut layout)?;
            pos = riff.next;
        }
        if layout.segments == 0 {
            return Err(DemuxError::UnsupportedContainer);
        }
        Ok(layout)
    }

    fn segment(&mut self, riff: &Chunk, layout: &mut Layout) -> Result<()> {
        let end = riff.end()?;
        let mut pos = riff.start.saturating_add(4);
        let known = layout.data.len();
        loop {
            let chunk = match self.chunk(pos, end) {
                Ok(Some(chunk)) => chunk,
                Ok(None) => return Ok(()),
                // Les images de ce segment sont connues : ce qui suit n'est qu'un index, que le parcours remplace.
                Err(DemuxError::Truncated) if layout.video.is_some() && layout.data.len() > known => return Ok(()),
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
                let codec = demux_video_codec_from_fourcc(format)
                    .or_else(|| demux_video_codec_from_fourcc(handler))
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
                found = Some(Stream { codec, number, scale, rate, width, height, extra, index: None });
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
                    offset: offset.saturating_add(base).saturating_add(8),
                    size: u32::from_le_bytes([s0, s1, s2, s3]),
                    keyframe: u32::from_le_bytes([f0, f1, f2, f3]) & AVIIF_KEYFRAME != 0,
                };
                push_sample(&mut samples, sample)?;
            }
            pos = pos.saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
            left = left.saturating_sub(batch);
        }
        Ok((!samples.is_empty()).then_some(samples))
    }

    /// Les images d'après l'index OpenDML : une liste d'index, un par segment. `None` si sa forme n'est pas celle-là.
    fn open_dml(&mut self, index: &Chunk) -> Result<Option<Vec<Sample>>> {
        let Some((count, _)) = self.dml_header(index, [4, 0, 0, 0], INDEX_ENTRY_BYTES)? else { return Ok(None) };
        let mut samples = Vec::new();
        let mut entry = index.start.saturating_add(DML_HEADER_BYTES.into());
        for _ in 0..count {
            let at = u64::from_le_bytes(self.read_at::<8>(entry)?);
            entry = entry.saturating_add(16);
            let Some(part) = self.chunk(at, self.len)? else { return Ok(None) };
            let Some((count, base)) = self.dml_header(&part, [2, 0, 0, 1], DML_ENTRY_BYTES)? else { return Ok(None) };
            if count > MAX_LONG_INDEX_ENTRIES as usize {
                return Err(DemuxError::IndexTooLarge);
            }
            let len = count.saturating_mul(DML_ENTRY_BYTES);
            let entries = self.read_vec(part.start.saturating_add(DML_HEADER_BYTES.into()), len)?;
            for [o0, o1, o2, o3, s0, s1, s2, s3] in entries.as_chunks::<DML_ENTRY_BYTES>().0 {
                let size = u32::from_le_bytes([*s0, *s1, *s2, *s3]);
                let sample = Sample {
                    offset: base.saturating_add(u32::from_le_bytes([*o0, *o1, *o2, *o3]).into()),
                    size: size & !NOT_KEYFRAME,
                    keyframe: size & NOT_KEYFRAME == 0,
                };
                push_sample(&mut samples, sample)?;
            }
        }
        Ok(Some(samples))
    }

    /// Nombre d'entrées de `entry` octets et position de base d'un index OpenDML de type `kind`.
    fn dml_header(&mut self, index: &Chunk, kind: [u8; 4], entry: usize) -> Result<Option<(usize, u64)>> {
        if index.size < DML_HEADER_BYTES || self.read_at::<4>(index.start)? != kind {
            return Ok(None);
        }
        let count = u32::from_le_bytes(self.read_at::<4>(index.start.saturating_add(4))?);
        let base = u64::from_le_bytes(self.read_at::<8>(index.start.saturating_add(12))?);
        let count = usize::try_from(count).unwrap_or(usize::MAX);
        let room = usize::try_from(index.size.saturating_sub(DML_HEADER_BYTES)).unwrap_or(0);
        Ok((count.saturating_mul(entry) <= room).then_some((count, base)))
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
                    found = Some(source.sample(Sample { offset: chunk.start, size: chunk.size, keyframe: true })?);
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
                let sample = Sample { offset: chunk.start, size: chunk.size, keyframe: false };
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
        let dml = stream.index.as_ref().map(|index| self.open_dml(index));
        if let Some(samples) = usable(dml)?
            && self.covers(&samples, data, stream.number)?
        {
            return Ok(samples);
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

    /// Lit le debut d'un paquet MPEG-4 Part 2 (borne a `MAX_VOL_SCAN_BYTES`) pour verifier l'en-tete VOP.
    pub(super) fn head_for_vop(&mut self, sample: Sample) -> Result<Vec<u8>> {
        let to_read = usize::try_from(sample.size).unwrap_or(MAX_VOL_SCAN_BYTES).min(MAX_VOL_SCAN_BYTES);
        self.read_vec(sample.offset, to_read)
    }

    /// Extrait les echantillons video MPEG-4 Part 2 via `idx1` strict (couverture continue de `movi`
    /// sur toutes les pistes, hors `JUNK` / `LIST rec `), avec repli borne sur `movi`.
    /// Renvoie `(samples, used_movi_scan)`.
    pub(super) fn mpeg4_samples(&mut self, layout: &Layout, stream: &Stream) -> Result<(Vec<Sample>, bool)> {
        if layout.has_avix || layout.data.len() > 1 {
            return Err(DemuxError::UnsupportedContainer);
        }
        let Some(&part) = layout.data.first() else {
            return Err(DemuxError::MalformedData);
        };
        if let Some(index) = &layout.index {
            let indexed = self.indexed_strict(index, part, stream.number);
            if let Some(samples) = usable(Some(indexed))? {
                return Ok((samples, false));
            }
        }
        let samples = self.scanned_mpeg4(part, stream.number)?;
        Ok((samples, true))
    }

    /// Valide `idx1` en controlant que toutes les pistes couvrent `movi` sans doublon, desordre ni trou
    /// (seuls `JUNK` et `LIST rec ` verifies dans le fichier sont admis), et que FourCC + taille concordent
    /// avec l'en-tete reel de chaque chunk dans `movi`.
    fn indexed_strict(&mut self, index: &Chunk, data: (u64, u64), stream: usize) -> Result<Option<Vec<Sample>>> {
        if !u64::from(index.size).is_multiple_of(16) {
            return Ok(None);
        }
        let count = usize::try_from(index.size).unwrap_or(0).checked_div(INDEX_ENTRY_BYTES).unwrap_or(0);
        if count > MAX_AVI_CHUNKS as usize {
            return Err(DemuxError::IndexTooLarge);
        }
        let list_type = data.0.saturating_sub(4);
        let movi_end = data.1;
        let mut base: Option<u64> = None;
        let mut cursor = data.0;
        let mut samples = Vec::new();
        let mut pos = index.start;
        let mut left = count;

        while left > 0 {
            let batch = left.min(4096);
            let bytes = self.read_vec(pos, batch.saturating_mul(INDEX_ENTRY_BYTES))?;
            for entry in bytes.as_chunks::<INDEX_ENTRY_BYTES>().0 {
                let [i0, i1, i2, i3, f0, f1, f2, f3, o0, o1, o2, o3, s0, s1, s2, s3] = *entry;
                let entry_id = [i0, i1, i2, i3];
                let flags = u32::from_le_bytes([f0, f1, f2, f3]);
                let raw_off = u64::from(u32::from_le_bytes([o0, o1, o2, o3]));
                let size = u32::from_le_bytes([s0, s1, s2, s3]);

                if entry_id == *b"rec " && (flags & 0x0000_0001) != 0 {
                    continue;
                }
                let resolved_base = match base {
                    Some(b) => b,
                    None => {
                        let mut found = None;
                        for candidate in [list_type, 0] {
                            let Some(at) = raw_off.checked_add(candidate) else {
                                continue;
                            };
                            let inside = at >= data.0 && at.checked_add(8).is_some_and(|e| e <= movi_end);
                            if inside && self.read_at::<4>(at).is_ok_and(|id| id == entry_id) {
                                found = Some(candidate);
                                break;
                            }
                        }
                        let Some(found) = found else { return Ok(None) };
                        base = Some(found);
                        found
                    }
                };
                let Some(chunk_pos) = raw_off.checked_add(resolved_base) else {
                    return Ok(None);
                };
                let Some(data_offset) = chunk_pos.checked_add(8) else {
                    return Ok(None);
                };
                let Some(data_end) = data_offset.checked_add(u64::from(size)) else {
                    return Ok(None);
                };
                if chunk_pos < data.0 || data_end > movi_end || chunk_pos < cursor {
                    return Ok(None);
                }
                if chunk_pos > cursor && !self.verify_movi_gap(cursor, chunk_pos, movi_end)? {
                    return Ok(None);
                }
                let Ok(real_hdr) = self.read_at::<8>(chunk_pos) else {
                    return Ok(None);
                };
                let [r0, r1, r2, r3, rs0, rs1, rs2, rs3] = real_hdr;
                let real_id = [r0, r1, r2, r3];
                let real_size = u32::from_le_bytes([rs0, rs1, rs2, rs3]);
                if real_id != entry_id || real_size != size {
                    return Ok(None);
                }
                let padded_end = if !u64::from(size).is_multiple_of(2) && data_end < movi_end {
                    data_end.checked_add(1).ok_or(DemuxError::MalformedData)?
                } else {
                    data_end
                };
                cursor = padded_end;

                if is_video_chunk(entry_id, stream) {
                    push_sample(
                        &mut samples,
                        Sample { offset: data_offset, size, keyframe: flags & AVIIF_KEYFRAME != 0 },
                    )?;
                }
            }
            pos = pos.saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
            left = left.saturating_sub(batch);
        }

        if cursor < movi_end && !self.verify_movi_gap(cursor, movi_end, movi_end)? {
            return Ok(None);
        }
        Ok((!samples.is_empty()).then_some(samples))
    }

    /// Verifie de facon bornee que `[pos, target)` dans `movi` ne contient que `JUNK` ou `LIST rec `.
    fn verify_movi_gap(&mut self, mut pos: u64, target: u64, movi_end: u64) -> Result<bool> {
        while pos < target {
            self.chunks = self.chunks.saturating_add(1);
            if self.chunks > MAX_AVI_CHUNKS {
                return Err(DemuxError::LimitExceeded);
            }
            let Some(header_end) = pos.checked_add(8) else {
                return Ok(false);
            };
            if header_end > movi_end || header_end > target {
                return Ok(false);
            }
            let Ok([a, b, c, d, s0, s1, s2, s3]) = self.read_at::<8>(pos) else {
                return Ok(false);
            };
            let id = [a, b, c, d];
            let size = u64::from(u32::from_le_bytes([s0, s1, s2, s3]));
            let Some(payload_end) = header_end.checked_add(size) else {
                return Ok(false);
            };
            if payload_end > movi_end {
                return Ok(false);
            }
            if id == *b"JUNK" {
                let padded_end = if !size.is_multiple_of(2) && payload_end < movi_end {
                    let Some(p) = payload_end.checked_add(1) else {
                        return Ok(false);
                    };
                    p
                } else {
                    payload_end
                };
                if padded_end > target {
                    return Ok(false);
                }
                pos = padded_end;
            } else if id == *b"LIST" {
                if size < 4 {
                    return Ok(false);
                }
                let Some(list_hdr_end) = header_end.checked_add(4) else {
                    return Ok(false);
                };
                if list_hdr_end > target {
                    return Ok(false);
                }
                if self.read_at::<4>(header_end).ok() != Some(*b"rec ") {
                    return Ok(false);
                }
                pos = list_hdr_end;
            } else {
                return Ok(false);
            }
        }
        Ok(pos == target)
    }

    /// Parcours borne de `movi` pour MPEG-4 Part 2 : propage les troncatures/corruptions au lieu de les taire.
    fn scanned_mpeg4(&mut self, part: (u64, u64), stream: usize) -> Result<Vec<Sample>> {
        let mut samples = Vec::new();
        self.walk_mpeg4(part.0, part.1, 1, stream, &mut samples)?;
        Ok(samples)
    }

    fn walk_mpeg4(
        &mut self,
        mut pos: u64,
        end: u64,
        depth: usize,
        stream: usize,
        samples: &mut Vec<Sample>,
    ) -> Result<()> {
        if depth > MAX_BOX_DEPTH {
            return Err(DemuxError::NestingTooDeep);
        }
        while let Some(chunk) = self.chunk(pos, end)? {
            if chunk.id == *b"LIST" {
                let (kind, sub_start) = self.list(&chunk)?;
                if kind == *b"rec " {
                    self.walk_mpeg4(sub_start, chunk.end()?, depth.saturating_add(1), stream, samples)?;
                }
            } else if is_video_chunk(chunk.id, stream) {
                push_sample(samples, Sample { offset: chunk.start, size: chunk.size, keyframe: false })?;
            }
            pos = chunk.next;
        }
        Ok(())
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
