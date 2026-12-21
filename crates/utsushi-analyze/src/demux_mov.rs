//! Démultiplexeur MOV (ISO BMFF, H.264 et HEVC) borné - sous-lot F.2b.
//!
//! Réutilise les primitives ISO BMFF de [`crate::isobmff`]. Zéro `unsafe`, zéro dépendance nouvelle,
//! zéro panique : profondeur <= 32, <= 64 pistes, `moov`/`stbl` <= 8 Mio et <= 100 000 entrées,
//! `CodecPrivate` <= 64 Kio, paquet <= 16 Mio.

#![deny(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects
)]

use std::fmt;
use std::io::{self, Read, Seek, SeekFrom};

use utsushi_ipc::limits::{MAX_DIMENSION, MAX_POSITION_US, MAX_TRACKS};
use utsushi_ipc::packet::{StreamInit, VideoPacket};
use utsushi_ipc::{Codec, ColorMatrix, ErrorCode, Rotation, Sar};

use crate::isobmff::{BoxHeader, Fields, HeaderError, codec_of, decode_box_header};
use crate::limits::{
    MAX_BOX_DEPTH, MAX_CODEC_PRIVATE_BYTES, MAX_DEMUX_BOXES, MAX_DEMUX_MOOV_BYTES, MAX_INDEX_ENTRIES,
    MAX_LONG_INDEX_ENTRIES, MAX_LONG_MOOV_BYTES, MAX_PACKET_BYTES,
};

type Result<T> = std::result::Result<T, DemuxError>;

/// Erreurs typées du démultiplexeur MOV. Aucune variante ne contient de chemin ni de texte issu du fichier (C29).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DemuxError {
    Io(io::ErrorKind),
    Truncated,
    NotIsoBmff,
    FragmentedMov,
    UnsupportedEditList,
    UnsupportedCodec,
    UnsupportedSampleDescription,
    InvalidBoxSize,
    BoxOverflow,
    BoxTooShort,
    DuplicateBox,
    TooManyBoxes,
    NestingTooDeep,
    MoovTooLarge,
    StblTooLarge,
    IndexTooLarge,
    CodecPrivateTooLarge,
    PacketTooLarge,
    TooManyTracks,
    MissingMoov,
    MissingVideoTrack,
    MissingCodecPrivate,
    IncompleteSampleTable,
    ZeroTimescale,
    InvalidDimensions,
    DimensionOutOfRange,
    TimestampOutOfRange,
    SampleOutOfBounds,
}

impl DemuxError {
    pub fn code(self) -> ErrorCode {
        match self {
            DemuxError::Io(_) => ErrorCode::OpenFailed,
            DemuxError::NotIsoBmff
            | DemuxError::FragmentedMov
            | DemuxError::UnsupportedEditList
            | DemuxError::UnsupportedCodec
            | DemuxError::UnsupportedSampleDescription => ErrorCode::UnsupportedFormat,
            DemuxError::TooManyBoxes
            | DemuxError::NestingTooDeep
            | DemuxError::MoovTooLarge
            | DemuxError::StblTooLarge
            | DemuxError::IndexTooLarge
            | DemuxError::CodecPrivateTooLarge
            | DemuxError::PacketTooLarge
            | DemuxError::TooManyTracks
            | DemuxError::DimensionOutOfRange
            | DemuxError::TimestampOutOfRange => ErrorCode::LimitExceeded,
            DemuxError::Truncated
            | DemuxError::InvalidBoxSize
            | DemuxError::BoxOverflow
            | DemuxError::BoxTooShort
            | DemuxError::DuplicateBox
            | DemuxError::MissingMoov
            | DemuxError::MissingVideoTrack
            | DemuxError::MissingCodecPrivate
            | DemuxError::IncompleteSampleTable
            | DemuxError::ZeroTimescale
            | DemuxError::InvalidDimensions
            | DemuxError::SampleOutOfBounds => ErrorCode::CorruptMedia,
        }
    }
}

impl fmt::Display for DemuxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            DemuxError::Io(_) => "le fichier n'a pas pu être lu",
            DemuxError::NotIsoBmff
            | DemuxError::FragmentedMov
            | DemuxError::UnsupportedEditList
            | DemuxError::UnsupportedCodec
            | DemuxError::UnsupportedSampleDescription => "ce format vidéo n'est pas pris en charge",
            DemuxError::TooManyBoxes
            | DemuxError::NestingTooDeep
            | DemuxError::MoovTooLarge
            | DemuxError::StblTooLarge
            | DemuxError::IndexTooLarge
            | DemuxError::CodecPrivateTooLarge
            | DemuxError::PacketTooLarge
            | DemuxError::TooManyTracks
            | DemuxError::DimensionOutOfRange
            | DemuxError::TimestampOutOfRange => "ce fichier dépasse les limites de lecture",
            DemuxError::Truncated
            | DemuxError::InvalidBoxSize
            | DemuxError::BoxOverflow
            | DemuxError::BoxTooShort
            | DemuxError::DuplicateBox
            | DemuxError::MissingMoov
            | DemuxError::MissingVideoTrack
            | DemuxError::MissingCodecPrivate
            | DemuxError::IncompleteSampleTable
            | DemuxError::ZeroTimescale
            | DemuxError::InvalidDimensions
            | DemuxError::SampleOutOfBounds => "ce fichier est abîmé ou incomplet",
        };
        f.write_str(text)
    }
}

impl std::error::Error for DemuxError {}

/// Métadonnées de la piste vidéo sélectionnée, prêtes pour le canal de paquets F.2a.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DemuxTrackInfo {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub duration_us: u64,
    pub codec_private: Vec<u8>,
}

impl DemuxTrackInfo {
    /// Convertit la piste en message `StreamInit` du canal de paquets v1 (F.2a).
    pub fn to_stream_init(&self, epoch: u32) -> StreamInit {
        StreamInit {
            epoch,
            codec: self.codec,
            width: self.width,
            height: self.height,
            matrix: ColorMatrix::Bt709,
            full_range: false,
            sar: Sar::new(1, 1),
            rotation: Rotation::Deg0,
            codec_private: self.codec_private.clone(),
        }
    }
}

/// Paquet vidéo élémentaire produit par le démultiplexeur (aligné sur `VideoPacket` du canal F.2a).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DemuxPacket {
    pub pts_us: i64,
    pub dts_us: i64,
    pub keyframe: bool,
    pub discontinuity: bool,
    pub data: Vec<u8>,
}

impl DemuxPacket {
    /// Convertit le paquet en `VideoPacket` du canal de paquets v1 (F.2a).
    pub fn to_video_packet(self, epoch: u32) -> VideoPacket {
        VideoPacket {
            epoch,
            pts_us: self.pts_us,
            dts_us: Some(self.dts_us),
            is_keyframe: self.keyframe,
            discontinuity: self.discontinuity,
            data: self.data,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SampleIndex {
    pub(crate) offset: u64,
    pub(crate) size: u32,
    pub(crate) pts_us: i64,
    pub(crate) dts_us: i64,
    pub(crate) keyframe: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct StscEntry {
    pub(crate) first_chunk: u32,
    pub(crate) samples_per_chunk: u32,
    pub(crate) sample_description_index: u32,
}

enum TrackCandidate {
    Video(DemuxTrackInfo, Vec<SampleIndex>),
    UnsupportedVideo,
    Other,
}

/// Ce qui change selon le conteneur : les bornes de l'index et les listes d'édition admises.
#[derive(Debug, Clone, Copy)]
struct Limits {
    entries: u32,
    moov: u64,
    /// Admet les écarts courants d'un MP4 : départ retardé (entrées vides avant l'unique entrée de la liste d'édition),
    /// image de taille nulle qui prolonge la précédente, `udta` terminé par des zéros.
    mp4: bool,
}

impl Limits {
    const MOV: Limits = Limits { entries: MAX_INDEX_ENTRIES, moov: MAX_DEMUX_MOOV_BYTES, mp4: false };
    /// Un MP4 est souvent un film entier.
    const MP4: Limits = Limits { entries: MAX_LONG_INDEX_ENTRIES, moov: MAX_LONG_MOOV_BYTES, mp4: true };

    fn moov_bytes(self) -> usize {
        usize::try_from(self.moov).unwrap_or(usize::MAX)
    }
}

/// Démultiplexeur MOV borné (ISO BMFF, H.264 et HEVC).
pub struct MovDemuxer<R> {
    reader: R,
    file_len: u64,
    track: DemuxTrackInfo,
    samples: Vec<SampleIndex>,
    cursor: usize,
    discontinuity: bool,
}

impl<R: Read + Seek> MovDemuxer<R> {
    /// Ouvre un fichier MOV/ISO BMFF et construit l'index borné de la première piste vidéo H.264/HEVC.
    pub fn open(reader: R) -> Result<Self> {
        Self::open_with(reader, Limits::MOV)
    }

    /// Comme [`MovDemuxer::open`] pour un MP4, qui a la même structure : les bornes de l'index sont plus larges, et un départ
    /// retardé est admis.
    pub fn open_mp4(reader: R) -> Result<Self> {
        Self::open_with(reader, Limits::MP4)
    }

    fn open_with(mut reader: R, limits: Limits) -> Result<Self> {
        let file_len = reader.seek(SeekFrom::End(0)).map_err(|e| DemuxError::Io(e.kind()))?;
        if file_len < 8 {
            return Err(DemuxError::Truncated);
        }
        let mut parser = Parser { reader, file_len, limits, movie_timescale: None, boxes: 0, mdat_ranges: Vec::new() };
        let (track, samples) = parser.parse_file()?;
        Ok(Self { reader: parser.reader, file_len, track, samples, cursor: 0, discontinuity: false })
    }

    pub fn track(&self) -> &DemuxTrackInfo {
        &self.track
    }

    pub fn sample_count(&self) -> usize {
        self.samples.len()
    }

    /// Positionne la lecture sur la dernière image clé de `pts_us <= target_us` (ou la première si toutes sont après).
    pub fn seek(&mut self, target_us: i64) -> Result<()> {
        let mut best: Option<usize> = None;
        let mut first_key: Option<usize> = None;
        for (idx, sample) in self.samples.iter().enumerate() {
            if sample.keyframe {
                if first_key.is_none() {
                    first_key = Some(idx);
                }
                if sample.pts_us <= target_us {
                    best = Some(idx);
                }
            }
        }
        self.cursor = best.or(first_key).unwrap_or(0);
        self.discontinuity = true;
        Ok(())
    }

    /// Lit le paquet vidéo suivant dans l'ordre de décodage (DTS). Renvoie `Ok(None)` à la fin du flux (`Eos`).
    pub fn next_packet(&mut self) -> Result<Option<DemuxPacket>> {
        // Taille nulle (MP4) : l'image précédente reste affichée.
        while self.samples.get(self.cursor).is_some_and(|sample| sample.size == 0) {
            self.cursor = self.cursor.saturating_add(1);
        }
        let Some(&entry) = self.samples.get(self.cursor) else {
            return Ok(None);
        };
        let size = usize::try_from(entry.size).map_err(|_| DemuxError::PacketTooLarge)?;
        if size > MAX_PACKET_BYTES {
            return Err(DemuxError::PacketTooLarge);
        }
        let end = entry.offset.checked_add(u64::from(entry.size)).ok_or(DemuxError::SampleOutOfBounds)?;
        if end > self.file_len {
            return Err(DemuxError::SampleOutOfBounds);
        }
        self.reader.seek(SeekFrom::Start(entry.offset)).map_err(|e| DemuxError::Io(e.kind()))?;
        let mut data = vec![0u8; size];
        self.reader.read_exact(&mut data).map_err(|e| match e.kind() {
            io::ErrorKind::UnexpectedEof => DemuxError::Truncated,
            kind => DemuxError::Io(kind),
        })?;
        self.cursor = self.cursor.saturating_add(1);
        let discontinuity = std::mem::replace(&mut self.discontinuity, false);
        Ok(Some(DemuxPacket {
            pts_us: entry.pts_us,
            dts_us: entry.dts_us,
            keyframe: entry.keyframe,
            discontinuity,
            data,
        }))
    }
}

/// Début de la piste dans le film.
#[derive(Debug, Clone, Copy, Default)]
struct Edit {
    /// Première position affichée, en ticks de la piste.
    media_time: i64,
    /// Attente avant elle, en ticks du film.
    delay: u64,
}

pub(crate) struct Parser<R> {
    pub(crate) reader: R,
    pub(crate) file_len: u64,
    limits: Limits,
    /// Échelle de temps du film (`mvhd`), celle des durées de la liste d'édition.
    movie_timescale: Option<u32>,
    boxes: u32,
    pub(crate) mdat_ranges: Vec<(u64, u64)>,
}

impl<R: Read + Seek> Parser<R> {
    /// Lecteur d'un MP4 (bornes de l'index et de `moov` plus larges, comme [`MovDemuxer::open_mp4`]), pour les modules
    /// qui lisent d'autres pistes que la vidéo.
    pub(crate) fn for_mp4(reader: R, file_len: u64) -> Self {
        Self { reader, file_len, limits: Limits::MP4, movie_timescale: None, boxes: 0, mdat_ranges: Vec::new() }
    }

    pub(crate) fn read_fixed<const N: usize>(&mut self, offset: u64) -> Result<[u8; N]> {
        let count = u64::try_from(N).map_err(|_| DemuxError::Truncated)?;
        let end = offset.checked_add(count).ok_or(DemuxError::Truncated)?;
        if end > self.file_len {
            return Err(DemuxError::Truncated);
        }
        self.reader.seek(SeekFrom::Start(offset)).map_err(|e| DemuxError::Io(e.kind()))?;
        let mut buf = [0u8; N];
        self.reader.read_exact(&mut buf).map_err(|e| match e.kind() {
            io::ErrorKind::UnexpectedEof => DemuxError::Truncated,
            kind => DemuxError::Io(kind),
        })?;
        Ok(buf)
    }

    pub(crate) fn read_box_bytes(
        &mut self,
        header: &BoxHeader,
        max_bytes: usize,
        too_large: DemuxError,
    ) -> Result<Vec<u8>> {
        let len_u64 = header.payload_len();
        let max_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
        if len_u64 > max_u64 {
            return Err(too_large);
        }
        let len = usize::try_from(len_u64).map_err(|_| too_large)?;
        let end = header.payload_start.checked_add(len_u64).ok_or(DemuxError::BoxOverflow)?;
        if end > self.file_len {
            return Err(DemuxError::Truncated);
        }
        self.reader.seek(SeekFrom::Start(header.payload_start)).map_err(|e| DemuxError::Io(e.kind()))?;
        let mut buf = vec![0u8; len];
        self.reader.read_exact(&mut buf).map_err(|e| match e.kind() {
            io::ErrorKind::UnexpectedEof => DemuxError::Truncated,
            kind => DemuxError::Io(kind),
        })?;
        Ok(buf)
    }

    pub(crate) fn next_box(&mut self, pos: &mut u64, end: u64) -> Result<Option<BoxHeader>> {
        if *pos >= end {
            return Ok(None);
        }
        self.boxes = self.boxes.saturating_add(1);
        if self.boxes > MAX_DEMUX_BOXES {
            return Err(DemuxError::TooManyBoxes);
        }
        let remaining = end.saturating_sub(*pos);
        if remaining < 8 {
            return Err(DemuxError::Truncated);
        }
        let head8 = self.read_fixed::<8>(*pos)?;
        let header = decode_box_header(
            *pos,
            end,
            head8,
            |offset| self.read_fixed::<8>(offset),
            |err| match err {
                HeaderError::Truncated => DemuxError::Truncated,
                HeaderError::InvalidBoxSize => DemuxError::InvalidBoxSize,
                HeaderError::BoxOverflow => DemuxError::BoxOverflow,
            },
        )?;
        *pos = header.end;
        Ok(Some(header))
    }

    fn parse_file(&mut self) -> Result<(DemuxTrackInfo, Vec<SampleIndex>)> {
        let moov = self.locate_moov()?;
        self.check_container_depth(&moov)?;
        self.parse_moov(&moov)
    }

    /// Vérifie `ftyp`, parcourt les boîtes de premier niveau (collecte les `mdat`) et renvoie `moov`.
    pub(crate) fn locate_moov(&mut self) -> Result<BoxHeader> {
        let head8 = self.read_fixed::<8>(0)?;
        let mut head_fields = Fields(&head8);
        head_fields.skip(4).ok_or(DemuxError::Truncated)?;
        if head_fields.take::<4>().ok_or(DemuxError::Truncated)? != *b"ftyp" {
            return Err(DemuxError::NotIsoBmff);
        }

        let mut pos = 0u64;
        let mut first_box = true;
        let mut moov: Option<BoxHeader> = None;

        while let Some(header) = self.next_box(&mut pos, self.file_len)? {
            if first_box {
                first_box = false;
                continue;
            }
            match &header.kind {
                b"moof" => return Err(DemuxError::FragmentedMov),
                b"moov" => {
                    if moov.is_some() {
                        return Err(DemuxError::DuplicateBox);
                    }
                    if header.payload_len() > self.limits.moov {
                        return Err(DemuxError::MoovTooLarge);
                    }
                    moov = Some(header);
                }
                b"mdat" => {
                    self.mdat_ranges.push((header.payload_start, header.end));
                }
                _ => {}
            }
        }

        moov.ok_or(DemuxError::MissingMoov)
    }

    /// Vérifie de manière itérative qu'aucune boîte conteneur dans `moov` ne dépasse `MAX_BOX_DEPTH` (32).
    pub(crate) fn check_container_depth(&mut self, root: &BoxHeader) -> Result<()> {
        let mut stack: Vec<(u64, u64, usize, bool)> = Vec::with_capacity(MAX_BOX_DEPTH);
        stack.push((root.payload_start, root.end, 1, false));
        while let Some((mut pos, end, depth, zero_ended)) = stack.pop() {
            while !(zero_ended && end.saturating_sub(pos) < 8)
                && let Some(child) = self.next_box(&mut pos, end)?
            {
                if is_container_box(&child.kind) {
                    let next_depth = depth.saturating_add(1);
                    if next_depth > MAX_BOX_DEPTH {
                        return Err(DemuxError::NestingTooDeep);
                    }
                    let zero_ended = self.limits.mp4 && child.kind == *b"udta";
                    stack.push((child.payload_start, child.end, next_depth, zero_ended));
                }
            }
        }
        Ok(())
    }

    fn parse_moov(&mut self, moov: &BoxHeader) -> Result<(DemuxTrackInfo, Vec<SampleIndex>)> {
        let mut pos = moov.payload_start;
        let mut seen_mvhd = false;
        let mut track_count: usize = 0;
        let mut selected: Option<(DemuxTrackInfo, Vec<SampleIndex>)> = None;
        let mut saw_unsupported_video = false;

        while let Some(child) = self.next_box(&mut pos, moov.end)? {
            match &child.kind {
                b"mvex" => return Err(DemuxError::FragmentedMov),
                b"mvhd" => {
                    only_once(&mut seen_mvhd)?;
                    self.validate_mvhd(&child)?;
                }
                b"trak" => {
                    track_count = track_count.saturating_add(1);
                    if track_count > usize::from(MAX_TRACKS) {
                        return Err(DemuxError::TooManyTracks);
                    }
                    if selected.is_none() {
                        match self.parse_trak(&child)? {
                            TrackCandidate::Video(info, samples) => selected = Some((info, samples)),
                            TrackCandidate::UnsupportedVideo => saw_unsupported_video = true,
                            TrackCandidate::Other => {}
                        }
                    }
                }
                _ => {}
            }
        }

        if let Some(found) = selected {
            Ok(found)
        } else if saw_unsupported_video {
            Err(DemuxError::UnsupportedCodec)
        } else {
            Err(DemuxError::MissingVideoTrack)
        }
    }

    fn validate_mvhd(&mut self, mvhd: &BoxHeader) -> Result<()> {
        let raw = self.read_box_bytes(mvhd, 128, DemuxError::MoovTooLarge)?;
        let mut f = Fields(&raw);
        let version = f.u8().ok_or(DemuxError::BoxTooShort)?;
        f.skip(3).ok_or(DemuxError::BoxTooShort)?;
        let timescale = match version {
            0 => {
                f.skip(8).ok_or(DemuxError::BoxTooShort)?;
                f.u32().ok_or(DemuxError::BoxTooShort)?
            }
            1 => {
                f.skip(16).ok_or(DemuxError::BoxTooShort)?;
                f.u32().ok_or(DemuxError::BoxTooShort)?
            }
            _ => return Err(DemuxError::NotIsoBmff),
        };
        if timescale == 0 {
            return Err(DemuxError::ZeroTimescale);
        }
        self.movie_timescale = Some(timescale);
        Ok(())
    }

    fn parse_trak(&mut self, trak: &BoxHeader) -> Result<TrackCandidate> {
        let mut pos = trak.payload_start;
        let mut seen_mdia = false;
        let mut seen_edts = false;
        let mut mdia: Option<BoxHeader> = None;
        let mut edit = Ok(Edit::default());

        while let Some(child) = self.next_box(&mut pos, trak.end)? {
            match &child.kind {
                b"edts" => {
                    only_once(&mut seen_edts)?;
                    edit = match self.parse_edts(&child) {
                        // Refusé plus loin, et seulement si la piste est la vidéo.
                        Err(DemuxError::UnsupportedEditList) if self.limits.mp4 => Err(DemuxError::UnsupportedEditList),
                        edit => Ok(edit?),
                    };
                }
                b"mdia" => {
                    only_once(&mut seen_mdia)?;
                    mdia = Some(child);
                }
                _ => {}
            }
        }

        let Some(mdia) = mdia else {
            return Ok(TrackCandidate::Other);
        };
        self.parse_mdia(&mdia, edit)
    }

    /// Parse `edts` / `elst` : accepte uniquement l'absence d'entrée ou un décalage initial unique
    /// (1 entrée, vitesse normale 1.0, `media_time >= 0`), précédé d'entrées vides si [`Limits::mp4`]. Tout autre
    /// cas est refusé avec `UnsupportedEditList`.
    fn parse_edts(&mut self, edts: &BoxHeader) -> Result<Edit> {
        let mut pos = edts.payload_start;
        let mut seen_elst = false;
        let mut edit = Edit::default();

        while let Some(child) = self.next_box(&mut pos, edts.end)? {
            if child.kind == *b"elst" {
                only_once(&mut seen_elst)?;
                edit = self.parse_elst(&child)?;
            }
        }
        Ok(edit)
    }

    /// Position du média affichée à l'instant 0, en ticks de la piste (négative si le départ est retardé).
    fn start_ticks(&self, edit: Edit, timescale: u32) -> Result<i64> {
        if edit.delay == 0 {
            return Ok(edit.media_time);
        }
        let movie = i128::from(self.movie_timescale.ok_or(DemuxError::UnsupportedEditList)?);
        let delay = i128::from(edit.delay)
            .checked_mul(i128::from(timescale))
            .and_then(|ticks| ticks.checked_div(movie))
            .and_then(|ticks| i64::try_from(ticks).ok())
            .ok_or(DemuxError::TimestampOutOfRange)?;
        edit.media_time.checked_sub(delay).ok_or(DemuxError::TimestampOutOfRange)
    }

    fn parse_elst(&mut self, elst: &BoxHeader) -> Result<Edit> {
        let raw = self.read_box_bytes(elst, 1024, DemuxError::UnsupportedEditList)?;
        let mut f = Fields(&raw);
        let version = f.u8().ok_or(DemuxError::BoxTooShort)?;
        f.skip(3).ok_or(DemuxError::BoxTooShort)?;
        let count = f.u32().ok_or(DemuxError::BoxTooShort)?;
        if count == 0 {
            return Ok(Edit::default());
        }
        if count > 1 && !self.limits.mp4 {
            return Err(DemuxError::UnsupportedEditList);
        }
        let mut delay = 0u64;
        let mut left = count;
        let media_time = loop {
            left = left.checked_sub(1).ok_or(DemuxError::UnsupportedEditList)?;
            let (duration, media_time) = match version {
                0 => {
                    let duration = u64::from(f.u32().ok_or(DemuxError::BoxTooShort)?);
                    (duration, i64::from(f.i32().ok_or(DemuxError::BoxTooShort)?))
                }
                1 => {
                    let duration = f.u64().ok_or(DemuxError::BoxTooShort)?;
                    (duration, f.i64().ok_or(DemuxError::BoxTooShort)?)
                }
                _ => return Err(DemuxError::UnsupportedEditList),
            };
            let rate = (f.i16().ok_or(DemuxError::BoxTooShort)?, f.i16().ok_or(DemuxError::BoxTooShort)?);
            if rate != (1, 0) {
                return Err(DemuxError::UnsupportedEditList);
            }
            // -1 : rien à afficher pendant cette durée.
            if media_time == -1 && self.limits.mp4 {
                delay = delay.checked_add(duration).ok_or(DemuxError::TimestampOutOfRange)?;
                continue;
            }
            if media_time < 0 || left > 0 {
                return Err(DemuxError::UnsupportedEditList);
            }
            break media_time;
        };
        Ok(Edit { media_time, delay })
    }

    fn parse_mdia(&mut self, mdia: &BoxHeader, edit: Result<Edit>) -> Result<TrackCandidate> {
        let mut pos = mdia.payload_start;
        let mut seen_mdhd = false;
        let mut seen_hdlr = false;
        let mut seen_minf = false;
        let mut timescale: Option<u32> = None;
        let mut is_video = false;
        let mut minf: Option<BoxHeader> = None;

        while let Some(child) = self.next_box(&mut pos, mdia.end)? {
            match &child.kind {
                b"mdhd" => {
                    only_once(&mut seen_mdhd)?;
                    timescale = Some(self.parse_mdhd(&child)?);
                }
                b"hdlr" => {
                    only_once(&mut seen_hdlr)?;
                    is_video = self.parse_hdlr_is_video(&child)?;
                }
                b"minf" => {
                    only_once(&mut seen_minf)?;
                    minf = Some(child);
                }
                _ => {}
            }
        }

        if !is_video {
            return Ok(TrackCandidate::Other);
        }
        let timescale = timescale.ok_or(DemuxError::ZeroTimescale)?;
        if timescale == 0 {
            return Err(DemuxError::ZeroTimescale);
        }
        let Some(minf) = minf else {
            return Err(DemuxError::IncompleteSampleTable);
        };

        let mut mpos = minf.payload_start;
        let mut seen_stbl = false;
        let mut stbl: Option<BoxHeader> = None;
        while let Some(child) = self.next_box(&mut mpos, minf.end)? {
            if child.kind == *b"stbl" {
                only_once(&mut seen_stbl)?;
                stbl = Some(child);
            }
        }
        let stbl = stbl.ok_or(DemuxError::IncompleteSampleTable)?;
        if stbl.payload_len() > self.limits.moov {
            return Err(DemuxError::StblTooLarge);
        }
        let edts_media_time = self.start_ticks(edit?, timescale)?;
        self.parse_stbl(&stbl, timescale, edts_media_time)
    }

    fn parse_mdhd(&mut self, mdhd: &BoxHeader) -> Result<u32> {
        let raw = self.read_box_bytes(mdhd, 64, DemuxError::MoovTooLarge)?;
        let mut f = Fields(&raw);
        let version = f.u8().ok_or(DemuxError::BoxTooShort)?;
        f.skip(3).ok_or(DemuxError::BoxTooShort)?;
        let timescale = match version {
            0 => {
                f.skip(8).ok_or(DemuxError::BoxTooShort)?;
                f.u32().ok_or(DemuxError::BoxTooShort)?
            }
            1 => {
                f.skip(16).ok_or(DemuxError::BoxTooShort)?;
                f.u32().ok_or(DemuxError::BoxTooShort)?
            }
            _ => return Err(DemuxError::NotIsoBmff),
        };
        if timescale == 0 {
            return Err(DemuxError::ZeroTimescale);
        }
        Ok(timescale)
    }

    fn parse_hdlr_is_video(&mut self, hdlr: &BoxHeader) -> Result<bool> {
        if hdlr.payload_len() < 12 {
            return Err(DemuxError::BoxTooShort);
        }
        let raw = self.read_fixed::<12>(hdlr.payload_start)?;
        let mut f = Fields(&raw);
        f.skip(8).ok_or(DemuxError::BoxTooShort)?;
        let handler = f.take::<4>().ok_or(DemuxError::BoxTooShort)?;
        Ok(handler == *b"vide")
    }

    fn parse_stbl(&mut self, stbl: &BoxHeader, timescale: u32, edts_media_time: i64) -> Result<TrackCandidate> {
        let mut pos = stbl.payload_start;
        let mut seen_stsd = false;
        let mut seen_stts = false;
        let mut seen_ctts = false;
        let mut seen_stss = false;
        let mut seen_stsc = false;
        let mut seen_stsz = false;
        let mut seen_chunks = false;

        let mut stsd_info: Option<Option<(DemuxTrackInfo, u32)>> = None;
        let mut stts: Vec<(u32, u32)> = Vec::new();
        let mut ctts: Option<Vec<(u32, i64)>> = None;
        let mut stss: Option<Vec<u32>> = None;
        let mut stsc: Vec<StscEntry> = Vec::new();
        let mut stsz: Vec<u32> = Vec::new();
        let mut chunk_offsets: Vec<u64> = Vec::new();

        while let Some(child) = self.next_box(&mut pos, stbl.end)? {
            match &child.kind {
                b"stsd" => {
                    only_once(&mut seen_stsd)?;
                    stsd_info = Some(self.parse_stsd(&child)?);
                }
                b"stts" => {
                    only_once(&mut seen_stts)?;
                    stts = self.parse_stts(&child)?;
                }
                b"ctts" => {
                    only_once(&mut seen_ctts)?;
                    ctts = Some(self.parse_ctts(&child)?);
                }
                b"stss" => {
                    only_once(&mut seen_stss)?;
                    stss = Some(self.parse_stss(&child)?);
                }
                b"stsc" => {
                    only_once(&mut seen_stsc)?;
                    stsc = self.parse_stsc(&child)?;
                }
                b"stsz" => {
                    only_once(&mut seen_stsz)?;
                    stsz = self.parse_stsz(&child)?;
                }
                b"stco" => {
                    only_once(&mut seen_chunks)?;
                    chunk_offsets = self.parse_stco(&child)?;
                }
                b"co64" => {
                    only_once(&mut seen_chunks)?;
                    chunk_offsets = self.parse_co64(&child)?;
                }
                _ => {}
            }
        }

        let Some(maybe_track) = stsd_info else {
            return Err(DemuxError::IncompleteSampleTable);
        };
        let Some((mut track, stsd_entry_count)) = maybe_track else {
            return Ok(TrackCandidate::UnsupportedVideo);
        };

        if stsz.is_empty() || chunk_offsets.is_empty() || stsc.is_empty() || stts.is_empty() {
            return Err(DemuxError::IncompleteSampleTable);
        }

        let samples = build_sample_index(
            &stsz,
            &stts,
            ctts.as_deref(),
            stss.as_deref(),
            &stsc,
            stsd_entry_count,
            &chunk_offsets,
            timescale,
            edts_media_time,
            self.file_len,
            &self.mdat_ranges,
        )?;

        if let Some(max_pts) = samples.iter().map(|s| s.pts_us).max()
            && max_pts > 0
        {
            track.duration_us = u64::try_from(max_pts).unwrap_or(0);
        }

        Ok(TrackCandidate::Video(track, samples))
    }

    /// Renvoie `Ok(None)` si le codec vidéo est hors H.264/HEVC (ProRes, MJPEG, VP9, AV1...).
    fn parse_stsd(&mut self, stsd: &BoxHeader) -> Result<Option<(DemuxTrackInfo, u32)>> {
        if stsd.payload_len() < 8 {
            return Err(DemuxError::BoxTooShort);
        }
        let head = self.read_fixed::<8>(stsd.payload_start)?;
        let mut f = Fields(&head);
        f.skip(4).ok_or(DemuxError::BoxTooShort)?;
        let entry_count = f.u32().ok_or(DemuxError::BoxTooShort)?;
        if entry_count == 0 {
            return Err(DemuxError::IncompleteSampleTable);
        }
        if entry_count > MAX_DEMUX_BOXES {
            return Err(DemuxError::TooManyBoxes);
        }

        let mut pos = stsd.payload_start.checked_add(8).ok_or(DemuxError::BoxOverflow)?;
        let Some(entry) = self.next_box(&mut pos, stsd.end)? else {
            return Err(DemuxError::BoxTooShort);
        };
        let codec = codec_of(&entry.kind);
        let expected_cfg = match codec {
            Codec::H264 => *b"avcC",
            Codec::Hevc => *b"hvcC",
            _ => return Ok(None),
        };

        // VisualSampleEntry : 78 octets d'en-tête fixe (largeur/hauteur aux octets 24..28 du payload).
        const VISUAL_FIXED_LEN: u64 = 78;
        if entry.payload_len() < VISUAL_FIXED_LEN {
            return Err(DemuxError::BoxTooShort);
        }
        let visual = self.read_fixed::<28>(entry.payload_start)?;
        let mut vf = Fields(&visual);
        vf.skip(24).ok_or(DemuxError::BoxTooShort)?;
        let width = u32::from(vf.u16().ok_or(DemuxError::BoxTooShort)?);
        let height = u32::from(vf.u16().ok_or(DemuxError::BoxTooShort)?);
        if width == 0 || height == 0 {
            return Err(DemuxError::InvalidDimensions);
        }
        if width > MAX_DIMENSION || height > MAX_DIMENSION {
            return Err(DemuxError::DimensionOutOfRange);
        }

        let mut sub_pos = entry.payload_start.checked_add(VISUAL_FIXED_LEN).ok_or(DemuxError::BoxOverflow)?;
        let mut codec_private: Option<Vec<u8>> = None;
        while let Some(sub) = self.next_box(&mut sub_pos, entry.end)? {
            if sub.kind == expected_cfg {
                let raw = self.read_box_bytes(&sub, MAX_CODEC_PRIVATE_BYTES, DemuxError::CodecPrivateTooLarge)?;
                if raw.is_empty() {
                    return Err(DemuxError::MissingCodecPrivate);
                }
                codec_private = Some(raw);
                break;
            }
        }
        let codec_private = codec_private.ok_or(DemuxError::MissingCodecPrivate)?;
        // Vérifie que les autres descriptions déclarées par entry_count existent réellement dans stsd.
        let mut actual_entries = 1u32;
        while actual_entries < entry_count {
            let Some(_) = self.next_box(&mut pos, stsd.end)? else {
                return Err(DemuxError::BoxTooShort);
            };
            actual_entries = actual_entries.saturating_add(1);
        }
        Ok(Some((DemuxTrackInfo { codec, width, height, duration_us: 0, codec_private }, entry_count)))
    }

    pub(crate) fn parse_stts(&mut self, stts: &BoxHeader) -> Result<Vec<(u32, u32)>> {
        let raw = self.read_box_bytes(stts, self.limits.moov_bytes(), DemuxError::StblTooLarge)?;
        let mut f = Fields(&raw);
        f.skip(4).ok_or(DemuxError::BoxTooShort)?;
        let count = f.u32().ok_or(DemuxError::BoxTooShort)?;
        if count > self.limits.entries {
            return Err(DemuxError::IndexTooLarge);
        }
        let count_usize = usize::try_from(count).map_err(|_| DemuxError::IndexTooLarge)?;
        let mut out = Vec::with_capacity(bounded_capacity(&f, count_usize, 8));
        for _ in 0..count_usize {
            let sample_count = f.u32().ok_or(DemuxError::BoxTooShort)?;
            let sample_delta = f.u32().ok_or(DemuxError::BoxTooShort)?;
            out.push((sample_count, sample_delta));
        }
        Ok(out)
    }

    fn parse_ctts(&mut self, ctts: &BoxHeader) -> Result<Vec<(u32, i64)>> {
        let raw = self.read_box_bytes(ctts, self.limits.moov_bytes(), DemuxError::StblTooLarge)?;
        let mut f = Fields(&raw);
        let version = f.u8().ok_or(DemuxError::BoxTooShort)?;
        f.skip(3).ok_or(DemuxError::BoxTooShort)?;
        if version > 1 {
            return Err(DemuxError::NotIsoBmff);
        }
        let count = f.u32().ok_or(DemuxError::BoxTooShort)?;
        if count > self.limits.entries {
            return Err(DemuxError::IndexTooLarge);
        }
        let count_usize = usize::try_from(count).map_err(|_| DemuxError::IndexTooLarge)?;
        let mut out = Vec::with_capacity(bounded_capacity(&f, count_usize, 8));
        for _ in 0..count_usize {
            let sample_count = f.u32().ok_or(DemuxError::BoxTooShort)?;
            let offset = if version == 0 {
                i64::from(f.u32().ok_or(DemuxError::BoxTooShort)?)
            } else {
                i64::from(f.i32().ok_or(DemuxError::BoxTooShort)?)
            };
            out.push((sample_count, offset));
        }
        Ok(out)
    }

    fn parse_stss(&mut self, stss: &BoxHeader) -> Result<Vec<u32>> {
        let raw = self.read_box_bytes(stss, self.limits.moov_bytes(), DemuxError::StblTooLarge)?;
        let mut f = Fields(&raw);
        f.skip(4).ok_or(DemuxError::BoxTooShort)?;
        let count = f.u32().ok_or(DemuxError::BoxTooShort)?;
        if count > self.limits.entries {
            return Err(DemuxError::IndexTooLarge);
        }
        let count_usize = usize::try_from(count).map_err(|_| DemuxError::IndexTooLarge)?;
        let mut out = Vec::with_capacity(bounded_capacity(&f, count_usize, 4));
        for _ in 0..count_usize {
            out.push(f.u32().ok_or(DemuxError::BoxTooShort)?);
        }
        Ok(out)
    }

    pub(crate) fn parse_stsc(&mut self, stsc: &BoxHeader) -> Result<Vec<StscEntry>> {
        let raw = self.read_box_bytes(stsc, self.limits.moov_bytes(), DemuxError::StblTooLarge)?;
        let mut f = Fields(&raw);
        f.skip(4).ok_or(DemuxError::BoxTooShort)?;
        let count = f.u32().ok_or(DemuxError::BoxTooShort)?;
        if count > self.limits.entries {
            return Err(DemuxError::IndexTooLarge);
        }
        let count_usize = usize::try_from(count).map_err(|_| DemuxError::IndexTooLarge)?;
        let mut out = Vec::with_capacity(bounded_capacity(&f, count_usize, 12));
        for _ in 0..count_usize {
            let first_chunk = f.u32().ok_or(DemuxError::BoxTooShort)?;
            let samples_per_chunk = f.u32().ok_or(DemuxError::BoxTooShort)?;
            let sample_description_index = f.u32().ok_or(DemuxError::BoxTooShort)?;
            out.push(StscEntry { first_chunk, samples_per_chunk, sample_description_index });
        }
        Ok(out)
    }

    pub(crate) fn parse_stsz(&mut self, stsz: &BoxHeader) -> Result<Vec<u32>> {
        let raw = self.read_box_bytes(stsz, self.limits.moov_bytes(), DemuxError::StblTooLarge)?;
        let mut f = Fields(&raw);
        f.skip(4).ok_or(DemuxError::BoxTooShort)?;
        let fixed_size = f.u32().ok_or(DemuxError::BoxTooShort)?;
        let count = f.u32().ok_or(DemuxError::BoxTooShort)?;
        if count > self.limits.entries {
            return Err(DemuxError::IndexTooLarge);
        }
        let count_usize = usize::try_from(count).map_err(|_| DemuxError::IndexTooLarge)?;
        let max_pkt = u32::try_from(MAX_PACKET_BYTES).unwrap_or(u32::MAX);
        if fixed_size != 0 {
            if fixed_size > max_pkt {
                return Err(DemuxError::PacketTooLarge);
            }
            return Ok(vec![fixed_size; count_usize]);
        }
        let mut out = Vec::with_capacity(bounded_capacity(&f, count_usize, 4));
        for _ in 0..count_usize {
            let sz = f.u32().ok_or(DemuxError::BoxTooShort)?;
            if sz == 0 && !self.limits.mp4 {
                return Err(DemuxError::InvalidBoxSize);
            }
            if sz > max_pkt {
                return Err(DemuxError::PacketTooLarge);
            }
            out.push(sz);
        }
        Ok(out)
    }

    pub(crate) fn parse_stco(&mut self, stco: &BoxHeader) -> Result<Vec<u64>> {
        let raw = self.read_box_bytes(stco, self.limits.moov_bytes(), DemuxError::StblTooLarge)?;
        let mut f = Fields(&raw);
        f.skip(4).ok_or(DemuxError::BoxTooShort)?;
        let count = f.u32().ok_or(DemuxError::BoxTooShort)?;
        if count > self.limits.entries {
            return Err(DemuxError::IndexTooLarge);
        }
        let count_usize = usize::try_from(count).map_err(|_| DemuxError::IndexTooLarge)?;
        let mut out = Vec::with_capacity(bounded_capacity(&f, count_usize, 4));
        for _ in 0..count_usize {
            out.push(u64::from(f.u32().ok_or(DemuxError::BoxTooShort)?));
        }
        Ok(out)
    }

    pub(crate) fn parse_co64(&mut self, co64: &BoxHeader) -> Result<Vec<u64>> {
        let raw = self.read_box_bytes(co64, self.limits.moov_bytes(), DemuxError::StblTooLarge)?;
        let mut f = Fields(&raw);
        f.skip(4).ok_or(DemuxError::BoxTooShort)?;
        let count = f.u32().ok_or(DemuxError::BoxTooShort)?;
        if count > self.limits.entries {
            return Err(DemuxError::IndexTooLarge);
        }
        let count_usize = usize::try_from(count).map_err(|_| DemuxError::IndexTooLarge)?;
        let mut out = Vec::with_capacity(bounded_capacity(&f, count_usize, 8));
        for _ in 0..count_usize {
            out.push(f.u64().ok_or(DemuxError::BoxTooShort)?);
        }
        Ok(out)
    }
}

/// Capacité à réserver pour `count` entrées de `entry_len` octets : jamais plus que ce que les octets restants peuvent
/// contenir (un `count` déclaré par un fichier tronqué ou hostile ne dicte pas l'allocation).
fn bounded_capacity(remaining: &Fields<'_>, count: usize, entry_len: usize) -> usize {
    count.min(remaining.0.len().checked_div(entry_len).unwrap_or(0))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_sample_index(
    stsz: &[u32],
    stts: &[(u32, u32)],
    ctts: Option<&[(u32, i64)]>,
    stss: Option<&[u32]>,
    stsc: &[StscEntry],
    stsd_entry_count: u32,
    chunk_offsets: &[u64],
    timescale: u32,
    edts_media_time: i64,
    file_len: u64,
    mdat_ranges: &[(u64, u64)],
) -> Result<Vec<SampleIndex>> {
    let sample_count = stsz.len();

    // Validation stricte de stts : la somme exacte des compteurs doit égaler stsz.len().
    let mut total_stts = 0usize;
    for &(count, _) in stts {
        let c = usize::try_from(count).map_err(|_| DemuxError::IncompleteSampleTable)?;
        total_stts = total_stts.checked_add(c).ok_or(DemuxError::IncompleteSampleTable)?;
    }
    if total_stts != sample_count {
        return Err(DemuxError::IncompleteSampleTable);
    }

    let mut dts_list = Vec::with_capacity(sample_count);
    let mut cur_dts: i128 = 0;
    for &(count, delta) in stts {
        for _ in 0..count {
            dts_list.push(cur_dts);
            cur_dts = cur_dts.checked_add(i128::from(delta)).ok_or(DemuxError::TimestampOutOfRange)?;
        }
    }

    // Validation stricte de ctts : si la boîte est présente, la somme exacte des compteurs doit égaler stsz.len().
    let mut cts_list = vec![0i128; sample_count];
    if let Some(ctts_entries) = ctts {
        let mut total_ctts = 0usize;
        for &(count, _) in ctts_entries {
            let c = usize::try_from(count).map_err(|_| DemuxError::IncompleteSampleTable)?;
            total_ctts = total_ctts.checked_add(c).ok_or(DemuxError::IncompleteSampleTable)?;
        }
        if total_ctts != sample_count {
            return Err(DemuxError::IncompleteSampleTable);
        }
        let mut idx = 0usize;
        for &(count, offset) in ctts_entries {
            for _ in 0..count {
                let slot = cts_list.get_mut(idx).ok_or(DemuxError::IncompleteSampleTable)?;
                *slot = i128::from(offset);
                idx = idx.saturating_add(1);
            }
        }
    }

    let mut is_key = vec![stss.is_none(); sample_count];
    if let Some(sync_samples) = stss {
        for &s1 in sync_samples {
            let idx_u32 = s1.checked_sub(1).ok_or(DemuxError::IncompleteSampleTable)?;
            let idx = usize::try_from(idx_u32).map_err(|_| DemuxError::IncompleteSampleTable)?;
            let slot = is_key.get_mut(idx).ok_or(DemuxError::IncompleteSampleTable)?;
            *slot = true;
        }
    }

    // Validation stricte de stsc avant d'émettre les paquets :
    // - first_chunk commence à 1, strictement croissant, <= total_chunks ;
    // - samples_per_chunk > 0 ;
    // - sample_description_index dans 1..=stsd_entry_count (sinon table corrompue) ;
    //   une description existante > 1 sort du périmètre mono-configuration (UnsupportedFormat) ;
    // - le nombre total d'échantillons couverts par tous les runs égale exactement stsz.len().
    let total_chunks = chunk_offsets.len();
    let mut total_stsc_samples = 0usize;
    let mut prev_first_chunk: Option<usize> = None;
    for (run_idx, run) in stsc.iter().enumerate() {
        if run.samples_per_chunk == 0 {
            return Err(DemuxError::IncompleteSampleTable);
        }
        if run.sample_description_index == 0 || run.sample_description_index > stsd_entry_count {
            return Err(DemuxError::IncompleteSampleTable);
        }
        if run.sample_description_index != 1 {
            return Err(DemuxError::UnsupportedSampleDescription);
        }
        let first_chunk_0 = usize::try_from(run.first_chunk.checked_sub(1).ok_or(DemuxError::IncompleteSampleTable)?)
            .map_err(|_| DemuxError::IncompleteSampleTable)?;
        if first_chunk_0 >= total_chunks {
            return Err(DemuxError::IncompleteSampleTable);
        }
        match prev_first_chunk {
            None => {
                if first_chunk_0 != 0 {
                    return Err(DemuxError::IncompleteSampleTable);
                }
            }
            Some(prev) => {
                if first_chunk_0 <= prev {
                    return Err(DemuxError::IncompleteSampleTable);
                }
            }
        }
        prev_first_chunk = Some(first_chunk_0);

        let next_chunk_0 = if let Some(next) = stsc.get(run_idx.saturating_add(1)) {
            let nc = usize::try_from(next.first_chunk.checked_sub(1).ok_or(DemuxError::IncompleteSampleTable)?)
                .map_err(|_| DemuxError::IncompleteSampleTable)?;
            if nc <= first_chunk_0 || nc > total_chunks {
                return Err(DemuxError::IncompleteSampleTable);
            }
            nc
        } else {
            total_chunks
        };
        let chunks_in_run = next_chunk_0.checked_sub(first_chunk_0).ok_or(DemuxError::IncompleteSampleTable)?;
        let spc = usize::try_from(run.samples_per_chunk).map_err(|_| DemuxError::IncompleteSampleTable)?;
        let run_samples = chunks_in_run.checked_mul(spc).ok_or(DemuxError::IncompleteSampleTable)?;
        total_stsc_samples = total_stsc_samples.checked_add(run_samples).ok_or(DemuxError::IncompleteSampleTable)?;
    }
    if total_stsc_samples != sample_count {
        return Err(DemuxError::IncompleteSampleTable);
    }

    let mut samples = Vec::with_capacity(sample_count);
    let mut sample_idx = 0usize;
    let ts_i128 = i128::from(timescale);
    let edts_i128 = i128::from(edts_media_time);

    for (run_idx, run) in stsc.iter().enumerate() {
        let first_chunk_0 = usize::try_from(run.first_chunk.checked_sub(1).ok_or(DemuxError::IncompleteSampleTable)?)
            .map_err(|_| DemuxError::IncompleteSampleTable)?;
        let next_chunk_0 = if let Some(next) = stsc.get(run_idx.saturating_add(1)) {
            usize::try_from(next.first_chunk.checked_sub(1).ok_or(DemuxError::IncompleteSampleTable)?)
                .map_err(|_| DemuxError::IncompleteSampleTable)?
        } else {
            total_chunks
        };

        for chunk_idx in first_chunk_0..next_chunk_0 {
            let mut offset = *chunk_offsets.get(chunk_idx).ok_or(DemuxError::IncompleteSampleTable)?;
            for _ in 0..run.samples_per_chunk {
                let &size = stsz.get(sample_idx).ok_or(DemuxError::IncompleteSampleTable)?;
                let end = offset.checked_add(u64::from(size)).ok_or(DemuxError::SampleOutOfBounds)?;
                if end > file_len || !in_any_mdat(offset, end, mdat_ranges) {
                    return Err(DemuxError::SampleOutOfBounds);
                }
                let dts_ticks = *dts_list.get(sample_idx).ok_or(DemuxError::IncompleteSampleTable)?;
                let cts_ticks = *cts_list.get(sample_idx).ok_or(DemuxError::IncompleteSampleTable)?;
                let pts_ticks = dts_ticks
                    .checked_add(cts_ticks)
                    .and_then(|t| t.checked_sub(edts_i128))
                    .ok_or(DemuxError::TimestampOutOfRange)?;
                let dts_us = ticks_to_us(dts_ticks, ts_i128)?;
                let pts_us = ticks_to_us(pts_ticks, ts_i128)?;
                let keyframe = size > 0 && is_key.get(sample_idx).copied().unwrap_or(false);

                samples.push(SampleIndex { offset, size, pts_us, dts_us, keyframe });
                offset = end;
                sample_idx = sample_idx.saturating_add(1);
            }
        }
    }

    if samples.len() != sample_count {
        return Err(DemuxError::IncompleteSampleTable);
    }
    Ok(samples)
}

fn in_any_mdat(start: u64, end: u64, mdat_ranges: &[(u64, u64)]) -> bool {
    mdat_ranges.iter().any(|&(m_start, m_end)| start >= m_start && end <= m_end)
}

pub(crate) fn ticks_to_us(ticks: i128, timescale: i128) -> Result<i64> {
    let scaled = ticks.checked_mul(1_000_000).ok_or(DemuxError::TimestampOutOfRange)?;
    let us_i128 = scaled.checked_div(timescale).ok_or(DemuxError::ZeroTimescale)?;
    let us = i64::try_from(us_i128).map_err(|_| DemuxError::TimestampOutOfRange)?;
    if us.unsigned_abs() > MAX_POSITION_US.unsigned_abs() {
        return Err(DemuxError::TimestampOutOfRange);
    }
    Ok(us)
}

pub(crate) fn only_once(seen: &mut bool) -> Result<()> {
    if std::mem::replace(seen, true) { Err(DemuxError::DuplicateBox) } else { Ok(()) }
}

fn is_container_box(kind: &[u8; 4]) -> bool {
    matches!(
        kind,
        b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" | b"edts" | b"dinf" | b"udta" | b"sinf" | b"schi" | b"tref"
    )
}
