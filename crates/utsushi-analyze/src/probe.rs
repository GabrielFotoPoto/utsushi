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

use utsushi_ipc::limits::{MAX_CHAPTERS, MAX_DIMENSION, MAX_DURATION_MS, MAX_TITLE_LEN, MAX_TRACKS};
use utsushi_ipc::{
    ChapterInfo, Codec, Message, PixelFormat, ProbeInfo, Rotation, Sar, Title, TrackInfo, TrackKind, VideoInfo,
};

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
#[derive(Clone, Copy)]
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

    fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_be_bytes(self.take()?))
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
    sar: Option<Sar>,
}

struct VideoTrack {
    sample: SampleEntry,
    rotation: Rotation,
}

/// Ce que la sonde retient d'une piste : sa description, et la vidéo si c'est la première piste vidéo.
struct ParsedTrack {
    info: TrackInfo,
    video: Option<VideoTrack>,
}

/// `mdia` : nature (handler), langue, nom du handler et description d'image.
struct Media {
    kind: TrackKind,
    language: Option<[u8; 3]>,
    title: Title,
    sample: Option<SampleEntry>,
}

/// Le handler `hdlr` porte un nom lisible après 24 octets de champs fixes (version, drapeaux, type, réservé).
const HDLR_NAME_OFFSET: u64 = 24;

/// Octets lus pour un texte du fichier : assez pour 64 octets de titre assaini même si le fichier en met davantage
/// (les caractères retirés ne comptent pas), sans jamais dépendre de la taille annoncée.
const TEXT_READ_LEN: usize = MAX_TITLE_LEN * 4;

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

    /// Lit au plus `N` octets de la charge de `header`, `skip` octets après son début, sans jamais sortir de la
    /// boîte : retourne le tampon et le nombre d'octets lus (la borne `N` est une constante, pas le fichier).
    fn payload_prefix<const N: usize>(&mut self, header: &BoxHeader, skip: u64, want: u64) -> Result<([u8; N], usize)> {
        let available = header.payload_len().saturating_sub(skip);
        let count = usize::try_from(want.min(available)).unwrap_or(N).min(N);
        let mut buf = [0u8; N];
        if count == 0 {
            return Ok((buf, 0));
        }
        let offset = header.payload_start.checked_add(skip).ok_or(ProbeError::BoxTooShort)?;
        let end = offset.checked_add(count as u64).ok_or(ProbeError::Truncated)?;
        if end > self.len {
            return Err(ProbeError::Truncated);
        }
        self.bytes_read = self.bytes_read.saturating_add(count as u64);
        if self.bytes_read > MAX_BYTES_READ {
            return Err(ProbeError::ReadBudgetExceeded);
        }
        self.reader.seek(SeekFrom::Start(offset)).map_err(|e| ProbeError::Io(e.kind()))?;
        let target = buf.get_mut(..count).ok_or(ProbeError::BoxTooShort)?;
        self.reader.read_exact(target).map_err(|e| match e.kind() {
            std::io::ErrorKind::UnexpectedEof => ProbeError::Truncated,
            kind => ProbeError::Io(kind),
        })?;
        Ok((buf, count))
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
        let mut tracks = Vec::new();
        let mut chapters = None;
        let mut pos = moov.payload_start;
        while let Some(child) = self.next_box(&mut pos, moov.end)? {
            match &child.kind {
                b"mvhd" => {
                    only_once(&mut seen_mvhd)?;
                    duration_ms = Some(self.parse_mvhd(&child)?);
                }
                b"trak" => {
                    if tracks.len() >= usize::from(MAX_TRACKS) {
                        return Err(ProbeError::TooManyTracks);
                    }
                    let track = self.parse_trak(&child, video.is_none())?;
                    tracks.push(track.info);
                    video = video.or(track.video);
                }
                // Les chapitres de la première `udta` qui en porte ; les suivantes sont ignorées.
                b"udta" if chapters.is_none() => chapters = self.parse_udta(&child)?,
                _ => {}
            }
        }
        let duration_ms = duration_ms.ok_or(ProbeError::MissingMvhd)?;
        let video = match video {
            Some(VideoTrack { sample, rotation }) => {
                let (width, height) = (u32::from(sample.width), u32::from(sample.height));
                if width > MAX_DIMENSION || height > MAX_DIMENSION {
                    return Err(ProbeError::DimensionOutOfRange);
                }
                if (width == 0) != (height == 0) {
                    return Err(ProbeError::InvalidDimensions);
                }
                // Une piste vidéo sans surface (0 x 0) n'est pas une vidéo à lire.
                (width != 0).then_some(VideoInfo {
                    width,
                    height,
                    codec: sample.codec,
                    pixel_format: PixelFormat::Unknown,
                    sar: sample.sar,
                    rotation,
                })
            }
            None => None,
        };
        let info = ProbeInfo { duration_ms, video, tracks, chapters: chapters.unwrap_or_default() };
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

    /// Décrit une piste. `want_video` : la description d'image et la rotation ne sont lues que pour la première piste
    /// vidéo ; une piste vidéo sans description d'image est abîmée.
    fn parse_trak(&mut self, trak: &BoxHeader, want_video: bool) -> Result<ParsedTrack> {
        let mut media = None;
        let mut tkhd = None;
        let mut seen_mdia = false;
        let mut pos = trak.payload_start;
        while let Some(child) = self.next_box(&mut pos, trak.end)? {
            match &child.kind {
                b"tkhd" if tkhd.is_none() => tkhd = Some(child),
                b"mdia" => {
                    only_once(&mut seen_mdia)?;
                    media = Some(self.parse_mdia(&child)?);
                }
                _ => {}
            }
        }
        let Some(media) = media else {
            let info = TrackInfo { kind: TrackKind::Other, language: None, title: Title::default() };
            return Ok(ParsedTrack { info, video: None });
        };
        let info = TrackInfo { kind: media.kind, language: media.language, title: media.title };
        if media.kind != TrackKind::Video || !want_video {
            return Ok(ParsedTrack { info, video: None });
        }
        let sample = media.sample.ok_or(ProbeError::MissingSampleEntry)?;
        let rotation = match tkhd {
            Some(tkhd) => self.parse_tkhd(&tkhd)?,
            None => Rotation::Deg0,
        };
        Ok(ParsedTrack { info, video: Some(VideoTrack { sample, rotation }) })
    }

    fn parse_mdia(&mut self, mdia: &BoxHeader) -> Result<Media> {
        let mut handler = None;
        let mut language = None;
        let mut seen_mdhd = false;
        let mut title = Title::default();
        let mut sample = None;
        let mut seen_minf = false;
        let mut pos = mdia.payload_start;
        while let Some(child) = self.next_box(&mut pos, mdia.end)? {
            match &child.kind {
                b"mdhd" if !seen_mdhd => {
                    seen_mdhd = true;
                    language = self.parse_mdhd(&child)?;
                }
                b"hdlr" => {
                    if handler.is_some() {
                        return Err(ProbeError::DuplicateBox);
                    }
                    let raw = self.payload::<12>(&child, 0)?;
                    let mut f = Fields(&raw);
                    f.skip(8)?;
                    handler = Some(f.take::<4>()?);
                    title = self.parse_handler_name(&child)?;
                }
                b"minf" => {
                    only_once(&mut seen_minf)?;
                    sample = self.parse_minf(&child)?;
                }
                _ => {}
            }
        }
        Ok(Media { kind: track_kind(handler), language, title, sample })
    }

    /// Nom du handler : texte C (terminé par un octet nul) venu du fichier, assaini (UTF-8 remplacé si invalide,
    /// caractères de contrôle et de sens d'écriture retirés, 64 octets au plus). Ce n'est pas un titre choisi
    /// par l'auteur mais, faute de mieux dans un MP4, le seul nom que porte une piste.
    fn parse_handler_name(&mut self, hdlr: &BoxHeader) -> Result<Title> {
        let (raw, count) = self.payload_prefix::<TEXT_READ_LEN>(hdlr, HDLR_NAME_OFFSET, u64::MAX)?;
        Ok(sanitized_text(raw.get(..count).unwrap_or_default()))
    }

    /// Langue de `mdhd` (ISO 639-2 sur trois fois cinq bits). `None` si elle est absente, indéterminée (`und`) ou
    /// invalide : la langue est une information, jamais une raison de refuser le fichier.
    fn parse_mdhd(&mut self, mdhd: &BoxHeader) -> Result<Option<[u8; 3]>> {
        let Some([version]) = lenient(self.payload::<1>(mdhd, 0))? else { return Ok(None) };
        let offset = if version == 1 { 32 } else { 20 };
        let Some(raw) = lenient(self.payload::<2>(mdhd, offset))? else { return Ok(None) };
        let packed = u16::from_be_bytes(raw);
        let letter = |shift: u32| u8::try_from((packed >> shift) & 0x1F).ok().and_then(|v| v.checked_add(0x60));
        let (Some(a), Some(b), Some(c)) = (letter(10), letter(5), letter(0)) else { return Ok(None) };
        let code = [a, b, c];
        let valid = code.iter().all(u8::is_ascii_lowercase) && code != *b"und";
        Ok(valid.then_some(code))
    }

    /// Rotation d'affichage d'après la matrice de `tkhd` (ISO 14496-12). Seuls les quarts de tour exacts sont
    /// reconnus ; tout le reste (identité, miroir, cisaillement) donne `Deg0`. Une matrice absente ou trop courte
    /// aussi : l'orientation est une information, jamais une raison de refuser le fichier.
    fn parse_tkhd(&mut self, tkhd: &BoxHeader) -> Result<Rotation> {
        let Some([version]) = lenient(self.payload::<1>(tkhd, 0))? else { return Ok(Rotation::Deg0) };
        let offset = match version {
            0 => 40,
            1 => 52,
            _ => return Ok(Rotation::Deg0),
        };
        // a, b, u, c, d : u est ignoré.
        let Some(raw) = lenient(self.payload::<20>(tkhd, offset))? else { return Ok(Rotation::Deg0) };
        let mut f = Fields(&raw);
        let (a, b) = (f.i32()?, f.i32()?);
        f.skip(4)?;
        let (c, d) = (f.i32()?, f.i32()?);
        Ok(rotation_of(a, b, c, d))
    }

    /// Chapitres de la boîte `chpl` (convention Nero, écrite par ffmpeg et mp4box) d'une `udta`.
    fn parse_udta(&mut self, udta: &BoxHeader) -> Result<Option<Vec<ChapterInfo>>> {
        let mut pos = udta.payload_start;
        while let Some(child) = self.next_box(&mut pos, udta.end)? {
            if child.kind == *b"chpl" {
                // Une boîte trop courte pour son en-tête n'a aucun chapitre exploitable : ce n'est pas une erreur.
                return match self.parse_chpl(&child) {
                    Err(ProbeError::BoxTooShort) => Ok(Some(Vec::new())),
                    other => other.map(Some),
                };
            }
        }
        Ok(None)
    }

    /// Au plus `MAX_CHAPTERS` chapitres, dans l'ordre du temps. Une liste trop longue est tronquée, une liste coupée
    /// (boîte plus courte que son compte) garde ce qui a été lu : les chapitres sont une information.
    fn parse_chpl(&mut self, chpl: &BoxHeader) -> Result<Vec<ChapterInfo>> {
        const UNITS_PER_MS: u64 = 10_000; // temps en dixièmes de microseconde
        let [version] = self.payload::<1>(chpl, 0)?;
        // Version 0 : 4 octets (version et drapeaux) ; version 1 : 4 octets réservés de plus.
        let mut offset: u64 = if version == 1 { 8 } else { 4 };
        let [count] = self.payload::<1>(chpl, offset)?;
        offset = offset.saturating_add(1);
        let mut chapters = Vec::new();
        for _ in 0..usize::from(count).min(MAX_CHAPTERS) {
            let head = match self.payload::<9>(chpl, offset) {
                Ok(head) => head,
                Err(ProbeError::BoxTooShort) => break,
                Err(error) => return Err(error),
            };
            let mut f = Fields(&head);
            let start = f.u64()?;
            let [len] = f.take::<1>()?;
            offset = offset.saturating_add(9);
            let (raw, got) = self.payload_prefix::<TEXT_READ_LEN>(chpl, offset, u64::from(len))?;
            offset = offset.saturating_add(u64::from(len));
            let start_ms = start.checked_div(UNITS_PER_MS).unwrap_or(0);
            if start_ms <= MAX_DURATION_MS {
                chapters.push(ChapterInfo { start_ms, title: sanitized_text(raw.get(..got).unwrap_or_default()) });
            }
        }
        chapters.sort_by_key(|chapter| chapter.start_ms);
        Ok(chapters)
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
    /// (taille, type, 24 octets réservés, largeur, hauteur) et ses boîtes enfants (SAR dans `pasp`). Le nombre
    /// d'entrées n'est jamais parcouru. `None` quand l'entrée est absente ou trop courte : l'appelant décide si
    /// c'est une erreur.
    fn parse_stsd(&mut self, stsd: &BoxHeader) -> Result<Option<SampleEntry>> {
        const ENTRY_HEADER: u64 = 8;
        const VISUAL_ENTRY: u32 = 36;
        // En-tête de l'entrée (8 octets) puis les 78 octets des champs visuels : les boîtes enfants suivent.
        const VISUAL_FIELDS_END: u64 = 86;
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
        let entry_start = stsd.payload_start.checked_add(ENTRY_HEADER).ok_or(ProbeError::BoxOverflow)?;
        let entry_end = entry_start.checked_add(u64::from(entry_size)).ok_or(ProbeError::BoxOverflow)?;
        let sar = self.find_sar(entry_start.saturating_add(VISUAL_FIELDS_END), entry_end)?;
        Ok(Some(SampleEntry { codec: codec_of(&fourcc), width, height, sar }))
    }

    /// Cherche `pasp` parmi les boîtes enfants de l'entrée (de `from` à `end`) : espacement horizontal et vertical.
    fn find_sar(&mut self, from: u64, end: u64) -> Result<Option<Sar>> {
        let mut pos = from;
        while let Some(child) = self.next_box(&mut pos, end)? {
            if child.kind == *b"pasp" {
                let raw = self.payload::<8>(&child, 0)?;
                let mut f = Fields(&raw);
                return Ok(Sar::from_ratio(f.u32()?, f.u32()?));
            }
        }
        Ok(None)
    }
}

/// Une information facultative (langue, rotation) dont la boîte est trop courte est absente, pas une erreur ;
/// toute autre erreur (entrée-sortie, fichier tronqué, budget) reste une erreur.
fn lenient<T>(read: Result<T>) -> Result<Option<T>> {
    match read {
        Ok(value) => Ok(Some(value)),
        Err(ProbeError::BoxTooShort) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Texte d'un fichier : jusqu'au premier octet nul, UTF-8 (remplacé si invalide), assaini selon la règle du contrat.
fn sanitized_text(bytes: &[u8]) -> Title {
    let text = bytes.split(|b| *b == 0).next().unwrap_or_default();
    Title::sanitized(&String::from_utf8_lossy(text))
}

fn track_kind(handler: Option<[u8; 4]>) -> TrackKind {
    match handler.as_ref() {
        Some(b"vide") => TrackKind::Video,
        Some(b"soun") => TrackKind::Audio,
        Some(b"sbtl" | b"subt" | b"text" | b"clcp") => TrackKind::Subtitle,
        _ => TrackKind::Other,
    }
}

/// Matrice 2 x 2 (a, b, c, d en 16.16) d'un quart de tour dans le sens horaire : (0, 1, -1, 0), un demi-tour :
/// (-1, 0, 0, -1), trois quarts : (0, -1, 1, 0). Convention des matrices de `tkhd` de QuickTime et d'ISO 14496-12.
fn rotation_of(a: i32, b: i32, c: i32, d: i32) -> Rotation {
    const ONE: i32 = 0x1_0000;
    const MINUS_ONE: i32 = -0x1_0000;
    match (a, b, c, d) {
        (0, ONE, MINUS_ONE, 0) => Rotation::Deg90,
        (MINUS_ONE, 0, 0, MINUS_ONE) => Rotation::Deg180,
        (0, MINUS_ONE, ONE, 0) => Rotation::Deg270,
        _ => Rotation::Deg0,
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
