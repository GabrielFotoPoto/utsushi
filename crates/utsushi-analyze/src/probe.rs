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

use std::cell::Cell;
use std::io::{Read, Seek, SeekFrom};

use utsushi_ipc::limits::{
    MAX_AUDIO_CHANNELS, MAX_AUDIO_SAMPLE_RATE, MAX_CHAPTERS, MAX_DIMENSION, MAX_DURATION_MS, MAX_TITLE_LEN, MAX_TRACKS,
    MIN_AUDIO_SAMPLE_RATE,
};
use utsushi_ipc::{
    ChapterInfo, Codec, Container, Message, PixelFormat, ProbeInfo, Rotation, Sar, Title, TrackInfo, TrackKind,
    VideoInfo, forget_duplicate_track_ids,
};

use crate::demux::DemuxError as MkvDemuxError;
use crate::demux::mkv::MkvDemuxer;
use utsushi_ipc::h264::PrefixError;

use crate::error::ProbeError;
use crate::isobmff::{BoxHeader, HeaderError, codec_of, decode_box_header};
use crate::limits::{
    MAX_BOXES, MAX_BYTES_READ, MAX_DEMUX_OPEN_ELEMENTS, MAX_EBML_DEPTH, MAX_EBML_ELEMENT_SIZE, MAX_EBML_ELEMENTS,
    MAX_EBML_HEADER_SIZE, MAX_INDEX_BYTES, MAX_INDEX_ENTRIES, MAX_MOOV_SIZE, MAX_TOP_LEVEL_HEADER_BYTES,
};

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

/// Champs d'un tableau d'octets déjà lu, consommés de gauche à droite (entiers grands-boutiens).
struct Fields<'a>(crate::isobmff::Fields<'a>);

impl<'a> Fields<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self(crate::isobmff::Fields(bytes))
    }

    fn take<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.0.take().ok_or(ProbeError::BoxTooShort)
    }

    fn skip(&mut self, count: usize) -> Result<()> {
        self.0.skip(count).ok_or(ProbeError::BoxTooShort)
    }

    fn u16(&mut self) -> Result<u16> {
        self.0.u16().ok_or(ProbeError::BoxTooShort)
    }

    fn i32(&mut self) -> Result<i32> {
        self.0.i32().ok_or(ProbeError::BoxTooShort)
    }

    fn u32(&mut self) -> Result<u32> {
        self.0.u32().ok_or(ProbeError::BoxTooShort)
    }

    fn u64(&mut self) -> Result<u64> {
        self.0.u64().ok_or(ProbeError::BoxTooShort)
    }
}

/// Description d'image lue dans `stsd` (première entrée seulement).
struct SampleEntry {
    codec: Codec,
    width: u16,
    height: u16,
    sar: Option<Sar>,
    pixel_format: PixelFormat,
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
    audio: Option<AudioEntry>,
    subtitle_codec: Codec,
}

/// Ce que la sonde retient d'une entrée audio de `stsd` : codec, canaux et fréquence (`0` : inconnu).
struct AudioEntry {
    codec: Codec,
    channels: u8,
    sample_rate: u32,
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
        let head8 = self.read_at::<8>(*pos)?;
        let header = decode_box_header(
            *pos,
            end,
            head8,
            |offset| self.read_at::<8>(offset),
            |err| match err {
                HeaderError::Truncated => ProbeError::Truncated,
                HeaderError::InvalidBoxSize => ProbeError::InvalidBoxSize,
                HeaderError::BoxOverflow => ProbeError::BoxOverflow,
            },
        )?;
        *pos = header.end;
        Ok(Some(header))
    }

    fn run(mut self) -> Result<ProbeInfo> {
        if self.len < 4 {
            return Err(ProbeError::Truncated);
        }
        let head4 = self.read_at::<4>(0)?;
        if head4 == EBML_MAGIC {
            return self.probe_ebml();
        }
        if head4 == *b"OggS" {
            return self.probe_ogg();
        }
        if head4 == *b"RIFF" {
            return self.probe_riff();
        }
        if head4 == *b"fLaC" {
            return self.probe_flac();
        }
        if head4.first_chunk::<3>() == Some(b"ID3") {
            return self.probe_id3();
        }
        if is_mp3_frame_header(head4) {
            return Ok(container_only(Container::Mp3));
        }
        if self.len < 8 {
            return Err(ProbeError::Truncated);
        }
        let first = self.read_at::<8>(0)?;
        let mut fields = Fields::new(&first);
        fields.skip(4)?;
        if fields.take::<4>()? == *b"ftyp" {
            return self.probe_isobmff();
        }
        if let Some(info) = self.probe_mpeg_ts(head4)? {
            return Ok(info);
        }
        Err(ProbeError::NotMp4)
    }

    fn probe_isobmff(&mut self) -> Result<ProbeInfo> {
        let mut container = Container::Mp4;
        let mut pos = 0;
        let mut seen_ftyp = false;
        while let Some(header) = self.next_box(&mut pos, self.len)? {
            if !seen_ftyp && header.kind == *b"ftyp" {
                seen_ftyp = true;
                if header.payload_len() >= 4 {
                    let brand = self.payload::<4>(&header, 0)?;
                    if brand == *b"qt  " {
                        container = Container::Mov;
                    }
                }
            } else if header.kind == *b"moov" {
                return self.parse_moov(&header, container);
            }
        }
        Err(ProbeError::MissingMoov)
    }

    fn probe_ogg(&mut self) -> Result<ProbeInfo> {
        // En-tête minimal d'une page Ogg : 27 octets, version 0 à l'offset 4.
        if self.len < 27 {
            return Err(ProbeError::Truncated);
        }
        let [version] = self.read_at::<1>(4)?;
        if version != 0 {
            return Err(ProbeError::InvalidBoxSize);
        }
        Ok(container_only(Container::Ogg))
    }

    fn probe_riff(&mut self) -> Result<ProbeInfo> {
        if self.len < 12 {
            return Err(ProbeError::Truncated);
        }
        let form = self.read_at::<4>(8)?;
        match &form {
            b"WAVE" => Ok(container_only(Container::Wav)),
            b"AVI " => crate::avi::probe_avi(&mut self.reader, self.len, &mut self.bytes_read),
            _ => Err(ProbeError::UnsupportedContainer),
        }
    }

    fn probe_flac(&mut self) -> Result<ProbeInfo> {
        // 4 octets "fLaC" + 4 octets en-tête METADATA_BLOCK_STREAMINFO + 34 octets STREAMINFO.
        if self.len < 42 {
            return Err(ProbeError::Truncated);
        }
        let meta = self.read_at::<4>(4)?;
        let block_type = meta.first().copied().unwrap_or(0xFF) & 0x7F;
        let len_hi = u32::from(meta.get(1).copied().unwrap_or(0));
        let len_mid = u32::from(meta.get(2).copied().unwrap_or(0));
        let len_lo = u32::from(meta.get(3).copied().unwrap_or(0));
        let block_len = (len_hi << 16) | (len_mid << 8) | len_lo;
        if block_type != 0 || block_len != 34 {
            return Err(ProbeError::InvalidBoxSize);
        }
        Ok(container_only(Container::Flac))
    }

    fn probe_id3(&mut self) -> Result<ProbeInfo> {
        if self.len < 10 {
            return Err(ProbeError::Truncated);
        }
        let head = self.read_at::<10>(0)?;
        let major = head.get(3).copied().unwrap_or(0xFF);
        let minor = head.get(4).copied().unwrap_or(0xFF);
        if major == 0xFF || minor == 0xFF {
            return Err(ProbeError::InvalidBoxSize);
        }
        let s0 = head.get(6).copied().unwrap_or(0x80);
        let s1 = head.get(7).copied().unwrap_or(0x80);
        let s2 = head.get(8).copied().unwrap_or(0x80);
        let s3 = head.get(9).copied().unwrap_or(0x80);
        if (s0 | s1 | s2 | s3) & 0x80 != 0 {
            return Err(ProbeError::InvalidBoxSize);
        }
        let tag_size = (u64::from(s0) << 21) | (u64::from(s1) << 14) | (u64::from(s2) << 7) | u64::from(s3);
        let tag_end = tag_size.checked_add(10).ok_or(ProbeError::BoxOverflow)?;
        if tag_end > self.len {
            return Err(ProbeError::Truncated);
        }
        Ok(container_only(Container::Mp3))
    }

    fn probe_mpeg_ts(&mut self, head4: [u8; 4]) -> Result<Option<ProbeInfo>> {
        // MPEG-TS : paquets de 188 octets commençant par 0x47.
        if head4.first().copied() == Some(0x47) && self.len >= 376 {
            let [b1] = self.read_at::<1>(188)?;
            if b1 == 0x47 {
                if self.len >= 564 {
                    let [b2] = self.read_at::<1>(376)?;
                    if b2 != 0x47 {
                        return Ok(None);
                    }
                }
                return Ok(Some(container_only(Container::MpegTs)));
            }
        }
        // M2TS : paquets de 192 octets avec préfixe 4 octets puis 0x47.
        if self.len >= 384 {
            let [b0] = self.read_at::<1>(4)?;
            let [b1] = self.read_at::<1>(196)?;
            if b0 == 0x47 && b1 == 0x47 {
                return Ok(Some(container_only(Container::MpegTs)));
            }
        }
        Ok(None)
    }

    /// Lecture d'un entier VINT EBML. Pour une taille (`mask_marker = true`), renvoie `None` si la taille est
    /// inconnue (tous les bits de valeur à 1) ; pour un ID (`mask_marker = false`), refuse plus de 4 octets.
    fn read_ebml_vint(&mut self, pos: &mut u64, end: u64, mask_marker: bool) -> Result<Option<u64>> {
        if *pos >= end {
            return Err(ProbeError::Truncated);
        }
        let [first] = self.read_at::<1>(*pos)?;
        if first == 0 {
            return Err(ProbeError::InvalidBoxSize);
        }
        let width = first.leading_zeros().saturating_add(1);
        let max_width = if mask_marker { 8 } else { 4 };
        if width > max_width {
            return Err(ProbeError::InvalidBoxSize);
        }
        let next_pos = pos.checked_add(u64::from(width)).ok_or(ProbeError::BoxOverflow)?;
        if next_pos > end {
            return Err(ProbeError::Truncated);
        }
        let mut value: u64 = if mask_marker {
            if width == 8 { 0 } else { u64::from(first & ((1u8 << 8u32.saturating_sub(width)).saturating_sub(1))) }
        } else {
            u64::from(first)
        };
        let mut offset = pos.checked_add(1).ok_or(ProbeError::BoxOverflow)?;
        let mut i = 1u32;
        while i < width {
            let [b] = self.read_at::<1>(offset)?;
            value = (value << 8) | u64::from(b);
            offset = offset.checked_add(1).ok_or(ProbeError::BoxOverflow)?;
            i = i.saturating_add(1);
        }
        *pos = next_pos;
        if mask_marker {
            let value_bits = width.saturating_mul(7);
            let unknown_sentinel = if value_bits >= 64 { u64::MAX } else { (1u64 << value_bits).saturating_sub(1) };
            if value == unknown_sentinel {
                return Ok(None);
            }
        }
        Ok(Some(value))
    }

    /// Sonde EBML bornée (MKV / WebM) : valide l'en-tête, identifie le `DocType`, puis vérifie les budgets
    /// de taille, de profondeur (`MAX_EBML_DEPTH`) et d'index (`MAX_INDEX_BYTES` / `MAX_INDEX_ENTRIES`) de CF3.
    fn probe_ebml(&mut self) -> Result<ProbeInfo> {
        let mut pos: u64 = 4;
        let header_size = self.read_ebml_vint(&mut pos, self.len, true)?.ok_or(ProbeError::InvalidBoxSize)?;
        if header_size > MAX_EBML_HEADER_SIZE {
            return Err(ProbeError::ElementTooLarge);
        }
        let header_end = pos.checked_add(header_size).ok_or(ProbeError::BoxOverflow)?;
        if header_end > self.len {
            return Err(ProbeError::Truncated);
        }
        let mut container = None;
        while pos < header_end {
            self.boxes = self.boxes.saturating_add(1);
            if self.boxes > MAX_EBML_ELEMENTS {
                return Err(ProbeError::TooManyBoxes);
            }
            let id = self.read_ebml_vint(&mut pos, header_end, false)?.ok_or(ProbeError::InvalidBoxSize)?;
            let size = self.read_ebml_vint(&mut pos, header_end, true)?.ok_or(ProbeError::InvalidBoxSize)?;
            let elem_end = pos.checked_add(size).ok_or(ProbeError::BoxOverflow)?;
            if elem_end > header_end {
                return Err(ProbeError::BoxOverflow);
            }
            if id == 0x4282 {
                // DocType : "matroska" ou "webm" (au plus 16 octets).
                if size > 16 {
                    return Err(ProbeError::UnsupportedContainer);
                }
                let mut buf = [0u8; 16];
                let count = usize::try_from(size).unwrap_or(0);
                let mut i = 0usize;
                while i < count {
                    let off = pos.checked_add(i as u64).ok_or(ProbeError::BoxOverflow)?;
                    let [b] = self.read_at::<1>(off)?;
                    if let Some(slot) = buf.get_mut(i) {
                        *slot = b;
                    }
                    i = i.saturating_add(1);
                }
                let doc = buf.get(..count).unwrap_or(&[]);
                container = match doc {
                    b"matroska" => Some(Container::Mkv),
                    b"webm" => Some(Container::WebM),
                    _ => return Err(ProbeError::UnsupportedContainer),
                };
            }
            pos = elem_end;
        }
        let container = container.ok_or(ProbeError::UnsupportedContainer)?;

        // Parcours itératif borné des éléments suivants (Segment, SeekHead, Tracks, Cluster, Cues...).
        // Les Cluster de premier niveau du Segment (taille connue) sont sautés sur un compteur dédié
        // borné à `MAX_DEMUX_OPEN_ELEMENTS` (16 384) sans faire confiance au `SeekHead`, afin de
        // contrôler chaque bloc `Cues` rencontré (doublons compris).
        let mut stack = [0u64; MAX_EBML_DEPTH];
        let mut depth: usize = 0;
        let mut in_segment = false;
        let mut clusters: u32 = 0;
        let mut cue_entries: u32 = 0;
        let mut cues_bytes: u64 = 0;
        while pos < self.len {
            while depth > 0 {
                let top = stack.get(depth.saturating_sub(1)).copied().unwrap_or(0);
                if top <= pos {
                    depth = depth.saturating_sub(1);
                } else {
                    break;
                }
            }
            if depth == 0 {
                in_segment = false;
            }
            let limit =
                if depth > 0 { stack.get(depth.saturating_sub(1)).copied().unwrap_or(self.len) } else { self.len };
            let bytes_before = self.bytes_read;
            let id = self.read_ebml_vint(&mut pos, limit, false)?.ok_or(ProbeError::InvalidBoxSize)?;
            let size = self.read_ebml_vint(&mut pos, limit, true)?;
            if id == 0x1F43_B675 && depth == 1 && in_segment {
                match size {
                    Some(sz) => {
                        clusters = clusters.saturating_add(1);
                        if clusters > MAX_DEMUX_OPEN_ELEMENTS {
                            return Err(ProbeError::TooManyBoxes);
                        }
                        self.bytes_read = bytes_before;
                        if sz > MAX_EBML_ELEMENT_SIZE && pos.checked_add(sz).is_none_or(|e| e > limit) {
                            return Err(ProbeError::ElementTooLarge);
                        }
                        let elem_end = pos.checked_add(sz).ok_or(ProbeError::ElementTooLarge)?;
                        if elem_end > limit {
                            return Err(ProbeError::BoxOverflow);
                        }
                        pos = elem_end;
                        continue;
                    }
                    None => {
                        // Cluster de taille inconnue suivi de données dans le Segment : impossible
                        // de garantir qu'aucun `Cues` hors budget ne suit (CF3).
                        if pos < limit {
                            return Err(ProbeError::InvalidBoxSize);
                        }
                        continue;
                    }
                }
            }
            self.boxes = self.boxes.saturating_add(1);
            if self.boxes > MAX_EBML_ELEMENTS {
                return Err(ProbeError::TooManyBoxes);
            }
            match size {
                Some(sz) => {
                    if id == 0x1C53_BB6B && depth == 1 && in_segment {
                        cues_bytes = cues_bytes.saturating_add(sz);
                        if cues_bytes > MAX_INDEX_BYTES {
                            return Err(ProbeError::IndexTooLarge);
                        }
                        let elem_end = pos.checked_add(sz).ok_or(ProbeError::ElementTooLarge)?;
                        if elem_end > limit {
                            return Err(ProbeError::BoxOverflow);
                        }
                        self.scan_ebml_cues(pos, elem_end, &mut cue_entries)?;
                        pos = elem_end;
                        continue;
                    }
                    if sz > MAX_EBML_ELEMENT_SIZE && pos.checked_add(sz).is_none_or(|e| e > limit) {
                        return Err(ProbeError::ElementTooLarge);
                    }
                    let elem_end = pos.checked_add(sz).ok_or(ProbeError::ElementTooLarge)?;
                    if elem_end > limit {
                        return Err(ProbeError::BoxOverflow);
                    }
                    if is_ebml_master(id) {
                        if depth >= MAX_EBML_DEPTH {
                            return Err(ProbeError::NestingTooDeep);
                        }
                        if id == 0x1853_8067 && depth == 0 {
                            in_segment = true;
                        }
                        if let Some(slot) = stack.get_mut(depth) {
                            *slot = elem_end;
                        }
                        depth = depth.saturating_add(1);
                    } else {
                        pos = elem_end;
                    }
                }
                None => {
                    if id == 0x1F43_B675 {
                        if pos < limit {
                            return Err(ProbeError::InvalidBoxSize);
                        }
                        continue;
                    }
                    if is_ebml_master(id) {
                        if depth >= MAX_EBML_DEPTH {
                            return Err(ProbeError::NestingTooDeep);
                        }
                        if id == 0x1853_8067 && depth == 0 {
                            in_segment = true;
                        }
                        if let Some(slot) = stack.get_mut(depth) {
                            *slot = limit;
                        }
                        depth = depth.saturating_add(1);
                    } else {
                        return Err(ProbeError::InvalidBoxSize);
                    }
                }
            }
        }
        if container == Container::Mkv {
            return self.enrich_mkv_probe();
        }
        Ok(container_only(container))
    }

    /// Complète la sonde MKV (`video`, `duration_ms`, `tracks`) via `MkvDemuxer` (F.2d.1),
    /// en passant par un lecteur compté afin que toutes les lectures (y compris `CodecPrivate`)
    /// respectent le budget cumulé `MAX_BYTES_READ`. Un budget séparé, borné par `MAX_INDEX_BYTES`,
    /// ne couvre que les octets réellement lus pendant l'analyse des `Cues` de niveau 1 du Segment.
    /// Un fichier Matroska minimal sans `Segment` ou sans piste vidéo reste reconnu comme `Container::Mkv`
    /// (`video: None`), tandis que toute anomalie ou limite hostile renvoie une erreur typée.
    fn enrich_mkv_probe(&mut self) -> Result<ProbeInfo> {
        self.reader.seek(SeekFrom::Start(0)).map_err(|e| ProbeError::Io(e.kind()))?;
        let mut budget_error = None;
        let result = {
            let in_cues = Cell::new(false);
            let in_top_level = Cell::new(false);
            let counted = BudgetedReader {
                inner: &mut self.reader,
                bytes_read: &mut self.bytes_read,
                limit: MAX_BYTES_READ,
                in_cues: &in_cues,
                cues_bytes: 0,
                cues_limit: MAX_INDEX_BYTES,
                in_top_level: &in_top_level,
                top_level_bytes: 0,
                top_level_limit: MAX_TOP_LEVEL_HEADER_BYTES,
                exceeded: &mut budget_error,
            };
            let mut cues_hook = |active: bool| in_cues.set(active);
            let mut top_level_hook = |active: bool| in_top_level.set(active);
            match MkvDemuxer::open_with_hooks(counted, &mut cues_hook, &mut top_level_hook) {
                Ok(demux) => {
                    let cfg = demux.video_config();
                    let duration_ms = cfg.duration_us.checked_div(1_000).unwrap_or(0);
                    if duration_ms > MAX_DURATION_MS {
                        Err(ProbeError::DurationOutOfRange)
                    } else {
                        let chapters = demux
                            .chapters()
                            .iter()
                            .filter(|c| duration_ms == 0 || c.start_ms <= duration_ms)
                            .take(MAX_CHAPTERS)
                            .cloned()
                            .collect();
                        Ok(ProbeInfo {
                            container: Container::Mkv,
                            duration_ms,
                            video: Some(VideoInfo {
                                codec: cfg.codec,
                                width: cfg.width,
                                height: cfg.height,
                                pixel_format: pixel_format_of(cfg.codec, &cfg.codec_private)?,
                                sar: cfg.sar,
                                rotation: cfg.rotation,
                            }),
                            tracks: {
                                let mut tracks = demux.tracks().to_vec();
                                forget_duplicate_track_ids(&mut tracks);
                                tracks
                            },
                            chapters,
                        })
                    }
                }
                Err(MkvDemuxError::NoVideoTrack | MkvDemuxError::Truncated) => Ok(container_only(Container::Mkv)),
                Err(err) => Err(map_mkv_demux_error(err)),
            }
        };
        if let Some(error) = budget_error {
            return Err(error);
        }
        result
    }

    /// Parcourt un bloc `Cues` borné (`end - start <= MAX_INDEX_BYTES`) dans un tampon fixe de 8 Kio
    /// sur la pile (aucune allocation) afin d'appliquer `MAX_INDEX_ENTRIES` sans être bloqué par
    /// `MAX_EBML_ELEMENTS` ni par `MAX_BYTES_READ`.
    fn scan_ebml_cues(&mut self, start: u64, end: u64, cue_entries: &mut u32) -> Result<()> {
        let mut buf = [0u8; 8192];
        let mut buf_pos: usize = 0;
        let mut buf_len: usize = 0;
        let mut cur = start;
        let mut file_pos = start;
        let mut seen: u32 = 0;
        let max_children = MAX_INDEX_ENTRIES.saturating_mul(2);

        self.reader.seek(SeekFrom::Start(start)).map_err(|e| ProbeError::Io(e.kind()))?;

        let read_byte = |reader: &mut R,
                         buf: &mut [u8; 8192],
                         buf_pos: &mut usize,
                         buf_len: &mut usize,
                         cur: &mut u64,
                         file_pos: &mut u64|
         -> Result<u8> {
            if *cur >= end {
                return Err(ProbeError::Truncated);
            }
            if *buf_pos >= *buf_len {
                let remaining = end.saturating_sub(*file_pos);
                let want = usize::try_from(remaining).unwrap_or(buf.len()).min(buf.len());
                let slice = buf.get_mut(..want).ok_or(ProbeError::Truncated)?;
                let n = reader.read(slice).map_err(|e| ProbeError::Io(e.kind()))?;
                if n == 0 {
                    return Err(ProbeError::Truncated);
                }
                *buf_pos = 0;
                *buf_len = n;
                *file_pos = file_pos.saturating_add(u64::try_from(n).unwrap_or(0));
            }
            let b = buf.get(*buf_pos).copied().ok_or(ProbeError::Truncated)?;
            *buf_pos = buf_pos.saturating_add(1);
            *cur = cur.saturating_add(1);
            Ok(b)
        };

        let read_vint = |reader: &mut R,
                         buf: &mut [u8; 8192],
                         buf_pos: &mut usize,
                         buf_len: &mut usize,
                         cur: &mut u64,
                         file_pos: &mut u64,
                         mask_marker: bool|
         -> Result<Option<u64>> {
            let first = read_byte(reader, buf, buf_pos, buf_len, cur, file_pos)?;
            if first == 0 {
                return Err(ProbeError::InvalidBoxSize);
            }
            let width = first.leading_zeros().saturating_add(1);
            let max_width = if mask_marker { 8 } else { 4 };
            if width > max_width {
                return Err(ProbeError::InvalidBoxSize);
            }
            let mut value: u64 = if mask_marker {
                if width == 8 { 0 } else { u64::from(first & ((1u8 << 8u32.saturating_sub(width)).saturating_sub(1))) }
            } else {
                u64::from(first)
            };
            let mut i = 1u32;
            while i < width {
                let b = read_byte(reader, buf, buf_pos, buf_len, cur, file_pos)?;
                value = (value << 8) | u64::from(b);
                i = i.saturating_add(1);
            }
            if mask_marker {
                let value_bits = width.saturating_mul(7);
                let unknown_sentinel = if value_bits >= 64 { u64::MAX } else { (1u64 << value_bits).saturating_sub(1) };
                if value == unknown_sentinel {
                    return Ok(None);
                }
            }
            Ok(Some(value))
        };

        while cur < end {
            seen = seen.saturating_add(1);
            if seen > max_children {
                return Err(ProbeError::IndexTooLarge);
            }
            let id = read_vint(&mut self.reader, &mut buf, &mut buf_pos, &mut buf_len, &mut cur, &mut file_pos, false)?
                .ok_or(ProbeError::InvalidBoxSize)?;
            let sz = read_vint(&mut self.reader, &mut buf, &mut buf_pos, &mut buf_len, &mut cur, &mut file_pos, true)?
                .ok_or(ProbeError::InvalidBoxSize)?;
            let elem_end = cur.checked_add(sz).ok_or(ProbeError::BoxOverflow)?;
            if elem_end > end {
                return Err(ProbeError::BoxOverflow);
            }
            if id == 0xBB {
                *cue_entries = cue_entries.saturating_add(1);
                if *cue_entries > MAX_INDEX_ENTRIES {
                    return Err(ProbeError::IndexTooLarge);
                }
            }
            let buffered = buf_len.saturating_sub(buf_pos);
            if let Ok(skip_usize) = usize::try_from(sz)
                && skip_usize <= buffered
            {
                buf_pos = buf_pos.saturating_add(skip_usize);
                cur = elem_end;
            } else {
                cur = elem_end;
                file_pos = elem_end;
                buf_pos = 0;
                buf_len = 0;
                self.reader.seek(SeekFrom::Start(elem_end)).map_err(|e| ProbeError::Io(e.kind()))?;
            }
        }
        Ok(())
    }

    fn parse_moov(&mut self, moov: &BoxHeader, container: Container) -> Result<ProbeInfo> {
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
                    pixel_format: sample.pixel_format,
                    sar: sample.sar,
                    rotation,
                })
            }
            None => None,
        };
        forget_duplicate_track_ids(&mut tracks);
        let info = ProbeInfo { container, duration_ms, video, tracks, chapters: chapters.unwrap_or_default() };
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
                let mut f = Fields::new(&raw);
                f.skip(8)?;
                (f.u32()?, Some(f.u32()?).filter(|d| *d != u32::MAX).map(u64::from))
            }
            1 => {
                let raw = self.payload::<28>(mvhd, 4)?;
                let mut f = Fields::new(&raw);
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
            let info = TrackInfo::basic(TrackKind::Other, None, Title::default());
            return Ok(ParsedTrack { info, video: None });
        };
        let mut info = TrackInfo::basic(media.kind, media.language, media.title);
        // Comme ffmpeg : « par défaut » = piste activée (bit 0 des drapeaux de `tkhd`) ; sans `tkhd`, inconnu.
        info.default = match &tkhd {
            Some(tkhd) => self.tkhd_enabled(tkhd)?,
            None => false,
        };
        if let Some(tkhd) = &tkhd {
            info.track_id = self.tkhd_track_id(tkhd)?;
        }
        if let Some(audio) = media.audio {
            (info.codec, info.channels, info.sample_rate) = (audio.codec, audio.channels, audio.sample_rate);
        } else if media.kind == TrackKind::Subtitle {
            info.codec = media.subtitle_codec;
        }
        if media.kind != TrackKind::Video || !want_video {
            return Ok(ParsedTrack { info, video: None });
        }
        let sample = media.sample.ok_or(ProbeError::MissingSampleEntry)?;
        info.codec = sample.codec;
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
        let mut minf = None;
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
                    let mut f = Fields::new(&raw);
                    f.skip(8)?;
                    handler = Some(f.take::<4>()?);
                    title = self.parse_handler_name(&child)?;
                }
                b"minf" => {
                    only_once(&mut seen_minf)?;
                    minf = Some(child);
                }
                _ => {}
            }
        }
        // La description d'image n'a de sens que pour une piste vidéo : lue sur une piste audio, l'entrée `mp4a`
        // (36 octets de champs, pas 86) ferait chercher `pasp` au milieu de `esds`.
        let mut audio = None;
        let mut subtitle_codec = Codec::Unknown;
        match (track_kind(handler), minf) {
            (TrackKind::Video, Some(minf)) => sample = self.parse_minf(&minf)?,
            (TrackKind::Audio, Some(minf)) => audio = self.parse_audio_minf(&minf)?,
            (TrackKind::Subtitle, Some(minf)) if handler != Some(*b"clcp") => {
                subtitle_codec = self.parse_subtitle_minf(&minf)?;
            }
            _ => {}
        }
        Ok(Media { kind: track_kind(handler), language, title, sample, audio, subtitle_codec })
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

    /// `track_ID` de `tkhd` (octet 12 en version 0, 20 en version 1) ; `0` (inconnu) si la boîte est tronquée.
    fn tkhd_track_id(&mut self, tkhd: &BoxHeader) -> Result<u32> {
        let Some([version]) = lenient(self.payload::<1>(tkhd, 0))? else { return Ok(0) };
        let offset = match version {
            0 => 12,
            1 => 20,
            _ => return Ok(0),
        };
        Ok(lenient(self.payload::<4>(tkhd, offset))?.map_or(0, u32::from_be_bytes))
    }

    /// Bit 0 des drapeaux de `tkhd` : piste activée. Des drapeaux absents ou tronqués : non activée, sans erreur.
    fn tkhd_enabled(&mut self, tkhd: &BoxHeader) -> Result<bool> {
        let Some(raw) = lenient(self.payload::<4>(tkhd, 0))? else { return Ok(false) };
        Ok(raw[3] & 1 == 1)
    }

    /// Métadonnées audio de `minf` > `stbl` > `stsd` : une structure abîmée ou ambiguë (doublon, boîte courte
    /// ou mal formée) vaut « inconnu », sans refuser le fichier ; seules les erreurs d'E/S et les budgets
    /// (`TooManyBoxes`, `ReadBudgetExceeded`, `TooManyTracks`) restent fatales.
    fn parse_audio_minf(&mut self, minf: &BoxHeader) -> Result<Option<AudioEntry>> {
        match self.parse_audio_minf_strict(minf) {
            Ok(entry) => Ok(entry),
            Err(
                error @ (ProbeError::Io(_)
                | ProbeError::TooManyBoxes
                | ProbeError::ReadBudgetExceeded
                | ProbeError::TooManyTracks),
            ) => Err(error),
            Err(_) => Ok(None),
        }
    }

    fn parse_audio_minf_strict(&mut self, minf: &BoxHeader) -> Result<Option<AudioEntry>> {
        let mut entry = None;
        let mut seen_stbl = false;
        let mut pos = minf.payload_start;
        while let Some(stbl) = self.next_box(&mut pos, minf.end)? {
            if stbl.kind != *b"stbl" {
                continue;
            }
            only_once(&mut seen_stbl)?;
            let mut seen_stsd = false;
            let mut inner = stbl.payload_start;
            while let Some(stsd) = self.next_box(&mut inner, stbl.end)? {
                if stsd.kind == *b"stsd" {
                    only_once(&mut seen_stsd)?;
                    entry = self.parse_audio_stsd(&stsd)?;
                }
            }
        }
        Ok(entry)
    }

    /// Première entrée audio de `stsd` : taille, type, 6 octets réservés, index de référence, version du son (2
    /// octets), 6 octets de révision et fabricant, canaux (2), 6 octets d'échantillon, puis fréquence en 16.16.
    /// Une entrée de version 2 (QuickTime) range ces valeurs ailleurs : inconnues. `None` quand l'entrée est
    /// absente ou trop courte (`BoxTooShort`) : ce sont des informations ; une erreur d'E/S ou de budget
    /// remonte, et les autres erreurs de structure sont converties en « inconnu » par `parse_audio_minf`.
    fn parse_audio_stsd(&mut self, stsd: &BoxHeader) -> Result<Option<AudioEntry>> {
        const ENTRY_HEADER: u64 = 8;
        const AUDIO_ENTRY: u32 = 36;
        let Some(raw) = lenient(self.payload::<44>(stsd, 0))? else { return Ok(None) };
        let mut f = Fields::new(&raw);
        f.skip(4)?;
        let count = f.u32()?;
        let entry_size = f.u32()?;
        let fourcc = f.take::<4>()?;
        f.skip(8)?;
        let sound_version = f.u16()?;
        f.skip(6)?;
        let channels = f.u16()?;
        f.skip(6)?;
        let rate = f.u32()? >> 16;
        let fits = u64::from(entry_size) <= stsd.payload_len().saturating_sub(ENTRY_HEADER);
        if count == 0 || entry_size < AUDIO_ENTRY || !fits {
            return Ok(None);
        }
        let known = sound_version < 2;
        let channels = u8::try_from(channels).ok().filter(|c| known && (1..=MAX_AUDIO_CHANNELS).contains(c));
        let rate = Some(rate).filter(|r| known && (MIN_AUDIO_SAMPLE_RATE..=MAX_AUDIO_SAMPLE_RATE).contains(r));
        Ok(Some(AudioEntry {
            codec: audio_codec_of(&fourcc),
            channels: channels.unwrap_or(0),
            sample_rate: rate.unwrap_or(0),
        }))
    }

    /// Codec de sous-titres MP4 de `minf` > `stbl` > `stsd` : une structure abîmée ou ambiguë (doublon,
    /// boîte courte ou mal formée) vaut `Codec::Unknown`, sans refuser le fichier ; seules les erreurs d'E/S
    /// et les budgets (`TooManyBoxes`, `ReadBudgetExceeded`, `TooManyTracks`) restent fatales.
    fn parse_subtitle_minf(&mut self, minf: &BoxHeader) -> Result<Codec> {
        match self.parse_subtitle_minf_strict(minf) {
            Ok(codec) => Ok(codec),
            Err(
                error @ (ProbeError::Io(_)
                | ProbeError::TooManyBoxes
                | ProbeError::ReadBudgetExceeded
                | ProbeError::TooManyTracks),
            ) => Err(error),
            Err(_) => Ok(Codec::Unknown),
        }
    }

    fn parse_subtitle_minf_strict(&mut self, minf: &BoxHeader) -> Result<Codec> {
        let mut codec = Codec::Unknown;
        let mut seen_stbl = false;
        let mut pos = minf.payload_start;
        while let Some(stbl) = self.next_box(&mut pos, minf.end)? {
            if stbl.kind != *b"stbl" {
                continue;
            }
            only_once(&mut seen_stbl)?;
            let mut seen_stsd = false;
            let mut inner = stbl.payload_start;
            while let Some(stsd) = self.next_box(&mut inner, stbl.end)? {
                if stsd.kind == *b"stsd" {
                    only_once(&mut seen_stsd)?;
                    codec = self.parse_subtitle_stsd(&stsd)?;
                }
            }
        }
        Ok(codec)
    }

    /// Première entrée de sous-titres de `stsd` : seul `tx3g` est reconnu (`Codec::Tx3g`), tout autre format
    /// ou entrée absente/tronquée vaut `Codec::Unknown`.
    fn parse_subtitle_stsd(&mut self, stsd: &BoxHeader) -> Result<Codec> {
        let Some(raw) = lenient(self.payload::<8>(stsd, 0))? else { return Ok(Codec::Unknown) };
        let mut f = Fields::new(&raw);
        f.skip(4)?;
        let count = f.u32()?;
        if count == 0 {
            return Ok(Codec::Unknown);
        }
        let mut pos = stsd.payload_start.checked_add(8).ok_or(ProbeError::BoxOverflow)?;
        let Some(entry) = self.next_box(&mut pos, stsd.end)? else { return Ok(Codec::Unknown) };
        Ok(subtitle_codec_of(&entry.kind))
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
        let mut f = Fields::new(&raw);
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
            let mut f = Fields::new(&head);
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
        let mut f = Fields::new(&raw);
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
        let codec = codec_of(&fourcc);
        let config_tag = match codec {
            Codec::H264 => Some(b"avcC"),
            Codec::Hevc => Some(b"hvcC"),
            _ => None,
        };
        let (sar, config) =
            self.find_sar_and_config(entry_start.saturating_add(VISUAL_FIELDS_END), entry_end, config_tag)?;
        let pixel_format = match (codec, config) {
            (Codec::H264, Some((prefix, total_len))) => pixel_format_from_avcc(&prefix, total_len)?,
            (Codec::Hevc, Some((prefix, total_len))) => {
                let format = utsushi_ipc::hevc::hvcc_prefix_format(&prefix, total_len)
                    .map_err(|_| ProbeError::InvalidCodecConfig)?;
                pixel_format_from_hevc(format)?
            }
            _ => PixelFormat::Unknown,
        };
        Ok(Some(SampleEntry { codec, width, height, sar, pixel_format }))
    }

    /// Cherche `pasp` et `avcC` parmi les boîtes enfants de l'entrée (de `from` à `end`) : espacement horizontal et
    /// vertical, puis le début du bloc `avcC` (de quoi lire le SPS) avec sa taille réelle.
    fn find_sar_and_config(
        &mut self,
        from: u64,
        end: u64,
        config_tag: Option<&[u8; 4]>,
    ) -> Result<(Option<Sar>, Option<ConfigPrefix>)> {
        let mut pos = from;
        let mut sar = None;
        let mut config = None;
        while let Some(child) = self.next_box(&mut pos, end)? {
            match &child.kind {
                b"pasp" if sar.is_none() => {
                    let raw = self.payload::<8>(&child, 0)?;
                    let mut f = Fields::new(&raw);
                    sar = Sar::from_ratio(f.u32()?, f.u32()?);
                }
                kind if config_tag == Some(kind) && config.is_none() => {
                    let total = usize::try_from(child.payload_len()).map_err(|_| ProbeError::BoxOverflow)?;
                    let bytes = if kind == b"hvcC" {
                        let (prefix, count) =
                            self.payload_prefix::<HVCC_PREFIX_LEN>(&child, 0, HVCC_PREFIX_LEN as u64)?;
                        prefix.get(..count).unwrap_or_default().to_vec()
                    } else {
                        let (prefix, count) =
                            self.payload_prefix::<AVCC_PREFIX_LEN>(&child, 0, AVCC_PREFIX_LEN as u64)?;
                        prefix.get(..count).unwrap_or_default().to_vec()
                    };
                    config = Some((bytes, total));
                }
                _ => {}
            }
        }
        Ok((sar, config))
    }
}

/// Début d'un bloc de configuration de codec (`avcC`/`hvcC`) lu et sa taille réelle.
type ConfigPrefix = (Vec<u8>, usize);

/// Octets de tête de `avcC` lus par la sonde : les champs de format de chaque SPS y sont (les SPS entiers ne sont pas
/// lus). Pour un MP4 ou un MOV, un SPS plus loin que cette borne est refusé (`CodecConfigBeyondLimit`) ; pour un MKV,
/// le bloc est déjà lu en entier sous budget : il n'est pas tronqué.
pub(crate) const AVCC_PREFIX_LEN: usize = 4096;

/// Octets de tête d'un `hvcC` lus par la sonde : l'en-tête suffit pour la profondeur et la chrominance.
const HVCC_PREFIX_LEN: usize = utsushi_ipc::hevc::HVCC_HEADER_LEN;

/// Format de pixels annoncé par la sonde : `P010` au-delà de 8 bits, sinon `Unknown` (comme avant). Un H.264 qui n'est
/// pas en 4:2:0 est refusé ici (aucun format du contrat ne le décrit) ; un SPS illisible est un fichier abîmé.
fn pixel_format_from_avcc(prefix: &[u8], total_len: usize) -> Result<PixelFormat> {
    // Tous les SPS partent au décodeur : le plus exigeant décide.
    let formats = utsushi_ipc::h264::avcc_prefix_sps_formats(prefix, total_len).map_err(|error| match error {
        PrefixError::BeyondPrefix => ProbeError::CodecConfigBeyondLimit,
        PrefixError::Malformed => ProbeError::InvalidCodecConfig,
    })?;
    if formats.iter().any(|format| format.is_high_bit_depth()) {
        Ok(PixelFormat::P010)
    } else if formats.iter().any(|format| format.chroma_format_idc != 1) {
        Err(ProbeError::UnsupportedChroma)
    } else {
        Ok(PixelFormat::Unknown)
    }
}

fn pixel_format_of(codec: Codec, codec_private: &[u8]) -> Result<PixelFormat> {
    match codec {
        Codec::H264 => pixel_format_from_avcc(codec_private, codec_private.len()),
        Codec::Hevc => {
            let format = utsushi_ipc::hevc::hvcc_format(codec_private).map_err(|_| ProbeError::InvalidCodecConfig)?;
            pixel_format_from_hevc(format)
        }
        _ => Ok(PixelFormat::Unknown),
    }
}

fn pixel_format_from_hevc(format: utsushi_ipc::hevc::HvccFormat) -> Result<PixelFormat> {
    if format.is_nv12() {
        Ok(PixelFormat::Unknown)
    } else if format.is_main10_420() {
        Ok(PixelFormat::P010)
    } else if format.chroma_format_idc != 1 {
        Err(ProbeError::UnsupportedChroma)
    } else {
        Err(ProbeError::UnsupportedBitDepth)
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

/// Codec d'une entrée audio d'après son type ; DTS et tout autre : `Unknown`. `mp4a` vaut AAC : le type d'objet de
/// `esds` (qui distinguerait un MP3 rangé sous `mp4a`) n'est pas lu.
fn audio_codec_of(fourcc: &[u8; 4]) -> Codec {
    match fourcc {
        b"mp4a" => Codec::Aac,
        b"fLaC" => Codec::Flac,
        b"alac" => Codec::Alac,
        b"ac-3" => Codec::Ac3,
        b"ec-3" => Codec::Eac3,
        b"Opus" => Codec::Opus,
        b".mp3" => Codec::Mp3,
        b"sowt" | b"twos" | b"lpcm" | b"in24" | b"in32" | b"fl32" | b"fl64" => Codec::Pcm,
        _ => Codec::Unknown,
    }
}

/// Codec d'une entrée de sous-titres MP4 d'après son fourcc : seul `tx3g` est reconnu.
fn subtitle_codec_of(fourcc: &[u8; 4]) -> Codec {
    match fourcc {
        b"tx3g" => Codec::Tx3g,
        _ => Codec::Unknown,
    }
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

fn container_only(container: Container) -> ProbeInfo {
    ProbeInfo { container, duration_ms: 0, video: None, tracks: Vec::new(), chapters: Vec::new() }
}

/// Vérifie un en-tête de trame MPEG audio (sync 11 bits, version != réservée, layer != réservé,
/// bitrate != 0xF, fréquence != réservée).
fn is_mp3_frame_header(h: [u8; 4]) -> bool {
    let b0 = h.first().copied().unwrap_or(0);
    let b1 = h.get(1).copied().unwrap_or(0);
    let b2 = h.get(2).copied().unwrap_or(0);
    b0 == 0xFF
        && (b1 & 0xE0) == 0xE0
        && ((b1 >> 3) & 0x03) != 0x01
        && ((b1 >> 1) & 0x03) != 0x00
        && (b2 >> 4) != 0x0F
        && ((b2 >> 2) & 0x03) != 0x03
}

/// Éléments maîtres EBML dans lesquels la sonde descend pour contrôler la profondeur et les index (CF3).
fn is_ebml_master(id: u64) -> bool {
    matches!(
        id,
        0x1A45_DFA3 // EBML
            | 0x1853_8067 // Segment
            | 0x114D_9B74 // SeekHead
            | 0x4DBB // Seek
            | 0x1549_A966 // Info
            | 0x1654_AE6B // Tracks
            | 0xAE // TrackEntry
            | 0x1043_A770 // Chapters
            | 0x1254_C367 // Tags
    )
}

/// Lecteur compté partagé avec `MkvDemuxer::open` lors de l'enrichissement de la sonde MKV : chaque
/// octet lu alimente `MAX_BYTES_READ`, sauf pendant l'analyse d'un `Cues` (`MAX_INDEX_BYTES`) ou la
/// lecture d'un en-tête de premier niveau du `Segment` (`MAX_TOP_LEVEL_HEADER_BYTES`).
struct BudgetedReader<'a, R> {
    inner: &'a mut R,
    bytes_read: &'a mut u64,
    limit: u64,
    in_cues: &'a Cell<bool>,
    cues_bytes: u64,
    cues_limit: u64,
    in_top_level: &'a Cell<bool>,
    top_level_bytes: u64,
    top_level_limit: u64,
    exceeded: &'a mut Option<ProbeError>,
}

impl<R: Read> Read for BudgetedReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.in_top_level.get() {
            return Self::read_budgeted(
                self.inner,
                buf,
                &mut self.top_level_bytes,
                self.top_level_limit,
                self.exceeded,
                ProbeError::ReadBudgetExceeded,
                "top-level header budget exceeded",
            );
        }
        if self.in_cues.get() {
            return Self::read_budgeted(
                self.inner,
                buf,
                &mut self.cues_bytes,
                self.cues_limit,
                self.exceeded,
                ProbeError::IndexTooLarge,
                "cues index budget exceeded",
            );
        }
        Self::read_budgeted(
            self.inner,
            buf,
            self.bytes_read,
            self.limit,
            self.exceeded,
            ProbeError::ReadBudgetExceeded,
            "read budget exceeded",
        )
    }
}

impl<R: Read> BudgetedReader<'_, R> {
    fn read_budgeted(
        inner: &mut R,
        buf: &mut [u8],
        used: &mut u64,
        limit: u64,
        exceeded: &mut Option<ProbeError>,
        error: ProbeError,
        message: &'static str,
    ) -> std::io::Result<usize> {
        if *used >= limit {
            if exceeded.is_none() {
                *exceeded = Some(error);
            }
            return Err(std::io::Error::other(message));
        }
        let remaining = limit.saturating_sub(*used);
        let want = usize::try_from(remaining.saturating_add(1)).unwrap_or(buf.len()).min(buf.len());
        let Some(slice) = buf.get_mut(..want) else {
            return Ok(0);
        };
        let n = inner.read(slice)?;
        *used = used.saturating_add(n as u64);
        if *used > limit {
            if exceeded.is_none() {
                *exceeded = Some(error);
            }
            return Err(std::io::Error::other(message));
        }
        Ok(n)
    }
}

impl<R: Seek> Seek for BudgetedReader<'_, R> {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(pos)
    }
}

fn map_mkv_demux_error(err: MkvDemuxError) -> ProbeError {
    match err {
        MkvDemuxError::Io(kind) => ProbeError::Io(kind),
        MkvDemuxError::Truncated => ProbeError::Truncated,
        MkvDemuxError::UnsupportedContainer
        | MkvDemuxError::UnsupportedCodec
        | MkvDemuxError::UnsupportedProfile
        | MkvDemuxError::UnsupportedEncoding
        | MkvDemuxError::UnsupportedLacing
        | MkvDemuxError::NoVideoTrack => ProbeError::UnsupportedContainer,
        MkvDemuxError::NestingTooDeep => ProbeError::NestingTooDeep,
        MkvDemuxError::TooManyTracks => ProbeError::TooManyTracks,
        MkvDemuxError::IndexTooLarge => ProbeError::IndexTooLarge,
        MkvDemuxError::PacketTooLarge
        | MkvDemuxError::CodecPrivateTooLarge
        | MkvDemuxError::HeaderStripTooLarge
        | MkvDemuxError::LimitExceeded => ProbeError::ElementTooLarge,
        MkvDemuxError::InvalidDimensions => ProbeError::InvalidDimensions,
        MkvDemuxError::MalformedData | MkvDemuxError::InvalidTimestamp | MkvDemuxError::Cancelled => {
            ProbeError::InvalidBoxSize
        }
    }
}
