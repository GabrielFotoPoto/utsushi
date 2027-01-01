//! Décodeur audio confiné S.2 (Symphonia FLAC/Vorbis/WAV-PCM/MP3, AAC système en 1, 2 ou 6 canaux, `oxideav-ac3`
//! AC-3 / E-AC-3).
//!
//! Exécuté exclusivement dans le processus fils confiné AppContainer `utsushi.audio` (D10, 0 capacité).
//! - Aucun accès par chemin : lit uniquement la poignée RO reçue dans `Open` (C14).
//! - Refus typé et explicite (`UnsupportedFormat` / `CorruptMedia`), jamais de silence trompeur (CS5, Q2).
//! - Retrait propre du délai d'amorçage codec (`delay`), streaming borné en mémoire (<= 32 Mo, CS6).
#![allow(unsafe_code)]

use std::collections::VecDeque;
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::sync::{Arc, OnceLock};

use crate::ac3::{Ac3Decoder, Ac3Error};
use crate::mp4_mask::MaskedFile;
use symphonia::core::codecs::audio::well_known::{
    CODEC_ID_AAC, CODEC_ID_AC3, CODEC_ID_ALAC, CODEC_ID_EAC3, CODEC_ID_FLAC, CODEC_ID_MP1, CODEC_ID_MP2, CODEC_ID_MP3,
    CODEC_ID_OPUS, CODEC_ID_VORBIS,
};
use symphonia::core::codecs::audio::{AudioCodecId, AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::{Error as SymphoniaError, SeekErrorKind};
use symphonia::core::formats::probe::{Hint, Probe};
use symphonia::core::formats::{FormatOptions, FormatReader, MediaInfo, SeekMode, SeekTo, Track, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{Time, TimeBase};
use utsushi_ipc::limits::{MAX_AUDIO_BLOCK_FRAMES, MAX_AUDIO_CHANNELS, MAX_POSITION_US};
use utsushi_ipc::{Codec, ErrorCode, Readability, Unreadable, audio_readability};

#[cfg(target_os = "macos")]
use crate::audio_toolbox_aac::{AudioToolboxAacDecoder as SystemAacDecoder, DECODER_NAME as SYSTEM_AAC_NAME};
#[cfg(windows)]
use crate::mft_aac::MftAacDecoder as SystemAacDecoder;

#[cfg(windows)]
const SYSTEM_AAC_NAME: &str = "mft-aac";

/// Taille maximale acceptée pour un paquet audio individuel (2 Mio, CS6).
const MAX_PACKET_BYTES: usize = 2 * 1024 * 1024;

/// Taille maximale de la file PCM interne en échantillons f32 (<= 1 Mio, CS6).
const MAX_PENDING_SAMPLES: usize = 262_144;

/// Nombre maximal de paquets corrompus consécutifs tolérés avant d'échouer en `CorruptMedia`.
const MAX_CONSECUTIVE_DECODE_ERRORS: u32 = 8;

/// Nombre de trames par bloc PCM livré au tampon circulaire (~20 ms à 48 kHz).
pub const STREAM_BLOCK_FRAMES: u32 = 960;

enum Backend {
    Symphonia(Box<dyn AudioDecoder>),
    Ac3(Ac3Decoder),
    #[cfg(any(windows, target_os = "macos"))]
    SystemAac(SystemAacDecoder),
}

/// Session de décodage audio streaming dans le processus fils confiné.
pub struct AudioDecoderSession {
    format: Option<Box<dyn FormatReader>>,
    track_id: u32,
    time_base: Option<TimeBase>,
    backend: Backend,
    decoder_name: String,
    sample_rate: u32,
    channels: u8,
    duration_us: Option<i64>,
    seekable: bool,
    /// Trames à écarter en début de flux (amorçage codec ou échantillons avant la cible d'un saut).
    priming_remaining: u64,
    /// Tampon FIFO d'échantillons f32 entrelacés prêts à être découpés en blocs fixes.
    pending: VecDeque<f32>,
    /// Nombre total de trames déjà émises sur l'époque courante (après retrait de l'amorçage).
    emitted_frames: u64,
    /// Instant de départ de l'époque courante en microsecondes.
    epoch_start_us: i64,
    /// Indique si au moins un échantillon valide a été produit (interdit le silence trompeur CS5).
    produced_any: bool,
    /// Indique qu'au moins une trame a été décodée avec succès (même si rognée par `priming_remaining`).
    decoded_any: bool,
    /// Fin du démultiplexage atteinte (plus qu'à vider `pending`).
    eof: bool,
    /// Débit estimé (bits/s) sur les paquets lus, 0 si inconnu.
    bitrate_bps: u32,
    bytes_read: u64,
    /// Copie de la poignée du fichier : le lecteur MP4 de Symphonia ne se repositionne plus une fois le fichier lu
    /// jusqu'au bout (isomp4: no atom pending read), il est donc rouvert avant un saut qui suit la fin du flux.
    reopen: Option<File>,
    /// MP4 dont une autre piste finit avant la cible d'un saut : positions des types à masquer à la
    /// réouverture, et les pistes audio du fichier (le lecteur rouvert n'en montre plus qu'une).
    masked: Option<(Vec<u64>, Vec<Track>)>,
    /// Index AVI audio deja calcule lors de la premiere ouverture (evite tout re-parcours `idx1`/`movi`
    /// lors de `reopen_demuxer` ou `select_track`).
    avi_index: Option<Arc<crate::avi::AviAudioIndex>>,
    /// Erreurs de decodage consecutives sur le flux courant (reprise bornee MP3 AVI).
    consecutive_decode_errors: u32,
}

/// Détecte les signatures d'en-tête de flux bruts non pris en charge (AC-3, E-AC-3, DTS, TrueHD)
/// afin de renvoyer `UnsupportedAudioAc3` ou `UnsupportedAudio` (jamais `CorruptMedia` ni silence, CS5 / Q2).
pub fn detect_unsupported_raw_header(head: &[u8]) -> Option<&'static str> {
    if head.len() >= 4 {
        // AC-3 / E-AC-3 syncword 0x0B77 (big-endian) ou 0x770B (little-endian).
        if (head[0] == 0x0B && head[1] == 0x77) || (head[0] == 0x77 && head[1] == 0x0B) {
            return Some("ac3-raw");
        }
        // DTS core syncword (big-endian 16-bit / 14-bit / little-endian).
        if head.starts_with(&[0x7F, 0xFE, 0x80, 0x01])
            || head.starts_with(&[0xFE, 0x7F, 0x01, 0x80])
            || head.starts_with(&[0x1F, 0xFF, 0xE8, 0x00])
        {
            return Some("dts-raw");
        }
    }
    // TrueHD / MLP major sync (0xF8726FBA ou 0xF8726FBB à l'offset 4).
    if head.len() >= 8 && (head[4..8] == [0xF8, 0x72, 0x6F, 0xBA] || head[4..8] == [0xF8, 0x72, 0x6F, 0xBB]) {
        return Some("truehd-raw");
    }
    None
}

fn duration_from_time_base(
    time_base: Option<TimeBase>,
    duration: Option<symphonia::core::units::Duration>,
) -> Option<i64> {
    let (tb, dur) = (time_base?, duration?);
    let time = tb.calc_duration(dur)?;
    let us = time.as_nanos() / 1_000;
    let us = i64::try_from(us).ok()?;
    (us > 0).then(|| us.min(MAX_POSITION_US))
}

fn track_duration_us(track: &Track, media_info: &MediaInfo, sample_rate: u32) -> Option<i64> {
    if let Some(us) = duration_from_time_base(track.time_base, track.duration) {
        return Some(us);
    }
    if let Some(frames) = track.num_frames
        && frames > 0
    {
        let us = (u128::from(frames) * 1_000_000) / u128::from(sample_rate.max(1));
        if let Ok(us) = i64::try_from(us)
            && us > 0
        {
            return Some(us.min(MAX_POSITION_US));
        }
    }
    // Repli sur `media_info` : Symphonia 0.6.1 renseigne la durée globale MKV (et notre lecteur AVI) ici.
    duration_from_time_base(media_info.time_base, media_info.duration)
}

impl AudioDecoderSession {
    /// Ouvre et sonde le flux audio depuis une poignée de fichier en lecture seule (C14, sans chemin).
    pub fn open(file: File, start_us: i64) -> Result<Self, ErrorCode> {
        Self::open_track(file, start_us, None)
    }

    /// Comme [`open`](Self::open), en ouvrant directement la piste audio d'identifiant `track_id` du conteneur
    /// (`None` : piste par défaut). Une piste absente, non audio ou illisible est refusée (`UnsupportedAudio`).
    pub fn open_track(file: File, start_us: i64, track_id: Option<u32>) -> Result<Self, ErrorCode> {
        Self::open_track_with_probe(file, start_us, track_id, false)
    }

    /// Ouvre un fichier pour la mesure de volume : tente d'abord la sonde avec lecteurs de balises
    /// (ID3v2, ID3v1, APEv2), puis se replie sur la sonde de lecture sans balises en cas d'échec
    /// (ex. ID3v2 abîmé sauté comme bruit en lecture) afin de poursuivre par analyse `ebur128`.
    pub fn open_track_for_measure(file: File, track_id: Option<u32>) -> Result<Self, ErrorCode> {
        let fallback = file.try_clone().ok();
        match Self::open_track_with_probe(file, 0, track_id, true) {
            Ok(session) => Ok(session),
            Err(err) => {
                let Some(mut f) = fallback else {
                    return Err(err);
                };
                f.seek(SeekFrom::Start(0)).map_err(|_| err)?;
                Self::open_track_with_probe(f, 0, track_id, false)
            }
        }
    }

    fn open_track_with_probe(
        mut file: File,
        start_us: i64,
        track_id: Option<u32>,
        with_metadata_probe: bool,
    ) -> Result<Self, ErrorCode> {
        let file_len = file.metadata().map_err(|_| ErrorCode::OpenFailed)?.len();
        if file_len == 0 {
            return Err(ErrorCode::CorruptMedia);
        }

        // Inspection rapide de l'en-tête pour identifier les flux bruts refusés (AC-3, DTS, TrueHD).
        let mut head = [0u8; 32];
        let n = file.read(&mut head).map_err(|_| ErrorCode::OpenFailed)?;
        if let Some(raw_kind) = detect_unsupported_raw_header(&head[..n]) {
            return Err(map_unsupported_raw_error(raw_kind));
        }
        file.seek(SeekFrom::Start(0)).map_err(|_| ErrorCode::OpenFailed)?;

        let reopen = file.try_clone().ok();
        Self::open_source(Box::new(file), Hint::new(), start_us, reopen, track_id, None, with_metadata_probe)
    }

    /// Ouvre et sonde un flux audio en mémoire (ex. fuzzing du décodeur MP3 Symphonia du fils).
    pub fn open_bytes(bytes: Vec<u8>, hint_ext: Option<&str>) -> Result<Self, ErrorCode> {
        Self::open_bytes_with_probe(bytes, hint_ext, false)
    }

    /// Comme [`open_bytes`](Self::open_bytes) pour le chemin de mesure : sonde avec balises ID3/APE puis repli
    /// sur la sonde de lecture sans balises en cas d'échec.
    pub fn open_bytes_for_measure(bytes: Vec<u8>, hint_ext: Option<&str>) -> Result<Self, ErrorCode> {
        match Self::open_bytes_with_probe(bytes.clone(), hint_ext, true) {
            Ok(session) => Ok(session),
            Err(_) => Self::open_bytes_with_probe(bytes, hint_ext, false),
        }
    }

    fn open_bytes_with_probe(
        bytes: Vec<u8>,
        hint_ext: Option<&str>,
        with_metadata_probe: bool,
    ) -> Result<Self, ErrorCode> {
        if bytes.is_empty() {
            return Err(ErrorCode::CorruptMedia);
        }
        let n = bytes.len().min(32);
        if let Some(raw_kind) = detect_unsupported_raw_header(&bytes[..n]) {
            return Err(map_unsupported_raw_error(raw_kind));
        }
        let mut hint = Hint::new();
        if let Some(ext) = hint_ext {
            hint.with_extension(ext);
        }
        Self::open_source(Box::new(Cursor::new(bytes)), hint, 0, None, None, None, with_metadata_probe)
    }

    /// Ouvre un flux audio depuis une [`MediaSource`] quelconque (ex. source non repositionnable en test).
    pub fn open_media_source(source: Box<dyn MediaSource>, hint_ext: Option<&str>) -> Result<Self, ErrorCode> {
        let mut hint = Hint::new();
        if let Some(ext) = hint_ext {
            hint.with_extension(ext);
        }
        Self::open_source(source, hint, 0, None, None, None, false)
    }

    fn open_source(
        source: Box<dyn MediaSource>,
        hint: Hint,
        start_us: i64,
        reopen: Option<File>,
        wanted_track: Option<u32>,
        cached_avi_index: Option<Arc<crate::avi::AviAudioIndex>>,
        with_metadata_probe: bool,
    ) -> Result<Self, ErrorCode> {
        let seekable = source.is_seekable();
        let (format, avi_index) =
            open_format_reader(source, hint, wanted_track, cached_avi_index, with_metadata_probe)?;

        let track = match wanted_track {
            Some(id) => audio_track_by_id(format.as_ref(), id).ok_or(ErrorCode::UnsupportedAudio)?,
            None => format.default_track(TrackType::Audio).ok_or(ErrorCode::UnsupportedAudio)?,
        };
        let track_id = track.id;
        let time_base = track.time_base;
        let (backend, decoder_name, actual_rate, actual_channels) = build_backend(track)?;
        let duration_us = track_duration_us(track, format.media_info(), actual_rate);
        // Le délai d'amorçage (priming) est porté par `packet.trim_start` / `packet.trim_end` dans Symphonia 0.6.
        // Pour AAC raw via MFT, si aucun `trim_start` n'est indiqué, le décodeur MF retire déjà l'amorçage standard.
        let priming_remaining = 0u64;

        let mut session = Self {
            format: Some(format),
            track_id,
            time_base,
            backend,
            decoder_name,
            sample_rate: actual_rate,
            channels: actual_channels,
            duration_us,
            seekable,
            priming_remaining,
            pending: VecDeque::with_capacity((STREAM_BLOCK_FRAMES as usize) * usize::from(actual_channels) * 2),
            emitted_frames: 0,
            epoch_start_us: start_us.clamp(0, MAX_POSITION_US),
            produced_any: false,
            decoded_any: false,
            eof: false,
            bitrate_bps: 0,
            bytes_read: 0,
            reopen,
            masked: None,
            avi_index,
            consecutive_decode_errors: 0,
        };

        // Décode au moins un premier paquet avant d'annoncer AudioRingInit : garantit qu'un flux
        // tronqué ou corrompu (CS5) échoue immédiatement en `CorruptMedia` sans jamais émettre de silence.
        session.fill_until((STREAM_BLOCK_FRAMES as usize) * usize::from(session.channels))?;
        if !session.produced_any {
            return Err(ErrorCode::CorruptMedia);
        }
        // Placée après la validation : une position au-delà du son est une fin de flux, pas un fichier abîmé.
        if start_us > 0 {
            session.seek(start_us)?;
        }

        Ok(session)
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u8 {
        self.channels
    }

    /// Durée connue de la piste audio en microsecondes, ou `None` si le conteneur ne la renseigne pas.
    pub fn duration_us(&self) -> Option<i64> {
        self.duration_us
    }

    /// Indique si la source sous-jacente autorise les sauts (seek) aléatoires.
    pub fn is_seekable(&self) -> bool {
        self.seekable
    }

    pub fn decoder_name(&self) -> &str {
        &self.decoder_name
    }

    pub fn bitrate_bps(&self) -> u32 {
        self.bitrate_bps
    }

    /// Identifiant, dans le conteneur, de la piste jouée.
    pub fn track_id(&self) -> u32 {
        self.track_id
    }

    /// Extrait une mesure de volume depuis les balises ReplayGain / R128 du conteneur, uniquement s'il y a
    /// exactement une piste audio (pistes audio non décodables comprises) et hors AVI.
    pub fn read_loudness_tags(&mut self) -> Option<crate::normalize::LoudnessMeasure> {
        if self.avi_index.is_some() {
            return None;
        }
        let format = self.format.as_mut()?;
        let tracks = self.masked.as_ref().map_or_else(|| format.tracks(), |(_, all)| all);
        if !crate::replaygain::has_single_audio_track(tracks) {
            return None;
        }
        let allow_per_track = self.masked.is_none() && tracks.len() == 1;
        crate::replaygain::parse_loudness_from_metadata(&mut format.metadata(), allow_per_track)
    }

    /// Position (µs) du prochain bloc : début de l'époque plus les trames déjà émises.
    pub fn position_us(&self) -> i64 {
        let offset_us = i128::from(self.emitted_frames) * 1_000_000 / i128::from(self.sample_rate.max(1));
        self.epoch_start_us.saturating_add(i64::try_from(offset_us).unwrap_or(i64::MAX)).clamp(0, MAX_POSITION_US)
    }

    /// Bascule vers la piste audio `track_id` à la position courante. La piste est d'abord vérifiée sans toucher au
    /// fichier (présente, audio, lisible) : un refus laisse la lecture intacte. Les poignées dupliquées partagent le
    /// curseur du fichier : si la réouverture échoue ensuite, l'ancien démultiplexeur est repositionné.
    pub fn select_track(&mut self, track_id: u32) -> Result<(), ErrorCode> {
        if track_id == 0 {
            return Err(ErrorCode::UnsupportedAudio);
        }
        let format = self.format.as_ref().ok_or(ErrorCode::CorruptMedia)?;
        let tracks = self.masked.as_ref().map_or_else(|| format.tracks(), |(_, all)| all);
        let track = audio_track(tracks, track_id).ok_or(ErrorCode::UnsupportedAudio)?;
        build_backend(track)?;
        let position_us = self.position_us();
        let original = self.reopen.as_ref().ok_or(ErrorCode::NotSupported)?;
        let mut file = original.try_clone().map_err(|_| ErrorCode::OpenFailed)?;
        file.seek(SeekFrom::Start(0)).map_err(|_| ErrorCode::OpenFailed)?;
        let reopen = file.try_clone().ok();
        // Libère l'ancien démultiplexeur avant d'en ouvrir un autre : deux lecteurs ne coexistent jamais sous le
        // plafond mémoire du fils (32 Mio). Un échec le rétablit ci-dessous.
        self.format = None;
        self.pending.clear();
        let cached_avi_index = self.avi_index.clone();
        // Ouverte au début puis placée : une piste plus courte que la position est alors finie, et non « abîmée ».
        let opened = Self::open_source(Box::new(file), Hint::new(), 0, reopen, Some(track_id), cached_avi_index, false)
            .and_then(|mut fresh| fresh.seek(position_us).map(|()| fresh));
        match opened {
            Ok(fresh) => {
                *self = fresh;
                Ok(())
            }
            Err(code) => {
                // Piste jugée lisible mais abîmée : on revient à la piste précédente, à la même position.
                self.seek(position_us).map_err(|_| code)?;
                Err(code)
            }
        }
    }

    /// Positionne le flux au nouvel instant `target_us` (en microsecondes).
    pub fn seek(&mut self, target_us: i64) -> Result<(), ErrorCode> {
        self.seek_with_mode(target_us, SeekMode::Accurate)
    }

    /// Positionne le flux pour la mesure de volume : `SeekMode::Coarse` pour AVI, `Accurate` pour les autres formats.
    /// Sans repere de temps (`time_base == None`), l'atterrissage reel est inconnu : echec immediat.
    pub(crate) fn seek_for_measure(&mut self, target_us: i64) -> Result<(), ErrorCode> {
        if self.time_base.is_none() {
            return Err(ErrorCode::CorruptMedia);
        }
        let mode = if self.avi_index.is_some() { SeekMode::Coarse } else { SeekMode::Accurate };
        self.seek_with_mode(target_us, mode)
    }

    fn seek_with_mode(&mut self, target_us: i64, mode: SeekMode) -> Result<(), ErrorCode> {
        let cible_initiale = target_us.clamp(0, MAX_POSITION_US);
        if self.eof || self.reopen.is_some() {
            self.reopen_demuxer()?;
        }
        let cible_ns = i128::from(cible_initiale) * 1_000;
        let mut cible = cible_initiale;
        let mut atterrissage_ns = None;
        let mut out_of_range = false;
        let mut tentative = 0;
        loop {
            let time = Time::try_new(cible / 1_000_000, ((cible % 1_000_000) * 1_000) as u32)
                .ok_or(ErrorCode::LimitExceeded)?;
            let format = self.format.as_mut().ok_or(ErrorCode::CorruptMedia)?;
            let seeked = match format.seek(mode, SeekTo::Time { time, track_id: Some(self.track_id) }) {
                Ok(seeked) => seeked,
                Err(SymphoniaError::SeekError(SeekErrorKind::OutOfRange)) => {
                    // Au plus une fois par saut, hors du compte des reculs : le saut est toujours refait.
                    if self.mask_other_tracks()? {
                        continue;
                    }
                    out_of_range = true;
                    break;
                }
                Err(_) => return Err(ErrorCode::CorruptMedia),
            };
            let arrivee_ns = self.time_base.and_then(|tb| tb.calc_time(seeked.actual_ts)).map(|t| t.as_nanos());
            atterrissage_ns = arrivee_ns;
            if let Some(actual_ns) = arrivee_ns
                && actual_ns > cible_ns
                && cible > 0
                && tentative + 1 < 16
                && self.reopen.is_some()
            {
                let depassement_us = i64::try_from((actual_ns - cible_ns) / 1_000).unwrap_or(i64::MAX);
                let pas = depassement_us.max(1_000_000);
                cible = cible.saturating_sub(pas).max(0);
                self.reopen_demuxer()?;
                tentative += 1;
                continue;
            }
            break;
        }
        let (epoch_start_us, frames_a_jeter) = match atterrissage_ns {
            Some(actual_ns) if actual_ns <= cible_ns => {
                let sr = i128::from(self.sample_rate);
                let frames = ((cible_ns - actual_ns) * sr + 500_000_000) / 1_000_000_000;
                let frames = u64::try_from(frames).unwrap_or(u64::MAX);
                let premier_ns = actual_ns + (i128::from(frames) * 1_000_000_000) / sr;
                let premier_us = ((premier_ns + 500) / 1_000).clamp(0, i128::from(MAX_POSITION_US));
                (premier_us as i64, frames)
            }
            Some(actual_ns) => {
                let us = ((actual_ns + 500) / 1_000).clamp(0, i128::from(MAX_POSITION_US));
                (us as i64, 0)
            }
            None => (cible_initiale, 0),
        };
        match &mut self.backend {
            Backend::Symphonia(dec) => dec.reset(),
            Backend::Ac3(dec) => dec.reset(),
            #[cfg(any(windows, target_os = "macos"))]
            Backend::SystemAac(aac) => aac.reset()?,
        }
        self.pending.clear();
        self.emitted_frames = 0;
        self.epoch_start_us = epoch_start_us;
        self.eof = out_of_range;
        self.priming_remaining = frames_a_jeter;
        self.consecutive_decode_errors = 0;
        Ok(())
    }

    /// Rouvre le démultiplexeur sur la même poignée (pistes et décodeur inchangés) afin qu'un fichier MP4/AAC
    /// lu jusqu'au bout se repositionne sans erreur `no atom pending read`.
    /// Pour AVI, reutilise l'index en cache sans re-parcourir `idx1`/`movi`.
    fn reopen_demuxer(&mut self) -> Result<(), ErrorCode> {
        let Some(file) = self.reopen.as_ref() else { return Ok(()) };
        let mut file = file.try_clone().map_err(|_| ErrorCode::OpenFailed)?;
        file.seek(SeekFrom::Start(0)).map_err(|_| ErrorCode::OpenFailed)?;
        // Liberer l'ancien FormatReader avant probe() pour ne pas doubler la memoire sous le plafond 32 Mio.
        self.format = None;
        let source: Box<dyn MediaSource> = match &self.masked {
            Some((types, _)) => Box::new(MaskedFile::new(file, types.clone())),
            None => Box::new(file),
        };
        let (format, avi_index) =
            open_format_reader(source, Hint::new(), Some(self.track_id), self.avi_index.clone(), false)?;
        let track = audio_track_by_id(format.as_ref(), self.track_id).ok_or(ErrorCode::CorruptMedia)?;
        self.time_base = track.time_base;
        self.format = Some(format);
        if let Some(idx) = avi_index {
            self.avi_index = Some(idx);
        }
        Ok(())
    }

    /// Après un `OutOfRange` : rouvre le MP4 sans les autres pistes. `false` si ce n'est pas un MP4, s'il n'y a rien
    /// à masquer ou si le démultiplexeur refuse cette vue : le saut reste alors une fin de flux, comme avant.
    fn mask_other_tracks(&mut self) -> Result<bool, ErrorCode> {
        if self.masked.is_some() || self.avi_index.is_some() {
            return Ok(false);
        }
        let Some(file) = self.reopen.as_ref() else { return Ok(false) };
        let mut file = file.try_clone().map_err(|_| ErrorCode::OpenFailed)?;
        // Le parcours déplace le curseur partagé avec le démultiplexeur : celui-ci est rouvert dans tous les cas.
        let Some(format) = self.format.take() else { return Ok(false) };
        let audio: Vec<Track> = format.tracks().iter().filter(|t| is_audio(t)).cloned().collect();
        drop(format);
        self.masked = crate::mp4_mask::other_tracks(&mut file, self.track_id).map(|types| (types, audio));
        let found = self.masked.is_some();
        if self.reopen_demuxer().is_err() {
            self.masked = None;
            self.reopen_demuxer()?;
            return Ok(false);
        }
        Ok(found)
    }

    /// Produit le prochain bloc PCM f32 entrelacé (`Some((frames, pts_us))`) dans `out`, ou `None` à `Eos`.
    pub fn next_block(&mut self, out: &mut Vec<f32>) -> Result<Option<(u32, i64)>, ErrorCode> {
        let ch = usize::from(self.channels);
        let target_frames = STREAM_BLOCK_FRAMES.min(MAX_AUDIO_BLOCK_FRAMES) as usize;
        let target_samples = target_frames * ch;

        self.fill_until(target_samples)?;

        let avail_frames = self.pending.len() / ch;
        if avail_frames == 0 {
            if !self.produced_any {
                return Err(ErrorCode::CorruptMedia);
            }
            return Ok(None);
        }

        let take_frames = avail_frames.min(target_frames);
        let take_samples = take_frames * ch;
        out.clear();
        out.reserve(take_samples);
        for _ in 0..take_samples {
            if let Some(s) = self.pending.pop_front() {
                out.push(s);
            }
        }

        let offset_us = ((self.emitted_frames as i128) * 1_000_000i128 / i128::from(self.sample_rate)) as i64;
        let pts_us = self.epoch_start_us.saturating_add(offset_us).clamp(-MAX_POSITION_US, MAX_POSITION_US);
        self.emitted_frames = self.emitted_frames.saturating_add(take_frames as u64);

        Ok(Some((take_frames as u32, pts_us)))
    }

    fn fill_until(&mut self, wanted_samples: usize) -> Result<(), ErrorCode> {
        let mut ch = usize::from(self.channels);
        let mut tmp = Vec::<f32>::new();
        let is_avi = self.avi_index.is_some();
        let mut local_consecutive_errors = 0u32;

        while !self.eof && self.pending.len() < wanted_samples {
            let next_packet = self.format.as_mut().ok_or(ErrorCode::CorruptMedia)?.next_packet();
            match next_packet {
                Ok(Some(packet)) => {
                    if packet.track_id != self.track_id {
                        continue;
                    }
                    if packet.data.len() > MAX_PACKET_BYTES {
                        return Err(ErrorCode::LimitExceeded);
                    }
                    // Paquet de silence synthetique emis par `AviAudioReader` apres resynchronisation bornee.
                    if is_avi && packet.data.is_empty() {
                        let dur = packet.dur.get();
                        if (self.produced_any || self.decoded_any) && dur > 0 {
                            if let Backend::Symphonia(dec) = &mut self.backend {
                                dec.reset();
                            }
                            self.push_silence_frames(dur, packet.trim_start.get(), packet.trim_end.get())?;
                        }
                        continue;
                    }
                    self.bytes_read = self.bytes_read.saturating_add(packet.data.len() as u64);

                    tmp.clear();
                    match &mut self.backend {
                        Backend::Symphonia(dec) => match dec.decode(&packet) {
                            Ok(buf) => {
                                if is_avi {
                                    self.consecutive_decode_errors = 0;
                                } else {
                                    local_consecutive_errors = 0;
                                }
                                self.decoded_any = true;
                                if buf.spec().channels().count() != ch {
                                    return Err(ErrorCode::CorruptMedia);
                                }
                                buf.copy_to_vec_interleaved(&mut tmp);
                            }
                            Err(SymphoniaError::DecodeError(_)) => {
                                let count = if is_avi {
                                    self.consecutive_decode_errors = self.consecutive_decode_errors.saturating_add(1);
                                    self.consecutive_decode_errors
                                } else {
                                    local_consecutive_errors = local_consecutive_errors.saturating_add(1);
                                    local_consecutive_errors
                                };
                                if count >= MAX_CONSECUTIVE_DECODE_ERRORS {
                                    return Err(ErrorCode::CorruptMedia);
                                }
                                // Reprise bornee MP3 dans AVI : une trame a en-tete valide mais contenu illisible
                                // est remplacee par un silence de meme duree (`packet.dur`) pour preserver les PTS.
                                let dur = packet.dur.get();
                                if is_avi && (self.produced_any || self.decoded_any) && dur > 0 {
                                    dec.reset();
                                    self.push_silence_frames(dur, packet.trim_start.get(), packet.trim_end.get())?;
                                }
                                continue;
                            }
                            Err(_) => return Err(ErrorCode::CorruptMedia),
                        },
                        Backend::Ac3(dec) => match dec.decode_packet(&packet.data, &mut tmp) {
                            Ok(()) => {
                                local_consecutive_errors = 0;
                                self.decoded_any = true;
                                if let Some(actual) = dec.channels() {
                                    self.channels = actual;
                                    ch = usize::from(actual);
                                }
                            }
                            Err(Ac3Error::Recoverable) => {
                                local_consecutive_errors = local_consecutive_errors.saturating_add(1);
                                if local_consecutive_errors >= MAX_CONSECUTIVE_DECODE_ERRORS {
                                    return Err(ErrorCode::CorruptMedia);
                                }
                                continue;
                            }
                            // Fréquence ou canaux changés en cours de flux : arrêt immédiat, jamais ignoré.
                            Err(Ac3Error::StreamChanged) => return Err(ErrorCode::CorruptMedia),
                            Err(Ac3Error::Fatal(code)) => return Err(code),
                        },
                        #[cfg(any(windows, target_os = "macos"))]
                        Backend::SystemAac(aac) => {
                            aac.decode_packet(&packet.data, &mut tmp)?;
                            local_consecutive_errors = 0;
                            self.decoded_any = true;
                        }
                    }

                    self.push_decoded_samples(&tmp, packet.trim_start.get(), packet.trim_end.get())?;
                }
                Ok(None) => {
                    self.eof = true;
                    #[cfg(any(windows, target_os = "macos"))]
                    if let Backend::SystemAac(aac) = &mut self.backend {
                        tmp.clear();
                        aac.finish(&mut tmp)?;
                        self.push_decoded_samples(&tmp, 0, 0)?;
                    }
                    break;
                }
                Err(SymphoniaError::IoError(ref io_err)) if io_err.kind() == std::io::ErrorKind::UnexpectedEof => {
                    // Fichier tronqué avant tout échantillon produit -> CorruptMedia (CS5).
                    if !self.produced_any {
                        return Err(ErrorCode::CorruptMedia);
                    }
                    self.eof = true;
                    break;
                }
                Err(_) => return Err(ErrorCode::CorruptMedia),
            }
        }
        Ok(())
    }

    fn push_silence_frames(&mut self, total_frames: u64, trim_start: u64, trim_end: u64) -> Result<(), ErrorCode> {
        let ch = usize::from(self.channels);
        let total = usize::try_from(total_frames).map_err(|_| ErrorCode::LimitExceeded)?;
        let mut start_frame = usize::try_from(trim_start).unwrap_or(total).min(total);
        let end_trim = usize::try_from(trim_end).unwrap_or(0).min(total.saturating_sub(start_frame));
        let end_frame = total.saturating_sub(end_trim);

        if self.priming_remaining > 0 && start_frame < end_frame {
            let avail = (end_frame - start_frame) as u64;
            let drop_frames = self.priming_remaining.min(avail);
            self.priming_remaining -= drop_frames;
            start_frame += drop_frames as usize;
        }
        if start_frame >= end_frame {
            return Ok(());
        }
        let samples = (end_frame - start_frame).checked_mul(ch).ok_or(ErrorCode::LimitExceeded)?;
        if self.pending.len().saturating_add(samples) > MAX_PENDING_SAMPLES {
            return Err(ErrorCode::LimitExceeded);
        }
        self.pending.extend(std::iter::repeat_n(0.0f32, samples));
        self.produced_any = true;
        Ok(())
    }

    fn push_decoded_samples(&mut self, samples: &[f32], trim_start: u64, trim_end: u64) -> Result<(), ErrorCode> {
        let ch = usize::from(self.channels);
        if samples.is_empty() {
            return Ok(());
        }
        if !samples.len().is_multiple_of(ch) {
            return Err(ErrorCode::CorruptMedia);
        }
        let total_frames = samples.len() / ch;
        let mut start_frame = usize::try_from(trim_start).unwrap_or(total_frames).min(total_frames);
        let end_trim = usize::try_from(trim_end).unwrap_or(0).min(total_frames.saturating_sub(start_frame));
        let end_frame = total_frames.saturating_sub(end_trim);

        // Retire le délai d'amorçage restant (priming codec) en début de flux.
        if self.priming_remaining > 0 && start_frame < end_frame {
            let avail = (end_frame - start_frame) as u64;
            let drop_frames = self.priming_remaining.min(avail);
            self.priming_remaining -= drop_frames;
            start_frame += drop_frames as usize;
        }

        if start_frame >= end_frame {
            return Ok(());
        }

        let slice = &samples[(start_frame * ch)..(end_frame * ch)];
        if self.pending.len().saturating_add(slice.len()) > MAX_PENDING_SAMPLES {
            return Err(ErrorCode::LimitExceeded);
        }
        for &s in slice {
            if !s.is_finite() {
                return Err(ErrorCode::CorruptMedia);
            }
            self.pending.push_back(s);
        }
        self.produced_any = true;

        // Mise à jour simple du débit estimé (bits/s) pour `StatsReply`.
        let total_decoded_frames = self.emitted_frames.saturating_add((self.pending.len() / ch) as u64);
        if total_decoded_frames > 0 {
            let bps =
                (u128::from(self.bytes_read) * 8 * u128::from(self.sample_rate)) / u128::from(total_decoded_frames);
            self.bitrate_bps = u32::try_from(bps).unwrap_or(u32::MAX);
        }
        Ok(())
    }
}

type OpenedFormat = (Box<dyn FormatReader>, Option<Arc<crate::avi::AviAudioIndex>>);

/// Sonde de lecture : enregistre exactement les formats conteneurs de `utsushi-audio`, sans aucun lecteur
/// de métadonnées externe (ID3v2, ID3v1, APEv2) afin de ne pas consommer la mémoire de lecture ni rejeter
/// un MP3 dont l'ID3v2 de tête est abîmé.
fn playback_probe() -> &'static Probe {
    static PROBE: OnceLock<Probe> = OnceLock::new();
    PROBE.get_or_init(|| {
        let mut probe = Probe::default();
        probe.register_format::<symphonia::default::formats::FlacReader<'_>>();
        probe.register_format::<symphonia::default::formats::IsoMp4Reader<'_>>();
        probe.register_format::<symphonia::default::formats::MpaReader<'_>>();
        probe.register_format::<symphonia::default::formats::WavReader<'_>>();
        probe.register_format::<symphonia::default::formats::OggReader<'_>>();
        probe.register_format::<symphonia::default::formats::MkvReader<'_>>();
        probe
    })
}

/// Ouvre le lecteur de format : demultiplexeur AVI borne si en-tete `RIFF....AVI ` (avec reutilisation
/// de l'index AVI deja calcule si present), sinon sonde Symphonia (avec ou sans lecteurs de balises).
fn open_format_reader(
    mut source: Box<dyn MediaSource>,
    hint: Hint,
    wanted_track: Option<u32>,
    cached_avi_index: Option<Arc<crate::avi::AviAudioIndex>>,
    with_metadata_probe: bool,
) -> Result<OpenedFormat, ErrorCode> {
    if let Some(index) = cached_avi_index {
        let reader = crate::avi::AviAudioReader::open_with_index(source, index, wanted_track)?;
        let fresh_index = reader.index();
        return Ok((Box::new(reader), Some(fresh_index)));
    }
    let mut head = [0u8; 12];
    let mut read = 0usize;
    while read < head.len() {
        match source.read(&mut head[read..]) {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(_) => return Err(ErrorCode::OpenFailed),
        }
    }
    source.seek(SeekFrom::Start(0)).map_err(|_| ErrorCode::OpenFailed)?;
    if crate::avi::is_avi_header(&head[..read]) {
        let reader = crate::avi::AviAudioReader::open(source, wanted_track)?;
        let index = reader.index();
        return Ok((Box::new(reader), Some(index)));
    }
    if !with_metadata_probe && read >= 3 && &head[..3] == b"ID3" {
        source = crate::id3_skip::skip_leading_id3v2(source).map_err(|_| ErrorCode::OpenFailed)?;
    }
    let mss = MediaSourceStream::new(source, Default::default());
    let probe = if with_metadata_probe { symphonia::default::get_probe() } else { playback_probe() };
    let reader = probe
        .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
        .map_err(|e| map_probe_error(&e))?;
    Ok((reader, None))
}

/// Construit le décodeur d'une piste audio : applique les refus de codec, de fréquence et de canaux (CS5, B4, B5) puis
/// ouvre Symphonia, le MFT AAC ou `oxideav-ac3`. Renvoie le décodeur, son nom, la fréquence et les canaux annoncés.
fn build_backend(track: &Track) -> Result<(Backend, String, u32, u8), ErrorCode> {
    let params = track.codec_params.as_ref().and_then(|p| p.audio()).ok_or(ErrorCode::UnsupportedAudio)?;

    let codec = params.codec;
    // Refus typé et explicite (CS5, jamais de silence) : la règle « lisible » est celle d'`utsushi-ipc`, la même
    // que le principal applique à la sonde. Les refus propres au flux (ASC, HE-AAC) viennent plus bas.
    let ipc_codec = ipc_codec_of(codec);
    refuse_if_unreadable(ipc_codec, 0, 0)?;

    let sample_rate = params.sample_rate.ok_or(ErrorCode::CorruptMedia)?;
    refuse_if_unreadable(ipc_codec, 0, sample_rate)?;
    let is_ac3 = codec == CODEC_ID_AC3 || codec == CODEC_ID_EAC3;
    let channels_usize = if is_ac3 {
        // Seule la première trame décodée fait foi (un 7.1 peut sortir sur 6 canaux) : la valeur déclarée par le
        // conteneur (3, 5, 7, 8 ou absente) n'est pas retenue, ce nombre ne sert que de seuil de départ.
        2
    } else if codec == CODEC_ID_AAC {
        let asc = params.extra_data.as_deref().unwrap_or(&[]);
        let declared = params.channels.as_ref().map(|ch| ch.count());
        usize::from(aac_channels_for_decode(asc, declared)?)
    } else if let Some(ch) = params.channels.as_ref() {
        ch.count()
    } else {
        return Err(ErrorCode::CorruptMedia);
    };
    if channels_usize == 0 || channels_usize > usize::from(MAX_AUDIO_CHANNELS) {
        return Err(ErrorCode::UnsupportedAudio);
    }
    let channels = channels_usize as u8;
    // 3, 4, 5 ou 7 canaux (et AAC 7.1) : refus typé sans lecture trompeuse de L/R seuls (B4, B5). Pour l'AC-3 le
    // nombre de canaux ne vient pas du conteneur : il est négocié à la première trame décodée.
    refuse_if_unreadable(ipc_codec, if is_ac3 { 0 } else { channels }, sample_rate)?;

    // Le délai d'amorçage (priming) est porté par `packet.trim_start` / `packet.trim_end` dans Symphonia 0.6.
    // Pour AAC raw via MFT, si aucun `trim_start` n'est indiqué, le décodeur MF retire déjà l'amorçage standard.

    let (backend, decoder_name, actual_rate, actual_channels) = if codec == CODEC_ID_AAC {
        #[cfg(any(windows, target_os = "macos"))]
        {
            let asc = params.extra_data.as_deref().unwrap_or(&[]);
            let aac = SystemAacDecoder::new(sample_rate, channels, asc)?;
            let r = aac.sample_rate();
            let c = aac.channels();
            (Backend::SystemAac(aac), SYSTEM_AAC_NAME.to_string(), r, c)
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            return Err(ErrorCode::UnsupportedAudio);
        }
    } else if is_ac3 {
        let dec = Ac3Decoder::new(codec == CODEC_ID_EAC3, sample_rate, channels)?;
        (Backend::Ac3(dec), "oxideav-ac3".to_string(), sample_rate, channels)
    } else {
        let dec = symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .map_err(|e| match e {
                SymphoniaError::Unsupported(_) => ErrorCode::UnsupportedAudio,
                _ => ErrorCode::CorruptMedia,
            })?;
        let name = symphonia_decoder_name(codec);
        (Backend::Symphonia(dec), name, sample_rate, channels)
    };
    Ok((backend, decoder_name, actual_rate, actual_channels))
}

/// Extrait le nombre de canaux depuis un `AudioSpecificConfig` MPEG-4 (ISO/IEC 14496-3).
/// Renvoie `None` si l'en-tête est absent, étendu ou PCE (`channelConfiguration == 0`).
pub fn aac_channels_from_asc(asc: &[u8]) -> Option<u8> {
    if asc.len() < 2 {
        return None;
    }
    let aot = asc[0] >> 3;
    if aot == 31 {
        return None;
    }
    let freq_idx = ((asc[0] & 0x07) << 1) | (asc[1] >> 7);
    let ch_cfg = if freq_idx == 0x0F {
        if asc.len() < 5 {
            return None;
        }
        (asc[4] >> 3) & 0x0F
    } else {
        (asc[1] >> 3) & 0x0F
    };
    match ch_cfg {
        1..=6 => Some(ch_cfg),
        7 => Some(8), // 7.1
        _ => None,
    }
}

/// Resout les canaux AAC depuis l'ASC ou, s'il est vide, depuis le conteneur.
/// Un conteneur multicanal avec ASC vide est refuse (pas de MFT sans verification).
fn aac_channels_for_decode(asc: &[u8], declared_channels: Option<usize>) -> Result<u8, ErrorCode> {
    if asc.is_empty() {
        return match declared_channels {
            Some(ch @ (1 | 2)) => Ok(ch as u8),
            _ => Err(ErrorCode::UnsupportedAudio),
        };
    }
    let ch = aac_channels_from_asc(asc).ok_or(ErrorCode::UnsupportedAudio)?;
    if ch > 2 && is_he_aac_asc(asc) {
        return Err(ErrorCode::UnsupportedAudio);
    }
    Ok(ch)
}

/// Detecte un AudioSpecificConfig explicite HE-AAC (SBR = AOT 5 ou PS = AOT 29).
pub(crate) fn is_he_aac_asc(asc: &[u8]) -> bool {
    if asc.is_empty() {
        return false;
    }
    let aot = asc[0] >> 3;
    aot == 5 || aot == 29
}

/// Piste audio d'identifiant `id` : une piste vidéo ou sans paramètres audio ne compte jamais.
fn audio_track_by_id(format: &dyn FormatReader, id: u32) -> Option<&Track> {
    audio_track(format.tracks(), id)
}

fn audio_track(tracks: &[Track], id: u32) -> Option<&Track> {
    tracks.iter().find(|t| t.id == id && is_audio(t))
}

fn is_audio(track: &Track) -> bool {
    track.codec_params.as_ref().and_then(|p| p.audio()).is_some()
}

/// Codec Symphonia vers le codec de la règle partagée ; les familles PCM et autres passent par `Pcm` (le décodeur
/// Symphonia refuse lui-même ce qu'il ne connaît pas).
fn ipc_codec_of(codec: AudioCodecId) -> Codec {
    if codec == CODEC_ID_FLAC {
        Codec::Flac
    } else if codec == CODEC_ID_VORBIS {
        Codec::Vorbis
    } else if codec == CODEC_ID_MP3 || codec == CODEC_ID_MP2 || codec == CODEC_ID_MP1 {
        Codec::Mp3
    } else if codec == CODEC_ID_AAC {
        Codec::Aac
    } else if codec == CODEC_ID_AC3 {
        Codec::Ac3
    } else if codec == CODEC_ID_EAC3 {
        Codec::Eac3
    } else if codec == CODEC_ID_OPUS {
        Codec::Opus
    } else if codec == CODEC_ID_ALAC {
        Codec::Alac
    } else {
        Codec::Pcm
    }
}

/// Refus connus dès les en-têtes d'une piste AAC : les mêmes règles de canaux et de fréquence que [`build_backend`].
pub(crate) fn check_aac_config(asc: &[u8], channels: u8, sample_rate: u32) -> Result<(), ErrorCode> {
    let channels = aac_channels_for_decode(asc, Some(usize::from(channels)))?;
    refuse_if_unreadable(Codec::Aac, channels, sample_rate)
}

/// Applique la règle « lisible » : `Unreadable` donne le même code d'erreur que les refus d'origine.
fn refuse_if_unreadable(codec: Codec, channels: u8, sample_rate: u32) -> Result<(), ErrorCode> {
    match audio_readability(codec, channels, sample_rate) {
        Readability::Unreadable(Unreadable::SampleRate) => Err(ErrorCode::LimitExceeded),
        Readability::Unreadable(_) => Err(ErrorCode::UnsupportedAudio),
        Readability::Readable | Readability::Unknown => Ok(()),
    }
}

fn map_unsupported_raw_error(raw_kind: &str) -> ErrorCode {
    if raw_kind == "ac3-raw" { ErrorCode::UnsupportedAudioAc3 } else { ErrorCode::UnsupportedAudio }
}

fn map_probe_error(err: &SymphoniaError) -> ErrorCode {
    match err {
        SymphoniaError::Unsupported(_) => ErrorCode::UnsupportedAudio,
        _ => ErrorCode::CorruptMedia,
    }
}

fn symphonia_decoder_name(codec: AudioCodecId) -> String {
    if codec == CODEC_ID_FLAC {
        "symphonia-flac".to_string()
    } else if codec == CODEC_ID_VORBIS {
        "symphonia-vorbis".to_string()
    } else if codec == CODEC_ID_MP3 || codec == CODEC_ID_MP2 || codec == CODEC_ID_MP1 {
        "symphonia-mp3".to_string()
    } else {
        "symphonia-pcm".to_string()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use symphonia::core::errors::{Error as SymphoniaError, Result as SymphoniaResult, SeekErrorKind};
    use symphonia::core::formats::{FormatInfo, FormatReader, MediaInfo, SeekMode, SeekTo, SeekedTo, Track};
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::Metadata;
    use symphonia::core::packet::Packet;
    use utsushi_ipc::ErrorCode;

    use super::{
        AudioDecoderSession, aac_channels_for_decode, aac_channels_from_asc, detect_unsupported_raw_header,
        is_he_aac_asc,
    };

    struct SeekInjectingFormatReader {
        inner: Box<dyn FormatReader>,
        injected: VecDeque<Option<SymphoniaError>>,
        seek_calls: Arc<AtomicUsize>,
    }

    impl FormatReader for SeekInjectingFormatReader {
        fn format_info(&self) -> &FormatInfo {
            self.inner.format_info()
        }

        fn media_info(&self) -> &MediaInfo {
            self.inner.media_info()
        }

        fn metadata(&mut self) -> Metadata<'_> {
            self.inner.metadata()
        }

        fn seek(&mut self, mode: SeekMode, to: SeekTo) -> SymphoniaResult<SeekedTo> {
            self.seek_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(Some(err)) = self.injected.pop_front() {
                return Err(err);
            }
            self.inner.seek(mode, to)
        }

        fn tracks(&self) -> &[Track] {
            self.inner.tracks()
        }

        fn next_packet(&mut self) -> SymphoniaResult<Option<Packet>> {
            self.inner.next_packet()
        }

        fn into_inner<'s>(self: Box<Self>) -> MediaSourceStream<'s>
        where
            Self: 's,
        {
            self.inner.into_inner()
        }
    }

    fn open_flac_with_seek_injector(
        injected: impl IntoIterator<Item = Option<SymphoniaError>>,
    ) -> (AudioDecoderSession, Arc<AtomicUsize>) {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("ZZ-TEST-s2-sine.flac");
        let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("lecture {} : {e}", path.display()));
        let mut session = AudioDecoderSession::open_bytes(bytes, Some("flac")).expect("open_bytes FLAC");
        assert!(session.reopen.is_none(), "reopen doit etre None pour isoler format.seek()");
        assert!(!session.eof, "la session ne doit pas etre en EOF avant le test de seek");
        let seek_calls = Arc::new(AtomicUsize::new(0));
        let inner = session.format.take().expect("FormatReader present");
        session.format = Some(Box::new(SeekInjectingFormatReader {
            inner,
            injected: injected.into_iter().collect(),
            seek_calls: Arc::clone(&seek_calls),
        }));
        (session, seek_calls)
    }

    #[test]
    fn detecte_les_entetes_bruts_ac3_dts_truehd() {
        assert_eq!(detect_unsupported_raw_header(&[0x0B, 0x77, 0x00, 0x00]), Some("ac3-raw"));
        assert_eq!(detect_unsupported_raw_header(&[0x7F, 0xFE, 0x80, 0x01]), Some("dts-raw"));
        assert_eq!(
            detect_unsupported_raw_header(&[0x00, 0x00, 0x00, 0x00, 0xF8, 0x72, 0x6F, 0xBA]),
            Some("truehd-raw")
        );
        assert_eq!(detect_unsupported_raw_header(b"RIFF\x24\x00\x00\x00WAVE"), None);
        assert_eq!(detect_unsupported_raw_header(b"fLaC\x00\x00\x00\x22"), None);
    }

    #[test]
    fn extrait_canaux_aac_depuis_asc() {
        // AAC-LC (2), 48 kHz (idx=3), stéréo (ch=2) -> 00010_001 1_0010_000 = 0x11, 0x90
        assert_eq!(aac_channels_from_asc(&[0x11, 0x90]), Some(2));
        // AAC-LC (2), 48 kHz (idx=3), 7.1 (ch=7) -> 00010_001 1_0111_000 = 0x11, 0xB8
        assert_eq!(aac_channels_from_asc(&[0x11, 0xB8]), Some(8));
        assert_eq!(aac_channels_from_asc(&[]), None);
    }

    #[test]
    fn asc_tronque_ou_hostile_est_refuse() {
        // Longueurs 0 et 1 : en-tete incomplet.
        assert_eq!(aac_channels_from_asc(&[]), None);
        assert_eq!(aac_channels_from_asc(&[0x11]), None);
        // AAC-LC (2), frequence explicite (idx=15), 4 octets : channelConfiguration absent.
        assert_eq!(aac_channels_from_asc(&[0x17, 0x80, 0x5D, 0xC0]), None);
        // Meme ASC complet sur 5 octets avec channelConfiguration = 6.
        assert_eq!(aac_channels_from_asc(&[0x17, 0x80, 0x5D, 0xC0, 0x30]), Some(6));
        // AOT 31 (en-tete etendu) refuse.
        assert_eq!(aac_channels_from_asc(&[0xF8, 0x00]), None);
    }

    #[test]
    fn is_he_aac_detecte_he_aac_51() {
        assert!(is_he_aac_asc(&[0x29, 0xB0]), "HE-AAC 5.1 (AOT=5, 48 kHz, 6 canaux) doit etre detecte");
        assert!(!is_he_aac_asc(&[0x11, 0xB0]), "AAC-LC 5.1 ne doit pas etre pris pour HE-AAC");
        assert!(!is_he_aac_asc(&[]));
    }

    #[test]
    fn asc_vide_avec_conteneur_multicanal_est_refuse_avant_le_mft() {
        // Un conteneur qui declare 6 canaux ne doit pas faire passer un ASC vide au MFT.
        assert_eq!(aac_channels_for_decode(&[], Some(6)), Err(ErrorCode::UnsupportedAudio));
        assert_eq!(aac_channels_for_decode(&[], Some(8)), Err(ErrorCode::UnsupportedAudio));
        assert_eq!(aac_channels_for_decode(&[], Some(2)), Ok(2));
        assert_eq!(aac_channels_for_decode(&[], None), Err(ErrorCode::UnsupportedAudio));
        assert_eq!(aac_channels_for_decode(&[0x11, 0xB0], Some(6)), Ok(6));
        assert_eq!(aac_channels_for_decode(&[0x29, 0xB0], Some(6)), Err(ErrorCode::UnsupportedAudio));
    }

    /// GIVEN un `FormatReader::seek` qui renvoie `SeekError(OutOfRange)` sans passer par `reopen_demuxer`
    /// WHEN on demande un saut hors plage puis un saut arriere
    /// THEN le premier saut produit `Eos` propre (session vivante) et le saut arriere reprend le son.
    #[test]
    fn given_format_seek_out_of_range_when_seeking_then_clean_eos_and_backward_seek_resumes() {
        let (mut session, seek_calls) =
            open_flac_with_seek_injector([Some(SymphoniaError::SeekError(SeekErrorKind::OutOfRange)), None]);
        let mut out = Vec::new();

        session.seek(60_000_000).expect("SeekError(OutOfRange) doit produire Eos propre sans erreur");
        assert_eq!(seek_calls.load(Ordering::SeqCst), 1, "format.seek doit avoir ete appele directement");
        assert!(session.eof, "OutOfRange doit positionner eof pour rendre Eos");
        assert_eq!(session.next_block(&mut out).expect("next_block apres OutOfRange"), None, "Eos propre attendu");

        // Saut arriere sur la meme session vivante (sans reopen_demuxer) : le son reprend.
        session.seek(100_000).expect("saut arriere apres OutOfRange doit reussir");
        assert_eq!(seek_calls.load(Ordering::SeqCst), 2, "second format.seek attendu");
        assert!(!session.eof, "eof doit etre leve apres saut arriere");
        let (frames, pts_us) =
            session.next_block(&mut out).expect("lecture apres saut arriere").expect("bloc PCM attendu");
        assert!(frames > 0);
        assert_eq!(pts_us, 100_000);
        assert!(out.iter().any(|s| s.abs() > 0.1), "le signal apres saut arriere ne doit pas etre muet");
    }

    /// GIVEN un `FormatReader::seek` qui echoue pour une autre raison qu'`OutOfRange` (sans `reopen_demuxer`)
    /// WHEN `session.seek(...)` est appele
    /// THEN `ErrorCode::CorruptMedia` reste rendu.
    #[test]
    fn given_format_seek_other_error_when_seeking_then_corrupt_media() {
        let errors = [
            SymphoniaError::SeekError(SeekErrorKind::Unseekable),
            SymphoniaError::IoError(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "corrupt")),
        ];
        for injected_err in errors {
            let (mut session, seek_calls) = open_flac_with_seek_injector([Some(injected_err)]);
            let err = session.seek(100_000).expect_err("une erreur autre qu'OutOfRange doit echouer");
            assert_eq!(seek_calls.load(Ordering::SeqCst), 1, "format.seek doit avoir ete appele directement");
            assert_eq!(err, ErrorCode::CorruptMedia);
        }
    }

    /// GIVEN une session AVI ouverte sur un `File` a 2 pistes audio
    /// WHEN `seek` (qui appelle `reopen_demuxer`) et `select_track` sont appeles
    /// THEN l'instance `Arc<AviAudioIndex>` est strictement reutilisee (`Arc::ptr_eq`), sans re-parcours `idx1`/`movi`.
    #[test]
    fn given_avi_file_session_when_reopen_and_select_track_then_reuses_same_avi_index() {
        let push_chunk = |dst: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]| {
            dst.extend_from_slice(id);
            dst.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            dst.extend_from_slice(payload);
            if payload.len() % 2 == 1 {
                dst.push(0);
            }
        };
        let make_list = |list_type: &[u8; 4], body: &[u8]| -> Vec<u8> {
            let mut payload = Vec::with_capacity(4 + body.len());
            payload.extend_from_slice(list_type);
            payload.extend_from_slice(body);
            let mut out = Vec::new();
            push_chunk(&mut out, b"LIST", &payload);
            out
        };
        let mut frame = vec![0u8; 384];
        frame[0] = 0xFF;
        frame[1] = 0xFB;
        frame[2] = (9 << 4) | 0x04; // 128 kbps, 48 kHz
        frame[3] = 0x04;

        let mut avih = [0u8; 56];
        avih[0..4].copy_from_slice(&33_333u32.to_le_bytes());
        avih[24..28].copy_from_slice(&2u32.to_le_bytes());

        let make_aud_strl = || {
            let mut strh = [0u8; 56];
            strh[0..4].copy_from_slice(b"auds");
            strh[20..24].copy_from_slice(&1152u32.to_le_bytes());
            strh[24..28].copy_from_slice(&48_000u32.to_le_bytes());
            strh[32..36].copy_from_slice(&6u32.to_le_bytes());
            let mut strf = [0u8; 30];
            strf[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
            strf[2..4].copy_from_slice(&2u16.to_le_bytes());
            strf[4..8].copy_from_slice(&48_000u32.to_le_bytes());
            strf[12..14].copy_from_slice(&1152u16.to_le_bytes());
            strf[16..18].copy_from_slice(&12u16.to_le_bytes());
            let mut strl = Vec::new();
            push_chunk(&mut strl, b"strh", &strh);
            push_chunk(&mut strl, b"strf", &strf);
            strl
        };

        let mut hdrl_body = Vec::new();
        push_chunk(&mut hdrl_body, b"avih", &avih);
        hdrl_body.extend_from_slice(&make_list(b"strl", &make_aud_strl()));
        hdrl_body.extend_from_slice(&make_list(b"strl", &make_aud_strl()));

        let mut movi_body = Vec::new();
        for _ in 0..6 {
            push_chunk(&mut movi_body, b"00wb", &frame);
            push_chunk(&mut movi_body, b"01wb", &frame);
        }
        let mut riff_payload = b"AVI ".to_vec();
        riff_payload.extend_from_slice(&make_list(b"hdrl", &hdrl_body));
        riff_payload.extend_from_slice(&make_list(b"movi", &movi_body));
        let mut avi = b"RIFF".to_vec();
        avi.extend_from_slice(&(riff_payload.len() as u32).to_le_bytes());
        avi.extend_from_slice(&riff_payload);

        let tmp = std::env::temp_dir().join(format!("ZZ-TEST-decode-reopen-cache-{}.avi", std::process::id()));
        std::fs::write(&tmp, &avi).expect("write temp avi");
        let file = std::fs::File::open(&tmp).expect("open temp avi");

        let mut session = AudioDecoderSession::open_track(file, 0, Some(1)).expect("open track 1");
        let initial_idx = Arc::clone(session.avi_index.as_ref().expect("avi_index present"));

        session.seek(48_000).expect("seek avec reopen_demuxer");
        assert!(
            Arc::ptr_eq(&initial_idx, session.avi_index.as_ref().expect("avi_index apres seek")),
            "reopen_demuxer doit reutiliser le meme Arc<AviAudioIndex>"
        );

        session.select_track(2).expect("select_track(2)");
        assert_eq!(session.track_id(), 2);
        assert!(
            Arc::ptr_eq(&initial_idx, session.avi_index.as_ref().expect("avi_index apres select_track")),
            "select_track doit reutiliser le meme Arc<AviAudioIndex>"
        );

        let _ = std::fs::remove_file(&tmp);
    }

    /// Arbitrage Lot B (pt 3) : GIVEN un flux MP3 seul (hors AVI) contenant des trames valides suivies de
    /// trames a contenu corrompu (< 8 puis >= 8 consecutives)
    /// WHEN il est decode par `AudioDecoderSession`
    /// THEN le comportement est strictement identique a `main` : compteur local a `fill_until` (jamais persiste
    /// dans `self.consecutive_decode_errors`), 0 silence synthetique insere, et `CorruptMedia` a partir de 8 erreurs.
    #[test]
    fn given_standalone_mp3_with_decode_errors_when_decoded_then_matches_main_non_persistent_counter() {
        // Trame MPEG-1 Layer III 48 kHz stereo 128 kbps (384 octets) silence valide.
        let mut ok_frame = vec![0u8; 384];
        ok_frame[0] = 0xFF;
        ok_frame[1] = 0xFB;
        ok_frame[2] = (9 << 4) | 0x04;
        ok_frame[3] = 0x04;

        // Trame a en-tete valide mais side-info/donnees corrompues (declenche DecodeError Symphonia).
        let mut bad_frame = ok_frame.clone();
        for b in bad_frame[4..].iter_mut() {
            *b = 0xFF;
        }

        // 1. 2 trames valides + 5 trames corrompues (< 8) -> termine proprement, 0 silence ajoute,
        //    et `self.consecutive_decode_errors` reste a 0 (non persiste hors AVI).
        let mut mp3_5 = Vec::new();
        mp3_5.extend_from_slice(&ok_frame);
        mp3_5.extend_from_slice(&ok_frame);
        for _ in 0..5 {
            mp3_5.extend_from_slice(&bad_frame);
        }
        let mut session = AudioDecoderSession::open_bytes(mp3_5, Some("mp3")).expect("ouverture MP3 seul");
        assert!(session.avi_index.is_none());
        let mut out = Vec::new();
        let mut total_frames = 0u64;
        while let Some((frames, _)) =
            session.next_block(&mut out).expect("MP3 < 8 erreurs consecutives ne doit pas echouer")
        {
            total_frames += u64::from(frames);
        }
        assert!(
            total_frames > 0 && total_frames <= 2 * 1152,
            "aucun silence synthetique hors AVI (frames={total_frames})"
        );
        assert_eq!(
            session.consecutive_decode_errors, 0,
            "hors AVI, le compteur d'erreurs ne doit pas persister sur la session"
        );

        // 2. 2 trames valides + 9 trames corrompues (>= 8) -> CorruptMedia.
        let mut mp3_9 = Vec::new();
        mp3_9.extend_from_slice(&ok_frame);
        mp3_9.extend_from_slice(&ok_frame);
        for _ in 0..9 {
            mp3_9.extend_from_slice(&bad_frame);
        }
        let mut session9 = AudioDecoderSession::open_bytes(mp3_9, Some("mp3")).expect("ouverture MP3 9 erreurs");
        let mut err = None;
        loop {
            match session9.next_block(&mut out) {
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(e) => {
                    err = Some(e);
                    break;
                }
            }
        }
        assert_eq!(err, Some(ErrorCode::CorruptMedia), "MP3 seul >= 8 erreurs consecutives -> CorruptMedia");
    }

    /// GIVEN un AVI MP3 (alternance silence / sinus sur 8 min), pour `dwSampleSize = 0` et
    /// `dwSampleSize = 1` avec chunks de 1 000 octets coupant les trames de 384 octets,
    /// WHEN on saute vers 6 cibles (silence du debut, zones actives, pauses, et trois cibles
    /// a moins de 2 s d'une transition silence <-> sinus),
    /// THEN `seek_for_measure` (`Coarse`) et `seek` (`Accurate`) donnent le meme horodatage
    /// et la meme transition silence / sinus, a 100 ms pres.
    #[test]
    fn avi_mp3_seek_for_measure_aligne_avec_seek_a_100ms_pres() {
        const TOLERANCE_US: i64 = 100_000;
        const OBSERVE_US: i64 = 2_500_000;
        const SUBWIN_FRAMES: usize = 480; // 10 ms a 48 kHz
        const ACTIVE_PEAK: f32 = 0.02;

        fn push_chunk(dst: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) {
            dst.extend_from_slice(id);
            dst.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
            dst.extend_from_slice(payload);
            if payload.len() % 2 == 1 {
                dst.push(0);
            }
        }
        fn make_list(list_type: &[u8; 4], body: &[u8]) -> Vec<u8> {
            let mut payload = Vec::with_capacity(4 + body.len());
            payload.extend_from_slice(list_type);
            payload.extend_from_slice(body);
            let mut out = Vec::new();
            push_chunk(&mut out, b"LIST", &payload);
            out
        }
        fn build_avi_mp3(scale: u32, rate: u32, sample_size: u32, chunks: &[Vec<u8>]) -> Vec<u8> {
            let mut avih = [0u8; 56];
            avih[0..4].copy_from_slice(&40_000u32.to_le_bytes());
            avih[16..20].copy_from_slice(&1u32.to_le_bytes());
            avih[24..28].copy_from_slice(&1u32.to_le_bytes());

            let mut aud_strh = [0u8; 56];
            aud_strh[0..4].copy_from_slice(b"auds");
            aud_strh[20..24].copy_from_slice(&scale.to_le_bytes());
            aud_strh[24..28].copy_from_slice(&rate.to_le_bytes());
            aud_strh[32..36].copy_from_slice(&u32::try_from(chunks.len()).unwrap().to_le_bytes());
            aud_strh[44..48].copy_from_slice(&sample_size.to_le_bytes());

            let mut aud_strf = [0u8; 30];
            aud_strf[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
            aud_strf[2..4].copy_from_slice(&2u16.to_le_bytes());
            aud_strf[4..8].copy_from_slice(&48_000u32.to_le_bytes());
            aud_strf[8..12].copy_from_slice(&16_000u32.to_le_bytes());
            aud_strf[12..14].copy_from_slice(&1u16.to_le_bytes());
            aud_strf[16..18].copy_from_slice(&12u16.to_le_bytes());

            let mut aud_strl = Vec::new();
            push_chunk(&mut aud_strl, b"strh", &aud_strh);
            push_chunk(&mut aud_strl, b"strf", &aud_strf);

            let mut hdrl_body = Vec::new();
            push_chunk(&mut hdrl_body, b"avih", &avih);
            hdrl_body.extend_from_slice(&make_list(b"strl", &aud_strl));

            let mut movi_body = Vec::new();
            let mut idx1_body = Vec::new();
            for chunk in chunks {
                let off = 4u32 + u32::try_from(movi_body.len()).unwrap();
                push_chunk(&mut movi_body, b"00wb", chunk);
                idx1_body.extend_from_slice(b"00wb");
                idx1_body.extend_from_slice(&0x10u32.to_le_bytes());
                idx1_body.extend_from_slice(&off.to_le_bytes());
                idx1_body.extend_from_slice(&u32::try_from(chunk.len()).unwrap().to_le_bytes());
            }

            let mut riff_payload = b"AVI ".to_vec();
            riff_payload.extend_from_slice(&make_list(b"hdrl", &hdrl_body));
            riff_payload.extend_from_slice(&make_list(b"movi", &movi_body));
            push_chunk(&mut riff_payload, b"idx1", &idx1_body);

            let mut avi = b"RIFF".to_vec();
            avi.extend_from_slice(&u32::try_from(riff_payload.len()).unwrap().to_le_bytes());
            avi.extend_from_slice(&riff_payload);
            avi
        }

        #[derive(Debug)]
        struct Probe {
            first_pts_us: i64,
            initial_active: bool,
            first_transition_us: Option<i64>,
        }

        fn probe_after_seek(session: &mut AudioDecoderSession) -> Probe {
            let sr = i64::from(session.sample_rate());
            let ch = usize::from(session.channels());
            let mut buf = Vec::new();
            let mut first_pts_us = None;
            let mut initial_active = None;
            let mut first_transition_us = None;
            let mut frames_read = 0i64;
            let max_frames = (OBSERVE_US * sr) / 1_000_000;

            while frames_read < max_frames {
                let Some((frames, pts_us)) = session.next_block(&mut buf).expect("next_block") else {
                    break;
                };
                if first_pts_us.is_none() {
                    first_pts_us = Some(pts_us);
                }
                let frames_usize = frames as usize;
                let mut f = 0usize;
                while f < frames_usize {
                    let end = (f + SUBWIN_FRAMES).min(frames_usize);
                    let peak = buf[f * ch..end * ch].iter().map(|s| s.abs()).fold(0.0f32, f32::max);
                    let active = peak >= ACTIVE_PEAK;
                    match initial_active {
                        None => initial_active = Some(active),
                        Some(init) if active != init && first_transition_us.is_none() => {
                            let win_pts = pts_us + ((f as i64) * 1_000_000) / sr;
                            first_transition_us = Some(win_pts);
                        }
                        _ => {}
                    }
                    f = end;
                }
                frames_read += i64::from(frames);
            }

            Probe {
                first_pts_us: first_pts_us.expect("au moins un bloc apres seek"),
                initial_active: initial_active.expect("au moins une sous-fenetre"),
                first_transition_us,
            }
        }

        // Extrait les trames MP3 48 kHz stereo 128 kbps de la fixture de test.
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("ZZ-TEST-s2-sine.mp3");
        let fixture = std::fs::read(&path).unwrap_or_else(|e| panic!("lecture {} : {e}", path.display()));
        let mut sine_frames = Vec::new();
        let mut i = 0usize;
        while i + 4 <= fixture.len() {
            if fixture[i] == 0xFF && (fixture[i + 1] & 0xFE) == 0xFA && (fixture[i + 2] & 0xFC) == 0x94 {
                let len = 384 + usize::from((fixture[i + 2] >> 1) & 0x01);
                if i + len <= fixture.len() {
                    sine_frames.push(fixture[i..i + len].to_vec());
                    i += len;
                    continue;
                }
            }
            i += 1;
        }
        assert!(sine_frames.len() >= 4, "fixture MP3 trop courte");
        let sine_pool = &sine_frames[1..sine_frames.len() - 1];

        let mut silent = vec![0u8; 384];
        silent[0] = 0xFF;
        silent[1] = 0xFB;
        silent[2] = 0x94;
        silent[3] = 0x04;

        // 8 min = 20 000 trames de 24 ms : silence jusqu'a 124,8 s, puis alternance ~15 s actif / ~5 s pause.
        let total_frames = 20_000usize;
        let mut frames = Vec::with_capacity(total_frames);
        for idx in 0..total_frames {
            let active = idx >= total_frames / 4 && ((idx / 208) % 4) != 0;
            if active {
                frames.push(sine_pool[idx % sine_pool.len()].clone());
            } else {
                frames.push(silent.clone());
            }
        }

        // 6 cibles (label, cible_us, transition attendue dans les 2,5 s) :
        // - 30 s : silence du debut
        // - 123,8 s : 1,0 s avant la transition silence -> sinus (124,800 s)
        // - 132 s : zone active (124,8..139,776 s)
        // - 141 s : pause (139,776..144,768 s)
        // - 298,5 s : 1,02 s avant la transition sinus -> silence (299,520 s)
        // - 403,3 s : 1,05 s avant la transition silence -> sinus (404,352 s)
        let targets: [(&str, i64, bool); 6] = [
            ("silence_debut", 30_000_000, false),
            ("avant_transition_silence_sinus_1", 123_800_000, true),
            ("zone_active", 132_000_000, false),
            ("pause", 141_000_000, false),
            ("avant_transition_sinus_silence", 298_500_000, true),
            ("avant_transition_silence_sinus_2", 403_300_000, true),
        ];

        let avi_zero = build_avi_mp3(1152, 48_000, 0, &frames);
        let raw_stream: Vec<u8> = frames.into_iter().flatten().collect();
        let split_chunks: Vec<Vec<u8>> = raw_stream.chunks(1_000).map(|c| c.to_vec()).collect();
        let avi_split = build_avi_mp3(1, 16_000, 1, &split_chunks);

        for (variant, avi) in [("dwSampleSize=0", avi_zero), ("dwSampleSize=1-coupe-1000o", avi_split)] {
            let mut s_coarse = AudioDecoderSession::open_bytes(avi.clone(), Some("avi")).expect("open coarse");
            let mut s_acc = AudioDecoderSession::open_bytes(avi, Some("avi")).expect("open accurate");

            for (label, target_us, expect_transition) in targets {
                s_coarse.seek_for_measure(target_us).expect("seek_for_measure");
                let p_coarse = probe_after_seek(&mut s_coarse);

                s_acc.seek(target_us).expect("seek accurate");
                let p_acc = probe_after_seek(&mut s_acc);

                let pts_diff = (p_coarse.first_pts_us - p_acc.first_pts_us).abs();
                assert!(
                    pts_diff <= TOLERANCE_US,
                    "[{variant} / {label}] ecart horodatage {pts_diff} us > {TOLERANCE_US} us (coarse={p_coarse:?}, acc={p_acc:?})"
                );
                assert_eq!(
                    p_coarse.initial_active, p_acc.initial_active,
                    "[{variant} / {label}] etat initial silence/sinus different (coarse={p_coarse:?}, acc={p_acc:?})"
                );
                assert_eq!(
                    p_acc.first_transition_us.is_some(),
                    expect_transition,
                    "[{variant} / {label}] reference accurate inattendue : {p_acc:?}"
                );
                match (p_coarse.first_transition_us, p_acc.first_transition_us) {
                    (Some(tc), Some(ta)) => {
                        let tr_diff = (tc - ta).abs();
                        assert!(
                            tr_diff <= TOLERANCE_US,
                            "[{variant} / {label}] ecart transition {tr_diff} us > {TOLERANCE_US} us (coarse={p_coarse:?}, acc={p_acc:?})"
                        );
                    }
                    (None, None) => {}
                    _ => panic!(
                        "[{variant} / {label}] transition presente d'un seul cote (coarse={p_coarse:?}, acc={p_acc:?})"
                    ),
                }
            }
        }
    }

    #[test]
    fn seek_for_measure_sans_time_base_echoue_sans_affecter_seek() {
        let (mut session, _) = open_flac_with_seek_injector([]);
        session.time_base = None;
        assert_eq!(
            session.seek_for_measure(100_000),
            Err(ErrorCode::CorruptMedia),
            "sans time_base, seek_for_measure doit refuser le saut"
        );
        assert!(session.seek(100_000).is_ok(), "seek de lecture normale ne doit pas etre bloque");
    }

    #[test]
    fn sonde_lecture_couvre_tous_les_formats_actives() {
        use super::{FormatOptions, Hint, MetadataOptions, playback_probe};
        use std::io::Cursor;

        // 1. Verifie que chaque format conteneur active dans Cargo.toml est reconnu par playback_probe().
        let fixtures_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let cases: &[(&str, &str)] = &[
            ("ZZ-TEST-s2-sine.flac", "flac"),
            ("ZZ-TEST-s2-sine.ogg", "ogg"),
            ("ZZ-TEST-s2-sine.mp3", "mp3"),
            ("ZZ-TEST-s2-sine-aac.mp4", "mp4"),
            ("ZZ-TEST-lotac3-eac3-stereo.mkv", "mkv"),
        ];
        for (file, ext) in cases {
            let bytes =
                std::fs::read(fixtures_dir.join(file)).unwrap_or_else(|e| panic!("fixture {file} introuvable : {e}"));
            let mss = MediaSourceStream::new(Box::new(Cursor::new(bytes)), Default::default());
            let mut hint = Hint::new();
            hint.with_extension(ext);
            assert!(
                playback_probe().probe(&hint, mss, FormatOptions::default(), MetadataOptions::default()).is_ok(),
                "playback_probe() ne reconnait pas le format {ext} ({file})"
            );
        }
        // WAV minimal PCM 16 bits mono 48 kHz (48 octets).
        let mut wav = Vec::with_capacity(48);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&40u32.to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&48_000u32.to_le_bytes());
        wav.extend_from_slice(&96_000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&4u32.to_le_bytes());
        wav.extend_from_slice(&[0u8; 4]);
        let mss = MediaSourceStream::new(Box::new(Cursor::new(wav)), Default::default());
        let mut hint = Hint::new();
        hint.with_extension("wav");
        assert!(
            playback_probe().probe(&hint, mss, FormatOptions::default(), MetadataOptions::default()).is_ok(),
            "playback_probe() ne reconnait pas le format wav"
        );

        // 2. Verifie qu'aucune feature format Symphonia supplementaire n'a ete ajoutee dans Cargo.toml
        // sans etre enregistree dans playback_probe().
        let cargo_toml = include_str!("../Cargo.toml");
        let symphonia_block = cargo_toml
            .split_once("symphonia = {")
            .and_then(|(_, rest)| rest.split_once("] }"))
            .map(|(inside, _)| inside)
            .expect("bloc symphonia introuvable dans Cargo.toml");
        let allowed = ["wav", "pcm", "flac", "ogg", "vorbis", "mkv", "isomp4", "mp3", "id3v2", "id3v1", "ape"];
        for token in symphonia_block.split('"').skip(1).step_by(2) {
            if token == "0.6.1" {
                continue;
            }
            assert!(
                allowed.contains(&token),
                "nouvelle feature symphonia '{token}' dans Cargo.toml : verifier si playback_probe() doit l'enregistrer"
            );
        }
    }
}
