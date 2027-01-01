//! Demultiplexeur AVI audio borne (MP3 `0x0055` CBR/ABR/VBR et AAC brut ou ADTS, 0 `unsafe`).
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

use std::collections::VecDeque;
use std::io::{self, SeekFrom};
use std::sync::{Arc, Mutex};

use crate::avi_aac::{self, AacConfig, AacStream, MAX_AAC_CHUNK_BYTES, SAMPLES_PER_FRAME};
use crate::decode::check_aac_config;
use utsushi_riff::{
    MAX_RIFF_SEGMENTS, MAX_TAIL_SCAN_CHUNKS, RiffError, RiffSegment, index_covers_strh_length,
    parse_opendml_index_with_budget, parse_riff_segments, verify_movi_tails,
};

use symphonia::core::audio::Channels;
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::AudioCodecParameters;
use symphonia::core::codecs::audio::well_known::{CODEC_ID_AAC, CODEC_ID_MP3};
use symphonia::core::common::FourCc;
use symphonia::core::errors::{Error as SymphoniaError, Result as SymphoniaResult, SeekErrorKind};
use symphonia::core::formats::{FormatId, FormatInfo, FormatReader, MediaInfo, SeekMode, SeekTo, SeekedTo, Track};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::{Metadata, MetadataLog};
use symphonia::core::packet::Packet;
use symphonia::core::units::{Duration as SymphoniaDuration, TimeBase, Timestamp};
use utsushi_ipc::ErrorCode;
use utsushi_ipc::limits::{MAX_AUDIO_SAMPLE_RATE, MAX_POSITION_US, MAX_TRACKS, MIN_AUDIO_SAMPLE_RATE};

/// Profondeur maximale d'imbrication de listes `LIST`.
const MAX_BOX_DEPTH: usize = 32;
/// Nombre maximal de chunks d'en-tete inspectes dans `RIFF` / `hdrl`.
const MAX_HEADER_CHUNKS: u32 = 4_096;
/// Taille maximale d'un chunk `strf` audio (`WAVEFORMATEX`, 64 Kio).
const MAX_AUDIO_STRF_BYTES: u64 = 64 * 1024;
/// Suite de `WAVEFORMATEX` retenue pour l'AAC (`HEAACWAVEINFO` et sa configuration).
const MAX_AAC_EXTRA_BYTES: u16 = 256;
/// Trames AAC relues avant la cible d'un saut (recouvrement de la MDCT).
const AAC_PREROLL_FRAMES: u64 = 2;
/// Taille maximale acceptee pour l'index `idx1` (16 Mio -> 1 048 576 entrees de 16 octets).
const MAX_IDX1_BYTES: u64 = 16 * 1024 * 1024;
/// Nombre maximal de chunks audio retenus pour une piste.
const MAX_AUDIO_CHUNKS: usize = 500_000;
/// Taille maximale d'un chunk audio individuel (2 Mio, aligne sur `MAX_PACKET_BYTES`).
const MAX_CHUNK_BYTES: u32 = 2 * 1024 * 1024;
/// Nombre maximal de chunks inspectes dans `movi` lors du repli sans `idx1`.
const MAX_MOVI_CHUNKS: u32 = 2_000_000;
/// Taille maximale du tampon de reassemblage et borne de recherche de resynchronisation MP3 (64 Kio).
/// Note : une seule resynchronisation peut couvrir plus de `MAX_CONSECUTIVE_CORRUPT_FRAMES` (8) trames
/// si elles tiennent dans cette limite de 64 Kio.
const MAX_RESYNC_BYTES: usize = 64 * 1024;
/// Nombre maximal d'octets ignores consecutivement lors d'une recherche de syncword MP3 initiale.
const MAX_SYNC_SKIP_BYTES: usize = 64 * 1024;
/// Nombre maximal de trames MP3 abimees consecutives avant refus en `CorruptMedia`.
pub(crate) const MAX_CONSECUTIVE_CORRUPT_FRAMES: u32 = 8;
/// Taille maximale d'un paquet de silence synthetique (en echantillons par canal, borne la file `pending`).
const SILENCE_PACKET_MAX_FRAMES: u64 = 4096;
/// Profondeur maximale du reservoir de bits MP3 (`main_data_begin` sur 9 bits = 511 octets).
const MP3_MAX_BIT_RESERVOIR_BYTES: usize = 511;

const FORMAT_INFO_AVI: FormatInfo = FormatInfo {
    format: FormatId::new(FourCc::new(*b"AVI ")),
    short_name: "avi",
    long_name: "Audio Video Interleave (MP3, AAC)",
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
struct CachedAudioChunk {
    chunk_pos: u64,
    size: u32,
}

/// Index AVI audio conserve en cache pour reouvrir la piste active sans re-parcourir `indx`/`idx1`/`movi`.
///
/// Ne conserve qu'une seule table de chunks en memoire (pour la piste active) afin de garantir
/// le budget memoire de 500 000 entrees meme sur un fichier multi-pistes.
pub struct AviAudioIndex {
    file_len: u64,
    has_avix: bool,
    riff_segments: Vec<RiffSegment>,
    movi_segments: Vec<(u64, u64)>,
    idx1_span: Option<(u64, u64)>,
    streams: Vec<AviAudioStream>,
    active_track: Mutex<(u32, Arc<Vec<CachedAudioChunk>>)>,
}

impl AviAudioIndex {
    /// Identifiant de la piste dont la table est actuellement en memoire.
    pub fn cached_track_id(&self) -> u32 {
        self.active_track.lock().map_or(0, |guard| guard.0)
    }

    /// Nombre d'entrees actuellement en memoire (une seule table active a la fois).
    pub fn cached_chunk_count(&self) -> usize {
        self.active_track.lock().map_or(0, |guard| guard.1.len())
    }
}

#[derive(Clone, Copy)]
struct AviAudioStream {
    track_id: u32,
    chunk_id: [u8; 4],
    channels: u8,
    sample_rate: u32,
    strh_scale: u32,
    strh_rate: u32,
    strh_length: u32,
    strh_sample_size: u32,
    /// Plage `(payload_start, payload_len)` du chunk `indx` OpenDML dans `strl`, si present.
    indx: Option<(u64, u64)>,
    /// `None` pour une piste MP3.
    aac: Option<AacStream>,
    /// `None` si la piste audio est lisible (MP3 ou AAC valide), sinon erreur limitee a cette piste.
    rejection: Option<ErrorCode>,
}

#[derive(Clone, Copy)]
struct Mp3FrameInfo {
    version: u8,
    frame_len: usize,
    samples: u64,
    sample_rate: u32,
    channels: u8,
    main_data_len: usize,
}

enum NextMp3Item {
    Frame(StreamPos, Mp3FrameInfo, Vec<u8>),
    Silence(u64),
    Eof,
}

/// Snapshot leger de la position dans le flux de chunks pour le pre-roll au `seek`.
#[derive(Clone, Copy)]
struct StreamPos {
    chunk_idx: usize,
    chunk_offset: usize,
    sample_ts: u64,
}

/// Parcours borne pour le fuzzing : ouverture, paquets, saut, paquets, sans decodeur (donc aussi sous Linux).
/// Au plus `max_packets` paquets avant et apres le saut. Renvoie leur nombre ; `Err` : un invariant est viole.
#[doc(hidden)]
pub fn walk_for_fuzz(bytes: Vec<u8>, max_packets: usize) -> Result<usize, String> {
    let Ok(mut reader) = AviAudioReader::open(Box::new(io::Cursor::new(bytes)), None) else { return Ok(0) };
    let max_len = if reader.aac.is_some() { MAX_AAC_CHUNK_BYTES } else { MAX_RESYNC_BYTES };
    let track_id = reader.track_id;
    let mut read = 0usize;
    for seek_to in [None, Some(SAMPLES_PER_FRAME)] {
        if let Some(target) = seek_to {
            let Ok(ts) = Timestamp::try_from(target) else { break };
            if reader.seek(SeekMode::Accurate, SeekTo::Timestamp { ts, track_id }).is_err() {
                break;
            }
        }
        for _ in 0..max_packets {
            let Ok(Some(packet)) = reader.next_packet() else { break };
            if packet.data.len() > max_len {
                return Err(format!("paquet AVI de {} octets", packet.data.len()));
            }
            read = read.saturating_add(1);
        }
    }
    Ok(read)
}

/// Demultiplexeur AVI audio borne implementant `FormatReader` (Symphonia 0.6).
pub struct AviAudioReader {
    source: Box<dyn MediaSource>,
    index: Arc<AviAudioIndex>,
    chunks: Arc<Vec<CachedAudioChunk>>,
    tracks: Vec<Track>,
    media_info: MediaInfo,
    metadata: MetadataLog,
    track_id: u32,
    chunk_id: [u8; 4],
    mpeg_version: u8,
    samples_per_frame: u64,
    sample_rate: u32,
    channels: u8,
    strh_scale: u32,
    strh_rate: u32,
    strh_sample_size: u32,
    /// Piste AAC : les chunks portent un en-tete ADTS a retirer.
    aac: Option<(AacStream, bool)>,
    stream_locked: bool,
    frames_read: u64,
    total_frame_bytes: u64,
    consecutive_corrupt_frames: u32,
    pending_silence_samples: u64,
    /// Index du prochain chunk a lire (ou en cours de lecture partielle).
    chunk_idx: usize,
    /// Octets deja consommes dans `chunks[chunk_idx]`.
    chunk_offset: usize,
    /// Chunk verifie en cours de consommation (evite de relire le fichier si > `MAX_RESYNC_BYTES`).
    loaded_chunk_idx: Option<usize>,
    loaded_chunk_data: Vec<u8>,
    /// Tampon de reassemblage inter-chunks pour trames MP3 a cheval sur deux `01wb`.
    buf: Vec<u8>,
    buf_pos: usize,
    /// Horodatage courant en echantillons (base `1 / sample_rate`).
    current_sample: u64,
    /// Position du debut de `buf[buf_pos..]` dans les chunks (pour calcul exact au seek).
    buf_chunks: Vec<(usize, usize, usize)>,
}

impl AviAudioReader {
    /// Ouvre et valide le conteneur AVI, puis indexe les chunks de la piste audio (MP3 ou AAC) choisie.
    pub fn open(mut source: Box<dyn MediaSource>, wanted_track: Option<u32>) -> Result<Self, ErrorCode> {
        let file_len = source.seek(SeekFrom::End(0)).map_err(|_| ErrorCode::OpenFailed)?;
        if file_len < 12 {
            return Err(ErrorCode::CorruptMedia);
        }

        let head = read_exact_at(&mut *source, 0, file_len, 12)?;
        if !is_avi_header(&head) {
            return Err(ErrorCode::CorruptMedia);
        }

        let segments = parse_riff_segments(&mut source, file_len, MAX_RIFF_SEGMENTS).map_err(map_riff_error)?;
        let has_avix = segments.len() > 1;
        let seg0 = segments.first().ok_or(ErrorCode::CorruptMedia)?;
        let riff_end = seg0.riff_end;

        let mut header_chunks = 0u32;
        let mut streams: Vec<AviAudioStream> = Vec::new();
        let mut total_streams = 0usize;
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

        // Collecte les plages `movi` de tous les segments ; en OpenDML multi-segments, chaque `AVIX` doit avoir `movi`.
        let mut movi_segments = Vec::with_capacity(segments.len());
        for seg in &segments {
            let Some(movi) = seg.movi else {
                return Err(ErrorCode::CorruptMedia);
            };
            movi_segments.push(movi);
        }

        // Valide la piste demandee d'apres les en-tetes (`strh`, `strf`) avant de lire le moindre index.
        let chosen = select_audio_stream(&streams, wanted_track)?;
        let mut entries_budget_used = 0usize;
        let chosen_chunks = build_track_chunks(
            &mut source,
            file_len,
            has_avix,
            &segments,
            &movi_segments,
            idx1_span,
            chosen,
            &mut entries_budget_used,
        )?;
        let chunks_arc = Arc::new(chosen_chunks);

        let index = Arc::new(AviAudioIndex {
            file_len,
            has_avix,
            riff_segments: segments,
            movi_segments,
            idx1_span,
            streams,
            active_track: Mutex::new((chosen.track_id, chunks_arc)),
        });
        Self::open_with_index(source, index, wanted_track)
    }

    /// Ouvre un lecteur AVI audio sur une source en reutilisant l'index deja calcule pour la piste active.
    /// En cas de changement de piste, re-parse uniquement l'index de la nouvelle piste et remplace la table
    /// en memoire sans conserver l'ancienne. Si la taille du fichier a change, effectue une ouverture complete.
    pub fn open_with_index(
        mut source: Box<dyn MediaSource>,
        index: Arc<AviAudioIndex>,
        wanted_track: Option<u32>,
    ) -> Result<Self, ErrorCode> {
        let current_len = match source.byte_len() {
            Some(len) => len,
            None => source.seek(SeekFrom::End(0)).map_err(|_| ErrorCode::OpenFailed)?,
        };
        if current_len != index.file_len {
            return Self::open(source, wanted_track);
        }
        let mut chosen = select_audio_stream(&index.streams, wanted_track)?;

        let cached_for_track = index
            .active_track
            .lock()
            .ok()
            .and_then(|guard| if guard.0 == chosen.track_id { Some(Arc::clone(&guard.1)) } else { None });
        let chunks = match cached_for_track {
            Some(existing) => existing,
            None => {
                let mut entries_budget_used = 0usize;
                let fresh = build_track_chunks(
                    &mut source,
                    index.file_len,
                    index.has_avix,
                    &index.riff_segments,
                    &index.movi_segments,
                    index.idx1_span,
                    chosen,
                    &mut entries_budget_used,
                )?;
                let fresh_arc = Arc::new(fresh);
                if let Ok(mut guard) = index.active_track.lock() {
                    *guard = (chosen.track_id, Arc::clone(&fresh_arc));
                }
                fresh_arc
            }
        };
        if chunks.is_empty() {
            return Err(ErrorCode::CorruptMedia);
        }

        let mut reader = Self {
            source,
            index,
            chunks,
            tracks: Vec::new(),
            media_info: MediaInfo::default(),
            metadata: MetadataLog::default(),
            track_id: chosen.track_id,
            chunk_id: chosen.chunk_id,
            mpeg_version: 0,
            samples_per_frame: 1152,
            sample_rate: chosen.sample_rate,
            channels: chosen.channels,
            strh_scale: chosen.strh_scale,
            strh_rate: chosen.strh_rate,
            strh_sample_size: chosen.strh_sample_size,
            aac: None,
            stream_locked: false,
            frames_read: 0,
            total_frame_bytes: 0,
            consecutive_corrupt_frames: 0,
            pending_silence_samples: 0,
            chunk_idx: 0,
            chunk_offset: 0,
            loaded_chunk_idx: None,
            loaded_chunk_data: Vec::new(),
            buf: Vec::new(),
            buf_pos: 0,
            current_sample: 0,
            buf_chunks: Vec::new(),
        };

        if let Some(aac) = chosen.aac {
            reader.start_aac(chosen, aac)?;
            return Ok(reader);
        }

        // Recoupe frequence et canaux declares dans WAVEFORMATEX avec la premiere trame MP3 :
        // s'ils different, la trame MP3 fait foi pour les parametres et horodatages.
        let NextMp3Item::Frame(_, first_info, _) = reader.read_next_mp3_item().map_err(|_| ErrorCode::CorruptMedia)?
        else {
            return Err(ErrorCode::CorruptMedia);
        };
        if !(MIN_AUDIO_SAMPLE_RATE..=MAX_AUDIO_SAMPLE_RATE).contains(&first_info.sample_rate)
            || !(1..=2).contains(&first_info.channels)
        {
            return Err(ErrorCode::CorruptMedia);
        }
        chosen.sample_rate = first_info.sample_rate;
        chosen.channels = first_info.channels;
        reader.mpeg_version = first_info.version;
        reader.samples_per_frame = first_info.samples;
        reader.sample_rate = first_info.sample_rate;
        reader.channels = first_info.channels;
        reader.stream_locked = true;
        reader.reset_stream();

        reader.tracks = reader.build_tracks(chosen);
        reader.media_info = build_media_info(chosen, &reader.chunks);
        Ok(reader)
    }

    /// Pistes lisibles ; `chosen` porte les parametres constates de la piste active.
    fn build_tracks(&self, chosen: AviAudioStream) -> Vec<Track> {
        self.index
            .streams
            .iter()
            .copied()
            .filter(|s| s.rejection.is_none())
            .map(|s| build_track(if s.track_id == chosen.track_id { chosen } else { s }))
            .collect()
    }

    /// Lit le premier chunk AAC pour savoir s'il porte un en-tete ADTS, puis fixe la configuration de la piste.
    fn start_aac(&mut self, mut chosen: AviAudioStream, mut aac: AacStream) -> Result<(), ErrorCode> {
        let first = self.read_aac_chunk(0).map_err(|_| ErrorCode::CorruptMedia)?.ok_or(ErrorCode::CorruptMedia)?;
        let adts = match avi_aac::parse_adts(&first) {
            Some(header) => {
                aac.config = aac.config_from_adts(header)?;
                true
            }
            None if aac.needs_adts => return Err(ErrorCode::UnsupportedAudio),
            None => false,
        };
        // Un chunk vaut 1 024 trames : la cadence du conteneur (`dwRate / dwScale`) doit le dire aussi.
        if !is_paced_per_frame(chosen.strh_rate, chosen.strh_scale, aac.config.sample_rate) {
            return Err(ErrorCode::UnsupportedAudio);
        }
        chosen.aac = Some(aac);
        chosen.sample_rate = aac.config.sample_rate;
        chosen.channels = aac.config.channels;
        self.sample_rate = chosen.sample_rate;
        self.channels = chosen.channels;
        self.aac = Some((aac, adts));
        self.tracks = self.build_tracks(chosen);
        self.media_info = build_media_info(chosen, &self.chunks);
        Ok(())
    }

    fn read_aac_chunk(&mut self, idx: usize) -> SymphoniaResult<Option<Vec<u8>>> {
        let Some(&chunk) = self.track_chunks().get(idx) else { return Ok(None) };
        utsushi_riff::read_verified_chunk(
            &mut self.source,
            chunk.chunk_pos,
            self.chunk_id,
            chunk.size,
            MAX_AAC_CHUNK_BYTES,
        )
        .map(Some)
        .map_err(|_| corrupt_io())
    }

    /// Une trame AAC par chunk : le rang du chunk donne l'horodatage.
    fn next_aac_packet(&mut self, adts: bool, config: AacConfig) -> SymphoniaResult<Option<Packet>> {
        let Some(mut data) = self.read_aac_chunk(self.chunk_idx)? else { return Ok(None) };
        if adts {
            let header = avi_aac::parse_adts(&data).ok_or_else(corrupt_io)?;
            let stream = self.aac.map(|(stream, _)| stream).ok_or_else(corrupt_io)?;
            let found = stream.config_from_adts(header).map_err(|_| corrupt_io())?;
            if found.asc() != config.asc() {
                return Err(SymphoniaError::DecodeError("avi aac changement de frequence ou de canaux"));
            }
            data.drain(..header.header_len);
        }
        let ts = u64::try_from(self.chunk_idx).map_err(|_| corrupt_io())?.saturating_mul(SAMPLES_PER_FRAME);
        let pts = Timestamp::try_from(ts).map_err(|_| corrupt_io())?;
        self.chunk_idx = self.chunk_idx.saturating_add(1);
        Ok(Some(Packet::new(self.track_id, pts, SymphoniaDuration::from(SAMPLES_PER_FRAME), data)))
    }

    /// Acces direct au chunk qui precede la cible de `AAC_PREROLL_FRAMES` trames.
    fn seek_aac(&mut self, target_sample: u64) -> SymphoniaResult<SeekedTo> {
        let frame = target_sample / SAMPLES_PER_FRAME;
        if usize::try_from(frame).map_or(true, |f| f >= self.track_chunks().len()) {
            return Err(SymphoniaError::SeekError(SeekErrorKind::OutOfRange));
        }
        let landing = frame.saturating_sub(AAC_PREROLL_FRAMES);
        self.chunk_idx = usize::try_from(landing).map_err(|_| corrupt_io())?;
        let required_ts = Timestamp::try_from(target_sample).map_err(|_| corrupt_io())?;
        let actual_ts = Timestamp::try_from(landing.saturating_mul(SAMPLES_PER_FRAME)).map_err(|_| corrupt_io())?;
        Ok(SeekedTo { track_id: self.track_id, required_ts, actual_ts })
    }

    /// Renvoie une reference partagee vers l'index AVI deja calcule (pour `reopen` / changement de piste).
    pub fn index(&self) -> Arc<AviAudioIndex> {
        Arc::clone(&self.index)
    }

    fn track_chunks(&self) -> &[CachedAudioChunk] {
        self.chunks.as_slice()
    }

    fn reset_stream(&mut self) {
        self.chunk_idx = 0;
        self.chunk_offset = 0;
        self.loaded_chunk_idx = None;
        self.loaded_chunk_data.clear();
        self.buf.clear();
        self.buf_pos = 0;
        self.current_sample = 0;
        self.frames_read = 0;
        self.total_frame_bytes = 0;
        self.consecutive_corrupt_frames = 0;
        self.pending_silence_samples = 0;
        self.buf_chunks.clear();
    }

    fn seek_to_pos(&mut self, pos: StreamPos) {
        self.chunk_idx = pos.chunk_idx;
        self.chunk_offset = pos.chunk_offset;
        self.loaded_chunk_idx = None;
        self.loaded_chunk_data.clear();
        self.buf.clear();
        self.buf_pos = 0;
        self.current_sample = pos.sample_ts;
        self.frames_read = if pos.sample_ts > 0 { 1 } else { 0 };
        self.total_frame_bytes = 0;
        self.consecutive_corrupt_frames = 0;
        self.pending_silence_samples = 0;
        self.buf_chunks.clear();
    }

    fn matches_stream(&self, info: Mp3FrameInfo) -> bool {
        info.version == self.mpeg_version && info.sample_rate == self.sample_rate && info.channels == self.channels
    }

    fn peek_header_at(&self, pos: usize) -> Option<[u8; 4]> {
        let s = self.buf.get(pos..pos.checked_add(4)?)?;
        Some([*s.first()?, *s.get(1)?, *s.get(2)?, *s.get(3)?])
    }

    /// Plafond absolu (en echantillons) correspondant a `skipped_bytes` au debit MP3 Layer III minimal
    /// valide pour la version MPEG du flux (32 kbps = 4000 octets/s en MPEG-1, 8 kbps = 1000 octets/s en MPEG-2/2.5).
    /// Protege contre un `dwScale`/`dwRate` hostile demandant une duree de silence demesuree.
    fn max_silence_samples_for_bytes(&self, skipped_bytes: usize) -> u64 {
        let min_bytes_per_sec: u128 = if self.mpeg_version == 0x03 { 4_000 } else { 1_000 };
        let bytes = u128::try_from(skipped_bytes).unwrap_or(u128::MAX);
        let sr = u128::from(self.sample_rate.max(1));
        let ceil_samples = bytes
            .checked_mul(sr)
            .and_then(|v| v.checked_add(min_bytes_per_sec.saturating_sub(1)))
            .and_then(|v| v.checked_div(min_bytes_per_sec))
            .unwrap_or(u128::from(u64::MAX));
        let capped = u64::try_from(ceil_samples).unwrap_or(u64::MAX);
        if skipped_bytes > 0 { capped.max(self.samples_per_frame) } else { 0 }
    }

    /// Estime la duree perdue (en echantillons) lors d'une resynchronisation bornee :
    /// - En VBR/ABR par trame (`dwSampleSize == 0`) avec atterrissage en debut de chunk (`c_off == 0`),
    ///   utilise la position du chunk (`c_idx * scale * sample_rate / rate - current_sample`), exacte a l'echantillon.
    /// - Sinon (CBR decoupe arbitrairement ou atterrissage en milieu de chunk), convertit `skipped_bytes`
    ///   via la taille moyenne observee des trames (`total_frame_bytes / frames_read`).
    ///
    /// Dans tous les cas, la duree est plafonnee par `max_silence_samples_for_bytes(skipped_bytes)`.
    fn estimate_lost_samples(&self, skipped_bytes: usize, (c_idx, c_off): (usize, usize)) -> u64 {
        let cap = self.max_silence_samples_for_bytes(skipped_bytes);
        if self.strh_sample_size == 0 && self.strh_rate == self.sample_rate && self.strh_rate > 0 && c_off == 0 {
            let expected = u128::try_from(c_idx).ok().and_then(|i| i.checked_mul(u128::from(self.strh_scale)));
            if let Some(exp) = expected
                && let Ok(exp_u64) = u64::try_from(exp)
                && exp_u64 > self.current_sample
            {
                return exp_u64.saturating_sub(self.current_sample).min(cap);
            }
        }
        if self.total_frame_bytes == 0 || self.frames_read == 0 {
            return self.samples_per_frame.min(cap);
        }
        let num = u128::from(u64::try_from(skipped_bytes).unwrap_or(u64::MAX))
            .saturating_mul(u128::from(self.samples_per_frame))
            .saturating_mul(u128::from(self.frames_read))
            .saturating_add(u128::from(self.total_frame_bytes / 2));
        let est = num.checked_div(u128::from(self.total_frame_bytes)).unwrap_or(0);
        u64::try_from(est).unwrap_or(self.samples_per_frame).min(cap)
    }

    /// Recherche bornee (<= `MAX_RESYNC_BYTES`, O(n) sans retour arriere) du prochain en-tete MP3
    /// de memes caracteristiques (version, couche Layer III, frequence, canaux) confirme par l'en-tete suivant.
    fn resync_next_confirmed_pair(&mut self) -> SymphoniaResult<u64> {
        let mut skipped = 0usize;
        loop {
            self.buf_pos = self.buf_pos.saturating_add(1);
            skipped = skipped.saturating_add(1);
            if skipped > MAX_RESYNC_BYTES {
                return Err(SymphoniaError::DecodeError("avi mp3 resync borne depassee"));
            }
            if self.buf.len().saturating_sub(self.buf_pos) < 4 {
                self.fill_buf(4)?;
                if self.buf.len().saturating_sub(self.buf_pos) < 4 {
                    return Err(SymphoniaError::DecodeError("avi mp3 resync impossible avant EOF"));
                }
            }
            let Some(hdr1) = self.peek_header_at(self.buf_pos) else {
                return Err(corrupt_io());
            };
            let Some(info1) = parse_mp3_header(hdr1) else {
                continue;
            };
            if !self.matches_stream(info1) {
                continue;
            }
            let needed = info1.frame_len.checked_add(4).ok_or_else(corrupt_io)?;
            if self.buf.len().saturating_sub(self.buf_pos) < needed {
                self.fill_buf(needed)?;
                if self.buf.len().saturating_sub(self.buf_pos) < needed {
                    return Err(SymphoniaError::DecodeError("avi mp3 resync non confirme avant EOF"));
                }
            }
            let Some(next_pos) = self.buf_pos.checked_add(info1.frame_len) else {
                continue;
            };
            let Some(hdr2) = self.peek_header_at(next_pos) else {
                continue;
            };
            if let Some(info2) = parse_mp3_header(hdr2)
                && self.matches_stream(info2)
            {
                self.consecutive_corrupt_frames = self.consecutive_corrupt_frames.saturating_add(1);
                if self.consecutive_corrupt_frames > MAX_CONSECUTIVE_CORRUPT_FRAMES {
                    return Err(SymphoniaError::DecodeError("avi mp3 trop de trames abimees consecutives"));
                }
                let lost = self.estimate_lost_samples(skipped, self.current_chunk_pos());
                return Ok(lost);
            }
        }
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
            let Some(&chunk) = self.track_chunks().get(self.chunk_idx) else {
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
            if self.loaded_chunk_idx != Some(self.chunk_idx) {
                let verified = utsushi_riff::read_verified_chunk(
                    &mut self.source,
                    chunk.chunk_pos,
                    self.chunk_id,
                    chunk.size,
                    MAX_CHUNK_BYTES as usize,
                )
                .map_err(|_| corrupt_io())?;
                self.loaded_chunk_data = verified;
                self.loaded_chunk_idx = Some(self.chunk_idx);
            }
            let remaining = chunk_size.saturating_sub(self.chunk_offset);
            let to_copy = remaining.min(avail_space);
            let slice_end = self.chunk_offset.checked_add(to_copy).ok_or_else(corrupt_io)?;
            let src = self.loaded_chunk_data.get(self.chunk_offset..slice_end).ok_or_else(corrupt_io)?;
            self.buf.extend_from_slice(src);
            self.chunk_offset = slice_end;
            self.buf_chunks.push((self.buf.len(), self.chunk_idx, self.chunk_offset));
            if self.chunk_offset >= chunk_size {
                self.chunk_idx = self.chunk_idx.saturating_add(1);
                self.chunk_offset = 0;
                self.loaded_chunk_idx = None;
                self.loaded_chunk_data.clear();
            }
            loaded = true;
        }
        Ok(loaded)
    }

    /// Saut approche pour la mesure (`SeekMode::Coarse`) : va au chunk depuis l'index/`strh`
    /// (pre-roll pour le reservoir MP3) puis se resynchronise sur une paire MP3 confirmee.
    fn seek_mp3_coarse(&mut self, target_sample: u64) -> SymphoniaResult<SeekedTo> {
        let oor = || SymphoniaError::SeekError(SeekErrorKind::OutOfRange);
        let chunks = self.track_chunks();
        if chunks.is_empty() || self.sample_rate == 0 || self.strh_scale == 0 || self.strh_rate == 0 {
            return Err(oor());
        }
        let seek_sample = target_sample.saturating_sub(self.samples_per_frame.saturating_mul(16));
        let denom = u128::from(self.sample_rate).checked_mul(u128::from(self.strh_scale)).ok_or_else(oor)?;
        let rate = u128::from(self.strh_rate);
        let units = u128::from(seek_sample).checked_mul(rate).and_then(|v| v.checked_div(denom)).ok_or_else(oor)?;
        let ss = u128::from(self.strh_sample_size);
        let (chunk_idx, base_pos) = if self.strh_sample_size == 0 {
            (usize::try_from(units).ok().filter(|&i| i < chunks.len()).ok_or_else(oor)?, units)
        } else {
            let target_byte = units.checked_mul(ss).ok_or_else(oor)?;
            let mut cum = 0u128;
            chunks
                .iter()
                .enumerate()
                .find_map(|(i, c)| {
                    let start = cum;
                    cum = cum.saturating_add(u128::from(c.size));
                    (cum > target_byte).then_some((i, start))
                })
                .ok_or_else(oor)?
        };
        let unit_rate = if self.strh_sample_size == 0 { rate } else { ss.checked_mul(rate).ok_or_else(oor)? };
        let to_sample = |pos: u128| pos.checked_mul(denom)?.checked_div(unit_rate).and_then(|v| u64::try_from(v).ok());
        let actual = to_sample(base_pos).ok_or_else(oor)?;
        if actual > target_sample
            || target_sample.saturating_sub(actual) > u64::from(self.sample_rate).saturating_mul(15)
        {
            return Err(oor());
        }
        self.seek_to_pos(StreamPos { chunk_idx, chunk_offset: 0, sample_ts: actual });
        let skipped = self.find_confirmed_mp3_sync()?.ok_or_else(oor)?;
        let landed_pos = if self.strh_sample_size == 0 { base_pos } else { base_pos.saturating_add(skipped as u128) };
        let landed = to_sample(landed_pos).unwrap_or(actual).min(target_sample);
        self.current_sample = landed;
        self.frames_read = u64::from(landed > 0);
        Ok(SeekedTo {
            track_id: self.track_id,
            required_ts: Timestamp::try_from(target_sample).map_err(|_| corrupt_io())?,
            actual_ts: Timestamp::try_from(landed).map_err(|_| corrupt_io())?,
        })
    }

    fn find_confirmed_mp3_sync(&mut self) -> SymphoniaResult<Option<usize>> {
        for skipped in 0..=MAX_RESYNC_BYTES {
            if self.buf.len().saturating_sub(self.buf_pos) < 4 {
                self.fill_buf(4)?;
                if self.buf.len().saturating_sub(self.buf_pos) < 4 {
                    return Ok(None);
                }
            }
            if let Some(info1) = self.peek_header_at(self.buf_pos).and_then(parse_mp3_header)
                && self.matches_stream(info1)
                && let Some(needed) = info1.frame_len.checked_add(4)
            {
                if self.buf.len().saturating_sub(self.buf_pos) < needed {
                    self.fill_buf(needed)?;
                }
                if self
                    .buf_pos
                    .checked_add(info1.frame_len)
                    .and_then(|p| self.peek_header_at(p))
                    .and_then(parse_mp3_header)
                    .is_some_and(|i2| self.matches_stream(i2))
                {
                    return Ok(Some(skipped));
                }
            }
            self.buf_pos = self.buf_pos.saturating_add(1);
        }
        Ok(None)
    }

    /// Extrait la prochaine trame MP3 valide, un intervalle de silence apres resynchronisation bornee, ou EOF.
    fn read_next_mp3_item(&mut self) -> SymphoniaResult<NextMp3Item> {
        let mut skipped = 0usize;
        let strict_boundary = self.frames_read > 0;
        loop {
            let avail = self.buf.len().saturating_sub(self.buf_pos);
            if avail < 4 {
                self.fill_buf(4)?;
                let avail_after = self.buf.len().saturating_sub(self.buf_pos);
                if avail_after < 4 {
                    if self.chunk_idx < self.track_chunks().len() {
                        return Err(corrupt_io());
                    }
                    if avail_after == 0 {
                        if skipped > 0 && strict_boundary {
                            return Err(SymphoniaError::DecodeError("avi mp3 flux corrompu"));
                        }
                        return Ok(NextMp3Item::Eof);
                    }
                    let tail = self.buf.get(self.buf_pos..).ok_or_else(corrupt_io)?;
                    if tail.iter().all(|&b| b == 0) {
                        return Ok(NextMp3Item::Eof);
                    }
                    return Err(SymphoniaError::DecodeError("avi mp3 queue tronquee ou corrompue"));
                }
            }
            let hdr = self.peek_header_at(self.buf_pos).ok_or_else(corrupt_io)?;
            if let Some(info) = parse_mp3_header(hdr) {
                if self.stream_locked && !self.matches_stream(info) {
                    // Confirme s'il s'agit d'un changement reel de frequence/canaux (confirme par 2 en-tetes
                    // consecutifs de memes parametres) -> CorruptMedia immediat ; un en-tete isole est traite
                    // comme une trame abimee (silence + resynchronisation bornee).
                    let needed = info.frame_len.checked_add(4).ok_or_else(corrupt_io)?;
                    if self.buf.len().saturating_sub(self.buf_pos) < needed {
                        self.fill_buf(needed)?;
                    }
                    let rem = self.buf.len().saturating_sub(self.buf_pos);
                    let confirmed_change = rem >= needed
                        && self
                            .buf_pos
                            .checked_add(info.frame_len)
                            .and_then(|p| self.peek_header_at(p))
                            .and_then(parse_mp3_header)
                            .is_some_and(|next| {
                                next.version == info.version
                                    && next.sample_rate == info.sample_rate
                                    && next.channels == info.channels
                            });
                    if confirmed_change {
                        return Err(SymphoniaError::DecodeError("avi mp3 changement de frequence ou de canaux"));
                    }
                    let lost = self.resync_next_confirmed_pair()?;
                    return Ok(NextMp3Item::Silence(lost));
                }
                if self.buf.len().saturating_sub(self.buf_pos) < info.frame_len {
                    self.fill_buf(info.frame_len)?;
                    if self.buf.len().saturating_sub(self.buf_pos) < info.frame_len {
                        // Fin normale acceptee uniquement sur la derniere trame en toute fin de fichier (EOF reel).
                        if self.chunk_idx >= self.track_chunks().len() && self.frames_read > 0 {
                            return Ok(NextMp3Item::Eof);
                        }
                        return Err(corrupt_io());
                    }
                }
                let (c_idx, c_off) = self.current_chunk_pos();
                let start_pos = StreamPos { chunk_idx: c_idx, chunk_offset: c_off, sample_ts: self.current_sample };
                let end = self.buf_pos.checked_add(info.frame_len).ok_or_else(corrupt_io)?;
                let data = self.buf.get(self.buf_pos..end).ok_or_else(corrupt_io)?.to_vec();
                self.buf_pos = end;
                self.current_sample = self.current_sample.saturating_add(info.samples);
                self.frames_read = self.frames_read.saturating_add(1);
                self.total_frame_bytes =
                    self.total_frame_bytes.saturating_add(u64::try_from(info.frame_len).unwrap_or(0));
                self.consecutive_corrupt_frames = 0;
                return Ok(NextMp3Item::Frame(start_pos, info, data));
            }
            // Une fois synchronise sur le flux MP3 : padding nul ou tag ID3v1 en fin de fichier -> EOF propre ;
            // sinon resynchronisation bornee sur la prochaine paire d'en-tetes valides.
            if strict_boundary {
                self.fill_buf(129)?;
                if self.chunk_idx >= self.track_chunks().len() {
                    let tail = self.buf.get(self.buf_pos..).ok_or_else(corrupt_io)?;
                    let is_id3v1 = tail.len() == 128 && tail.get(0..3) == Some(b"TAG".as_slice());
                    if is_id3v1 || tail.iter().all(|&b| b == 0) {
                        return Ok(NextMp3Item::Eof);
                    }
                }
                let lost = self.resync_next_confirmed_pair()?;
                return Ok(NextMp3Item::Silence(lost));
            }
            // Resynchronisation initiale octet par octet (ex. tag ID3v2 avant la premiere trame).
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

    fn seek(&mut self, mode: SeekMode, to: SeekTo) -> SymphoniaResult<SeekedTo> {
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

        if self.aac.is_some() {
            return self.seek_aac(target_sample);
        }
        if target_sample == 0 {
            self.reset_stream();
            let zero = Timestamp::try_from(0u64).map_err(|_| corrupt_io())?;
            return Ok(SeekedTo { track_id: self.track_id, required_ts: zero, actual_ts: zero });
        }
        if mode == SeekMode::Coarse {
            return self.seek_mp3_coarse(target_sample);
        }
        self.reset_stream();

        let mut history: VecDeque<(StreamPos, usize)> = VecDeque::new();
        let mut history_main_bytes = 0usize;
        loop {
            match self.read_next_mp3_item()? {
                NextMp3Item::Silence(lost) => {
                    self.current_sample = self.current_sample.saturating_add(lost);
                    history.clear();
                    history_main_bytes = 0;
                }
                NextMp3Item::Eof => break,
                NextMp3Item::Frame(frame_pos, info, _) => {
                    let frame_end = frame_pos.sample_ts.saturating_add(info.samples);
                    if frame_end > target_sample {
                        // Pre-roll couvrant jusqu'a 511 octets de reservoir (`main_data_begin`) PLUS 1 trame pour
                        // le recouvrement du filtre MDCT.
                        let landing = select_preroll_pos(&history, frame_pos);
                        self.seek_to_pos(landing);
                        let req_ts = Timestamp::try_from(target_sample).map_err(|_| corrupt_io())?;
                        let act_ts = Timestamp::try_from(landing.sample_ts).map_err(|_| corrupt_io())?;
                        return Ok(SeekedTo { track_id: self.track_id, required_ts: req_ts, actual_ts: act_ts });
                    }
                    history.push_back((frame_pos, info.main_data_len));
                    history_main_bytes = history_main_bytes.saturating_add(info.main_data_len);
                    while history.len() > 2 {
                        let front_bytes = history.front().map_or(0, |e| e.1);
                        let back_bytes = history.back().map_or(0, |e| e.1);
                        let covered = history_main_bytes.saturating_sub(front_bytes).saturating_sub(back_bytes);
                        if covered >= MP3_MAX_BIT_RESERVOIR_BYTES {
                            history.pop_front();
                            history_main_bytes = history_main_bytes.saturating_sub(front_bytes);
                        } else {
                            break;
                        }
                    }
                }
            }
        }

        Err(SymphoniaError::SeekError(SeekErrorKind::OutOfRange))
    }

    fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    fn next_packet(&mut self) -> SymphoniaResult<Option<Packet>> {
        if let Some((stream, adts)) = self.aac {
            return self.next_aac_packet(adts, stream.config);
        }
        loop {
            if self.pending_silence_samples > 0 {
                let chunk_samples = self.pending_silence_samples.min(SILENCE_PACKET_MAX_FRAMES);
                let pts = Timestamp::try_from(self.current_sample).map_err(|_| corrupt_io())?;
                self.current_sample = self.current_sample.saturating_add(chunk_samples);
                self.pending_silence_samples = self.pending_silence_samples.saturating_sub(chunk_samples);
                return Ok(Some(Packet::new(self.track_id, pts, SymphoniaDuration::from(chunk_samples), Vec::new())));
            }
            match self.read_next_mp3_item()? {
                NextMp3Item::Frame(pos, info, data) => {
                    let pts = Timestamp::try_from(pos.sample_ts).map_err(|_| corrupt_io())?;
                    let dur = SymphoniaDuration::from(info.samples);
                    return Ok(Some(Packet::new(self.track_id, pts, dur, data)));
                }
                NextMp3Item::Silence(lost) => {
                    self.pending_silence_samples = lost;
                }
                NextMp3Item::Eof => return Ok(None),
            }
        }
    }

    fn into_inner<'s>(self: Box<Self>) -> MediaSourceStream<'s>
    where
        Self: 's,
    {
        MediaSourceStream::new(self.source, Default::default())
    }
}

fn select_preroll_pos(history: &VecDeque<(StreamPos, usize)>, target_pos: StreamPos) -> StreamPos {
    let Some(&(mdct_pos, _)) = history.back() else {
        return target_pos;
    };
    let mut landing = mdct_pos;
    let mut reservoir_bytes = 0usize;
    for &(pos, main_len) in history.iter().rev().skip(1) {
        landing = pos;
        reservoir_bytes = reservoir_bytes.saturating_add(main_len);
        if reservoir_bytes >= MP3_MAX_BIT_RESERVOIR_BYTES {
            break;
        }
    }
    landing
}

fn build_media_info(stream: AviAudioStream, chunks: &[CachedAudioChunk]) -> MediaInfo {
    let mut info = MediaInfo::new();
    let max_pos = u128::try_from(MAX_POSITION_US).unwrap_or(0);
    let duration_us: Option<u128> = if stream.aac.is_some() {
        let frames = u128::try_from(chunks.len()).ok().and_then(|n| n.checked_mul(u128::from(SAMPLES_PER_FRAME)));
        let sr = u128::from(stream.sample_rate);
        frames.and_then(|f| f.checked_mul(1_000_000)).and_then(|v| v.checked_div(sr)).map(|us| us.min(max_pos))
    } else {
        // MP3 : calcul depuis l'index réel et la cadence `strh` (non fiable), strictement borné par le débit
        // minimal MPEG (8 kbps = 1 000 octets/s, marge 5 % -> 1 050 us/octet) et `MAX_POSITION_US`.
        let total_bytes = chunks.iter().fold(0u64, |acc, c| acc.saturating_add(u64::from(c.size)));
        let units = if stream.strh_sample_size == 0 {
            u128::try_from(chunks.len()).ok()
        } else {
            u128::from(total_bytes).checked_div(u128::from(stream.strh_sample_size))
        };
        let raw_us = units
            .and_then(|u| u.checked_mul(u128::from(stream.strh_scale)))
            .and_then(|v| v.checked_mul(1_000_000))
            .and_then(|v| v.checked_div(u128::from(stream.strh_rate)));
        let max_by_bytes = u128::from(total_bytes).saturating_mul(1_050).min(max_pos);
        raw_us.map(|us| us.min(max_by_bytes))
    };

    if let Some(us) = duration_us
        && us > 0
        && let Ok(us_u64) = u64::try_from(us)
        && let Some(tb) = TimeBase::try_from_recip(1_000_000)
    {
        info.with_time_base(tb);
        info.with_duration(SymphoniaDuration::new(us_u64));
    }
    info
}

fn build_track(stream: AviAudioStream) -> Track {
    let mut params = AudioCodecParameters::new();
    params.for_codec(CODEC_ID_MP3).with_sample_rate(stream.sample_rate);
    if let Some(aac) = stream.aac {
        params.for_codec(CODEC_ID_AAC).with_extra_data(aac.config.asc().into());
    }
    let channels = if stream.channels > 2 {
        Channels::Discrete(u16::from(stream.channels))
    } else if stream.channels == 1 {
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
        Some(id) => {
            let stream = streams.iter().copied().find(|s| s.track_id == id).ok_or(ErrorCode::UnsupportedAudio)?;
            if let Some(err) = stream.rejection {
                return Err(err);
            }
            Ok(stream)
        }
        None => {
            if let Some(readable) = streams.iter().copied().find(|s| s.rejection.is_none()) {
                return Ok(readable);
            }
            Err(streams.first().and_then(|s| s.rejection).unwrap_or(ErrorCode::UnsupportedAudio))
        }
    }
}

/// La cadence du conteneur (`dwRate / dwScale`) vaut un chunk pour 1 024 trames à `sample_rate`.
fn is_paced_per_frame(strh_rate: u32, strh_scale: u32, sample_rate: u32) -> bool {
    u64::from(strh_rate).saturating_mul(SAMPLES_PER_FRAME)
        == u64::from(sample_rate).saturating_mul(u64::from(strh_scale))
}

fn set_rejection(slot: &mut Option<ErrorCode>, err: ErrorCode) {
    if slot.is_none() {
        *slot = Some(err);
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
    let mut strh_scale = 0u32;
    let mut strh_rate = 0u32;
    let mut strh_length = 0u32;
    let mut strh_sample_size = 0u32;
    let mut parsed_strf: Option<(u16, u8, u32, u16)> = None;
    let mut indx: Option<(u64, u64)> = None;
    let mut aac: Option<AacStream> = None;
    let mut track_rejection: Option<ErrorCode> = None;

    while let Some(chunk) = next_chunk(source, pos, end, file_len, chunk_count, MAX_HEADER_CHUNKS)? {
        if chunk.id == *b"strh" {
            if chunk.payload_len < 48 {
                return Err(ErrorCode::CorruptMedia);
            }
            let buf = read_exact_at(source, chunk.payload_start, file_len, 48)?;
            let fcc_type = four_bytes_at(&buf, 0)?;
            if fcc_type == *b"auds" {
                is_audio = true;
                strh_scale = u32_le_at(&buf, 20)?;
                strh_rate = u32_le_at(&buf, 24)?;
                let dw_start = u32_le_at(&buf, 28)?;
                strh_length = u32_le_at(&buf, 32)?;
                strh_sample_size = u32_le_at(&buf, 44)?;
                if strh_scale == 0 || strh_rate == 0 {
                    set_rejection(&mut track_rejection, ErrorCode::CorruptMedia);
                }
                // Refus limite a cette piste pour un decalage initial `dwStart` non nul.
                if dw_start != 0 {
                    set_rejection(&mut track_rejection, ErrorCode::UnsupportedAudio);
                }
            }
        } else if chunk.id == *b"strf" && is_audio {
            if chunk.payload_len > MAX_AUDIO_STRF_BYTES {
                return Err(ErrorCode::LimitExceeded);
            }
            if chunk.payload_len < 16 {
                set_rejection(&mut track_rejection, ErrorCode::CorruptMedia);
            } else {
                let buf = read_exact_at(source, chunk.payload_start, file_len, 16)?;
                let format_tag = u16_le_at(&buf, 0)?;
                let n_channels = u16_le_at(&buf, 2)?;
                let sample_rate = u32_le_at(&buf, 4)?;
                let n_block_align = u16_le_at(&buf, 12)?;
                let mut cb_size = 0u16;
                let mut cb_fits = true;
                if chunk.payload_len >= 18 {
                    let cb_off = chunk.payload_start.checked_add(16).ok_or(ErrorCode::CorruptMedia)?;
                    let cb_buf = read_exact_at(source, cb_off, file_len, 2)?;
                    cb_size = u16_le_at(&cb_buf, 0)?;
                    let declared = 18u64.checked_add(u64::from(cb_size)).ok_or(ErrorCode::CorruptMedia)?;
                    if declared > chunk.payload_len {
                        cb_fits = false;
                        set_rejection(&mut track_rejection, ErrorCode::CorruptMedia);
                    }
                }
                if avi_aac::is_aac_tag(format_tag) {
                    if !cb_fits || cb_size > MAX_AAC_EXTRA_BYTES {
                        set_rejection(&mut track_rejection, ErrorCode::CorruptMedia);
                    } else {
                        let extra = if cb_size == 0 {
                            Vec::new()
                        } else {
                            let extra_off = chunk.payload_start.checked_add(18).ok_or(ErrorCode::CorruptMedia)?;
                            read_exact_at(source, extra_off, file_len, usize::from(cb_size))?
                        };
                        match avi_aac::parse_strf(format_tag, n_channels, sample_rate, &extra) {
                            Ok(stream) => aac = Some(stream),
                            Err(code) => set_rejection(&mut track_rejection, code),
                        }
                    }
                } else if format_tag != 0x0055 {
                    set_rejection(&mut track_rejection, ErrorCode::UnsupportedAudio);
                } else {
                    // Un `strf` AAC précédent de la même piste ne compte plus.
                    aac = None;
                    if chunk.payload_len < 18
                        || !(1..=2).contains(&n_channels)
                        || !(MIN_AUDIO_SAMPLE_RATE..=MAX_AUDIO_SAMPLE_RATE).contains(&sample_rate)
                        || n_block_align == 0
                        || (cb_size != 0 && cb_size < 12)
                    {
                        set_rejection(&mut track_rejection, ErrorCode::CorruptMedia);
                    }
                    if cb_fits && cb_size >= 12 {
                        let ext_off = chunk.payload_start.checked_add(18).ok_or(ErrorCode::CorruptMedia)?;
                        let ext = read_exact_at(source, ext_off, file_len, 12)?;
                        let w_id = u16_le_at(&ext, 0)?;
                        let fdw_flags = u32_le_at(&ext, 2)?;
                        // MPEGLAYER3_ID_UNKNOWN (0), MPEG (1), CONSTANTFRAMESIZE (2) ; PADDING_ISO (0), ON (1), OFF (2).
                        if w_id > 2 || fdw_flags > 2 {
                            set_rejection(&mut track_rejection, ErrorCode::CorruptMedia);
                        }
                    }
                }
                parsed_strf = Some((format_tag, u8::try_from(n_channels).unwrap_or(0), sample_rate, n_block_align));
            }
        } else if chunk.id == *b"indx" && is_audio {
            indx = Some((chunk.payload_start, chunk.payload_len));
        }
        pos = chunk.next_pos;
    }

    if !is_audio {
        return Ok(None);
    }
    let (format_tag, channels, sample_rate, n_block_align) = match parsed_strf {
        Some(v) => v,
        None => {
            set_rejection(&mut track_rejection, ErrorCode::CorruptMedia);
            (0, 0, 0, 0)
        }
    };
    if format_tag == 0x0055 && strh_sample_size != 0 && strh_sample_size != u32::from(n_block_align) {
        set_rejection(&mut track_rejection, ErrorCode::CorruptMedia);
    }
    // Configuration déjà connue (hors ADTS) : écartée ici, une piste illisible ne cache pas la suivante.
    if let Some(stream) = aac.filter(|stream| !stream.needs_adts) {
        let config = stream.config;
        if let Err(code) = check_aac_config(config.asc(), config.channels, config.sample_rate) {
            set_rejection(&mut track_rejection, code);
        }
        if !is_paced_per_frame(strh_rate, strh_scale, config.sample_rate) {
            set_rejection(&mut track_rejection, ErrorCode::UnsupportedAudio);
        }
    }
    let chunk_id = stream_chunk_id(stream_index, b"wb")?;
    let track_id = u32::try_from(stream_index.saturating_add(1)).map_err(|_| ErrorCode::LimitExceeded)?;
    Ok(Some(AviAudioStream {
        track_id,
        chunk_id,
        channels,
        sample_rate,
        strh_scale,
        strh_rate,
        strh_length,
        strh_sample_size,
        indx,
        aac,
        rejection: track_rejection,
    }))
}

fn stream_chunk_id(stream_index: usize, suffix: &[u8; 2]) -> Result<[u8; 4], ErrorCode> {
    if stream_index > 99 {
        return Err(ErrorCode::LimitExceeded);
    }
    let tens = u8::try_from(stream_index / 10).map_err(|_| ErrorCode::LimitExceeded)?;
    let ones = u8::try_from(stream_index % 10).map_err(|_| ErrorCode::LimitExceeded)?;
    Ok([b'0'.saturating_add(tens), b'0'.saturating_add(ones), suffix[0], suffix[1]])
}

fn map_riff_error(err: RiffError) -> ErrorCode {
    match err {
        RiffError::IndexTooLarge
        | RiffError::LimitExceeded
        | RiffError::ReadBudgetExceeded
        | RiffError::NestingTooDeep => ErrorCode::LimitExceeded,
        RiffError::Io(_)
        | RiffError::Truncated
        | RiffError::MalformedData
        | RiffError::HeaderMismatch
        | RiffError::OutOfSegments => ErrorCode::CorruptMedia,
    }
}

/// Construit la table de chunks pour la seule piste audio choisie `chosen`.
///
/// - En multi-segment (`has_avix`) : exige `indx` valide + controle borne de fin de chaque segment `movi`
///   pour cette piste (jamais de repli `idx1` ou `movi`, ni de controle sur les autres pistes).
/// - En mono-segment : lit `indx` s'il est present (tout depassement de budget est refuse), sinon repli
///   `idx1` ou `scan_movi` couvrant tout le segment pour cette piste uniquement.
/// - Les entrees audio de taille 0 sont omises et ne prouvent jamais la couverture d'un segment.
#[allow(clippy::too_many_arguments)]
fn build_track_chunks(
    source: &mut Box<dyn MediaSource>,
    file_len: u64,
    has_avix: bool,
    riff_segments: &[RiffSegment],
    movi_segments: &[(u64, u64)],
    idx1_span: Option<(u64, u64)>,
    chosen: AviAudioStream,
    entries_budget_used: &mut usize,
) -> Result<Vec<CachedAudioChunk>, ErrorCode> {
    if has_avix {
        let Some((indx_start, indx_len)) = chosen.indx else {
            return Err(ErrorCode::UnsupportedFormat);
        };
        let dml = parse_opendml_index_with_budget(
            source,
            file_len,
            indx_start,
            indx_len,
            riff_segments,
            |id| id == chosen.chunk_id,
            entries_budget_used,
            MAX_AUDIO_CHUNKS,
            MAX_CHUNK_BYTES,
            true,
        )
        .map_err(map_riff_error)?;
        let indexed_chunks = u64::try_from(dml.chunks.len()).unwrap_or(u64::MAX);
        let indexed_bytes = dml.chunks.iter().fold(0u64, |acc, c| acc.saturating_add(u64::from(c.size)));
        let accept_on_limit =
            index_covers_strh_length(indexed_chunks, Some(indexed_bytes), chosen.strh_length, chosen.strh_sample_size);
        verify_movi_tails(
            source,
            movi_segments,
            &dml.last_end_per_segment,
            MAX_TAIL_SCAN_CHUNKS,
            MAX_BOX_DEPTH,
            accept_on_limit,
            |id, sz| sz > 0 && id == chosen.chunk_id,
        )
        .map_err(map_riff_error)?;
        if dml.chunks.is_empty() {
            return Err(ErrorCode::CorruptMedia);
        }
        return Ok(dml.chunks.into_iter().map(|c| CachedAudioChunk { chunk_pos: c.chunk_pos, size: c.size }).collect());
    }

    // Mono-segment : lire `indx` s'il est present avant tout repli `idx1` ou `movi`.
    if let Some((indx_start, indx_len)) = chosen.indx {
        match parse_opendml_index_with_budget(
            source,
            file_len,
            indx_start,
            indx_len,
            riff_segments,
            |id| id == chosen.chunk_id,
            entries_budget_used,
            MAX_AUDIO_CHUNKS,
            MAX_CHUNK_BYTES,
            true,
        ) {
            Ok(dml) if !dml.chunks.is_empty() => {
                let indexed_chunks = u64::try_from(dml.chunks.len()).unwrap_or(u64::MAX);
                let indexed_bytes = dml.chunks.iter().fold(0u64, |acc, c| acc.saturating_add(u64::from(c.size)));
                let accept_on_limit = index_covers_strh_length(
                    indexed_chunks,
                    Some(indexed_bytes),
                    chosen.strh_length,
                    chosen.strh_sample_size,
                );
                match verify_movi_tails(
                    source,
                    movi_segments,
                    &dml.last_end_per_segment,
                    MAX_TAIL_SCAN_CHUNKS,
                    MAX_BOX_DEPTH,
                    accept_on_limit,
                    |id, sz| sz > 0 && id == chosen.chunk_id,
                ) {
                    Ok(()) => {
                        return Ok(dml
                            .chunks
                            .into_iter()
                            .map(|c| CachedAudioChunk { chunk_pos: c.chunk_pos, size: c.size })
                            .collect());
                    }
                    Err(RiffError::LimitExceeded | RiffError::ReadBudgetExceeded | RiffError::NestingTooDeep) => {
                        return Err(ErrorCode::LimitExceeded);
                    }
                    Err(_) => {}
                }
            }
            Err(RiffError::OutOfSegments | RiffError::Truncated) => return Err(ErrorCode::CorruptMedia),
            Ok(_) | Err(RiffError::MalformedData | RiffError::HeaderMismatch) => {}
            Err(err) => return Err(map_riff_error(err)),
        }
    }

    let &(movi_body_start, movi_end) = movi_segments.first().ok_or(ErrorCode::CorruptMedia)?;
    let movi_limit = movi_end.min(file_len);
    let max_idx1_entries = usize::try_from(MAX_IDX1_BYTES / 16).unwrap_or(1_048_576);
    let remaining_budget = MAX_AUDIO_CHUNKS.saturating_sub(*entries_budget_used);

    let raw_chunks = if let Some((idx_start, idx_len)) = idx1_span {
        match utsushi_riff::parse_idx1_with_chunk_limit(
            source,
            idx_start,
            idx_len,
            movi_body_start,
            movi_limit,
            u32::try_from(max_idx1_entries).unwrap_or(u32::MAX),
            remaining_budget,
            MAX_MOVI_CHUNKS,
            MAX_CHUNK_BYTES,
            |id| id == chosen.chunk_id,
        )
        .map_err(map_riff_error)?
        {
            Some(indexed) => indexed,
            None => utsushi_riff::scan_movi(
                source,
                movi_body_start,
                movi_limit,
                MAX_MOVI_CHUNKS,
                remaining_budget,
                MAX_BOX_DEPTH,
                |id| id == chosen.chunk_id,
            )
            .map_err(map_riff_error)?,
        }
    } else {
        utsushi_riff::scan_movi(
            source,
            movi_body_start,
            movi_limit,
            MAX_MOVI_CHUNKS,
            remaining_budget,
            MAX_BOX_DEPTH,
            |id| id == chosen.chunk_id,
        )
        .map_err(map_riff_error)?
    };

    let mut out = Vec::new();
    for chunk in raw_chunks {
        if chunk.size > MAX_CHUNK_BYTES {
            return Err(ErrorCode::LimitExceeded);
        }
        *entries_budget_used = entries_budget_used.saturating_add(1);
        if *entries_budget_used > MAX_AUDIO_CHUNKS {
            return Err(ErrorCode::LimitExceeded);
        }
        if chunk.size == 0 {
            continue;
        }
        out.push(CachedAudioChunk { chunk_pos: chunk.chunk_pos, size: chunk.size });
    }
    if out.is_empty() {
        return Err(ErrorCode::CorruptMedia);
    }
    Ok(out)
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
    let channel_mode = (hdr[3] >> 6) & 0x03;
    let channels: u8 = if channel_mode == 0x03 { 1 } else { 2 };
    let crc_bytes: usize = if (hdr[1] & 0x01) == 0 { 2 } else { 0 };
    let side_info_bytes: usize = if is_v1 {
        if channels == 1 { 17 } else { 32 }
    } else if channels == 1 {
        9
    } else {
        17
    };
    let main_data_len =
        frame_len_usize.saturating_sub(4usize.saturating_add(crc_bytes).saturating_add(side_info_bytes));
    Some(Mp3FrameInfo { version, frame_len: frame_len_usize, samples, sample_rate, channels, main_data_len })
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
