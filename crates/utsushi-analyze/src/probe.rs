//! Lecture bornée du conteneur MP4. Chaque lecture a une taille connue à la compilation (tableau
//! `[u8; N]` sur la pile) : rien n'est alloué d'après le fichier. Les boîtes inconnues sont sautées
//! d'après leur taille, jamais ouvertes ; on ne descend que dans le chemin `moov/trak/mdia/minf/stbl/stsd`.
//!
//! Les lints ci-dessous interdisent les écritures qui peuvent paniquer (indexation, `unwrap`,
//! arithmétique non contrôlée) : les entiers du fichier sont combinés avec `checked_*` ou `saturating_*`.

#![deny(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects
)]

use std::io::{Read, Seek, SeekFrom};

use utsushi_ipc::limits::{MAX_DIMENSION, MAX_DURATION_MS, MAX_TRACKS};
use utsushi_ipc::{Codec, Message, ProbeInfo};

use crate::error::ProbeError;
use crate::limits::{MAX_BOXES, MAX_BYTES_READ, MAX_MOOV_SIZE};

type Result<T> = std::result::Result<T, ProbeError>;

/// Signature d'en-tête EBML : Matroska et WebM (C11 : refus distinct d'un MP4 abîmé).
const EBML_MAGIC: [u8; 4] = [0x1A, 0x45, 0xDF, 0xA3];

/// Sonde le fichier lu par `reader` (une poignée de fichier en lecture seule, ou tout `Read + Seek`).
/// La taille du fichier est celle de la fin du flux, lue une seule fois.
pub fn probe<R: Read + Seek>(mut reader: R) -> Result<ProbeInfo> {
    let len = reader.seek(SeekFrom::End(0)).map_err(|e| ProbeError::Io(e.kind()))?;
    Prober { reader, len, bytes_read: 0, boxes: 0 }.run()
}

/// Message de réponse du processus d'analyse : `Probe` si la sonde a réussi, sinon `Error` avec un
/// code seul (jamais de texte ni de chemin).
pub fn reply(result: Result<ProbeInfo>) -> Message {
    match result {
        Ok(info) => Message::Probe(info),
        Err(error) => Message::Error { code: error.code() },
    }
}

/// En-tête d'une boîte déjà validé : `payload_start <= end <= fin du parent`.
struct BoxHeader {
    kind: [u8; 4],
    payload_start: u64,
    end: u64,
}

impl BoxHeader {
    fn payload_len(&self) -> u64 {
        self.end.saturating_sub(self.payload_start)
    }
}

/// Champs d'un tableau d'octets déjà lu, consommés de gauche à droite (entiers grands-boutiens).
struct Fields<'a>(&'a [u8]);

impl Fields<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N]> {
        let (head, rest) = self.0.split_first_chunk::<N>().ok_or(ProbeError::BoxTooShort)?;
        self.0 = rest;
        Ok(*head)
    }

    fn skip(&mut self, count: usize) -> Result<()> {
        let (_, rest) = self.0.split_at_checked(count).ok_or(ProbeError::BoxTooShort)?;
        self.0 = rest;
        Ok(())
    }

    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.take()?))
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take()?))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.take()?))
    }
}

/// Description d'image lue dans `stsd` (première entrée seulement).
struct SampleEntry {
    codec: Codec,
    width: u16,
    height: u16,
}

struct VideoTrack {
    sample: SampleEntry,
}

struct Prober<R> {
    reader: R,
    len: u64,
    bytes_read: u64,
    boxes: u32,
}

impl<R: Read + Seek> Prober<R> {
    /// Lit exactement `N` octets à `offset`, dans la limite du fichier et du budget de lecture.
    fn read_at<const N: usize>(&mut self, offset: u64) -> Result<[u8; N]> {
        let count = u64::try_from(N).map_err(|_| ProbeError::ReadBudgetExceeded)?;
        let end = offset.checked_add(count).ok_or(ProbeError::Truncated)?;
        if end > self.len {
            return Err(ProbeError::Truncated);
        }
        self.bytes_read = self.bytes_read.saturating_add(count);
        if self.bytes_read > MAX_BYTES_READ {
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

    /// Lit `N` octets de la charge de `header`, `skip` octets après son début ; refuse de sortir de la boîte.
    fn payload<const N: usize>(&mut self, header: &BoxHeader, skip: u64) -> Result<[u8; N]> {
        let count = u64::try_from(N).map_err(|_| ProbeError::BoxTooShort)?;
        let needed = skip.checked_add(count).ok_or(ProbeError::BoxTooShort)?;
        if needed > header.payload_len() {
            return Err(ProbeError::BoxTooShort);
        }
        let offset = header.payload_start.checked_add(skip).ok_or(ProbeError::BoxTooShort)?;
        self.read_at(offset)
    }

    /// Lit l'en-tête de la boîte à `*pos` dans un parent qui finit à `end`, puis place `*pos` après la boîte.
    /// `None` quand le parent est épuisé.
    fn next_box(&mut self, pos: &mut u64, end: u64) -> Result<Option<BoxHeader>> {
        if *pos >= end {
            return Ok(None);
        }
        self.boxes = self.boxes.saturating_add(1);
        if self.boxes > MAX_BOXES {
            return Err(ProbeError::TooManyBoxes);
        }
        let remaining = end.saturating_sub(*pos);
        if remaining < 8 {
            return Err(ProbeError::Truncated);
        }
        let mut head = Fields(&self.read_at::<8>(*pos)?);
        let size32 = head.u32()?;
        let kind = head.take::<4>()?;
        let (header_len, size) = match size32 {
            0 => (8, remaining),
            1 => {
                if remaining < 16 {
                    return Err(ProbeError::Truncated);
                }
                let offset = pos.checked_add(8).ok_or(ProbeError::BoxOverflow)?;
                (16, u64::from_be_bytes(self.read_at::<8>(offset)?))
            }
            n => (8, u64::from(n)),
        };
        if size < header_len {
            return Err(ProbeError::InvalidBoxSize);
        }
        if size > remaining {
            return Err(ProbeError::BoxOverflow);
        }
        let box_end = pos.checked_add(size).ok_or(ProbeError::BoxOverflow)?;
        let payload_start = pos.checked_add(header_len).ok_or(ProbeError::BoxOverflow)?;
        *pos = box_end;
        Ok(Some(BoxHeader { kind, payload_start, end: box_end }))
    }

    fn run(mut self) -> Result<ProbeInfo> {
        let first = self.read_at::<8>(0)?;
        if first.first_chunk::<4>() == Some(&EBML_MAGIC) {
            return Err(ProbeError::UnsupportedContainer);
        }
        let mut fields = Fields(&first);
        fields.skip(4)?;
        if fields.take::<4>()? != *b"ftyp" {
            return Err(ProbeError::NotMp4);
        }
        let mut pos = 0;
        while let Some(header) = self.next_box(&mut pos, self.len)? {
            if header.kind == *b"moov" {
                return self.parse_moov(&header);
            }
        }
        Err(ProbeError::MissingMoov)
    }

    fn parse_moov(&mut self, moov: &BoxHeader) -> Result<ProbeInfo> {
        if moov.end.saturating_sub(moov.payload_start) > MAX_MOOV_SIZE {
            return Err(ProbeError::MoovTooLarge);
        }
        let mut duration_ms = None;
        let mut seen_mvhd = false;
        let mut video = None;
        let mut tracks: u8 = 0;
        let mut pos = moov.payload_start;
        while let Some(child) = self.next_box(&mut pos, moov.end)? {
            match &child.kind {
                b"mvhd" => {
                    only_once(&mut seen_mvhd)?;
                    duration_ms = Some(self.parse_mvhd(&child)?);
                }
                b"trak" => {
                    tracks = tracks.checked_add(1).filter(|n| *n <= MAX_TRACKS).ok_or(ProbeError::TooManyTracks)?;
                    if video.is_none() {
                        video = self.parse_trak(&child)?;
                    }
                }
                _ => {}
            }
        }
        let duration_ms = duration_ms.ok_or(ProbeError::MissingMvhd)?;
        let (width, height, codec) = match video {
            Some(VideoTrack { sample }) => (u32::from(sample.width), u32::from(sample.height), sample.codec),
            None => (0, 0, Codec::Unknown),
        };
        if width > MAX_DIMENSION || height > MAX_DIMENSION {
            return Err(ProbeError::DimensionOutOfRange);
        }
        if (width == 0) != (height == 0) {
            return Err(ProbeError::InvalidDimensions);
        }
        let info = ProbeInfo { duration_ms, width, height, codec, tracks };
        // Ceinture et bretelles : la sonde ne sort jamais un résultat que le principal refuserait (C19).
        debug_assert!(Message::Probe(info.clone()).validate().is_ok());
        Ok(info)
    }

    /// Durée du film en millisecondes, d'après `mvhd` version 0 ou 1. Une durée toute à 1 (0xFFFFFFFF en v0,
    /// 0xFFFFFFFFFFFFFFFF en v1) veut dire « inconnue » (ISO 14496-12) : elle donne 0, jamais une fausse durée.
    fn parse_mvhd(&mut self, mvhd: &BoxHeader) -> Result<u64> {
        let [version] = self.payload::<1>(mvhd, 0)?;
        let (timescale, duration) = match version {
            0 => {
                let raw = self.payload::<16>(mvhd, 4)?;
                let mut f = Fields(&raw);
                f.skip(8)?;
                (f.u32()?, Some(f.u32()?).filter(|d| *d != u32::MAX).map(u64::from))
            }
            1 => {
                let raw = self.payload::<28>(mvhd, 4)?;
                let mut f = Fields(&raw);
                f.skip(16)?;
                (f.u32()?, Some(f.u64()?).filter(|d| *d != u64::MAX))
            }
            _ => return Err(ProbeError::UnsupportedMvhdVersion),
        };
        if timescale == 0 {
            return Err(ProbeError::ZeroTimescale);
        }
        let Some(duration) = duration else {
            return Ok(0);
        };
        let millis = u128::from(duration)
            .checked_mul(1000)
            .and_then(|scaled| scaled.checked_div(u128::from(timescale)))
            .and_then(|ms| u64::try_from(ms).ok())
            .filter(|ms| *ms <= MAX_DURATION_MS)
            .ok_or(ProbeError::DurationOutOfRange)?;
        Ok(millis)
    }

    /// `Some` si la piste est une piste vidéo (handler `vide`) ; une piste vidéo sans description d'image est abîmée.
    fn parse_trak(&mut self, trak: &BoxHeader) -> Result<Option<VideoTrack>> {
        let mut video = None;
        let mut seen_mdia = false;
        let mut pos = trak.payload_start;
        while let Some(child) = self.next_box(&mut pos, trak.end)? {
            if child.kind == *b"mdia" {
                only_once(&mut seen_mdia)?;
                video = self.parse_mdia(&child)?;
            }
        }
        Ok(video)
    }

    fn parse_mdia(&mut self, mdia: &BoxHeader) -> Result<Option<VideoTrack>> {
        let mut handler = None;
        let mut sample = None;
        let mut seen_minf = false;
        let mut pos = mdia.payload_start;
        while let Some(child) = self.next_box(&mut pos, mdia.end)? {
            match &child.kind {
                b"hdlr" => {
                    if handler.is_some() {
                        return Err(ProbeError::DuplicateBox);
                    }
                    let raw = self.payload::<12>(&child, 0)?;
                    let mut f = Fields(&raw);
                    f.skip(8)?;
                    handler = Some(f.take::<4>()?);
                }
                b"minf" => {
                    only_once(&mut seen_minf)?;
                    sample = self.parse_minf(&child)?;
                }
                _ => {}
            }
        }
        if handler != Some(*b"vide") {
            return Ok(None);
        }
        sample.map(|sample| Some(VideoTrack { sample })).ok_or(ProbeError::MissingSampleEntry)
    }

    fn parse_minf(&mut self, minf: &BoxHeader) -> Result<Option<SampleEntry>> {
        let mut sample = None;
        let mut seen_stbl = false;
        let mut pos = minf.payload_start;
        while let Some(child) = self.next_box(&mut pos, minf.end)? {
            if child.kind == *b"stbl" {
                only_once(&mut seen_stbl)?;
                sample = self.parse_stbl(&child)?;
            }
        }
        Ok(sample)
    }

    fn parse_stbl(&mut self, stbl: &BoxHeader) -> Result<Option<SampleEntry>> {
        let mut sample = None;
        let mut seen_stsd = false;
        let mut pos = stbl.payload_start;
        while let Some(child) = self.next_box(&mut pos, stbl.end)? {
            if child.kind == *b"stsd" {
                only_once(&mut seen_stsd)?;
                sample = self.parse_stsd(&child)?;
            }
        }
        Ok(sample)
    }

    /// Première entrée de `stsd` : version et drapeaux, nombre d'entrées, puis l'entrée visuelle
    /// (taille, type, 24 octets réservés, largeur, hauteur). Le nombre d'entrées n'est jamais parcouru.
    /// `None` quand l'entrée est absente ou trop courte : l'appelant décide si c'est une erreur.
    fn parse_stsd(&mut self, stsd: &BoxHeader) -> Result<Option<SampleEntry>> {
        const ENTRY_HEADER: u64 = 8;
        const VISUAL_ENTRY: u32 = 36;
        let Ok(raw) = self.payload::<44>(stsd, 0) else {
            return Ok(None);
        };
        let mut f = Fields(&raw);
        f.skip(4)?;
        let count = f.u32()?;
        let entry_size = f.u32()?;
        let fourcc = f.take::<4>()?;
        f.skip(24)?;
        let width = f.u16()?;
        let height = f.u16()?;
        let fits = u64::from(entry_size) <= stsd.payload_len().saturating_sub(ENTRY_HEADER);
        if count == 0 || entry_size < VISUAL_ENTRY || !fits {
            return Ok(None);
        }
        Ok(Some(SampleEntry { codec: codec_of(&fourcc), width, height }))
    }
}

/// Marque une boîte à occurrence unique comme vue ; la seconde occurrence est refusée.
fn only_once(seen: &mut bool) -> Result<()> {
    if std::mem::replace(seen, true) { Err(ProbeError::DuplicateBox) } else { Ok(()) }
}

fn codec_of(fourcc: &[u8; 4]) -> Codec {
    match fourcc {
        b"avc1" | b"avc3" => Codec::H264,
        b"hvc1" | b"hev1" => Codec::Hevc,
        b"av01" => Codec::Av1,
        b"vp09" => Codec::Vp9,
        _ => Codec::Unknown,
    }
}
