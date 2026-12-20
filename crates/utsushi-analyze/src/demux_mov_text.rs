//! Lecture des échantillons de sous-titres MP4 (`tx3g`) - lot ST.8.
//!
//! Un fichier neuf, à côté du démultiplexeur vidéo : il réutilise ses primitives (boîtes, tables
//! d'échantillons validées) sans toucher à la lecture vidéo. Zéro `unsafe`, zéro dépendance, zéro panique ;
//! plafonds : 64 pistes, 50 000 échantillons, 64 Kio par échantillon, 8 Mio au total, aucune allocation
//! dictée par le fichier avant son contrôle. L'interprétation du texte (longueur sur 16 bits, `styl`) revient
//! à l'analyseur `tx3g` (ST.4) : ici les échantillons sortent bruts, minutés.
//!
//! Hors périmètre : sous-titres en images (`subp`), `clcp` (CEA-608, repéré et jamais lu), fichiers fragmentés.

#![deny(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects
)]

use std::io::{self, Read, Seek, SeekFrom};

use utsushi_ipc::Title;
use utsushi_ipc::limits::MAX_TRACKS;

use crate::demux_mov::{DemuxError, Parser, StscEntry, build_sample_index, only_once, ticks_to_us};
use crate::isobmff::{BoxHeader, Fields};
use crate::limits::{MAX_DEMUX_BOXES, MAX_TEXT_SAMPLE_BYTES, MAX_TEXT_SAMPLES, MAX_TEXT_TOTAL_BYTES};

type Result<T> = std::result::Result<T, DemuxError>;

/// Octets du nom du handler lus au plus (le reste est ignoré).
const HDLR_PREFIX_MAX: usize = 256;
/// Début du nom dans `hdlr` : version et drapeaux (4), pré-défini (4), type (4), réservé (12).
const HDLR_NAME_OFFSET: usize = 24;

/// Nature d'une piste de sous-titres MP4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextFormat {
    /// `tx3g` (`mov_text`) : lisible.
    Tx3g,
    /// Tout le reste (`clcp`, `wvtt`, `stpp`, `subp`, `text`...) : listé, jamais lu.
    Unsupported,
}

/// Une piste de sous-titres repérée dans `moov`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovTextTrack {
    /// Rang de la piste parmi toutes celles de `moov` (à repasser à [`read_text_samples`]).
    pub index: u32,
    pub format: TextFormat,
    /// ISO 639-2 en minuscules ; `None` si absente, indéterminée (`und`) ou invalide.
    pub language: Option<[u8; 3]>,
    /// Nom du handler assaini (faute de mieux dans un MP4).
    pub title: Title,
}

/// Un échantillon de texte minuté (microsecondes) ; `data` est l'échantillon brut, non interprété.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextSample {
    pub start_us: i64,
    pub end_us: i64,
    pub data: Vec<u8>,
}

struct TrackScan {
    handler: [u8; 4],
    language: Option<[u8; 3]>,
    title: Title,
    timescale: u32,
    stbl: Option<BoxHeader>,
}

impl TrackScan {
    fn is_text(&self) -> bool {
        matches!(&self.handler, b"sbtl" | b"subt" | b"text" | b"clcp")
    }

    fn format_of(&self, entry_type: &[u8; 4]) -> TextFormat {
        if entry_type == b"tx3g" && self.handler != *b"clcp" { TextFormat::Tx3g } else { TextFormat::Unsupported }
    }
}

struct StblScan {
    entry_type: [u8; 4],
    entry_count: u32,
    tables: Tables,
}

#[derive(Default)]
struct Tables {
    stts: Vec<(u32, u32)>,
    stsc: Vec<StscEntry>,
    stsz: Vec<u32>,
    chunk_offsets: Vec<u64>,
}

/// Liste les pistes de sous-titres d'un MP4 (lit `moov` seulement, jamais les échantillons).
pub fn list_text_tracks<R: Read + Seek>(reader: R) -> Result<Vec<MovTextTrack>> {
    let (mut parser, moov) = open(reader)?;
    let mut found = Vec::new();
    for_each_trak(&mut parser, &moov, |parser, index, trak| {
        let scan = parser.scan_trak(trak)?;
        if scan.is_text() {
            let stbl = scan.stbl.ok_or(DemuxError::IncompleteSampleTable)?;
            let stsd = parser.scan_stbl(&stbl, false)?;
            found.push(MovTextTrack {
                index,
                format: scan.format_of(&stsd.entry_type),
                language: scan.language,
                title: scan.title,
            });
        }
        Ok(true)
    })?;
    Ok(found)
}

/// Lit les échantillons de la piste `track_index` (rang donné par [`list_text_tracks`]) dans l'ordre du fichier.
/// Une piste absente, qui n'est pas du texte ou dont le format n'est pas pris en charge : `UnsupportedCodec`.
pub fn read_text_samples<R: Read + Seek>(reader: R, track_index: u32) -> Result<Vec<TextSample>> {
    let (mut parser, moov) = open(reader)?;
    let mut selected: Option<(u32, StblScan)> = None;
    for_each_trak(&mut parser, &moov, |parser, index, trak| {
        if index != track_index {
            return Ok(true);
        }
        let scan = parser.scan_trak(trak)?;
        if !scan.is_text() {
            return Err(DemuxError::UnsupportedCodec);
        }
        let stbl = scan.stbl.ok_or(DemuxError::IncompleteSampleTable)?;
        let stsd = parser.scan_stbl(&stbl, true)?;
        if scan.format_of(&stsd.entry_type) != TextFormat::Tx3g {
            return Err(DemuxError::UnsupportedCodec);
        }
        selected = Some((scan.timescale, stsd));
        Ok(false)
    })?;
    let (timescale, stsd) = selected.ok_or(DemuxError::UnsupportedCodec)?;
    parser.collect_samples(timescale, stsd.entry_count, &stsd.tables)
}

fn open<R: Read + Seek>(mut reader: R) -> Result<(Parser<R>, BoxHeader)> {
    let file_len = reader.seek(SeekFrom::End(0)).map_err(|e| DemuxError::Io(e.kind()))?;
    if file_len < 8 {
        return Err(DemuxError::Truncated);
    }
    let mut parser = Parser { reader, file_len, boxes: 0, mdat_ranges: Vec::new() };
    let moov = parser.locate_moov()?;
    parser.check_container_depth(&moov)?;
    Ok((parser, moov))
}

/// Parcourt les `trak` de `moov` (rang, plafond de pistes, refus des fichiers fragmentés) ; `visit` rend
/// `false` pour s'arrêter plus tôt.
fn for_each_trak<R: Read + Seek>(
    parser: &mut Parser<R>,
    moov: &BoxHeader,
    mut visit: impl FnMut(&mut Parser<R>, u32, &BoxHeader) -> Result<bool>,
) -> Result<()> {
    let mut pos = moov.payload_start;
    let mut index: u32 = 0;
    while let Some(child) = parser.next_box(&mut pos, moov.end)? {
        match &child.kind {
            b"mvex" => return Err(DemuxError::FragmentedMov),
            b"trak" => {
                if usize::try_from(index).map_or(true, |rank| rank >= usize::from(MAX_TRACKS)) {
                    return Err(DemuxError::TooManyTracks);
                }
                if !visit(parser, index, &child)? {
                    return Ok(());
                }
                index = index.saturating_add(1);
            }
            _ => {}
        }
    }
    Ok(())
}

impl<R: Read + Seek> Parser<R> {
    /// `mdia` d'une piste : horloge et langue (`mdhd`), nature et nom (`hdlr`), puis `stbl`.
    fn scan_trak(&mut self, trak: &BoxHeader) -> Result<TrackScan> {
        let mut seen_mdia = false;
        let mut mdia: Option<BoxHeader> = None;
        let mut pos = trak.payload_start;
        while let Some(child) = self.next_box(&mut pos, trak.end)? {
            if child.kind == *b"mdia" {
                only_once(&mut seen_mdia)?;
                mdia = Some(child);
            }
        }
        let mut scan = TrackScan { handler: [0; 4], language: None, title: Title::default(), timescale: 0, stbl: None };
        let Some(mdia) = mdia else { return Ok(scan) };
        let (mut seen_mdhd, mut seen_hdlr, mut seen_minf) = (false, false, false);
        let mut minf: Option<BoxHeader> = None;
        let mut pos = mdia.payload_start;
        while let Some(child) = self.next_box(&mut pos, mdia.end)? {
            match &child.kind {
                b"mdhd" => {
                    only_once(&mut seen_mdhd)?;
                    (scan.timescale, scan.language) = self.parse_mdhd_text(&child)?;
                }
                b"hdlr" => {
                    only_once(&mut seen_hdlr)?;
                    (scan.handler, scan.title) = self.parse_hdlr_text(&child)?;
                }
                b"minf" => {
                    only_once(&mut seen_minf)?;
                    minf = Some(child);
                }
                _ => {}
            }
        }
        if let Some(minf) = minf {
            let mut seen_stbl = false;
            let mut pos = minf.payload_start;
            while let Some(child) = self.next_box(&mut pos, minf.end)? {
                if child.kind == *b"stbl" {
                    only_once(&mut seen_stbl)?;
                    scan.stbl = Some(child);
                }
            }
        }
        Ok(scan)
    }

    fn parse_mdhd_text(&mut self, mdhd: &BoxHeader) -> Result<(u32, Option<[u8; 3]>)> {
        let raw = self.read_box_bytes(mdhd, 64, DemuxError::MoovTooLarge)?;
        let mut f = Fields(&raw);
        let version = f.u8().ok_or(DemuxError::BoxTooShort)?;
        f.skip(3).ok_or(DemuxError::BoxTooShort)?;
        let (before_timescale, duration_len) = match version {
            0 => (8, 4),
            1 => (16, 8),
            _ => return Err(DemuxError::NotIsoBmff),
        };
        f.skip(before_timescale).ok_or(DemuxError::BoxTooShort)?;
        let timescale = f.u32().ok_or(DemuxError::BoxTooShort)?;
        if timescale == 0 {
            return Err(DemuxError::ZeroTimescale);
        }
        f.skip(duration_len).ok_or(DemuxError::BoxTooShort)?;
        // La langue est une information : absente ou illisible, elle n'est jamais une raison de refuser.
        Ok((timescale, f.u16().and_then(language_of)))
    }

    fn parse_hdlr_text(&mut self, hdlr: &BoxHeader) -> Result<([u8; 4], Title)> {
        let prefix_end = hdlr.payload_start.saturating_add(u64::try_from(HDLR_PREFIX_MAX).unwrap_or(256));
        let clipped = BoxHeader { end: hdlr.end.min(prefix_end), ..*hdlr };
        let raw = self.read_box_bytes(&clipped, HDLR_PREFIX_MAX, DemuxError::MoovTooLarge)?;
        let mut f = Fields(&raw);
        f.skip(8).ok_or(DemuxError::BoxTooShort)?;
        let handler = f.take::<4>().ok_or(DemuxError::BoxTooShort)?;
        let name = raw.get(HDLR_NAME_OFFSET..).unwrap_or_default();
        let name = name.split(|b| *b == 0).next().unwrap_or_default();
        Ok((handler, Title::sanitized(&String::from_utf8_lossy(name))))
    }

    /// `stsd` (une seule fois, première description) et, si demandé, les tables d'échantillons du `stbl`.
    fn scan_stbl(&mut self, stbl: &BoxHeader, with_tables: bool) -> Result<StblScan> {
        let mut seen = [false; 5];
        let [seen_stsd, seen_stts, seen_stsc, seen_stsz, seen_chunks] = &mut seen;
        let mut stsd: Option<([u8; 4], u32)> = None;
        let mut tables = Tables::default();
        let mut pos = stbl.payload_start;
        while let Some(child) = self.next_box(&mut pos, stbl.end)? {
            match &child.kind {
                b"stsd" => {
                    only_once(seen_stsd)?;
                    stsd = Some(self.parse_stsd_text(&child)?);
                }
                b"stts" if with_tables => {
                    only_once(seen_stts)?;
                    tables.stts = self.parse_stts(&child)?;
                }
                b"stsc" if with_tables => {
                    only_once(seen_stsc)?;
                    tables.stsc = self.parse_stsc(&child)?;
                }
                b"stsz" if with_tables => {
                    only_once(seen_stsz)?;
                    tables.stsz = self.parse_stsz(&child)?;
                    check_sample_sizes(&tables.stsz)?;
                }
                b"stco" if with_tables => {
                    only_once(seen_chunks)?;
                    tables.chunk_offsets = self.parse_stco(&child)?;
                }
                b"co64" if with_tables => {
                    only_once(seen_chunks)?;
                    tables.chunk_offsets = self.parse_co64(&child)?;
                }
                _ => {}
            }
        }
        let (entry_type, entry_count) = stsd.ok_or(DemuxError::IncompleteSampleTable)?;
        Ok(StblScan { entry_type, entry_count, tables })
    }

    /// Type de la première description ; les suivantes sont seulement comptées (existence vérifiée).
    fn parse_stsd_text(&mut self, stsd: &BoxHeader) -> Result<([u8; 4], u32)> {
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
        let first = self.next_box(&mut pos, stsd.end)?.ok_or(DemuxError::BoxTooShort)?;
        for _ in 1..entry_count {
            self.next_box(&mut pos, stsd.end)?.ok_or(DemuxError::BoxTooShort)?;
        }
        Ok((first.kind, entry_count))
    }

    fn collect_samples(&mut self, timescale: u32, entry_count: u32, tables: &Tables) -> Result<Vec<TextSample>> {
        if tables.stsz.is_empty() {
            return Ok(Vec::new());
        }
        if tables.chunk_offsets.is_empty() || tables.stsc.is_empty() || tables.stts.is_empty() {
            return Err(DemuxError::IncompleteSampleTable);
        }
        let index = build_sample_index(
            &tables.stsz,
            &tables.stts,
            None,
            None,
            &tables.stsc,
            entry_count,
            &tables.chunk_offsets,
            timescale,
            0,
            self.file_len,
            &self.mdat_ranges,
        )?;
        let durations = tables
            .stts
            .iter()
            .flat_map(|&(count, delta)| std::iter::repeat_n(delta, usize::try_from(count).unwrap_or(0)));
        let mut samples = Vec::with_capacity(index.len());
        for (entry, delta) in index.iter().zip(durations) {
            let size = usize::try_from(entry.size).map_err(|_| DemuxError::PacketTooLarge)?;
            let duration_us = ticks_to_us(i128::from(delta), i128::from(timescale))?;
            let end_us = entry.pts_us.checked_add(duration_us).ok_or(DemuxError::TimestampOutOfRange)?;
            self.reader.seek(SeekFrom::Start(entry.offset)).map_err(|e| DemuxError::Io(e.kind()))?;
            let mut data = vec![0u8; size];
            self.reader.read_exact(&mut data).map_err(|e| match e.kind() {
                io::ErrorKind::UnexpectedEof => DemuxError::Truncated,
                kind => DemuxError::Io(kind),
            })?;
            samples.push(TextSample { start_us: entry.pts_us, end_us, data });
        }
        Ok(samples)
    }
}

/// Plafonds sur la table `stsz` avant tout autre travail : nombre d'échantillons, taille de chacun, total.
fn check_sample_sizes(stsz: &[u32]) -> Result<()> {
    if stsz.len() > MAX_TEXT_SAMPLES {
        return Err(DemuxError::IndexTooLarge);
    }
    let mut total: usize = 0;
    for &size in stsz {
        let size = usize::try_from(size).map_err(|_| DemuxError::PacketTooLarge)?;
        if size > MAX_TEXT_SAMPLE_BYTES {
            return Err(DemuxError::PacketTooLarge);
        }
        total = total.saturating_add(size);
    }
    if total > MAX_TEXT_TOTAL_BYTES {
        return Err(DemuxError::IndexTooLarge);
    }
    Ok(())
}

/// Langue de `mdhd` : ISO 639-2 sur trois fois cinq bits ; `und` et tout code invalide valent « absente ».
fn language_of(packed: u16) -> Option<[u8; 3]> {
    let letter = |shift: u32| u8::try_from((packed >> shift) & 0x1F).ok().and_then(|v| v.checked_add(0x60));
    let code = [letter(10)?, letter(5)?, letter(0)?];
    (code.iter().all(u8::is_ascii_lowercase) && code != *b"und").then_some(code)
}
