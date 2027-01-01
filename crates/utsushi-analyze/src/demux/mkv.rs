//! Démultiplexeur MKV (EBML / Matroska) maison et borné (F.2c).
//!
//! 0 `unsafe`, zéro dépendance. Couvre `SeekHead`, `Info`, `Tracks` (<= 64 pistes), `Cues`
//! (<= 8 Mio, <= 100 000 entrées), `SimpleBlock`, `BlockGroup`, `header stripping` <= 64 octets.
//! Refuse proprement `zlib`/chiffrement, `header stripping` > 64 octets et lacing sur piste vidéo.
//! Saute `Attachments` et `Tags` par `seek` sans jamais lire leur contenu en mémoire (CF2c-3).

use std::io::{ErrorKind, Read, Seek, SeekFrom};

use utsushi_ipc::limits::{
    MAX_AUDIO_CHANNELS, MAX_AUDIO_SAMPLE_RATE, MAX_CHAPTERS, MAX_DIMENSION, MAX_DURATION_MS, MAX_POSITION_US,
    MAX_TITLE_LEN, MAX_TRACKS, MIN_AUDIO_SAMPLE_RATE,
};
use utsushi_ipc::{ChapterInfo, Codec, ColorMatrix, Rotation, Title, TrackInfo, TrackKind};

#[path = "mkv_subtitles.rs"]
mod subtitles;
pub use subtitles::{MkvSubtitleBlock, MkvSubtitleTrack, ScanLimits, SubtitleCompression, SubtitleScan};

use super::{DemuxError, DemuxPacket, VideoTrackConfig};
use crate::limits::{
    MAX_CODEC_PRIVATE_BYTES, MAX_DEMUX_OPEN_ELEMENTS, MAX_DEMUX_STEP_ELEMENTS, MAX_EBML_DEPTH, MAX_EBML_HEADER_SIZE,
    MAX_HEADER_STRIP_BYTES, MAX_INDEX_BYTES, MAX_INDEX_ENTRIES, MAX_SEEKHEAD_ENTRIES, MAX_VIDEO_PACKET_BYTES,
};

// --- Identifiants EBML / Matroska ------------------------------------------------------------------

const ID_EBML: u32 = 0x1A45_DFA3;
const ID_DOC_TYPE: u32 = 0x4282;

const ID_SEGMENT: u32 = 0x1853_8067;
const ID_SEEK_HEAD: u32 = 0x114D_9B74;
const ID_SEEK: u32 = 0x4DBB;
const ID_SEEK_ID: u32 = 0x53AB;
const ID_SEEK_POSITION: u32 = 0x53AC;

const ID_INFO: u32 = 0x1549_A966;
const ID_TIMESTAMP_SCALE: u32 = 0x2A_D7B1;
const ID_DURATION: u32 = 0x4489;

const ID_TRACKS: u32 = 0x1654_AE6B;
const ID_TRACK_ENTRY: u32 = 0xAE;
const ID_TRACK_NUMBER: u32 = 0xD7;
const ID_TRACK_UID: u32 = 0x73C5;
const ID_TRACK_TYPE: u32 = 0x83;
const ID_CODEC_ID: u32 = 0x86;
const ID_CODEC_PRIVATE: u32 = 0x63A2;
const ID_FLAG_DEFAULT: u32 = 0x88;
const ID_FLAG_FORCED: u32 = 0x55AA;
const ID_FLAG_HEARING_IMPAIRED: u32 = 0x55AB;
const ID_LANGUAGE: u32 = 0x22_B59C;
const ID_NAME: u32 = 0x536E;
const ID_AUDIO: u32 = 0xE1;
const ID_SAMPLING_FREQUENCY: u32 = 0xB5;
const ID_CHANNELS: u32 = 0x9F;
const ID_VIDEO: u32 = 0xE0;
const ID_PIXEL_WIDTH: u32 = 0xB0;
const ID_PIXEL_HEIGHT: u32 = 0xBA;

const ID_CONTENT_ENCODINGS: u32 = 0x6D80;
const ID_CONTENT_ENCODING: u32 = 0x6240;
const ID_CONTENT_ENCODING_SCOPE: u32 = 0x5032;
const ID_CONTENT_ENCODING_TYPE: u32 = 0x5033;
const ID_CONTENT_COMPRESSION: u32 = 0x5034;
const ID_CONTENT_COMP_ALGO: u32 = 0x4254;
const ID_CONTENT_COMP_SETTINGS: u32 = 0x4255;
const ID_CONTENT_ENCRYPTION: u32 = 0x5035;

const ID_CUES: u32 = 0x1C53_BB6B;
const ID_CUE_POINT: u32 = 0xBB;
const ID_CUE_TIME: u32 = 0xB3;
const ID_CUE_TRACK_POSITIONS: u32 = 0xB7;
const ID_CUE_TRACK: u32 = 0xF7;
const ID_CUE_CLUSTER_POSITION: u32 = 0xF1;
const ID_CUE_RELATIVE_POSITION: u32 = 0xF0;

const ID_CLUSTER: u32 = 0x1F43_B675;
const ID_CLUSTER_TIMESTAMP: u32 = 0xE7;
const ID_SIMPLE_BLOCK: u32 = 0xA3;
const ID_BLOCK_GROUP: u32 = 0xA0;
const ID_BLOCK: u32 = 0xA1;
const ID_REFERENCE_BLOCK: u32 = 0xFB;
const ID_BLOCK_DURATION: u32 = 0x9B;

const ID_ATTACHMENTS: u32 = 0x1941_A469;
const ID_CHAPTERS: u32 = 0x1043_A770;
const ID_EDITION_ENTRY: u32 = 0x45B9;
const ID_CHAPTER_ATOM: u32 = 0xB6;
const ID_CHAPTER_TIME_START: u32 = 0x91;
const ID_CHAPTER_DISPLAY: u32 = 0x80;
const ID_CHAPTER_STRING: u32 = 0x85;
const ID_TAGS: u32 = 0x1254_C367;
const ID_TAG: u32 = 0x7373;
const ID_TARGETS: u32 = 0x63C0;
const ID_TAG_TRACK_UID: u32 = 0x63C5;
const ID_SIMPLE_TAG: u32 = 0x67C8;
const ID_TAG_NAME: u32 = 0x45A3;
const ID_TAG_STRING: u32 = 0x4487;
const MAX_TAGS_BYTES: u64 = 64 * 1024;

const TRACK_TYPE_VIDEO: u64 = 1;
const TRACK_TYPE_AUDIO: u64 = 2;
const TRACK_TYPE_SUBTITLE: u64 = 17;
const DEFAULT_TIMESTAMP_SCALE_NS: u64 = 1_000_000;
const MAX_DOC_TYPE_BYTES: usize = 64;
const MAX_CODEC_ID_BYTES: usize = 64;
/// Octets lus d'un nom de piste : assez pour 64 octets de titre assaini, le reste est sauté (jamais un refus).
const MAX_TRACK_NAME_READ: u64 = (MAX_TITLE_LEN * 4) as u64;
/// Octets lus d'un code de langue ; un code plus long n'est pas de l'ISO 639-2.
const MAX_LANGUAGE_READ: u64 = 16;

#[derive(Debug, Clone, Copy)]
struct RawCue {
    cue_time: u64,
    track: u64,
    cluster_abs_pos: u64,
    rel_pos: Option<u64>,
}

#[derive(Debug, Clone, Copy)]
struct SubtitleCueRef {
    cluster_abs_pos: u64,
    rel_pos: Option<u64>,
}

/// Métadonnées d'index sous-titres (regroupées sur le tas pour garder `MkvDemuxer` compact).
struct SubtitleCueMeta {
    /// Positions de `Cluster` (validées, triées, dédupliquées) annoncées par `Cues` pour chaque piste de sous-titres.
    cue_clusters: Vec<(u64, Vec<SubtitleCueRef>)>,
    /// Couples `(track_number, track_uid)` des pistes de sous-titres dont l'`UID` est non nul et unique.
    uids: Vec<(u64, u64)>,
    /// Positions des éléments `Tags` de niveau 1 (connues dès `open()`, corps jamais lu à l'ouverture).
    tags_positions: Vec<u64>,
    /// Vrai une fois `Tags` lu (ou abandonné) au premier chargement de sous-titres par l'index.
    tags_loaded: bool,
    /// Nombre de blocs attendu d'après `Tags` (`NUMBER_OF_FRAMES`) pour chaque piste de sous-titres.
    expected_frames: Vec<(u64, u64)>,
}

#[derive(Debug, Clone, Copy)]
struct CueEntry {
    pts_us: i64,
    cluster_abs_pos: u64,
}

#[derive(Default)]
struct SeekTargets {
    info: Option<u64>,
    tracks: Option<u64>,
    cues: Option<u64>,
    chapters: Option<u64>,
    extra_seekheads: Vec<u64>,
}

struct SegmentIndex {
    /// Carte triée `(elem_start, id)` des éléments de premier niveau du `Segment`.
    top_level: Vec<(u64, u32)>,
    /// Positions de début des `Cluster` découverts au premier niveau (triées).
    cluster_positions: Vec<u64>,
    /// Nombre d'éléments `Attachments` sautés par `seek` sans lecture du corps.
    attachments_skipped: u32,
    /// Limite atteinte par le scan top-level (pour éviter un double comptage d'`Attachments`).
    scanned_end: u64,
    /// Indique qu'un `Cluster` de taille inconnue a interrompu la cartographie avant `segment_end`.
    has_unknown_cluster: bool,
}

/// Une `TrackEntry` lue : son numéro (unique dans `Tracks`), son `TrackInfo` et, selon la nature, la piste vidéo
/// sélectionnable ou la piste de sous-titres.
struct ParsedEntry {
    number: u64,
    uid: Option<u64>,
    all_uids: Vec<u64>,
    info: TrackInfo,
    video: Option<ParsedVideoTrack>,
    subtitle: Option<MkvSubtitleTrack>,
}

struct ParsedVideoTrack {
    track_number: u64,
    config: VideoTrackConfig,
    header_strip: Vec<u8>,
}

/// Jeton de position valide capturé avant une tentative de repositionnement réversible.
#[derive(Clone, Copy)]
struct CursorCheckpoint(u64);

/// Lecteur EBML bas niveau borné sur un `Read + Seek`.
struct EbmlCursor<R> {
    reader: R,
    pos: u64,
    pos_known: bool,
    len: u64,
    poisoned: Option<DemuxError>,
    /// Lectures groupées (balayage des sous-titres) : un appel système pour plusieurs octets, sans en lire un de trop.
    grouped: bool,
    /// Octets déjà lus, pas encore consommés : `ahead[ahead_from..ahead_to]`, à partir de `pos`.
    ahead: [u8; AHEAD_BYTES],
    ahead_from: usize,
    ahead_to: usize,
    /// Tampon de balayage (sous-titres uniquement, 64 Kio) : absorbe les petits sauts entre blocs sans `seek`.
    scan_buf: Option<Box<[u8]>>,
    scan_buf_paused: bool,
    scan_from: usize,
    scan_to: usize,
}

/// Taille du tampon de balayage sous-titres (libéré dès la fin de `scan_tracks`).
const SCAN_BUF_BYTES: usize = 64 * 1024;

/// Au plus la suite d'une taille EBML (7 octets) et le début d'un bloc (numéro de piste, décalage, drapeaux).
const AHEAD_BYTES: usize = 16;
/// Ce qu'un `SimpleBlock` fait toujours lire après sa taille.
const BLOCK_PREFIX_BYTES: usize = 4;

impl<R: Read + Seek> EbmlCursor<R> {
    fn new(mut reader: R) -> Result<Self, DemuxError> {
        let len = reader.seek(SeekFrom::End(0))?;
        let start = reader.seek(SeekFrom::Start(0))?;
        if start != 0 {
            return Err(DemuxError::Io(ErrorKind::InvalidData));
        }
        let ahead = [0; AHEAD_BYTES];
        Ok(Self {
            reader,
            pos: 0,
            pos_known: true,
            len,
            poisoned: None,
            grouped: false,
            ahead,
            ahead_from: 0,
            ahead_to: 0,
            scan_buf: None,
            scan_buf_paused: false,
            scan_from: 0,
            scan_to: 0,
        })
    }

    fn begin_scan_buffer(&mut self) {
        if self.len <= SCAN_BUF_BYTES as u64 {
            return;
        }
        self.ahead_from = 0;
        self.ahead_to = 0;
        self.scan_buf = Some(vec![0u8; SCAN_BUF_BYTES].into_boxed_slice());
        self.scan_buf_paused = false;
        self.scan_from = 0;
        self.scan_to = 0;
    }

    fn pause_scan_buffer(&mut self) {
        self.scan_buf_paused = true;
    }

    fn resume_scan_buffer(&mut self) {
        self.scan_buf_paused = false;
    }

    fn end_scan_buffer(&mut self) -> Result<(), DemuxError> {
        let had_buffer = self.scan_buf.is_some() || self.ahead_to > self.ahead_from;
        self.scan_buf = None;
        self.scan_buf_paused = false;
        self.scan_from = 0;
        self.scan_to = 0;
        self.ahead_from = 0;
        self.ahead_to = 0;
        // Garantis que la position réelle du lecteur est alignée sur `self.pos` même après une erreur.
        if had_buffer && self.pos_known && self.poisoned.is_none() {
            self.seek_raw(self.pos)?;
        }
        Ok(())
    }

    /// Avance jusqu'à `target` en réutilisant le tampon de balayage s'il couvre déjà la cible, sinon par `seek`.
    fn skip_to(&mut self, target: u64) -> Result<(), DemuxError> {
        self.check_usable()?;
        if target > self.len {
            return Err(DemuxError::Truncated);
        }
        if target == self.pos {
            return Ok(());
        }
        if self.scan_buf.is_some() {
            let buf_start = self.pos.saturating_sub(self.scan_from as u64);
            let buf_end = buf_start.saturating_add(self.scan_to as u64);
            if target >= buf_start && target <= buf_end {
                self.scan_from = (target - buf_start) as usize;
                self.pos = target;
                return Ok(());
            }
        }
        self.seek_raw(target)
    }

    fn check_usable(&self) -> Result<(), DemuxError> {
        if let Some(err) = self.poisoned {
            return Err(err);
        }
        if !self.pos_known {
            return Err(DemuxError::Io(ErrorKind::Other));
        }
        Ok(())
    }

    fn checkpoint(&self) -> Result<CursorCheckpoint, DemuxError> {
        self.check_usable()?;
        Ok(CursorCheckpoint(self.pos))
    }

    fn seek_to(&mut self, target: u64) -> Result<(), DemuxError> {
        self.check_usable()?;
        if target > self.len {
            return Err(DemuxError::Truncated);
        }
        if target != self.pos {
            return self.seek_raw(target);
        }
        Ok(())
    }

    fn restore(&mut self, checkpoint: CursorCheckpoint) -> Result<(), DemuxError> {
        self.seek_raw(checkpoint.0)?;
        self.poisoned = None;
        Ok(())
    }

    fn seek_raw(&mut self, target: u64) -> Result<(), DemuxError> {
        if target > self.len {
            let err = DemuxError::Truncated;
            self.pos_known = false;
            self.poisoned = Some(err);
            return Err(err);
        }
        (self.ahead_from, self.ahead_to) = (0, 0);
        (self.scan_from, self.scan_to) = (0, 0);
        // Le contrat de `std::io::Seek` ne garantit pas la position après une erreur :
        // tout échec invalide la position et marque le curseur inutilisable jusqu'à une
        // restauration réussie et prouvée via `restore`.
        self.pos_known = false;
        let actual = match self.reader.seek(SeekFrom::Start(target)) {
            Ok(pos) => pos,
            Err(e) => {
                let err = DemuxError::from(e);
                self.poisoned = Some(err);
                return Err(err);
            }
        };
        if actual != target {
            let err = DemuxError::Io(ErrorKind::InvalidData);
            self.poisoned = Some(err);
            return Err(err);
        }
        self.pos = actual;
        self.pos_known = true;
        Ok(())
    }

    fn read_exact_bounded(&mut self, mut buf: &mut [u8], limit: u64) -> Result<(), DemuxError> {
        self.check_usable()?;
        let end = self.pos.checked_add(buf.len() as u64).ok_or(DemuxError::MalformedData)?;
        if end > limit {
            return Err(DemuxError::Truncated);
        }
        if self.scan_buf.is_some() {
            while !buf.is_empty() {
                let avail = self.scan_to - self.scan_from;
                if avail > 0 {
                    let take = avail.min(buf.len());
                    if let (Some(to), Some(sb)) = (buf.get_mut(..take), self.scan_buf.as_deref())
                        && let Some(from) = sb.get(self.scan_from..self.scan_from + take)
                    {
                        to.copy_from_slice(from);
                    }
                    self.scan_from += take;
                    self.pos += take as u64;
                    buf = &mut buf[take..];
                    continue;
                }
                let room = usize::try_from(limit.min(self.len).saturating_sub(self.pos)).unwrap_or(usize::MAX);
                if room == 0 {
                    return Err(DemuxError::Truncated);
                }
                if buf.len() >= SCAN_BUF_BYTES || self.scan_buf_paused {
                    // Vide le tampon pour qu'un `skip_to` en arrière ne relise jamais d'anciens octets.
                    self.scan_from = 0;
                    self.scan_to = 0;
                    match self.reader.read(buf) {
                        Ok(0) => return Err(DemuxError::Truncated),
                        Ok(n) => {
                            self.pos += n as u64;
                            buf = &mut buf[n..];
                        }
                        Err(e) => return Err(DemuxError::from(e)),
                    }
                    continue;
                }
                let want = room.min(SCAN_BUF_BYTES);
                self.scan_from = 0;
                self.scan_to = 0;
                let Some(sb) = self.scan_buf.as_deref_mut() else {
                    return Err(DemuxError::Io(ErrorKind::Other));
                };
                match self.reader.read(&mut sb[..want]) {
                    Ok(0) => return Err(DemuxError::Truncated),
                    Ok(n) => self.scan_to = n,
                    Err(e) => return Err(DemuxError::from(e)),
                }
            }
            return Ok(());
        }
        let held = self.ahead.get(self.ahead_from..self.ahead_to).unwrap_or_default();
        let taken = held.len().min(buf.len());
        if let (Some(to), Some(from)) = (buf.get_mut(..taken), held.get(..taken)) {
            to.copy_from_slice(from);
        }
        self.ahead_from += taken;
        self.pos += taken as u64;
        buf = &mut buf[taken..];
        // On n'utilise pas `Read::read_exact` qui boucle indéfiniment sur `ErrorKind::Interrupted` :
        // une annulation doit remonter immédiatement (`DemuxError::Cancelled`).
        while !buf.is_empty() {
            match self.reader.read(buf) {
                Ok(0) => return Err(DemuxError::Truncated),
                Ok(n) => {
                    self.pos += n as u64;
                    buf = &mut buf[n..];
                }
                Err(e) => return Err(DemuxError::from(e)),
            }
        }
        Ok(())
    }

    /// En lectures groupées, lit d'un coup ce qui manque pour avoir `wanted` octets d'avance, sans passer `limit`.
    /// `wanted` ne compte que des octets que l'appelant lira de toute façon ; une fin de fichier est signalée par la
    /// lecture qui les demande.
    fn prefetch(&mut self, wanted: usize, limit: u64) -> Result<(), DemuxError> {
        if !self.grouped || self.scan_buf.is_some() {
            return Ok(());
        }
        self.check_usable()?;
        self.ahead.copy_within(self.ahead_from..self.ahead_to, 0);
        (self.ahead_from, self.ahead_to) = (0, self.ahead_to - self.ahead_from);
        let room = usize::try_from(limit.min(self.len).saturating_sub(self.pos)).unwrap_or(usize::MAX);
        let wanted = wanted.min(room).min(AHEAD_BYTES);
        while self.ahead_to < wanted {
            let Some(slot) = self.ahead.get_mut(self.ahead_to..wanted) else { break };
            match self.reader.read(slot) {
                Ok(0) => break,
                Ok(n) => self.ahead_to += n,
                Err(e) => return Err(DemuxError::from(e)),
            }
        }
        Ok(())
    }

    fn read_byte(&mut self, limit: u64) -> Result<u8, DemuxError> {
        let mut b = [0u8; 1];
        self.read_exact_bounded(&mut b, limit)?;
        Ok(b[0])
    }

    /// Lit un VINT EBML. Pour une taille (`mask_marker = true`), renvoie `None` si tous les bits
    /// utiles valent 1 (taille inconnue).
    fn read_vint(&mut self, limit: u64, mask_marker: bool) -> Result<Option<u64>, DemuxError> {
        let first = self.read_byte(limit)?;
        if first == 0 {
            return Err(DemuxError::MalformedData);
        }
        let width = first.leading_zeros() as usize + 1;
        if !mask_marker && width > 4 {
            return Err(DemuxError::MalformedData);
        }
        let mut val = if mask_marker {
            let mask = 0xFFu8.checked_shr(width as u32).unwrap_or(0);
            u64::from(first & mask)
        } else {
            u64::from(first)
        };
        if width > 1 {
            let mut rest = [0u8; 7];
            let tail = &mut rest[..width - 1];
            self.read_exact_bounded(tail, limit)?;
            for &next in &*tail {
                val = (val << 8) | u64::from(next);
            }
        }
        if mask_marker {
            let all_ones = (1u64 << (7 * width)) - 1;
            if val == all_ones {
                return Ok(None);
            }
        }
        Ok(Some(val))
    }

    fn read_header(&mut self, limit: u64) -> Result<(u32, Option<u64>), DemuxError> {
        // Un en-tête a au moins deux octets.
        self.prefetch(2, limit)?;
        let id = self.read_vint(limit, false)?.ok_or(DemuxError::MalformedData)?;
        let id = u32::try_from(id).map_err(|_| DemuxError::MalformedData)?;
        if self.grouped {
            self.prefetch(1, limit)?;
            let width = self.ahead.get(self.ahead_from).map_or(1, |first| first.leading_zeros() as usize + 1);
            let block = if id == ID_SIMPLE_BLOCK { BLOCK_PREFIX_BYTES } else { 0 };
            self.prefetch(width.min(8) + block, limit)?;
        }
        let size = self.read_vint(limit, true)?;
        Ok((id, size))
    }

    fn resolve_end(&self, size: Option<u64>, parent_end: u64, allow_unknown: bool) -> Result<u64, DemuxError> {
        match size {
            Some(sz) => {
                let end = self.pos.checked_add(sz).ok_or(DemuxError::MalformedData)?;
                if end > parent_end {
                    return Err(DemuxError::MalformedData);
                }
                Ok(end)
            }
            None if allow_unknown => Ok(parent_end),
            None => Err(DemuxError::MalformedData),
        }
    }

    fn read_uint(&mut self, size: u64, limit: u64) -> Result<u64, DemuxError> {
        if size > 8 {
            return Err(DemuxError::MalformedData);
        }
        let mut buf = [0u8; 8];
        let n = size as usize;
        self.read_exact_bounded(&mut buf[8 - n..], limit)?;
        Ok(u64::from_be_bytes(buf))
    }

    fn read_float(&mut self, size: u64, limit: u64) -> Result<f64, DemuxError> {
        match size {
            0 => Ok(0.0),
            4 => {
                let mut b = [0u8; 4];
                self.read_exact_bounded(&mut b, limit)?;
                Ok(f64::from(f32::from_be_bytes(b)))
            }
            8 => {
                let mut b = [0u8; 8];
                self.read_exact_bounded(&mut b, limit)?;
                Ok(f64::from_be_bytes(b))
            }
            _ => Err(DemuxError::MalformedData),
        }
    }

    fn read_bytes_bounded(&mut self, size: u64, max_len: usize, limit: u64) -> Result<Vec<u8>, DemuxError> {
        let n = usize::try_from(size).map_err(|_| DemuxError::LimitExceeded)?;
        if n > max_len {
            return Err(DemuxError::LimitExceeded);
        }
        let mut out = vec![0u8; n];
        self.read_exact_bounded(&mut out, limit)?;
        Ok(out)
    }
}

/// Démultiplexeur Matroska (`.mkv`) pour pistes vidéo H.264 et HEVC.
pub struct MkvDemuxer<R> {
    cursor: EbmlCursor<R>,
    config: VideoTrackConfig,
    tracks: Vec<TrackInfo>,
    subtitle_tracks: Box<[MkvSubtitleTrack]>,
    /// Plafond nommé qui a arrêté la dernière lecture de sous-titres (code seul).
    scan_cap: Option<utsushi_ipc::ErrorCode>,
    chapters: Vec<ChapterInfo>,
    video_track_number: u64,
    header_strip: Vec<u8>,
    timestamp_scale_ns: u64,
    segment_end: u64,
    first_cluster_pos: Option<u64>,
    cluster_positions: Vec<u64>,
    cues: Vec<CueEntry>,
    subtitle_meta: Box<SubtitleCueMeta>,
    scanned_end: u64,
    attachments_skipped: u32,
    current_cluster_end: Option<u64>,
    current_cluster_unknown_size: bool,
    current_cluster_ts: u64,
    pending_discontinuity: bool,
    at_eos: bool,
}

impl<R: Read + Seek> MkvDemuxer<R> {
    /// Ouvre un flux MKV, valide l'en-tête EBML, cartographie les éléments de premier niveau du
    /// `Segment`, lit `Info`, `Tracks`, `SeekHead` et `Cues`, puis positionne le lecteur sur le
    /// premier `Cluster`.
    pub fn open(reader: R) -> Result<Self, DemuxError> {
        let mut noop_cues = |_: bool| {};
        let mut noop_top = |_: bool| {};
        Self::open_with_hooks(reader, &mut noop_cues, &mut noop_top)
    }

    /// Variante utilisée par la sonde : `cues_hook(true/false)` signale les lectures qui analysent
    /// réellement un élément `Cues` de niveau 1 du Segment, et `top_level_hook(true/false)` signale
    /// la lecture des seuls en-têtes de premier niveau du Segment (jamais le corps des éléments).
    pub(crate) fn open_with_hooks(
        reader: R,
        cues_hook: &mut dyn FnMut(bool),
        top_level_hook: &mut dyn FnMut(bool),
    ) -> Result<Self, DemuxError> {
        let mut cursor = EbmlCursor::new(reader)?;
        parse_ebml_header(&mut cursor)?;
        let (segment_data_start, segment_end) = locate_segment(&mut cursor)?;

        // Passe 1 (CF2c-3) : parcours borné des en-têtes de premier niveau du Segment uniquement.
        // Aucun corps d'Attachments n'est lu ; la carte sert de liste blanche avant tout seek.
        let seg_index = scan_segment_top_level(&mut cursor, segment_data_start, segment_end, top_level_hook)?;
        let first_cluster_pos = seg_index.cluster_positions.first().copied();

        let mut budget = MAX_DEMUX_OPEN_ELEMENTS;
        let mut seek_targets = SeekTargets::default();
        let mut visited_seekheads: Vec<u64> = Vec::new();
        let mut timestamp_scale_ns: Option<u64> = None;
        let mut duration_ticks: Option<f64> = None;
        let mut video_track: Option<ParsedVideoTrack> = None;
        let mut parsed_tracks: Vec<TrackInfo> = Vec::new();
        let mut parsed_subtitles: Vec<MkvSubtitleTrack> = Vec::new();
        let mut subtitle_uids: Vec<(u64, u64)> = Vec::new();
        let mut parsed_chapters: Vec<ChapterInfo> = Vec::new();
        let mut chapters_seen = false;
        let mut raw_cues: Vec<RawCue> = Vec::new();
        let mut total_cues_bytes: u64 = 0;
        let mut total_cue_points: u32 = 0;
        let mut parsed_cues = false;

        // Passe 2 : lit les métadonnées situées avant le premier Cluster (en-têtes déjà validés).
        for &(elem_start, id) in &seg_index.top_level {
            if id == ID_CLUSTER {
                break;
            }
            match id {
                ID_SEEK_HEAD => {
                    cursor.seek_to(elem_start)?;
                    let (_, size) = cursor.read_header(segment_end)?;
                    let end = cursor.resolve_end(size, segment_end, false)?;
                    visited_seekheads.push(elem_start);
                    parse_seek_head(&mut cursor, end, segment_data_start, segment_end, &mut seek_targets, &mut budget)?;
                }
                ID_INFO => {
                    cursor.seek_to(elem_start)?;
                    let (_, size) = cursor.read_header(segment_end)?;
                    let end = cursor.resolve_end(size, segment_end, false)?;
                    let (scale, dur) = parse_info(&mut cursor, end, &mut budget)?;
                    timestamp_scale_ns = Some(scale);
                    duration_ticks = dur;
                }
                ID_TRACKS => {
                    cursor.seek_to(elem_start)?;
                    let (_, size) = cursor.read_header(segment_end)?;
                    let end = cursor.resolve_end(size, segment_end, false)?;
                    let (video, tracks, subtitles, uids) = parse_tracks(&mut cursor, end, &mut budget)?;
                    video_track = Some(video);
                    parsed_tracks = tracks;
                    parsed_subtitles = subtitles;
                    subtitle_uids = uids;
                }
                ID_CUES => {
                    cursor.seek_to(elem_start)?;
                    let (_, size) = cursor.read_header(segment_end)?;
                    let sz = size.ok_or(DemuxError::MalformedData)?;
                    total_cues_bytes = total_cues_bytes.checked_add(sz).ok_or(DemuxError::IndexTooLarge)?;
                    if total_cues_bytes > MAX_INDEX_BYTES {
                        return Err(DemuxError::IndexTooLarge);
                    }
                    let end = cursor.resolve_end(Some(sz), segment_end, false)?;
                    cues_hook(true);
                    cursor.begin_scan_buffer();
                    let parsed = parse_cues(
                        &mut cursor,
                        end,
                        segment_data_start,
                        segment_end,
                        &mut total_cue_points,
                        &mut raw_cues,
                    );
                    let ended = cursor.end_scan_buffer();
                    cues_hook(false);
                    parsed?;
                    ended?;
                    parsed_cues = true;
                }
                ID_CHAPTERS if !chapters_seen => {
                    cursor.seek_to(elem_start)?;
                    let (_, size) = cursor.read_header(segment_end)?;
                    let end = cursor.resolve_end(size, segment_end, false)?;
                    parsed_chapters = parse_chapters(&mut cursor, end, &mut budget)?;
                    chapters_seen = true;
                }
                _ => {}
            }
        }

        // Suit les SeekHead secondaires en validant chaque cible contre la carte AVANT toute lecture.
        let mut sh_idx = 0usize;
        while sh_idx < seek_targets.extra_seekheads.len() {
            let target = seek_targets.extra_seekheads[sh_idx];
            sh_idx += 1;
            if is_unverifiable_offset(&seg_index, target) {
                continue;
            }
            if visited_seekheads.contains(&target)
                || lookup_top_level(&seg_index.top_level, target) != Some(ID_SEEK_HEAD)
            {
                return Err(DemuxError::MalformedData);
            }
            if visited_seekheads.len() >= MAX_SEEKHEAD_ENTRIES as usize {
                return Err(DemuxError::LimitExceeded);
            }
            visited_seekheads.push(target);
            cursor.seek_to(target)?;
            let (_, size) = cursor.read_header(segment_end)?;
            let end = cursor.resolve_end(size, segment_end, false)?;
            parse_seek_head(&mut cursor, end, segment_data_start, segment_end, &mut seek_targets, &mut budget)?;
        }

        // Valide et complète Info, Tracks et Cues via SeekHead (liste blanche top_level avant lecture).
        // Les offsets situés au-delà d'un Cluster de taille inconnue sont ignorés sans lecture.
        if let Some(pos) = seek_targets.info
            && !is_unverifiable_offset(&seg_index, pos)
        {
            if lookup_top_level(&seg_index.top_level, pos) != Some(ID_INFO) {
                return Err(DemuxError::MalformedData);
            }
            if timestamp_scale_ns.is_none() {
                cursor.seek_to(pos)?;
                let (_, size) = cursor.read_header(segment_end)?;
                let end = cursor.resolve_end(size, segment_end, false)?;
                let (scale, dur) = parse_info(&mut cursor, end, &mut budget)?;
                timestamp_scale_ns = Some(scale);
                duration_ticks = dur;
            }
        }
        if let Some(pos) = seek_targets.tracks
            && !is_unverifiable_offset(&seg_index, pos)
        {
            if lookup_top_level(&seg_index.top_level, pos) != Some(ID_TRACKS) {
                return Err(DemuxError::MalformedData);
            }
            if video_track.is_none() {
                cursor.seek_to(pos)?;
                let (_, size) = cursor.read_header(segment_end)?;
                let end = cursor.resolve_end(size, segment_end, false)?;
                let (video, tracks, subtitles, uids) = parse_tracks(&mut cursor, end, &mut budget)?;
                video_track = Some(video);
                parsed_tracks = tracks;
                parsed_subtitles = subtitles;
                subtitle_uids = uids;
            }
        }
        if let Some(pos) = seek_targets.cues
            && !is_unverifiable_offset(&seg_index, pos)
        {
            if lookup_top_level(&seg_index.top_level, pos) != Some(ID_CUES) {
                return Err(DemuxError::MalformedData);
            }
            if !parsed_cues {
                cursor.seek_to(pos)?;
                let (_, size) = cursor.read_header(segment_end)?;
                let sz = size.ok_or(DemuxError::MalformedData)?;
                total_cues_bytes = total_cues_bytes.checked_add(sz).ok_or(DemuxError::IndexTooLarge)?;
                if total_cues_bytes > MAX_INDEX_BYTES {
                    return Err(DemuxError::IndexTooLarge);
                }
                let end = cursor.resolve_end(Some(sz), segment_end, false)?;
                cues_hook(true);
                cursor.begin_scan_buffer();
                let parsed =
                    parse_cues(&mut cursor, end, segment_data_start, segment_end, &mut total_cue_points, &mut raw_cues);
                let ended = cursor.end_scan_buffer();
                cues_hook(false);
                parsed?;
                ended?;
            }
        }
        if !chapters_seen {
            let chapters_pos = if let Some(pos) = seek_targets.chapters
                && !is_unverifiable_offset(&seg_index, pos)
            {
                if lookup_top_level(&seg_index.top_level, pos) != Some(ID_CHAPTERS) {
                    return Err(DemuxError::MalformedData);
                }
                Some(pos)
            } else {
                seg_index.top_level.iter().find(|&&(_, id)| id == ID_CHAPTERS).map(|&(pos, _)| pos)
            };
            if let Some(pos) = chapters_pos {
                cursor.seek_to(pos)?;
                let (_, size) = cursor.read_header(segment_end)?;
                let end = cursor.resolve_end(size, segment_end, false)?;
                parsed_chapters = parse_chapters(&mut cursor, end, &mut budget)?;
            }
        }
        let tags_positions: Vec<u64> =
            seg_index.top_level.iter().filter(|&&(_, id)| id == ID_TAGS).map(|&(pos, _)| pos).collect();

        let mut track = video_track.ok_or(DemuxError::NoVideoTrack)?;
        let scale_ns = timestamp_scale_ns.unwrap_or(DEFAULT_TIMESTAMP_SCALE_NS);
        if scale_ns == 0 {
            return Err(DemuxError::InvalidTimestamp);
        }
        if let Some(ticks) = duration_ticks {
            if !ticks.is_finite() || ticks < 0.0 {
                return Err(DemuxError::InvalidTimestamp);
            }
            let us = (ticks * (scale_ns as f64) / 1000.0).round();
            if us.is_finite() && us >= 0.0 && us <= (u64::MAX as f64) {
                track.config.duration_us = us as u64;
            }
        }

        // Convertit les Cues de la piste vidéo sélectionnée en microsecondes et trie par PTS.
        // CF2c-3 : chaque offset de Cues doit être exactement le début d'un Cluster connu (aucune lecture).
        let mut cues = Vec::new();
        let mut subtitle_cue_clusters: Vec<(u64, Vec<SubtitleCueRef>)> = Vec::new();
        for rc in raw_cues {
            if seg_index.cluster_positions.binary_search(&rc.cluster_abs_pos).is_err() {
                if is_unverifiable_offset(&seg_index, rc.cluster_abs_pos) {
                    continue;
                }
                return Err(DemuxError::MalformedData);
            }
            if rc.track == track.track_number {
                let pts_us = ticks_to_us(i128::from(rc.cue_time), scale_ns)?;
                cues.push(CueEntry { pts_us, cluster_abs_pos: rc.cluster_abs_pos });
            } else if parsed_subtitles.iter().any(|s| !s.ambiguous && s.track_number == rc.track) {
                let cue_ref = SubtitleCueRef { cluster_abs_pos: rc.cluster_abs_pos, rel_pos: rc.rel_pos };
                if let Some((_, list)) = subtitle_cue_clusters.iter_mut().find(|(t, _)| *t == rc.track) {
                    list.push(cue_ref);
                } else {
                    subtitle_cue_clusters.push((rc.track, vec![cue_ref]));
                }
            }
        }
        cues.sort_by_key(|c| c.pts_us);
        for (_, list) in &mut subtitle_cue_clusters {
            list.sort_by_key(|r| (r.cluster_abs_pos, r.rel_pos));
            list.dedup_by_key(|r| (r.cluster_abs_pos, r.rel_pos));
        }
        subtitle_uids
            .retain(|(track_num, _)| parsed_subtitles.iter().any(|s| !s.ambiguous && s.track_number == *track_num));

        // CF2c-2 : sondage borné du premier bloc vidéo dès l'ouverture (refus si lacé ou introuvable dans la borne).
        if let Some(cluster_pos) = first_cluster_pos {
            probe_first_video_block_lacing(&mut cursor, cluster_pos, segment_end, track.track_number)?;
        }

        // Repositionne au premier Cluster (ou en fin de segment si aucun Cluster).
        let start_pos = first_cluster_pos.unwrap_or(segment_end);
        cursor.seek_to(start_pos)?;

        Ok(Self {
            cursor,
            config: track.config,
            tracks: parsed_tracks,
            subtitle_tracks: parsed_subtitles.into_boxed_slice(),
            scan_cap: None,
            chapters: parsed_chapters,
            video_track_number: track.track_number,
            header_strip: track.header_strip,
            timestamp_scale_ns: scale_ns,
            segment_end,
            first_cluster_pos,
            cluster_positions: seg_index.cluster_positions,
            cues,
            subtitle_meta: Box::new(SubtitleCueMeta {
                cue_clusters: subtitle_cue_clusters,
                uids: subtitle_uids,
                tags_positions,
                tags_loaded: false,
                expected_frames: Vec::new(),
            }),
            scanned_end: seg_index.scanned_end,
            attachments_skipped: seg_index.attachments_skipped,
            current_cluster_end: None,
            current_cluster_unknown_size: false,
            current_cluster_ts: 0,
            pending_discontinuity: false,
            at_eos: first_cluster_pos.is_none(),
        })
    }

    /// Configuration de la piste vidéo sélectionnée.
    pub fn video_config(&self) -> &VideoTrackConfig {
        &self.config
    }

    /// Liste bornée des pistes déclarées dans `Tracks` (au plus `MAX_TRACKS`).
    pub fn tracks(&self) -> &[TrackInfo] {
        &self.tracks
    }

    /// Liste bornée des chapitres de la première édition de `Chapters` (au plus `MAX_CHAPTERS`, triés par temps).
    pub fn chapters(&self) -> &[ChapterInfo] {
        &self.chapters
    }

    /// Nombre d'entrées d'index (`Cues`) retenues pour la piste vidéo.
    pub fn cues_count(&self) -> usize {
        self.cues.len()
    }

    /// Nombre d'éléments `Attachments` sautés par `seek` sans lecture de contenu.
    pub fn attachments_skipped(&self) -> u32 {
        self.attachments_skipped
    }

    /// Lit le paquet vidéo suivant dans l'ordre du conteneur. Renvoie `Ok(None)` en fin de flux.
    pub fn next_packet(&mut self) -> Result<Option<DemuxPacket>, DemuxError> {
        self.cursor.check_usable()?;
        if self.at_eos {
            return Ok(None);
        }
        let mut steps = MAX_DEMUX_STEP_ELEMENTS;
        loop {
            tick_budget(&mut steps)?;
            if let Some(cluster_end) = self.current_cluster_end {
                if self.cursor.pos >= cluster_end {
                    self.current_cluster_end = None;
                    self.current_cluster_unknown_size = false;
                    continue;
                }
                let elem_start = self.cursor.pos;
                let (id, size) = self.cursor.read_header(cluster_end)?;
                if self.current_cluster_unknown_size
                    && matches!(
                        id,
                        ID_CLUSTER
                            | ID_CUES
                            | ID_ATTACHMENTS
                            | ID_CHAPTERS
                            | ID_TAGS
                            | ID_SEEK_HEAD
                            | ID_INFO
                            | ID_TRACKS
                    )
                {
                    self.cursor.seek_to(elem_start)?;
                    self.current_cluster_end = None;
                    self.current_cluster_unknown_size = false;
                    continue;
                }
                match id {
                    ID_CLUSTER_TIMESTAMP => {
                        let sz = size.ok_or(DemuxError::MalformedData)?;
                        self.current_cluster_ts = self.cursor.read_uint(sz, cluster_end)?;
                    }
                    ID_SIMPLE_BLOCK => {
                        let sz = size.ok_or(DemuxError::MalformedData)?;
                        if sz > MAX_VIDEO_PACKET_BYTES as u64 {
                            return Err(DemuxError::PacketTooLarge);
                        }
                        let end = self.cursor.resolve_end(Some(sz), cluster_end, false)?;
                        if let Some(pkt) = self.read_block_payload(end, true)? {
                            self.cursor.seek_to(end)?;
                            return Ok(Some(pkt));
                        }
                        self.cursor.seek_to(end)?;
                    }
                    ID_BLOCK_GROUP => {
                        let end = self.cursor.resolve_end(size, cluster_end, false)?;
                        if let Some(pkt) = self.read_block_group(end, &mut steps)? {
                            self.cursor.seek_to(end)?;
                            return Ok(Some(pkt));
                        }
                        self.cursor.seek_to(end)?;
                    }
                    _ => {
                        let end = self.cursor.resolve_end(size, cluster_end, false)?;
                        self.cursor.seek_to(end)?;
                    }
                }
            } else {
                if self.cursor.pos >= self.segment_end {
                    self.at_eos = true;
                    return Ok(None);
                }
                let elem_start = self.cursor.pos;
                let (id, size) = self.cursor.read_header(self.segment_end)?;
                match id {
                    ID_CLUSTER => {
                        let end = self.cursor.resolve_end(size, self.segment_end, true)?;
                        self.current_cluster_end = Some(end);
                        self.current_cluster_unknown_size = size.is_none();
                        self.current_cluster_ts = 0;
                    }
                    ID_ATTACHMENTS => {
                        let end = self.cursor.resolve_end(size, self.segment_end, false)?;
                        if elem_start >= self.scanned_end {
                            self.attachments_skipped = self.attachments_skipped.saturating_add(1);
                        }
                        self.cursor.seek_to(end)?;
                    }
                    _ => {
                        let end = self.cursor.resolve_end(size, self.segment_end, false)?;
                        self.cursor.seek_to(end)?;
                    }
                }
            }
        }
    }

    /// Repositionne le démultiplexeur via `Cues` sur l'image clé la plus proche `<= target_us`.
    /// En cas de refus ou d'erreur, l'état de lecture et la position du curseur restent inchangés ;
    /// si la restauration du curseur échoue, le démultiplexeur est marqué inutilisable.
    pub fn seek(&mut self, target_us: i64) -> Result<(), DemuxError> {
        self.cursor.check_usable()?;
        let idx = self.cues.partition_point(|c| c.pts_us <= target_us);
        let target_pos = if idx > 0 {
            self.cues[idx - 1].cluster_abs_pos
        } else if let Some(first) = self.first_cluster_pos {
            first
        } else {
            self.current_cluster_end = None;
            self.current_cluster_unknown_size = false;
            self.current_cluster_ts = 0;
            self.pending_discontinuity = true;
            self.at_eos = true;
            return Ok(());
        };
        if self.cluster_positions.binary_search(&target_pos).is_err() {
            return Err(DemuxError::MalformedData);
        }
        let checkpoint = self.cursor.checkpoint()?;
        let res = (|| -> Result<(u64, bool), DemuxError> {
            self.cursor.seek_to(target_pos)?;
            let (id, size) = self.cursor.read_header(self.segment_end)?;
            if id != ID_CLUSTER {
                return Err(DemuxError::MalformedData);
            }
            let end = self.cursor.resolve_end(size, self.segment_end, true)?;
            Ok((end, size.is_none()))
        })();
        let (end, unknown_size) = match res {
            Ok(v) => v,
            Err(e) => {
                if let Err(restore_err) = self.cursor.restore(checkpoint) {
                    self.current_cluster_end = None;
                    self.current_cluster_unknown_size = false;
                    return Err(restore_err);
                }
                return Err(e);
            }
        };
        self.current_cluster_end = Some(end);
        self.current_cluster_unknown_size = unknown_size;
        self.current_cluster_ts = 0;
        self.pending_discontinuity = true;
        self.at_eos = false;
        Ok(())
    }

    /// Restitue le lecteur sous-jacent.
    pub fn into_inner(self) -> R {
        self.cursor.reader
    }

    fn read_block_payload(&mut self, block_end: u64, is_simple_block: bool) -> Result<Option<DemuxPacket>, DemuxError> {
        let track_num = self.cursor.read_vint(block_end, true)?.ok_or(DemuxError::MalformedData)?;
        if track_num == 0 {
            return Err(DemuxError::MalformedData);
        }
        let mut hdr = [0u8; 3];
        if self.cursor.pos.checked_add(3).is_none_or(|e| e > block_end) {
            return Err(DemuxError::MalformedData);
        }
        self.cursor.read_exact_bounded(&mut hdr, block_end)?;
        if track_num != self.video_track_number {
            return Ok(None);
        }
        let rel_ts = i16::from_be_bytes([hdr[0], hdr[1]]);
        let flags = hdr[2];
        // CF2c-2 : lacing vidéo (bits 1..2 non nuls) strictement refusé ; la lecture s'arrête proprement.
        if (flags & 0x06) != 0 {
            self.current_cluster_end = None;
            self.current_cluster_unknown_size = false;
            self.at_eos = true;
            return Err(DemuxError::UnsupportedLacing);
        }
        let keyframe = is_simple_block && (flags & 0x80) != 0;
        let payload_len =
            usize::try_from(block_end.saturating_sub(self.cursor.pos)).map_err(|_| DemuxError::PacketTooLarge)?;
        let total_len = self.header_strip.len().checked_add(payload_len).ok_or(DemuxError::PacketTooLarge)?;
        if total_len > MAX_VIDEO_PACKET_BYTES {
            return Err(DemuxError::PacketTooLarge);
        }
        let ticks =
            i128::from(self.current_cluster_ts).checked_add(i128::from(rel_ts)).ok_or(DemuxError::InvalidTimestamp)?;
        let pts_us = ticks_to_us(ticks, self.timestamp_scale_ns)?;

        let mut data = Vec::with_capacity(total_len);
        data.extend_from_slice(&self.header_strip);
        let start = data.len();
        data.resize(total_len, 0);
        self.cursor.read_exact_bounded(&mut data[start..], block_end)?;
        let discontinuity = std::mem::take(&mut self.pending_discontinuity);
        Ok(Some(DemuxPacket { pts_us, dts_us: None, is_keyframe: keyframe, discontinuity, data }))
    }

    fn read_block_group(&mut self, group_end: u64, steps: &mut u32) -> Result<Option<DemuxPacket>, DemuxError> {
        let mut packet: Option<DemuxPacket> = None;
        let mut has_reference = false;
        while self.cursor.pos < group_end {
            tick_budget(steps)?;
            let (id, size) = self.cursor.read_header(group_end)?;
            match id {
                ID_BLOCK => {
                    let sz = size.ok_or(DemuxError::MalformedData)?;
                    if sz > MAX_VIDEO_PACKET_BYTES as u64 {
                        return Err(DemuxError::PacketTooLarge);
                    }
                    let end = self.cursor.resolve_end(Some(sz), group_end, false)?;
                    if let Some(pkt) = self.read_block_payload(end, false)? {
                        packet = Some(pkt);
                    }
                    self.cursor.seek_to(end)?;
                }
                ID_REFERENCE_BLOCK => {
                    let end = self.cursor.resolve_end(size, group_end, false)?;
                    has_reference = true;
                    self.cursor.seek_to(end)?;
                }
                _ => {
                    let end = self.cursor.resolve_end(size, group_end, false)?;
                    self.cursor.seek_to(end)?;
                }
            }
        }
        if let Some(pkt) = &mut packet {
            pkt.is_keyframe = !has_reference;
        }
        Ok(packet)
    }
}

// --- Fonctions de parsing bornées ------------------------------------------------------------------

fn tick_budget(budget: &mut u32) -> Result<(), DemuxError> {
    if *budget == 0 {
        return Err(DemuxError::LimitExceeded);
    }
    *budget -= 1;
    Ok(())
}

fn ticks_to_us(ticks: i128, scale_ns: u64) -> Result<i64, DemuxError> {
    let ns = ticks.checked_mul(i128::from(scale_ns)).ok_or(DemuxError::InvalidTimestamp)?;
    let us = ns / 1000;
    let us = i64::try_from(us).map_err(|_| DemuxError::InvalidTimestamp)?;
    let abs_us = us.checked_abs().ok_or(DemuxError::InvalidTimestamp)?;
    if abs_us > MAX_POSITION_US {
        return Err(DemuxError::InvalidTimestamp);
    }
    Ok(us)
}

fn lookup_top_level(top_level: &[(u64, u32)], pos: u64) -> Option<u32> {
    top_level.binary_search_by_key(&pos, |&(p, _)| p).ok().map(|i| top_level[i].1)
}

fn is_unverifiable_offset(seg_index: &SegmentIndex, pos: u64) -> bool {
    seg_index.has_unknown_cluster && pos >= seg_index.scanned_end
}

/// Parcourt de façon bornée les en-têtes des éléments de premier niveau du `Segment` en sautant
/// tous les corps par leur taille (CF2c-3 : aucun octet du corps d'`Attachments` n'est jamais lu).
fn scan_segment_top_level<R: Read + Seek>(
    cursor: &mut EbmlCursor<R>,
    segment_data_start: u64,
    segment_end: u64,
    top_level_hook: &mut dyn FnMut(bool),
) -> Result<SegmentIndex, DemuxError> {
    cursor.seek_to(segment_data_start)?;
    let mut cluster_budget = MAX_DEMUX_OPEN_ELEMENTS;
    let mut other_budget = crate::limits::MAX_EBML_ELEMENTS;
    let mut depth_budget = MAX_DEMUX_OPEN_ELEMENTS;
    let mut top_level = Vec::new();
    let mut cluster_positions = Vec::new();
    let mut attachments_skipped = 0u32;
    let mut total_cues_bytes = 0u64;

    while cursor.pos < segment_end {
        let elem_start = cursor.pos;
        // Seul l'en-tête EBML de premier niveau utilise le budget dédié ; le corps reste dans MAX_BYTES_READ.
        top_level_hook(true);
        let header = cursor.read_header(segment_end);
        top_level_hook(false);
        let (id, size) = header?;
        if id == ID_CLUSTER {
            tick_budget(&mut cluster_budget)?;
        } else {
            tick_budget(&mut other_budget)?;
        }
        top_level.push((elem_start, id));
        match id {
            ID_CLUSTER => {
                cluster_positions.push(elem_start);
                if size.is_none() {
                    // Cluster de taille inconnue : impossible de sauter son corps sans lire son contenu.
                    // Les offsets SeekHead/Cue au-delà de `scanned_end` seront ignorés sans lecture.
                    return Ok(SegmentIndex {
                        top_level,
                        cluster_positions,
                        attachments_skipped,
                        scanned_end: cursor.pos,
                        has_unknown_cluster: true,
                    });
                }
                let end = cursor.resolve_end(size, segment_end, false)?;
                cursor.seek_to(end)?;
            }
            ID_ATTACHMENTS => {
                let end = cursor.resolve_end(size, segment_end, false)?;
                attachments_skipped = attachments_skipped.saturating_add(1);
                cursor.seek_to(end)?;
            }
            ID_CUES => {
                let sz = size.ok_or(DemuxError::MalformedData)?;
                total_cues_bytes = total_cues_bytes.checked_add(sz).ok_or(DemuxError::IndexTooLarge)?;
                if total_cues_bytes > MAX_INDEX_BYTES {
                    return Err(DemuxError::IndexTooLarge);
                }
                let end = cursor.resolve_end(Some(sz), segment_end, false)?;
                cursor.seek_to(end)?;
            }
            ID_SEGMENT => {
                let end = cursor.resolve_end(size, segment_end, false)?;
                check_nested_depth(cursor, end, 2, &mut depth_budget)?;
                cursor.seek_to(end)?;
            }
            _ => {
                let end = cursor.resolve_end(size, segment_end, false)?;
                cursor.seek_to(end)?;
            }
        }
    }

    Ok(SegmentIndex {
        top_level,
        cluster_positions,
        attachments_skipped,
        scanned_end: cursor.pos,
        has_unknown_cluster: false,
    })
}

/// Inspecte de manière bornée l'en-tête du premier bloc vidéo à partir du premier `Cluster`
/// pour refuser le lacing vidéo dès l'ouverture (CF2c-2), sans lire de charge utile.
/// Renvoie `LimitExceeded` si aucun bloc vidéo n'est atteint dans la borne (jamais d'acceptation silencieuse).
fn probe_first_video_block_lacing<R: Read + Seek>(
    cursor: &mut EbmlCursor<R>,
    first_cluster_pos: u64,
    segment_end: u64,
    video_track_number: u64,
) -> Result<(), DemuxError> {
    cursor.seek_to(first_cluster_pos)?;
    let mut steps = MAX_DEMUX_STEP_ELEMENTS;
    let mut current_cluster_end: Option<u64> = None;
    let mut current_cluster_unknown = false;

    loop {
        tick_budget(&mut steps)?;
        if let Some(cluster_end) = current_cluster_end {
            if cursor.pos >= cluster_end {
                current_cluster_end = None;
                current_cluster_unknown = false;
                continue;
            }
            let elem_start = cursor.pos;
            let (id, size) = cursor.read_header(cluster_end)?;
            if current_cluster_unknown
                && matches!(
                    id,
                    ID_CLUSTER | ID_CUES | ID_ATTACHMENTS | ID_CHAPTERS | ID_TAGS | ID_SEEK_HEAD | ID_INFO | ID_TRACKS
                )
            {
                cursor.seek_to(elem_start)?;
                current_cluster_end = None;
                current_cluster_unknown = false;
                continue;
            }
            match id {
                ID_SIMPLE_BLOCK => {
                    let sz = size.ok_or(DemuxError::MalformedData)?;
                    if sz > MAX_VIDEO_PACKET_BYTES as u64 {
                        return Err(DemuxError::PacketTooLarge);
                    }
                    let end = cursor.resolve_end(Some(sz), cluster_end, false)?;
                    if let Some(laced) = inspect_block_lacing(cursor, end, video_track_number)? {
                        return if laced { Err(DemuxError::UnsupportedLacing) } else { Ok(()) };
                    }
                    cursor.seek_to(end)?;
                }
                ID_BLOCK_GROUP => {
                    let end = cursor.resolve_end(size, cluster_end, false)?;
                    while cursor.pos < end {
                        tick_budget(&mut steps)?;
                        let (bid, bsize) = cursor.read_header(end)?;
                        if bid == ID_BLOCK {
                            let bsz = bsize.ok_or(DemuxError::MalformedData)?;
                            if bsz > MAX_VIDEO_PACKET_BYTES as u64 {
                                return Err(DemuxError::PacketTooLarge);
                            }
                            let bend = cursor.resolve_end(Some(bsz), end, false)?;
                            if let Some(laced) = inspect_block_lacing(cursor, bend, video_track_number)? {
                                return if laced { Err(DemuxError::UnsupportedLacing) } else { Ok(()) };
                            }
                            cursor.seek_to(bend)?;
                        } else {
                            let bend = cursor.resolve_end(bsize, end, false)?;
                            cursor.seek_to(bend)?;
                        }
                    }
                    cursor.seek_to(end)?;
                }
                _ => {
                    let end = cursor.resolve_end(size, cluster_end, false)?;
                    cursor.seek_to(end)?;
                }
            }
        } else {
            if cursor.pos >= segment_end {
                return Ok(());
            }
            let (id, size) = cursor.read_header(segment_end)?;
            if id == ID_CLUSTER {
                let end = cursor.resolve_end(size, segment_end, true)?;
                current_cluster_end = Some(end);
                current_cluster_unknown = size.is_none();
            } else {
                // Saute strictement par seek (y compris Attachments) sans lire le corps.
                let end = cursor.resolve_end(size, segment_end, false)?;
                cursor.seek_to(end)?;
            }
        }
    }
}

fn inspect_block_lacing<R: Read + Seek>(
    cursor: &mut EbmlCursor<R>,
    block_end: u64,
    video_track_number: u64,
) -> Result<Option<bool>, DemuxError> {
    let track_num = cursor.read_vint(block_end, true)?.ok_or(DemuxError::MalformedData)?;
    if track_num == 0 {
        return Err(DemuxError::MalformedData);
    }
    if cursor.pos.checked_add(3).is_none_or(|e| e > block_end) {
        return Err(DemuxError::MalformedData);
    }
    let mut hdr = [0u8; 3];
    cursor.read_exact_bounded(&mut hdr, block_end)?;
    if track_num != video_track_number {
        return Ok(None);
    }
    Ok(Some((hdr[2] & 0x06) != 0))
}

fn parse_ebml_header<R: Read + Seek>(cursor: &mut EbmlCursor<R>) -> Result<(), DemuxError> {
    if cursor.len < 4 {
        return Err(DemuxError::Truncated);
    }
    let mut magic = [0u8; 4];
    cursor.read_exact_bounded(&mut magic, cursor.len)?;
    if magic != ID_EBML.to_be_bytes() {
        return Err(DemuxError::UnsupportedContainer);
    }
    let size = cursor.read_vint(cursor.len, true)?.ok_or(DemuxError::MalformedData)?;
    if size > MAX_EBML_HEADER_SIZE {
        return Err(DemuxError::LimitExceeded);
    }
    let header_end = cursor.pos.checked_add(size).ok_or(DemuxError::MalformedData)?;
    if header_end > cursor.len {
        return Err(DemuxError::Truncated);
    }

    let mut doctype: Option<Vec<u8>> = None;
    let mut elems = 64u32;
    while cursor.pos < header_end {
        tick_budget(&mut elems)?;
        let (id, sz) = cursor.read_header(header_end)?;
        let end = cursor.resolve_end(sz, header_end, false)?;
        if id == ID_DOC_TYPE {
            let raw = cursor.read_bytes_bounded(end - cursor.pos, MAX_DOC_TYPE_BYTES, end)?;
            // Retire les éventuels octets nuls de remplissage en fin de chaîne EBML.
            let trimmed = raw.into_iter().take_while(|&b| b != 0).collect();
            doctype = Some(trimmed);
        }
        cursor.seek_to(end)?;
    }

    match doctype.as_deref() {
        Some(b"matroska") => Ok(()),
        _ => Err(DemuxError::UnsupportedContainer),
    }
}

fn locate_segment<R: Read + Seek>(cursor: &mut EbmlCursor<R>) -> Result<(u64, u64), DemuxError> {
    let mut skipped = 16u32;
    while cursor.pos < cursor.len {
        tick_budget(&mut skipped)?;
        let (id, size) = cursor.read_header(cursor.len)?;
        if id == ID_SEGMENT {
            let data_start = cursor.pos;
            let end = cursor.resolve_end(size, cursor.len, true)?;
            return Ok((data_start, end));
        }
        let end = cursor.resolve_end(size, cursor.len, false)?;
        cursor.seek_to(end)?;
    }
    Err(DemuxError::Truncated)
}

fn check_nested_depth<R: Read + Seek>(
    cursor: &mut EbmlCursor<R>,
    initial_end: u64,
    start_depth: usize,
    budget: &mut u32,
) -> Result<(), DemuxError> {
    if start_depth > MAX_EBML_DEPTH {
        return Err(DemuxError::NestingTooDeep);
    }
    let mut stack = vec![initial_end];
    while let Some(&limit) = stack.last() {
        if cursor.pos >= limit {
            stack.pop();
            continue;
        }
        tick_budget(budget)?;
        let (id, size) = cursor.read_header(limit)?;
        let end = cursor.resolve_end(size, limit, false)?;
        if id == ID_SEGMENT {
            let next_depth = start_depth + stack.len();
            if next_depth > MAX_EBML_DEPTH {
                return Err(DemuxError::NestingTooDeep);
            }
            stack.push(end);
        } else {
            cursor.seek_to(end)?;
        }
    }
    Ok(())
}

fn parse_seek_head<R: Read + Seek>(
    cursor: &mut EbmlCursor<R>,
    end: u64,
    segment_data_start: u64,
    segment_end: u64,
    targets: &mut SeekTargets,
    budget: &mut u32,
) -> Result<(), DemuxError> {
    let mut entries = 0u32;
    while cursor.pos < end {
        tick_budget(budget)?;
        let (id, size) = cursor.read_header(end)?;
        let elem_end = cursor.resolve_end(size, end, false)?;
        if id == ID_SEEK {
            entries += 1;
            if entries > MAX_SEEKHEAD_ENTRIES {
                return Err(DemuxError::LimitExceeded);
            }
            let mut seek_id: Option<u32> = None;
            let mut seek_pos: Option<u64> = None;
            while cursor.pos < elem_end {
                tick_budget(budget)?;
                let (cid, csz) = cursor.read_header(elem_end)?;
                let cend = cursor.resolve_end(csz, elem_end, false)?;
                match cid {
                    ID_SEEK_ID => {
                        let raw = cursor.read_bytes_bounded(cend - cursor.pos, 4, cend)?;
                        if raw.is_empty() || raw.len() > 4 {
                            return Err(DemuxError::MalformedData);
                        }
                        let mut v = 0u32;
                        for b in raw {
                            v = (v << 8) | u32::from(b);
                        }
                        seek_id = Some(v);
                    }
                    ID_SEEK_POSITION => {
                        seek_pos = Some(cursor.read_uint(cend - cursor.pos, cend)?);
                    }
                    _ => {}
                }
                cursor.seek_to(cend)?;
            }
            if let (Some(sid), Some(rel)) = (seek_id, seek_pos) {
                let abs = segment_data_start.checked_add(rel).ok_or(DemuxError::MalformedData)?;
                if abs >= segment_end {
                    return Err(DemuxError::MalformedData);
                }
                match sid {
                    ID_INFO => targets.info = Some(abs),
                    ID_TRACKS => targets.tracks = Some(abs),
                    ID_CUES => targets.cues = Some(abs),
                    ID_CHAPTERS => targets.chapters = Some(abs),
                    ID_SEEK_HEAD => targets.extra_seekheads.push(abs),
                    _ => {}
                }
            }
        }
        cursor.seek_to(elem_end)?;
    }
    Ok(())
}

/// Lit les chapitres de la première `EditionEntry` d'un bloc `Chapters` (0x1043A770), sans imbrication :
/// au plus `MAX_CHAPTERS` chapitres, titres assainis par `Title`, bornés par le budget d'éléments et d'octets.
fn parse_chapters<R: Read + Seek>(
    cursor: &mut EbmlCursor<R>,
    end: u64,
    budget: &mut u32,
) -> Result<Vec<ChapterInfo>, DemuxError> {
    let mut chapters = Vec::new();
    while cursor.pos < end {
        tick_budget(budget)?;
        let (id, size) = cursor.read_header(end)?;
        let elem_end = cursor.resolve_end(size, end, false)?;
        if id == ID_EDITION_ENTRY {
            parse_edition_entry(cursor, elem_end, budget, &mut chapters)?;
            // Première édition seulement : on s'arrête sans consommer de budget sur les éditions suivantes.
            break;
        }
        cursor.seek_to(elem_end)?;
    }
    chapters.sort_by_key(|c| c.start_ms);
    Ok(chapters)
}

fn parse_edition_entry<R: Read + Seek>(
    cursor: &mut EbmlCursor<R>,
    end: u64,
    budget: &mut u32,
    chapters: &mut Vec<ChapterInfo>,
) -> Result<(), DemuxError> {
    while cursor.pos < end && chapters.len() < MAX_CHAPTERS {
        tick_budget(budget)?;
        let (id, size) = cursor.read_header(end)?;
        let elem_end = cursor.resolve_end(size, end, false)?;
        if id == ID_CHAPTER_ATOM
            && let Some(chapter) = parse_chapter_atom(cursor, elem_end, budget)?
        {
            chapters.push(chapter);
        }
        cursor.seek_to(elem_end)?;
    }
    Ok(())
}

fn parse_chapter_atom<R: Read + Seek>(
    cursor: &mut EbmlCursor<R>,
    end: u64,
    budget: &mut u32,
) -> Result<Option<ChapterInfo>, DemuxError> {
    let mut start_ms: Option<u64> = None;
    let mut title = Title::default();
    let mut display_seen = false;
    while cursor.pos < end {
        tick_budget(budget)?;
        let (id, size) = cursor.read_header(end)?;
        let elem_end = cursor.resolve_end(size, end, false)?;
        match id {
            ID_CHAPTER_TIME_START => {
                let ns = cursor.read_uint(elem_end - cursor.pos, elem_end)?;
                start_ms = Some(ns / 1_000_000);
            }
            ID_CHAPTER_DISPLAY if !display_seen => {
                display_seen = true;
                title = parse_chapter_display(cursor, elem_end, budget)?;
            }
            // Les ChapterAtom imbriqués et autres éléments ne sont pas descendus (hors périmètre, profondeur bornée).
            _ => {}
        }
        cursor.seek_to(elem_end)?;
    }
    Ok(start_ms.filter(|&ms| ms <= MAX_DURATION_MS).map(|start_ms| ChapterInfo { start_ms, title }))
}

fn parse_chapter_display<R: Read + Seek>(
    cursor: &mut EbmlCursor<R>,
    end: u64,
    budget: &mut u32,
) -> Result<Title, DemuxError> {
    let mut title = Title::default();
    let mut string_seen = false;
    while cursor.pos < end {
        tick_budget(budget)?;
        let (id, size) = cursor.read_header(end)?;
        let elem_end = cursor.resolve_end(size, end, false)?;
        if id == ID_CHAPTER_STRING && !string_seen {
            string_seen = true;
            let len = (elem_end - cursor.pos).min(MAX_TRACK_NAME_READ);
            let raw = cursor.read_bytes_bounded(len, MAX_TRACK_NAME_READ as usize, elem_end)?;
            let text = String::from_utf8_lossy(&raw);
            title = Title::sanitized(text.trim_end_matches('\0'));
        }
        cursor.seek_to(elem_end)?;
    }
    Ok(title)
}

fn parse_info<R: Read + Seek>(
    cursor: &mut EbmlCursor<R>,
    end: u64,
    budget: &mut u32,
) -> Result<(u64, Option<f64>), DemuxError> {
    let mut scale = DEFAULT_TIMESTAMP_SCALE_NS;
    let mut duration: Option<f64> = None;
    while cursor.pos < end {
        tick_budget(budget)?;
        let (id, size) = cursor.read_header(end)?;
        let elem_end = cursor.resolve_end(size, end, false)?;
        match id {
            ID_TIMESTAMP_SCALE => {
                scale = cursor.read_uint(elem_end - cursor.pos, elem_end)?;
                if scale == 0 {
                    return Err(DemuxError::InvalidTimestamp);
                }
            }
            ID_DURATION => {
                duration = Some(cursor.read_float(elem_end - cursor.pos, elem_end)?);
            }
            _ => {}
        }
        cursor.seek_to(elem_end)?;
    }
    Ok((scale, duration))
}

type ParsedTracks = (ParsedVideoTrack, Vec<TrackInfo>, Vec<MkvSubtitleTrack>, Vec<(u64, u64)>);

fn parse_tracks<R: Read + Seek>(
    cursor: &mut EbmlCursor<R>,
    end: u64,
    budget: &mut u32,
) -> Result<ParsedTracks, DemuxError> {
    let mut track_count = 0u32;
    let mut selected: Option<ParsedVideoTrack> = None;
    let mut tracks: Vec<TrackInfo> = Vec::new();
    let mut subtitles: Vec<MkvSubtitleTrack> = Vec::new();
    let mut subtitle_uids: Vec<(u64, u64)> = Vec::new();
    let mut all_uids: Vec<u64> = Vec::new();
    let mut numbers: Vec<u64> = Vec::new();
    while cursor.pos < end {
        tick_budget(budget)?;
        let (id, size) = cursor.read_header(end)?;
        let elem_end = cursor.resolve_end(size, end, false)?;
        if id == ID_TRACK_ENTRY {
            track_count += 1;
            if track_count > u32::from(MAX_TRACKS) {
                return Err(DemuxError::TooManyTracks);
            }
            let entry = parse_track_entry(cursor, elem_end, budget)?;
            numbers.push(entry.number);
            all_uids.extend(entry.all_uids);
            tracks.push(entry.info);
            if let Some(sub) = entry.subtitle {
                if let Some(uid) = entry.uid {
                    subtitle_uids.push((sub.track_number, uid));
                }
                subtitles.push(sub);
            }
            if selected.is_none()
                && let Some(video) = entry.video
            {
                selected = Some(video);
            }
        }
        cursor.seek_to(elem_end)?;
    }
    // Un numéro de piste désigne ses blocs : partagé avec une piste de n'importe quelle nature, il rend la piste de
    // sous-titres ambiguë (non lisible), sans refuser le fichier.
    for subtitle in &mut subtitles {
        if numbers.iter().filter(|&&n| n == subtitle.track_number).count() > 1 {
            subtitle.ambiguous = true;
        }
    }
    // TrackUID nul ou partagé par deux pistes quelconques : aucune preuve Tags possible.
    subtitle_uids.retain(|&(_, uid)| uid != 0 && all_uids.iter().filter(|&&u| u == uid).count() == 1);
    Ok((selected.ok_or(DemuxError::NoVideoTrack)?, tracks, subtitles, subtitle_uids))
}

fn parse_track_entry<R: Read + Seek>(
    cursor: &mut EbmlCursor<R>,
    end: u64,
    budget: &mut u32,
) -> Result<ParsedEntry, DemuxError> {
    let mut track_number: Option<u64> = None;
    let mut track_uid: Option<u64> = None;
    let mut seen_track_uid = false;
    let mut entry_uids: Vec<u64> = Vec::new();
    let mut duplicate_track_uid = false;
    let mut duplicate_track_number = false;
    let mut track_type: Option<u64> = None;
    let mut codec_id: Option<Vec<u8>> = None;
    let mut codec_private: Vec<u8> = Vec::new();
    let mut width: u32 = 0;
    let mut height: u32 = 0;
    let mut header_strip: Vec<u8> = Vec::new();
    let mut has_encoding_error: Option<DemuxError> = None;
    let mut seen_encodings = false;
    let mut language: Option<[u8; 3]> = None;
    let mut name = Title::default();
    let mut flag_default: u64 = 1;
    let mut forced = StrictFlag::default();
    let mut hearing_impaired = StrictFlag::default();
    let mut audio = AudioSettings::default();

    while cursor.pos < end {
        tick_budget(budget)?;
        let (id, size) = cursor.read_header(end)?;
        if id == ID_CODEC_PRIVATE
            && let Some(sz) = size
            && sz > MAX_CODEC_PRIVATE_BYTES as u64
        {
            return Err(DemuxError::CodecPrivateTooLarge);
        }
        let elem_end = cursor.resolve_end(size, end, false)?;
        match id {
            ID_TRACK_NUMBER => {
                let n = cursor.read_uint(elem_end - cursor.pos, elem_end)?;
                if n == 0 {
                    return Err(DemuxError::MalformedData);
                }
                if track_number.is_some() {
                    duplicate_track_number = true;
                }
                track_number = Some(n);
            }
            ID_TRACK_UID => {
                if seen_track_uid {
                    duplicate_track_uid = true;
                }
                seen_track_uid = true;
                if elem_end - cursor.pos <= 8 {
                    let uid = cursor.read_uint(elem_end - cursor.pos, elem_end)?;
                    entry_uids.push(uid);
                    track_uid = Some(uid);
                } else {
                    track_uid = None;
                }
            }
            ID_TRACK_TYPE => {
                track_type = Some(cursor.read_uint(elem_end - cursor.pos, elem_end)?);
            }
            ID_CODEC_ID => {
                let raw = cursor.read_bytes_bounded(elem_end - cursor.pos, MAX_CODEC_ID_BYTES, elem_end)?;
                codec_id = Some(raw.into_iter().take_while(|&b| b != 0).collect());
            }
            ID_CODEC_PRIVATE => {
                codec_private = cursor.read_bytes_bounded(elem_end - cursor.pos, MAX_CODEC_PRIVATE_BYTES, elem_end)?;
            }
            ID_FLAG_DEFAULT if elem_end - cursor.pos <= 8 => {
                let len = elem_end - cursor.pos;
                flag_default = if len == 0 { 1 } else { cursor.read_uint(len, elem_end)? };
            }
            ID_FLAG_FORCED | ID_FLAG_HEARING_IMPAIRED => {
                let len = elem_end - cursor.pos;
                let value = if (1..=8).contains(&len) { Some(cursor.read_uint(len, elem_end)?) } else { None };
                if id == ID_FLAG_FORCED { forced.set(value) } else { hearing_impaired.set(value) }
            }
            ID_LANGUAGE => {
                let len = (elem_end - cursor.pos).min(MAX_LANGUAGE_READ);
                let raw = cursor.read_bytes_bounded(len, MAX_LANGUAGE_READ as usize, elem_end)?;
                language = language_of(&raw);
            }
            ID_NAME => {
                let len = (elem_end - cursor.pos).min(MAX_TRACK_NAME_READ);
                let raw = cursor.read_bytes_bounded(len, MAX_TRACK_NAME_READ as usize, elem_end)?;
                let text = String::from_utf8_lossy(&raw);
                name = Title::sanitized(text.trim_end_matches('\0'));
            }
            ID_AUDIO => match parse_audio_settings(cursor, elem_end, budget) {
                Ok(settings) => audio = settings,
                Err(error @ (DemuxError::Io(_) | DemuxError::LimitExceeded)) => return Err(error),
                Err(_) => audio = AudioSettings::default(),
            },
            ID_VIDEO => {
                let (w, h) = parse_video_settings(cursor, elem_end, budget)?;
                width = w;
                height = h;
            }
            ID_CONTENT_ENCODINGS => {
                // Deux `ContentEncodings` dans une même piste : ambigu, donc non pris en charge,
                // sans écraser une première erreur de plafond (`HeaderStripTooLarge`).
                if std::mem::replace(&mut seen_encodings, true) {
                    has_encoding_error.get_or_insert(DemuxError::UnsupportedEncoding);
                } else {
                    match parse_content_encodings(cursor, elem_end, budget) {
                        Ok(strip) => header_strip = strip,
                        Err(error @ (DemuxError::Io(_) | DemuxError::LimitExceeded)) => return Err(error),
                        Err(error) => has_encoding_error = Some(error),
                    }
                }
            }
            _ => {}
        }
        cursor.seek_to(elem_end)?;
    }

    let Some(num) = track_number else {
        return Err(DemuxError::MalformedData);
    };
    let kind = match track_type {
        Some(TRACK_TYPE_VIDEO) => TrackKind::Video,
        Some(TRACK_TYPE_AUDIO) => TrackKind::Audio,
        Some(TRACK_TYPE_SUBTITLE) => TrackKind::Subtitle,
        _ => TrackKind::Other,
    };
    let mut track_info = TrackInfo::basic(kind, language, name);
    track_info.default = flag_default != 0;
    // Identifiant du conteneur : `0` (inconnu) s'il ne tient pas dans un u32.
    track_info.track_id = track_number.and_then(|n| u32::try_from(n).ok()).unwrap_or(0);
    track_info.forced = forced.get();
    track_info.hearing_impaired = hearing_impaired.get();
    if kind == TrackKind::Subtitle {
        track_info.codec = codec_id.as_deref().map_or(Codec::Unknown, subtitles::subtitle_codec_of);
    }
    if kind == TrackKind::Audio {
        track_info.codec = codec_id.as_deref().map_or(Codec::Unknown, audio_codec_of);
        track_info.channels = audio.channels;
        track_info.sample_rate = audio.sample_rate;
    }
    if track_type == Some(TRACK_TYPE_SUBTITLE) {
        let compression = match (has_encoding_error, header_strip.is_empty()) {
            (Some(DemuxError::HeaderStripTooLarge), _) => SubtitleCompression::HeaderStripTooLarge,
            (Some(_), _) => SubtitleCompression::Unsupported,
            (None, true) => SubtitleCompression::None,
            (None, false) => SubtitleCompression::HeaderStrip(header_strip),
        };
        let subtitle = MkvSubtitleTrack {
            track_number: num,
            codec: track_info.codec,
            codec_private,
            compression,
            // Hors `u32` ou `TrackNumber` en double dans la même `TrackEntry` : la piste n'est pas désignable.
            ambiguous: u32::try_from(num).is_err() || duplicate_track_number,
            info: track_info.clone(),
        };
        return Ok(ParsedEntry {
            number: num,
            uid: if duplicate_track_uid { None } else { track_uid },
            all_uids: entry_uids,
            info: track_info,
            video: None,
            subtitle: Some(subtitle),
        });
    }
    if track_type != Some(TRACK_TYPE_VIDEO) {
        return Ok(ParsedEntry {
            number: num,
            uid: if duplicate_track_uid { None } else { track_uid },
            all_uids: entry_uids,
            info: track_info,
            video: None,
            subtitle: None,
        });
    }
    if let Some(err) = has_encoding_error {
        return Err(err);
    }
    let codec = match codec_id.as_deref() {
        Some(b"V_MPEG4/ISO/AVC") => Codec::H264,
        Some(b"V_MPEGH/ISO/HEVC") => Codec::Hevc,
        _ => return Err(DemuxError::UnsupportedCodec),
    };
    track_info.codec = codec;
    if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(DemuxError::InvalidDimensions);
    }
    Ok(ParsedEntry {
        number: num,
        uid: if duplicate_track_uid { None } else { track_uid },
        all_uids: entry_uids,
        info: track_info,
        video: Some(ParsedVideoTrack {
            track_number: num,
            config: VideoTrackConfig {
                codec,
                width,
                height,
                duration_us: 0,
                matrix: ColorMatrix::Unknown,
                full_range: false,
                sar: None,
                rotation: Rotation::Deg0,
                codec_private,
            },
            header_strip,
        }),
        subtitle: None,
    })
}

/// Drapeau booléen lu sans indulgence (`FlagForced`, `FlagHearingImpaired`) : seule la valeur 1, écrite une seule fois,
/// vaut vrai. Un élément vide, de valeur autre que 0 et 1, ou répété (donc ambigu) vaut faux, sans refuser le fichier.
#[derive(Default)]
struct StrictFlag {
    value: bool,
    seen: bool,
    doubtful: bool,
}

impl StrictFlag {
    fn set(&mut self, read: Option<u64>) {
        self.doubtful |= self.seen || !matches!(read, Some(0 | 1));
        self.seen = true;
        self.value = read == Some(1);
    }

    fn get(&self) -> bool {
        self.value && !self.doubtful
    }
}

/// Canaux et fréquence d'une piste audio, `0` quand le fichier ne les dit pas ou hors des bornes du contrat.
#[derive(Default)]
struct AudioSettings {
    channels: u8,
    sample_rate: u32,
}

/// Élément `Audio` : seules les valeurs plausibles sont retenues ; une valeur absurde est « inconnue ».
/// L'appelant tolère une structure abîmée (métadonnées inconnues), sauf erreur d'E/S ou budget.
fn parse_audio_settings<R: Read + Seek>(
    cursor: &mut EbmlCursor<R>,
    end: u64,
    budget: &mut u32,
) -> Result<AudioSettings, DemuxError> {
    let mut settings = AudioSettings::default();
    while cursor.pos < end {
        tick_budget(budget)?;
        let (id, size) = cursor.read_header(end)?;
        let elem_end = cursor.resolve_end(size, end, false)?;
        let len = elem_end - cursor.pos;
        match id {
            ID_CHANNELS if len <= 8 => {
                let channels = cursor.read_uint(len, elem_end)?;
                settings.channels =
                    u8::try_from(channels).ok().filter(|c| (1..=MAX_AUDIO_CHANNELS).contains(c)).unwrap_or(0);
            }
            ID_SAMPLING_FREQUENCY if len == 4 || len == 8 => {
                let hertz = cursor.read_float(len, elem_end)?;
                let plausible = hertz.is_finite()
                    && hertz >= f64::from(MIN_AUDIO_SAMPLE_RATE)
                    && hertz <= f64::from(MAX_AUDIO_SAMPLE_RATE);
                settings.sample_rate = if plausible { hertz.round() as u32 } else { 0 };
            }
            _ => {}
        }
        cursor.seek_to(elem_end)?;
    }
    Ok(settings)
}

/// Code de langue Matroska : trois lettres minuscules ASCII (ISO 639-2), `und` exclu. Tout le reste : aucune langue.
fn language_of(raw: &[u8]) -> Option<[u8; 3]> {
    let trimmed: Vec<u8> = raw.iter().copied().take_while(|&b| b != 0).collect();
    let code: [u8; 3] = trimmed.as_slice().try_into().ok()?;
    (code.iter().all(u8::is_ascii_lowercase) && code != *b"und").then_some(code)
}

/// Codec d'une piste audio d'après son `CodecID` ; DTS, TrueHD et tout autre : `Unknown`.
fn audio_codec_of(codec_id: &[u8]) -> Codec {
    match codec_id {
        id if id.starts_with(b"A_AAC") => Codec::Aac,
        b"A_FLAC" => Codec::Flac,
        b"A_VORBIS" => Codec::Vorbis,
        b"A_OPUS" => Codec::Opus,
        b"A_MPEG/L3" => Codec::Mp3,
        b"A_AC3" => Codec::Ac3,
        b"A_EAC3" => Codec::Eac3,
        b"A_ALAC" => Codec::Alac,
        id if id.starts_with(b"A_PCM/") => Codec::Pcm,
        _ => Codec::Unknown,
    }
}

fn parse_video_settings<R: Read + Seek>(
    cursor: &mut EbmlCursor<R>,
    end: u64,
    budget: &mut u32,
) -> Result<(u32, u32), DemuxError> {
    let mut width = 0u32;
    let mut height = 0u32;
    while cursor.pos < end {
        tick_budget(budget)?;
        let (id, size) = cursor.read_header(end)?;
        let elem_end = cursor.resolve_end(size, end, false)?;
        match id {
            ID_PIXEL_WIDTH => {
                let v = cursor.read_uint(elem_end - cursor.pos, elem_end)?;
                width = u32::try_from(v).map_err(|_| DemuxError::InvalidDimensions)?;
            }
            ID_PIXEL_HEIGHT => {
                let v = cursor.read_uint(elem_end - cursor.pos, elem_end)?;
                height = u32::try_from(v).map_err(|_| DemuxError::InvalidDimensions)?;
            }
            _ => {}
        }
        cursor.seek_to(elem_end)?;
    }
    Ok((width, height))
}

fn parse_content_encodings<R: Read + Seek>(
    cursor: &mut EbmlCursor<R>,
    end: u64,
    budget: &mut u32,
) -> Result<Vec<u8>, DemuxError> {
    let mut seen_encoding = false;
    let mut header_strip = Vec::new();
    while cursor.pos < end {
        tick_budget(budget)?;
        let (id, size) = cursor.read_header(end)?;
        let elem_end = cursor.resolve_end(size, end, false)?;
        if id == ID_CONTENT_ENCODING {
            if seen_encoding {
                return Err(DemuxError::UnsupportedEncoding);
            }
            seen_encoding = true;
            header_strip = parse_single_content_encoding(cursor, elem_end, budget)?;
        }
        cursor.seek_to(elem_end)?;
    }
    Ok(header_strip)
}

fn parse_single_content_encoding<R: Read + Seek>(
    cursor: &mut EbmlCursor<R>,
    end: u64,
    budget: &mut u32,
) -> Result<Vec<u8>, DemuxError> {
    let mut scope: u64 = 1; // Défaut Matroska : contenu des trames
    let mut enc_type: u64 = 0; // Défaut Matroska : compression
    let mut strip: Option<Vec<u8>> = None;

    while cursor.pos < end {
        tick_budget(budget)?;
        let (id, size) = cursor.read_header(end)?;
        let elem_end = cursor.resolve_end(size, end, false)?;
        match id {
            ID_CONTENT_ENCODING_SCOPE => {
                scope = cursor.read_uint(elem_end - cursor.pos, elem_end)?;
            }
            ID_CONTENT_ENCODING_TYPE => {
                enc_type = cursor.read_uint(elem_end - cursor.pos, elem_end)?;
            }
            ID_CONTENT_ENCRYPTION => {
                return Err(DemuxError::UnsupportedEncoding);
            }
            ID_CONTENT_COMPRESSION => {
                strip = Some(parse_content_compression(cursor, elem_end, budget)?);
            }
            _ => {}
        }
        cursor.seek_to(elem_end)?;
    }

    if enc_type != 0 || scope != 1 {
        return Err(DemuxError::UnsupportedEncoding);
    }
    strip.ok_or(DemuxError::UnsupportedEncoding)
}

fn parse_content_compression<R: Read + Seek>(
    cursor: &mut EbmlCursor<R>,
    end: u64,
    budget: &mut u32,
) -> Result<Vec<u8>, DemuxError> {
    // Défaut Matroska : ContentCompAlgo = 0 (zlib) -> refusé en F.2c si absent.
    let mut algo: u64 = 0;
    let mut settings: Vec<u8> = Vec::new();
    while cursor.pos < end {
        tick_budget(budget)?;
        let (id, size) = cursor.read_header(end)?;
        if id == ID_CONTENT_COMP_SETTINGS
            && let Some(sz) = size
            && sz > MAX_HEADER_STRIP_BYTES as u64
        {
            return Err(DemuxError::HeaderStripTooLarge);
        }
        let elem_end = cursor.resolve_end(size, end, false)?;
        match id {
            ID_CONTENT_COMP_ALGO => {
                algo = cursor.read_uint(elem_end - cursor.pos, elem_end)?;
            }
            ID_CONTENT_COMP_SETTINGS => {
                settings = cursor.read_bytes_bounded(elem_end - cursor.pos, MAX_HEADER_STRIP_BYTES, elem_end)?;
            }
            _ => {}
        }
        cursor.seek_to(elem_end)?;
    }
    if algo != 3 {
        return Err(DemuxError::UnsupportedEncoding);
    }
    Ok(settings)
}

impl<R: Read + Seek> MkvDemuxer<R> {
    /// Lit les éléments `Tags` **une seule fois** au premier chargement de sous-titres par l'index,
    /// avec un plafond **commun** à tous (`MAX_TAGS_BYTES` = 64 Kio et un seul budget d'éléments).
    /// Tout dépassement, anomalie, ambiguïté ou erreur d'entrée-sortie supprime la preuve (repli sur le
    /// parcours complet) ; seule l'annulation (`DemuxError::Cancelled`) remonte.
    pub(super) fn ensure_subtitle_expected_frames(&mut self) -> Result<(), DemuxError> {
        if self.subtitle_meta.tags_loaded {
            return Ok(());
        }
        self.subtitle_meta.tags_loaded = true;
        if self.subtitle_meta.tags_positions.is_empty() || self.subtitle_meta.uids.is_empty() {
            return Ok(());
        }
        let checkpoint = match self.cursor.checkpoint() {
            Ok(cp) => cp,
            Err(DemuxError::Cancelled) => return Err(DemuxError::Cancelled),
            Err(_) => return Ok(()),
        };
        let result = (|| -> Result<Vec<(u64, u64)>, DemuxError> {
            let mut found = Vec::new();
            let mut remaining_bytes = MAX_TAGS_BYTES;
            let mut tags_budget = MAX_DEMUX_OPEN_ELEMENTS;
            for &elem_start in &self.subtitle_meta.tags_positions {
                if remaining_bytes == 0 {
                    return Ok(Vec::new());
                }
                self.cursor.seek_to(elem_start)?;
                let hdr_start = self.cursor.pos;
                let (_, size) = self.cursor.read_header(self.segment_end)?;
                let hdr_bytes = self.cursor.pos.saturating_sub(hdr_start);
                let Some(sz) = size else {
                    return Ok(Vec::new());
                };
                let Some(elem_total) = hdr_bytes.checked_add(sz) else {
                    return Ok(Vec::new());
                };
                if elem_total > remaining_bytes {
                    return Ok(Vec::new());
                }
                remaining_bytes -= elem_total;
                let end = self.cursor.resolve_end(Some(sz), self.segment_end, false)?;
                let max_len = usize::try_from(sz).map_err(|_| DemuxError::MalformedData)?;
                let body = self.cursor.read_bytes_bounded(sz, max_len, end)?;
                let mut mem = EbmlCursor::new(std::io::Cursor::new(body))?;
                let mem_end = mem.len;
                found.extend(parse_tags_number_of_frames(&mut mem, mem_end, &mut tags_budget)?);
            }
            Ok(found)
        })();
        match result {
            Ok(tag_frame_counts) => {
                for &(track_num, uid) in &self.subtitle_meta.uids {
                    if self.subtitle_tracks.iter().any(|s| !s.ambiguous && s.track_number == track_num) {
                        let matches: Vec<u64> =
                            tag_frame_counts.iter().filter(|(u, _)| *u == uid).map(|(_, n)| *n).collect();
                        if matches.len() == 1 {
                            self.subtitle_meta.expected_frames.push((track_num, matches[0]));
                        }
                    }
                }
                Ok(())
            }
            Err(DemuxError::Cancelled) => Err(DemuxError::Cancelled),
            Err(_) => {
                self.subtitle_meta.expected_frames.clear();
                if !self.cursor.pos_known || self.cursor.poisoned.is_some() {
                    let _ = self.cursor.restore(checkpoint);
                }
                Ok(())
            }
        }
    }
}

/// Lit les couples `(TrackUID, NUMBER_OF_FRAMES)` d'un élément `Tags` borné.
/// Plusieurs `TagTrackUID` ou plusieurs `NUMBER_OF_FRAMES` dans un même `Tag` sont ambigus :
/// renvoie `Err(DemuxError::MalformedData)` pour annuler toute preuve (repli sur le parcours complet).
fn parse_tags_number_of_frames<R: Read + Seek>(
    cursor: &mut EbmlCursor<R>,
    end: u64,
    budget: &mut u32,
) -> Result<Vec<(u64, u64)>, DemuxError> {
    let mut out = Vec::new();
    while cursor.pos < end {
        tick_budget(budget)?;
        let (id, size) = cursor.read_header(end)?;
        let elem_end = cursor.resolve_end(size, end, false)?;
        if id == ID_TAG {
            let mut uid: Option<u64> = None;
            let mut uid_count: u32 = 0;
            let mut frames: Option<u64> = None;
            let mut frames_count: u32 = 0;
            while cursor.pos < elem_end {
                tick_budget(budget)?;
                let (cid, csz) = cursor.read_header(elem_end)?;
                let cend = cursor.resolve_end(csz, elem_end, false)?;
                match cid {
                    ID_TARGETS => {
                        while cursor.pos < cend {
                            tick_budget(budget)?;
                            let (tid, tsz) = cursor.read_header(cend)?;
                            let tend = cursor.resolve_end(tsz, cend, false)?;
                            if tid == ID_TAG_TRACK_UID {
                                uid_count = uid_count.saturating_add(1);
                                if tend - cursor.pos <= 8 {
                                    uid = Some(cursor.read_uint(tend - cursor.pos, tend)?);
                                }
                            }
                            cursor.seek_to(tend)?;
                        }
                    }
                    ID_SIMPLE_TAG => {
                        let mut name = Vec::new();
                        let mut val = Vec::new();
                        let mut val_too_large = false;
                        while cursor.pos < cend {
                            tick_budget(budget)?;
                            let (sid, ssz) = cursor.read_header(cend)?;
                            let send = cursor.resolve_end(ssz, cend, false)?;
                            match sid {
                                ID_TAG_NAME if send - cursor.pos <= 64 => {
                                    name = cursor.read_bytes_bounded(send - cursor.pos, 64, send)?;
                                }
                                ID_TAG_STRING => {
                                    if send - cursor.pos <= 32 {
                                        val = cursor.read_bytes_bounded(send - cursor.pos, 32, send)?;
                                    } else {
                                        val_too_large = true;
                                    }
                                }
                                _ => {}
                            }
                            cursor.seek_to(send)?;
                        }
                        if name == b"NUMBER_OF_FRAMES" {
                            frames_count = frames_count.saturating_add(1);
                            if !val_too_large
                                && let Ok(s) = std::str::from_utf8(&val)
                                && let Ok(n) = s.trim().parse::<u64>()
                            {
                                frames = Some(n);
                            }
                        }
                    }
                    _ => {}
                }
                cursor.seek_to(cend)?;
            }
            if uid_count > 1 || frames_count > 1 {
                return Err(DemuxError::MalformedData);
            }
            if let (Some(u), Some(n)) = (uid, frames)
                && u != 0
            {
                out.push((u, n));
            }
        }
        cursor.seek_to(elem_end)?;
    }
    Ok(out)
}

fn parse_cues<R: Read + Seek>(
    cursor: &mut EbmlCursor<R>,
    end: u64,
    segment_data_start: u64,
    segment_end: u64,
    total_cue_points: &mut u32,
    out: &mut Vec<RawCue>,
) -> Result<(), DemuxError> {
    let mut non_cue_elems = MAX_DEMUX_OPEN_ELEMENTS;
    while cursor.pos < end {
        let (id, size) = cursor.read_header(end)?;
        let elem_end = cursor.resolve_end(size, end, false)?;
        if id == ID_CUE_POINT {
            *total_cue_points = total_cue_points.saturating_add(1);
            if *total_cue_points > MAX_INDEX_ENTRIES {
                return Err(DemuxError::IndexTooLarge);
            }
            let mut cue_time: Option<u64> = None;
            let mut positions: Vec<(u64, u64, Option<u64>)> = Vec::new();
            let mut point_elems = 64u32;
            while cursor.pos < elem_end {
                tick_budget(&mut point_elems)?;
                let (cid, csz) = cursor.read_header(elem_end)?;
                let cend = cursor.resolve_end(csz, elem_end, false)?;
                match cid {
                    ID_CUE_TIME => {
                        cue_time = Some(cursor.read_uint(cend - cursor.pos, cend)?);
                    }
                    ID_CUE_TRACK_POSITIONS => {
                        let mut track: Option<u64> = None;
                        let mut cluster_pos: Option<u64> = None;
                        let mut rel_pos: Option<u64> = None;
                        while cursor.pos < cend {
                            tick_budget(&mut point_elems)?;
                            let (pid, psz) = cursor.read_header(cend)?;
                            let pend = cursor.resolve_end(psz, cend, false)?;
                            match pid {
                                ID_CUE_TRACK => track = Some(cursor.read_uint(pend - cursor.pos, pend)?),
                                ID_CUE_CLUSTER_POSITION => {
                                    cluster_pos = Some(cursor.read_uint(pend - cursor.pos, pend)?);
                                }
                                ID_CUE_RELATIVE_POSITION => {
                                    let len = pend - cursor.pos;
                                    rel_pos = if len <= 8 { Some(cursor.read_uint(len, pend)?) } else { None };
                                }
                                _ => {}
                            }
                            cursor.skip_to(pend)?;
                        }
                        if let (Some(t), Some(rel)) = (track, cluster_pos) {
                            let abs = segment_data_start.checked_add(rel).ok_or(DemuxError::MalformedData)?;
                            if abs >= segment_end {
                                return Err(DemuxError::MalformedData);
                            }
                            positions.push((t, abs, rel_pos));
                        }
                    }
                    _ => {}
                }
                cursor.skip_to(cend)?;
            }
            if let Some(ct) = cue_time {
                for (t, abs, rel_pos) in positions {
                    if out.len() >= MAX_INDEX_ENTRIES as usize {
                        return Err(DemuxError::IndexTooLarge);
                    }
                    out.push(RawCue { cue_time: ct, track: t, cluster_abs_pos: abs, rel_pos });
                }
            }
        } else {
            tick_budget(&mut non_cue_elems)?;
        }
        cursor.skip_to(elem_end)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn given_direct_read_with_scan_buffer_when_skip_to_backwards_then_reads_real_bytes() {
        let mut data = vec![0xAAu8; SCAN_BUF_BYTES];
        data.extend(std::iter::repeat_n(0xBBu8, SCAN_BUF_BYTES));
        data.extend(std::iter::repeat_n(0xCCu8, SCAN_BUF_BYTES));
        let len = data.len() as u64;
        let mut cursor = EbmlCursor::new(Cursor::new(data)).expect("cursor ok");
        cursor.begin_scan_buffer();

        let mut head = [0u8; 16];
        cursor.read_exact_bounded(&mut head, len).expect("read head ok");
        assert_eq!(head, [0xAAu8; 16]);

        cursor.skip_to(SCAN_BUF_BYTES as u64).expect("skip to second chunk ok");
        let mut big = vec![0u8; SCAN_BUF_BYTES];
        cursor.read_exact_bounded(&mut big, len).expect("direct read ok");
        assert!(big.iter().all(|&b| b == 0xBB));

        // Retour en arriere juste avant pos : doit relire 0xBB, jamais les vieux octets 0xAA du tampon.
        cursor.skip_to(2 * SCAN_BUF_BYTES as u64 - 100).expect("skip backwards ok");
        let mut tail = [0u8; 16];
        cursor.read_exact_bounded(&mut tail, len).expect("read tail ok");
        assert_eq!(tail, [0xBBu8; 16]);
    }

    #[test]
    fn given_scan_buffer_read_ahead_when_end_scan_buffer_then_reader_position_matches_cursor_pos() {
        let mut data = vec![0u8; 2 * SCAN_BUF_BYTES];
        for (i, b) in data.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        let expected = data[100..116].to_vec();
        let len = data.len() as u64;
        let mut cursor = EbmlCursor::new(Cursor::new(data)).expect("cursor ok");
        cursor.begin_scan_buffer();

        let mut head = [0u8; 100];
        cursor.read_exact_bounded(&mut head, len).expect("read head ok");
        assert_eq!(cursor.pos, 100);

        cursor.end_scan_buffer().expect("end_scan_buffer ok");
        cursor.seek_to(100).expect("seek_to same pos ok");
        let mut after = [0u8; 16];
        cursor.read_exact_bounded(&mut after, len).expect("read after end_scan_buffer ok");
        assert_eq!(after.as_slice(), expected.as_slice());
        assert_eq!(cursor.reader.stream_position().expect("stream_position ok"), 116);
    }
}
