//! Lecture des blocs de sous-titres d'un MKV (lot ST.7), en sous-module de `mkv` pour réutiliser son curseur EBML.
//!
//! Pistes : codec (d'après le `CodecID`, jamais cru au-delà), `CodecPrivate` (64 Kio au plus), compression de
//! contenu (suppression d'en-tête reconstituée, zlib refusée sans décompression). Blocs : `SimpleBlock` et
//! `BlockGroup` (avec `BlockDuration`) d'une seule piste, les autres sont sautés par `seek`. Les pièces jointes
//! restent sautées (CF2c-3). L'interprétation d'un bloc (SRT, ASS, PGS...) revient aux analyseurs des lots suivants.
//!
//! Lecture bornée : plafonds d'éléments et de temps, 64 Kio (texte) ou 1 Mio (image) par bloc, 50 000 cues, 8 Mio
//! (texte) ou 64 Mio (image) au total. Tout dépassement de plafond retourne `DemuxError::LimitExceeded` (aucun bloc
//! n'est renvoyé). Un fichier tronqué ou un bloc isolé abîmé (horodatage hors bornes, bloc lacé, piste 0) garde les
//! blocs déjà lus et marque la lecture « partielle » ; les erreurs d'entrée-sortie et d'annulation remontent.

use std::io::{Read, Seek};
use std::time::{Duration, Instant};

use std::fmt;

use utsushi_ipc::limits::{
    MAX_POSITION_US, MAX_SUBTITLE_EXTRA_TRACKS, MAX_SUBTITLE_SET_BYTES, MAX_SUBTITLE_SET_CUES, subtitle_scan_budget,
};
use utsushi_ipc::{Codec, ErrorCode, TrackInfo};

use super::{
    DemuxError, ID_ATTACHMENTS, ID_BLOCK, ID_BLOCK_DURATION, ID_BLOCK_GROUP, ID_CHAPTERS, ID_CLUSTER,
    ID_CLUSTER_TIMESTAMP, ID_CUES, ID_INFO, ID_SEEK_HEAD, ID_SIMPLE_BLOCK, ID_TAGS, ID_TRACKS, MkvDemuxer, ticks_to_us,
};
use crate::limits::{
    MAX_SUBTITLE_CUES, MAX_SUBTITLE_IMAGE_BLOCK_BYTES, MAX_SUBTITLE_IMAGE_TOTAL_BYTES, MAX_SUBTITLE_SCAN_ELEMENTS,
    MAX_SUBTITLE_SCAN_TIME_MS, MAX_SUBTITLE_TEXT_BLOCK_BYTES, MAX_SUBTITLE_TEXT_TOTAL_BYTES,
};

/// Temps laissé au fils après l'échéance du principal.
const CHILD_SCAN_MARGIN: Duration = Duration::from_secs(5);

/// Durée d'une cue au plus : une heure, en microsecondes.
const MAX_BLOCK_DURATION_US: i64 = 3_600_000_000;

/// Codec du contrat IPC d'une piste de sous-titres d'après son `CodecID` (information, jamais une promesse de
/// lecture) ; tout `CodecID` inconnu vaut `Codec::Unknown`.
pub(super) fn subtitle_codec_of(codec_id: &[u8]) -> Codec {
    match codec_id {
        b"S_TEXT/UTF8" => Codec::Srt,
        b"S_TEXT/ASS" | b"S_TEXT/SSA" | b"S_ASS" | b"S_SSA" => Codec::Ass,
        b"S_TEXT/WEBVTT" => Codec::WebVtt,
        b"S_HDMV/PGS" => Codec::Pgs,
        b"S_VOBSUB" => Codec::VobSub,
        _ => Codec::Unknown,
    }
}

/// Les images (PGS, VobSub) ont des blocs plus gros que le texte.
fn is_image_codec(codec: Codec) -> bool {
    matches!(codec, Codec::Pgs | Codec::VobSub)
}

/// `ContentEncodings` d'une piste de sous-titres.
#[derive(Clone, PartialEq, Eq)]
pub enum SubtitleCompression {
    /// Aucune.
    None,
    /// Suppression d'en-tête : ces octets précèdent chaque bloc (64 octets au plus).
    HeaderStrip(Vec<u8>),
    /// Suppression d'en-tête dépassant `MAX_HEADER_STRIP_BYTES` : refusée en `HeaderStripTooLarge`.
    HeaderStripTooLarge,
    /// zlib, chiffrement ou autre : refusé à la lecture, jamais décompressé.
    Unsupported,
}

impl fmt::Debug for SubtitleCompression {
    /// Sans les octets d'en-tête, venus du fichier (C29).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("None"),
            Self::HeaderStrip(prefix) => f.debug_struct("HeaderStrip").field("len", &prefix.len()).finish(),
            Self::HeaderStripTooLarge => f.write_str("HeaderStripTooLarge"),
            Self::Unsupported => f.write_str("Unsupported"),
        }
    }
}

/// Une piste de sous-titres d'un MKV.
#[derive(Clone, PartialEq, Eq)]
pub struct MkvSubtitleTrack {
    /// Numéro de piste du conteneur (celui des blocs).
    pub track_number: u64,
    /// Le numéro est partagé avec une autre piste du fichier (toute nature) ou ne tient pas dans un `u32` (le `track_id`
    /// du contrat) : la piste est listée mais non lisible (`read_subtitle_blocks` la refuse en `MalformedData`).
    pub ambiguous: bool,
    /// Codec du contrat IPC (`Srt`, `Ass`, `WebVtt`, `Pgs`, `VobSub`, ou `Unknown`).
    pub codec: Codec,
    pub codec_private: Vec<u8>,
    pub compression: SubtitleCompression,
    /// Langue, titre assaini, `default`, `forced`, `hearing_impaired` et codec, comme la sonde les annonce.
    pub info: TrackInfo,
}

impl fmt::Debug for MkvSubtitleTrack {
    /// Sans `CodecPrivate` ni titre, venus du fichier (C29).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MkvSubtitleTrack")
            .field("track_number", &self.track_number)
            .field("ambiguous", &self.ambiguous)
            .field("codec", &self.codec)
            .field("codec_private_len", &self.codec_private.len())
            .field("compression", &self.compression)
            .field("language", &self.info.language)
            .finish()
    }
}

/// Un bloc lu : début, durée (`None` pour un `SimpleBlock`, sans `BlockDuration`) et octets bruts.
#[derive(Clone, PartialEq, Eq)]
pub struct MkvSubtitleBlock {
    pub start_us: i64,
    pub duration_us: Option<i64>,
    pub data: Vec<u8>,
}

impl fmt::Debug for MkvSubtitleBlock {
    /// Sans le contenu du bloc, venu du fichier (C29).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MkvSubtitleBlock")
            .field("start_us", &self.start_us)
            .field("duration_us", &self.duration_us)
            .field("data_len", &self.data.len())
            .finish()
    }
}

/// Résultat d'une lecture : blocs triés par début, et `partial` si la lecture est incomplète.
#[derive(Clone, PartialEq, Eq)]
pub struct SubtitleScan {
    pub blocks: Vec<MkvSubtitleBlock>,
    pub partial: bool,
}

impl fmt::Debug for SubtitleScan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubtitleScan").field("blocks", &self.blocks.len()).field("partial", &self.partial).finish()
    }
}

/// Plafonds de la lecture (réglables pour les tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanLimits {
    pub max_elements: u32,
    pub max_duration: Duration,
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self {
            max_elements: MAX_SUBTITLE_SCAN_ELEMENTS,
            max_duration: Duration::from_millis(MAX_SUBTITLE_SCAN_TIME_MS),
        }
    }
}

/// Une anomalie isolée du fichier (troncature, élément mal formé) garde ce qui est lu ; une erreur d'entrée-sortie,
/// une annulation ou un dépassement de plafond remonte.
fn is_file_anomaly(error: DemuxError) -> bool {
    !matches!(error, DemuxError::Io(_) | DemuxError::Cancelled | DemuxError::LimitExceeded)
}

/// Ce qui est lu d'une piste pendant un passage.
struct Slot {
    track: MkvSubtitleTrack,
    blocks: Vec<MkvSubtitleBlock>,
    total_bytes: usize,
    partial: bool,
}

impl Slot {
    fn new(track: MkvSubtitleTrack) -> Self {
        Self { track, blocks: Vec::new(), total_bytes: 0, partial: false }
    }
}

/// État d'une lecture en cours. La première piste est celle demandée ; les autres sont lues au passage et abandonnées
/// au moindre dépassement, sans jamais faire échouer la première.
struct Scan<F> {
    slots: Vec<Slot>,
    limits: ScanLimits,
    elapsed: F,
    elements: u32,
}

impl<F> Scan<F> {
    /// Fait de la place pour `size` octets dans la piste `index` sous les plafonds d'ensemble. Faux : la piste `index`
    /// (jamais la première) a été abandonnée.
    fn make_room(&mut self, index: usize, size: usize) -> bool {
        loop {
            let bytes: usize = self.slots.iter().map(|slot| slot.total_bytes).sum();
            let cues: usize = self.slots.iter().map(|slot| slot.blocks.len()).sum();
            if bytes.saturating_add(size) <= MAX_SUBTITLE_SET_BYTES && cues < MAX_SUBTITLE_SET_CUES {
                return true;
            }
            if index > 0 {
                self.slots.remove(index);
                return false;
            }
            // Seule, la première piste reste sous ses propres plafonds, inférieurs à ceux de l'ensemble.
            if self.slots.len() <= 1 {
                return true;
            }
            self.slots.pop();
        }
    }
}

/// Pourquoi la lecture s'arrête.
enum Stop {
    /// Fichier tronqué ou anomalie de structure : on garde les répliques valides déjà lues.
    Partial,
    /// Erreur d'entrée-sortie, annulation ou dépassement de plafond (`LimitExceeded`) : aucun bloc renvoyé.
    Fatal(DemuxError),
}

impl Stop {
    fn from_error(error: DemuxError) -> Self {
        if is_file_anomaly(error) { Self::Partial } else { Self::Fatal(error) }
    }
}

type Flow<T> = Result<T, Stop>;

type IndexedCluster = (u64, Vec<(u64, Option<u64>)>);

impl<R: Read + Seek> MkvDemuxer<R> {
    /// Les pistes de sous-titres déclarées dans `Tracks`, dans l'ordre du fichier.
    pub fn subtitle_tracks(&self) -> &[MkvSubtitleTrack] {
        &self.subtitle_tracks
    }

    /// Le plafond nommé qui a arrêté la dernière lecture, s'il y en a un.
    pub fn scan_cap(&self) -> Option<ErrorCode> {
        self.scan_cap
    }

    /// Lit les blocs de la piste `track_number` avec les plafonds par défaut.
    pub fn read_subtitle_blocks(&mut self, track_number: u64) -> Result<SubtitleScan, DemuxError> {
        self.read_subtitle_blocks_with(track_number, ScanLimits::default())
    }

    /// Lit les blocs de la piste `track_number` depuis le premier `Cluster`, puis repositionne le démultiplexeur
    /// au début (la lecture vidéo reste utilisable). Piste absente, vidéo ou de codec inconnu : `UnsupportedCodec` ;
    /// piste compressée (zlib) ou chiffrée : `UnsupportedEncoding`.
    pub fn read_subtitle_blocks_with(
        &mut self,
        track_number: u64,
        limits: ScanLimits,
    ) -> Result<SubtitleScan, DemuxError> {
        let started = Instant::now();
        self.read_subtitle_blocks_with_clock(track_number, limits, move || started.elapsed())
    }

    fn read_subtitle_blocks_with_clock(
        &mut self,
        track_number: u64,
        limits: ScanLimits,
        elapsed: impl FnMut() -> Duration,
    ) -> Result<SubtitleScan, DemuxError> {
        let track = self.readable_track(track_number)?;
        let mut scans = self.scan_tracks(vec![track], limits, elapsed)?;
        Ok(scans.remove(0).1)
    }

    /// Lit en **un seul passage** la piste `track_number` puis, si elle est en texte, les autres pistes texte lisibles
    /// (`MAX_SUBTITLE_EXTRA_TRACKS` au plus). La première rendue est la piste demandée ; les autres qui dépassent un
    /// plafond (de piste ou d'ensemble) sont omises.
    pub fn read_subtitle_blocks_with_others(
        &mut self,
        track_number: u64,
    ) -> Result<Vec<(u64, SubtitleScan)>, DemuxError> {
        let primary = self.readable_track(track_number)?;
        let mut tracks = vec![primary];
        // Si la piste demandée dispose d'un index Cues prouvé complet par Tags, ne pas annuler le gain
        // en y mêlant les autres pistes (souvent bien plus volumineuses).
        let primary_indexed = self.is_track_cue_indexed(track_number);
        if !primary_indexed && tracks.iter().all(|track| !is_image_codec(track.codec)) {
            let others = self.subtitle_tracks.iter().filter(|track| {
                track.track_number != track_number
                    && !is_image_codec(track.codec)
                    && self.readable_track(track.track_number).is_ok()
            });
            tracks.extend(others.take(MAX_SUBTITLE_EXTRA_TRACKS).cloned());
        }
        // Le principal coupe à `subtitle_scan_budget` et dit « trop lent » ; la marge le laisse parler le premier.
        let limits = ScanLimits {
            max_duration: subtitle_scan_budget(self.cursor.len) + CHILD_SCAN_MARGIN,
            ..ScanLimits::default()
        };
        let started = Instant::now();
        self.scan_tracks(tracks, limits, move || started.elapsed())
    }

    fn readable_track(&self, track_number: u64) -> Result<MkvSubtitleTrack, DemuxError> {
        let track = self
            .subtitle_tracks
            .iter()
            .find(|t| t.track_number == track_number)
            .cloned()
            .ok_or(DemuxError::UnsupportedCodec)?;
        if track.ambiguous {
            return Err(DemuxError::MalformedData);
        }
        if track.codec == Codec::Unknown {
            return Err(DemuxError::UnsupportedCodec);
        }
        match track.compression {
            SubtitleCompression::Unsupported => return Err(DemuxError::UnsupportedEncoding),
            SubtitleCompression::HeaderStripTooLarge => return Err(DemuxError::HeaderStripTooLarge),
            SubtitleCompression::None | SubtitleCompression::HeaderStrip(_) => {}
        }
        Ok(track)
    }

    fn scan_tracks(
        &mut self,
        tracks: Vec<MkvSubtitleTrack>,
        limits: ScanLimits,
        elapsed: impl FnMut() -> Duration,
    ) -> Result<Vec<(u64, SubtitleScan)>, DemuxError> {
        self.cursor.check_usable()?;
        self.scan_cap = None;
        let slots = tracks.into_iter().map(Slot::new).collect();
        let mut scan = Scan { slots, limits, elapsed, elements: 0 };
        if scan.slots.iter().all(|slot| {
            self.subtitle_meta.uids.iter().any(|(t, _)| *t == slot.track.track_number)
                && self
                    .subtitle_meta
                    .cue_clusters
                    .iter()
                    .any(|(t, list)| *t == slot.track.track_number && !list.is_empty())
        }) && let Err(error) = self.ensure_subtitle_expected_frames()
        {
            let _ = self.rewind_to_first_cluster();
            return Err(error);
        }
        self.cursor.grouped = true;
        self.cursor.begin_scan_buffer();
        let outcome = if let Some(indexed) = self.collect_subtitle_cue_clusters(&scan.slots) {
            match self.scan_indexed_clusters(&mut scan, &indexed) {
                Ok(true) => Ok(()),
                // Index incomplet ou mensonger : repli sur le parcours complet sans sous-titre perdu.
                Ok(false) => {
                    for slot in &mut scan.slots {
                        slot.blocks.clear();
                        slot.total_bytes = 0;
                        slot.partial = false;
                    }
                    self.scan_segment(&mut scan)
                }
                Err(stop) => Err(stop),
            }
        } else {
            self.scan_segment(&mut scan)
        };
        let ended = self.cursor.end_scan_buffer();
        self.cursor.grouped = false;
        if scan.elements > scan.limits.max_elements {
            self.scan_cap = Some(ErrorCode::SubtitleElementLimit);
        }
        let restored = self.rewind_to_first_cluster();
        match outcome {
            Ok(()) => {}
            Err(Stop::Partial) => scan.slots.iter_mut().for_each(|slot| slot.partial = true),
            Err(Stop::Fatal(error)) => return Err(error),
        }
        ended?;
        restored?;
        if (scan.elapsed)() >= scan.limits.max_duration {
            return Err(DemuxError::LimitExceeded);
        }
        scan.slots.iter_mut().for_each(|slot| slot.blocks.sort_by_key(|b| b.start_us));
        if (scan.elapsed)() >= scan.limits.max_duration {
            return Err(DemuxError::LimitExceeded);
        }
        Ok(scan
            .slots
            .into_iter()
            .map(|slot| (slot.track.track_number, SubtitleScan { blocks: slot.blocks, partial: slot.partial }))
            .collect())
    }

    fn rewind_to_first_cluster(&mut self) -> Result<(), DemuxError> {
        self.current_cluster_end = None;
        self.current_cluster_unknown_size = false;
        self.current_cluster_ts = 0;
        self.pending_discontinuity = false;
        self.at_eos = self.first_cluster_pos.is_none();
        let target = self.first_cluster_pos.unwrap_or(self.segment_end);
        self.cursor.seek_to(target)
    }

    fn tick(&self, scan: &mut Scan<impl FnMut() -> Duration>) -> Flow<()> {
        scan.elements = scan.elements.checked_add(1).ok_or(Stop::Fatal(DemuxError::LimitExceeded))?;
        if scan.elements > scan.limits.max_elements || (scan.elapsed)() >= scan.limits.max_duration {
            return Err(Stop::Fatal(DemuxError::LimitExceeded));
        }
        Ok(())
    }

    fn is_track_cue_indexed(&self, track_number: u64) -> bool {
        self.subtitle_meta.expected_frames.iter().any(|(t, _)| *t == track_number)
            && self.subtitle_meta.cue_clusters.iter().any(|(t, list)| *t == track_number && !list.is_empty())
    }

    /// Construit la liste triée/dédupliquée des clusters indexés si **toutes** les pistes demandées ont des `Cues`
    /// et un `NUMBER_OF_FRAMES` connu dans `Tags` (preuve de complétude).
    fn collect_subtitle_cue_clusters(&self, slots: &[Slot]) -> Option<Vec<IndexedCluster>> {
        if slots.is_empty() {
            return None;
        }
        let mut by_cluster: std::collections::BTreeMap<u64, Vec<(u64, Option<u64>)>> =
            std::collections::BTreeMap::new();
        for slot in slots {
            if !self.is_track_cue_indexed(slot.track.track_number) {
                return None;
            }
            let list =
                self.subtitle_meta.cue_clusters.iter().find(|(t, _)| *t == slot.track.track_number).map(|(_, l)| l)?;
            for cue_ref in list {
                by_cluster.entry(cue_ref.cluster_abs_pos).or_default().push((slot.track.track_number, cue_ref.rel_pos));
            }
        }
        Some(by_cluster.into_iter().collect())
    }

    /// Parcourt uniquement les clusters annoncés par `Cues` (en sautant directement via `CueRelativePosition`
    /// lorsqu'il est présent pour toutes les pistes attendues dans le cluster). Renvoie `Ok(false)` dès qu'un
    /// cluster/bloc annoncé présente une anomalie de fichier, marque une piste `partial`, ne contient pas la piste
    /// promise, ou si le total final ne correspond pas au `NUMBER_OF_FRAMES` des `Tags` (index incomplet ou
    /// mensonger). Seuls entrée-sortie, annulation et plafonds arrêtent en `Err(Stop::Fatal(_))`.
    fn scan_indexed_clusters(
        &mut self,
        scan: &mut Scan<impl FnMut() -> Duration>,
        indexed: &[IndexedCluster],
    ) -> Flow<bool> {
        match self.scan_indexed_clusters_inner(scan, indexed) {
            Ok(true) if scan.slots.iter().all(|slot| !slot.partial) => Ok(true),
            Ok(_) | Err(Stop::Partial) => Ok(false),
            Err(Stop::Fatal(error)) => Err(Stop::Fatal(error)),
        }
    }

    fn scan_indexed_clusters_inner(
        &mut self,
        scan: &mut Scan<impl FnMut() -> Duration>,
        indexed: &[IndexedCluster],
    ) -> Flow<bool> {
        for (cluster_pos, expected) in indexed {
            self.tick(scan)?;
            let before: Vec<(u64, usize)> = expected
                .iter()
                .filter_map(|(t, _)| {
                    scan.slots.iter().find(|s| s.track.track_number == *t).map(|s| (*t, s.blocks.len()))
                })
                .collect();
            self.cursor.skip_to(*cluster_pos).map_err(Stop::from_error)?;
            let (id, size) = self.cursor.read_header(self.segment_end).map_err(Stop::from_error)?;
            if id != ID_CLUSTER {
                return Ok(false);
            }
            let cluster_data_start = self.cursor.pos;
            let end = self.cursor.resolve_end(size, self.segment_end, true).map_err(Stop::from_error)?;
            self.current_cluster_ts = 0;

            let all_have_rel = size.is_some() && expected.iter().all(|(_, rp)| rp.is_some());
            if all_have_rel {
                // Lit le ClusterTimestamp en début de cluster (souvent le 1er élément).
                let (tid, tsz) = self.cursor.read_header(end).map_err(Stop::from_error)?;
                if tid != ID_CLUSTER_TIMESTAMP {
                    return Ok(false);
                }
                let tend = self.cursor.resolve_end(tsz, end, false).map_err(Stop::from_error)?;
                self.current_cluster_ts =
                    self.cursor.read_uint(tend.saturating_sub(self.cursor.pos), tend).map_err(Stop::from_error)?;
                for (track_num, rel_opt) in expected {
                    self.tick(scan)?;
                    let count_before =
                        scan.slots.iter().find(|s| s.track.track_number == *track_num).map(|s| s.blocks.len());
                    let Some(rel) = rel_opt else { return Ok(false) };
                    let Some(block_abs) = cluster_data_start.checked_add(*rel) else { return Ok(false) };
                    if block_abs >= end {
                        return Ok(false);
                    }
                    self.cursor.skip_to(block_abs).map_err(Stop::from_error)?;
                    let (bid, bsz) = self.cursor.read_header(end).map_err(Stop::from_error)?;
                    let bend = self.cursor.resolve_end(bsz, end, false).map_err(Stop::from_error)?;
                    match bid {
                        ID_SIMPLE_BLOCK => self.scan_block(scan, bend, None)?,
                        ID_BLOCK_GROUP => self.scan_group(scan, bend)?,
                        _ => return Ok(false),
                    }
                    if scan.slots.iter().any(|slot| slot.partial) {
                        return Ok(false);
                    }
                    let Some(before_len) = count_before else { return Ok(false) };
                    let after_len =
                        scan.slots.iter().find(|s| s.track.track_number == *track_num).map(|s| s.blocks.len());
                    if after_len.is_none_or(|n| n <= before_len) {
                        return Ok(false);
                    }
                }
            } else {
                self.scan_cluster(scan, end, size.is_none())?;
                if scan.slots.iter().any(|slot| slot.partial) {
                    return Ok(false);
                }
            }

            for (track_num, count_before) in before {
                if let Some(slot) = scan.slots.iter().find(|s| s.track.track_number == track_num)
                    && slot.blocks.len() == count_before
                {
                    return Ok(false);
                }
            }
        }
        // Vérification finale de complétude contre NUMBER_OF_FRAMES dans Tags.
        for slot in &scan.slots {
            let expected =
                self.subtitle_meta.expected_frames.iter().find(|(t, _)| *t == slot.track.track_number).map(|(_, n)| *n);
            if expected != Some(slot.blocks.len() as u64) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn scan_segment(&mut self, scan: &mut Scan<impl FnMut() -> Duration>) -> Flow<()> {
        let Some(first) = self.first_cluster_pos else { return Ok(()) };
        self.cursor.seek_to(first).map_err(Stop::from_error)?;
        while self.cursor.pos < self.segment_end {
            self.tick(scan)?;
            let (id, size) = self.cursor.read_header(self.segment_end).map_err(Stop::from_error)?;
            let end = self.cursor.resolve_end(size, self.segment_end, id == ID_CLUSTER).map_err(Stop::from_error)?;
            if id == ID_CLUSTER {
                self.cursor.resume_scan_buffer();
                self.current_cluster_ts = 0;
                self.scan_cluster(scan, end, size.is_none())?;
            } else {
                self.cursor.pause_scan_buffer();
                self.cursor.seek_to(end).map_err(Stop::from_error)?;
            }
        }
        Ok(())
    }

    fn scan_cluster(
        &mut self,
        scan: &mut Scan<impl FnMut() -> Duration>,
        cluster_end: u64,
        unknown_size: bool,
    ) -> Flow<()> {
        while self.cursor.pos < cluster_end {
            self.tick(scan)?;
            let elem_start = self.cursor.pos;
            let (id, size) = self.cursor.read_header(cluster_end).map_err(Stop::from_error)?;
            if unknown_size
                && matches!(
                    id,
                    ID_CLUSTER | ID_CUES | ID_ATTACHMENTS | ID_CHAPTERS | ID_TAGS | ID_SEEK_HEAD | ID_INFO | ID_TRACKS
                )
            {
                return self.cursor.skip_to(elem_start).map_err(Stop::from_error);
            }
            let end = self.cursor.resolve_end(size, cluster_end, false).map_err(Stop::from_error)?;
            match id {
                ID_CLUSTER_TIMESTAMP => {
                    let len = end.saturating_sub(self.cursor.pos);
                    self.current_cluster_ts = self.cursor.read_uint(len, end).map_err(Stop::from_error)?;
                }
                ID_SIMPLE_BLOCK => self.scan_block(scan, end, None)?,
                ID_BLOCK_GROUP => self.scan_group(scan, end)?,
                _ => {}
            }
            self.cursor.skip_to(end).map_err(Stop::from_error)?;
        }
        Ok(())
    }

    fn scan_group(&mut self, scan: &mut Scan<impl FnMut() -> Duration>, group_end: u64) -> Flow<()> {
        let mut block: Option<(u64, u64)> = None;
        let mut duration_ticks: Option<u64> = None;
        while self.cursor.pos < group_end {
            self.tick(scan)?;
            let (id, size) = self.cursor.read_header(group_end).map_err(Stop::from_error)?;
            let end = self.cursor.resolve_end(size, group_end, false).map_err(Stop::from_error)?;
            match id {
                ID_BLOCK => block = Some((self.cursor.pos, end)),
                ID_BLOCK_DURATION => {
                    let len = end.saturating_sub(self.cursor.pos);
                    duration_ticks = Some(self.cursor.read_uint(len, end).map_err(Stop::from_error)?);
                }
                _ => {}
            }
            self.cursor.skip_to(end).map_err(Stop::from_error)?;
        }
        if let Some((start, end)) = block {
            self.cursor.skip_to(start).map_err(Stop::from_error)?;
            self.scan_block(scan, end, Some(duration_ticks))?;
        }
        Ok(())
    }

    /// `duration` : `None` pour un `SimpleBlock` ; `Some(ticks)` (éventuellement absentes) pour un `Block`.
    fn scan_block(
        &mut self,
        scan: &mut Scan<impl FnMut() -> Duration>,
        block_end: u64,
        duration: Option<Option<u64>>,
    ) -> Flow<()> {
        let track_number = self.cursor.read_vint(block_end, true).map_err(Stop::from_error)?.ok_or(Stop::Partial)?;
        if track_number == 0 {
            return Err(Stop::Partial);
        }
        let mut header = [0u8; 3];
        self.cursor.read_exact_bounded(&mut header, block_end).map_err(Stop::from_error)?;
        let Some(index) = scan.slots.iter().position(|slot| slot.track.track_number == track_number) else {
            return Ok(());
        };
        let Some(slot) = scan.slots.get_mut(index) else { return Ok(()) };
        let [hi, lo, flags] = header;
        if flags & 0x06 != 0 {
            slot.partial = true;
            return Ok(());
        }
        let strip: &[u8] = match &slot.track.compression {
            SubtitleCompression::HeaderStrip(prefix) => prefix,
            _ => &[],
        };
        let strip_len = strip.len();
        let payload_len = usize::try_from(block_end.saturating_sub(self.cursor.pos))
            .map_err(|_| Stop::Fatal(DemuxError::LimitExceeded))?;
        let (block_cap, total_cap) = if is_image_codec(slot.track.codec) {
            (MAX_SUBTITLE_IMAGE_BLOCK_BYTES, MAX_SUBTITLE_IMAGE_TOTAL_BYTES)
        } else {
            (MAX_SUBTITLE_TEXT_BLOCK_BYTES, MAX_SUBTITLE_TEXT_TOTAL_BYTES)
        };
        let size = strip_len.checked_add(payload_len).ok_or(Stop::Fatal(DemuxError::LimitExceeded))?;
        let new_total = slot.total_bytes.checked_add(size).ok_or(Stop::Fatal(DemuxError::LimitExceeded))?;
        if size > block_cap || new_total > total_cap || slot.blocks.len() >= MAX_SUBTITLE_CUES {
            if index == 0 {
                if slot.track.codec == Codec::Ass && slot.blocks.len() >= MAX_SUBTITLE_CUES {
                    self.scan_cap = Some(ErrorCode::SubtitleEventLimit);
                }
                return Err(Stop::Fatal(DemuxError::LimitExceeded));
            }
            scan.slots.remove(index);
            return Ok(());
        }
        let strip = strip.to_vec();
        let rel_ts = i16::from_be_bytes([hi, lo]);
        // Le minutage se contrôle avant toute réservation ou lecture de la charge : un bloc écarté n'est jamais lu.
        let Some((start_us, duration_us)) = self.block_timing(rel_ts, duration) else {
            slot.partial = true;
            return Ok(());
        };
        // Les images ne partagent leur passage avec aucune autre piste : les plafonds d'ensemble sont ceux du texte.
        if !is_image_codec(slot.track.codec) && !scan.make_room(index, size) {
            return Ok(());
        }
        let mut data = Vec::with_capacity(size);
        data.extend_from_slice(&strip);
        data.resize(size, 0);
        let payload = data.get_mut(strip_len..).ok_or(Stop::Partial)?;
        self.cursor.read_exact_bounded(payload, block_end).map_err(Stop::from_error)?;
        if let Some(slot) = scan.slots.get_mut(index) {
            slot.total_bytes = new_total;
            slot.blocks.push(MkvSubtitleBlock { start_us, duration_us, data });
        }
        Ok(())
    }

    /// Début et durée en microsecondes ; `None` si l'un est négatif, hors des bornes du contrat ou trop long.
    fn block_timing(&self, rel_ts: i16, duration: Option<Option<u64>>) -> Option<(i64, Option<i64>)> {
        let ticks = i128::from(self.current_cluster_ts).checked_add(i128::from(rel_ts))?;
        let start_us = ticks_to_us(ticks, self.timestamp_scale_ns).ok()?;
        if start_us < 0 {
            return None;
        }
        let duration_us = match duration.flatten() {
            Some(ticks) => {
                let us = ticks_to_us(i128::from(ticks), self.timestamp_scale_ns).ok()?;
                if us > MAX_BLOCK_DURATION_US || start_us.checked_add(us)? > MAX_POSITION_US {
                    return None;
                }
                Some(us)
            }
            None => None,
        };
        Some((start_us, duration_us))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::io::{self, Cursor, Read, Seek, SeekFrom};
    use std::rc::Rc;
    use std::time::Duration;

    use crate::corpus_subtitles::{MkvSubtitleBlock, MkvSubtitleTrack, build_mkv_subtitles};

    use super::*;

    /// Lecteur factice qui fait avancer l'horloge simulee des que la plage `trigger` (le dernier bloc) est lue.
    struct AdvancingReader {
        inner: Cursor<Vec<u8>>,
        trigger_start: u64,
        trigger_end: u64,
        clock: Rc<Cell<Duration>>,
        after_trigger: Duration,
    }

    impl Read for AdvancingReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let start = self.inner.position();
            let n = self.inner.read(buf)?;
            let end = start.saturating_add(n as u64);
            if n > 0 && start < self.trigger_end && end > self.trigger_start {
                self.clock.set(self.after_trigger);
            }
            Ok(n)
        }
    }

    impl Seek for AdvancingReader {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.inner.seek(pos)
        }
    }

    #[test]
    fn st7b_given_derniere_lecture_depasse_max_duration_when_scan_finit_then_limit_exceeded() {
        let marker = b"ZZ-TEST-dernier-bloc-lent";
        let mut srt = MkvSubtitleTrack::srt(2, "fra", "ZZ-TEST-delai");
        srt.blocks = vec![MkvSubtitleBlock { timestamp_ms: 1_000, duration_ms: Some(1_000), data: marker.to_vec() }];
        let bytes = build_mkv_subtitles(&[srt]);
        let start =
            bytes.windows(marker.len()).position(|w| w == marker).expect("charge du dernier bloc presente dans le MKV")
                as u64;
        let clock = Rc::new(Cell::new(Duration::ZERO));
        let reader = AdvancingReader {
            inner: Cursor::new(bytes),
            trigger_start: start,
            trigger_end: start + marker.len() as u64,
            clock: Rc::clone(&clock),
            after_trigger: Duration::from_secs(10),
        };
        let mut demux = MkvDemuxer::open(reader).expect("ouverture MKV valide");
        // Avant la lecture du dernier bloc, l'horloge reste a 0 (< 1 s).
        assert_eq!(clock.get(), Duration::ZERO);
        let result = demux.read_subtitle_blocks_with_clock(
            2,
            ScanLimits { max_elements: 10_000, max_duration: Duration::from_secs(1) },
            || clock.get(),
        );
        assert_eq!(clock.get(), Duration::from_secs(10), "la lecture du dernier bloc a du declencher l'horloge");
        assert_eq!(result, Err(DemuxError::LimitExceeded));
    }
}
