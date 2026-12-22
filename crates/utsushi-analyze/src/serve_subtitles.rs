//! Boucle du processus d'analyse de sous-titres (lots T.2b et ST.9) : poignée de main, ouverture (`Open` pour un fichier
//! SRT, ou `OpenSubtitles` du protocole v8), lecture **bornée**, choix du format par le **contenu**, puis :
//!
//! - **texte** (indice `Srt`, `Ass`, `WebVtt`, `Tx3g`, inconnu, ou `Open`) : les cues en lots (`SubtitleCues`) jusqu'à
//!   `last`, puis le fils a fini ;
//! - **image** (indice `Pgs`, ou `VobSub` sur piste conteneur) : un flux de fenêtres de temps. Chaque `SubtitleWindow` reçoit les images de son
//!   intervalle (en-tête, morceaux de 15 Kio) puis `SubtitleWindowDone` ; une fenêtre d'une époque supérieure abandonne
//!   le travail en cours. Le décodage se fait à la première fenêtre, donc sous l'échéance de 2 s du chien de garde du
//!   principal ; le fils ne se donne aucun délai de plus.
//!
//! **Piste intégrée en texte (v10, lot S-a)** : après la piste choisie, les autres pistes texte lues dans le même passage
//! suivent (`SubtitleNextTrack` puis ses lots), sous des plafonds d'ensemble, puis `SubtitleTracksDone`. Une autre piste
//! illisible ou trop grande est omise sans erreur : le principal la demandera à part.
//!
//! Comme `serve`, elle ne connaît ni tube ni poignée du système : l'ouverture est un paramètre. Une piste d'un conteneur
//! (`track_id` non nul) passe par un second paramètre qui lit ses blocs (ST.7 pour MKV, ST.8 pour MP4).
//!
//! Aucun chemin n'arrive ici, et aucun texte du fichier ne sort dans une erreur : un code (`ErrorCode`) seulement.

use std::collections::VecDeque;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};

use utsushi_ipc::limits::{
    MAX_OUTSTANDING_WINDOWS, MAX_SUBTITLE_SET_BYTES, MAX_SUBTITLE_SET_CUES, MAX_SUBTITLE_SET_SPANS,
};
use utsushi_ipc::{Codec, ErrorCode, IpcError, Kind, Message, Role, is_image_subtitle_codec, read_message};

use crate::demux::DemuxError as MkvDemuxError;
use crate::demux::mkv::{MkvDemuxer, MkvSubtitleTrack, SubtitleScan};
use crate::demux_mov::DemuxError as MovDemuxError;
use crate::seek_buffered::SeekBuffered;
use crate::serve::{ServeError, send};
use crate::subtitles::cue::Cue;
use crate::subtitles::dispatch::{
    SubtitleFormat, TrackBlock, TrackCues, TrackData, detect_format, parse_images, parse_text, track_cues,
};
use crate::subtitles::image::ImageCue;
use crate::subtitles::pgs::MAX_PGS_STREAM_BYTES;
use crate::subtitles::text::MAX_TEXT_BYTES;
use crate::subtitles::transport::{
    check_cue_limits, check_wire_limits, cue_messages, image_messages, select_window_images,
};

/// Messages du principal gardés en attente entre deux lectures du service.
const MAX_QUEUED_MESSAGES: usize = 16;

/// Ce qui arrive du principal : en bloc (lecture directe) ou par un fil de lecture (annulation en cours de fenêtre).
trait Incoming {
    /// Le message suivant, en attendant.
    fn next(&mut self) -> Result<Message, ServeError>;
    /// Un message déjà arrivé, sans attendre.
    fn poll(&mut self) -> Result<Option<Message>, ServeError>;
}

/// Lecture directe : jamais de message « déjà arrivé », donc aucune annulation en cours de fenêtre.
struct Direct<'a, I: Read>(&'a mut I);

impl<I: Read> Incoming for Direct<'_, I> {
    fn next(&mut self) -> Result<Message, ServeError> {
        read_message(&mut self.0).map_err(ServeError::Ipc)?.ok_or(ServeError::Disconnected)
    }

    fn poll(&mut self) -> Result<Option<Message>, ServeError> {
        Ok(None)
    }
}

/// Un fil lit les messages du principal et les remet dans un canal : le service peut ainsi voir, entre deux images,
/// qu'une fenêtre d'une époque supérieure est arrivée.
struct Threaded {
    messages: Receiver<Result<Message, ServeError>>,
}

impl Threaded {
    fn spawn(mut input: impl Read + Send + 'static) -> Result<Threaded, ServeError> {
        // File bornée : un principal qui inonde de messages bloque le fil de lecture, il ne fait pas grossir la mémoire.
        let (sender, messages) = sync_channel(MAX_QUEUED_MESSAGES);
        std::thread::Builder::new()
            .name("sous-titres-lecture".to_owned())
            .spawn(move || {
                loop {
                    let item = match read_message(&mut input) {
                        Ok(Some(message)) => Ok(message),
                        Ok(None) => Err(ServeError::Disconnected),
                        Err(error) => Err(ServeError::Ipc(error)),
                    };
                    let last = item.is_err();
                    if sender.send(item).is_err() || last {
                        break;
                    }
                }
            })
            .map_err(|_| ServeError::Disconnected)?;
        Ok(Threaded { messages })
    }
}

impl Incoming for Threaded {
    fn next(&mut self) -> Result<Message, ServeError> {
        self.messages.recv().unwrap_or(Err(ServeError::Disconnected))
    }

    fn poll(&mut self) -> Result<Option<Message>, ServeError> {
        match self.messages.try_recv() {
            // La fin du flux n'interrompt pas le travail en cours : `next` la rapportera une fois la file vidée.
            Ok(Err(ServeError::Disconnected)) => Ok(None),
            Ok(item) => item.map(Some),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => Ok(None),
        }
    }
}

/// Sert une session de sous-titres, sans lecteur de pistes de conteneur : un `track_id` non nul reçoit
/// `Error(UnsupportedSubtitle)`. Lecture directe : pas d'annulation en cours de fenêtre.
///
/// Seules les fautes de protocole du principal sont renvoyées en `Err` ; un fichier illisible, trop gros ou invalide
/// reçoit une réponse `Error`.
pub fn serve_subtitles<R: Read>(
    input: &mut impl Read,
    output: &mut impl Write,
    open: impl FnOnce(u64) -> io::Result<R>,
) -> Result<(), ServeError> {
    serve_subtitles_tracks(input, output, open, |_, _| Err::<TrackData, _>(ErrorCode::UnsupportedSubtitle))
}

/// Ce qu'un lecteur de conteneur rend : la piste choisie et, lues au même passage, d'autres pistes texte.
#[derive(Debug)]
pub struct TrackSet {
    pub primary: TrackData,
    /// (`track_id`, blocs) des autres pistes.
    pub others: Vec<(u32, TrackData)>,
}

impl From<TrackData> for TrackSet {
    fn from(primary: TrackData) -> Self {
        Self { primary, others: Vec::new() }
    }
}

/// Comme [`serve_subtitles`], avec un lecteur de pistes de conteneur : `tracks(fichier, track_id)` rend les blocs de la
/// piste choisie par le principal (un [`TrackData`], ou un [`TrackSet`] avec d'autres pistes).
pub fn serve_subtitles_tracks<R: Read, T: Into<TrackSet>>(
    input: &mut impl Read,
    output: &mut impl Write,
    open: impl FnOnce(u64) -> io::Result<R>,
    tracks: impl FnOnce(R, u32) -> Result<T, ErrorCode>,
) -> Result<(), ServeError> {
    serve_core(&mut Direct(input), output, open, tracks)
}

/// Comme [`serve_subtitles_tracks`], avec un fil de lecture : une fenêtre d'époque supérieure abandonne le travail en
/// cours. C'est la boucle du fils livré.
pub fn serve_subtitles_session<R: Read, T: Into<TrackSet>>(
    input: impl Read + Send + 'static,
    output: &mut impl Write,
    open: impl FnOnce(u64) -> io::Result<R>,
    tracks: impl FnOnce(R, u32) -> Result<T, ErrorCode>,
) -> Result<(), ServeError> {
    serve_core(&mut Threaded::spawn(input)?, output, open, tracks)
}

/// Signature EBML (Matroska / MKV).
const EBML_MAGIC: [u8; 4] = [0x1A, 0x45, 0xDF, 0xA3];

/// Lit les blocs d'une piste de sous-titres d'un conteneur MKV (`MkvDemuxer::read_subtitle_blocks`) ou MP4
/// (`demux_mov_text::read_text_samples`, par `track_ID` de `tkhd`) et les convertit en [`TrackData`].
///
/// Le conteneur est reconnu par ses premiers octets (jamais par l'extension). Les plafonds cumulés ST.9 restent
/// appliqués ensuite par `track_cues` ; une piste MKV compressée zlib (`UnsupportedEncoding`) ou un `track_id`
/// inconnu/forgé renvoie `ErrorCode::UnsupportedSubtitle`.
pub fn read_container_subtitle_track<R: Read + Seek>(reader: R, track_id: u32) -> Result<TrackData, ErrorCode> {
    read_container_subtitle_tracks(reader, track_id).map(|set| set.primary)
}

/// Comme [`read_container_subtitle_track`], avec les autres pistes texte d'un MKV lues dans le même passage (aucune pour
/// un MP4).
pub fn read_container_subtitle_tracks<R: Read + Seek>(mut reader: R, track_id: u32) -> Result<TrackSet, ErrorCode> {
    if track_id == 0 {
        return Err(ErrorCode::UnsupportedSubtitle);
    }
    let (head, filled) = read_magic(&mut reader)?;
    if head.get(..filled).is_some_and(|prefix| prefix.starts_with(&EBML_MAGIC)) {
        read_mkv_subtitle_tracks(reader, track_id)
    } else if filled >= 8 && head.get(4..8) == Some(b"ftyp") {
        read_mp4_subtitle_track(reader, track_id).map(TrackSet::from)
    } else {
        Err(ErrorCode::UnsupportedSubtitle)
    }
}

fn read_magic(reader: &mut (impl Read + Seek)) -> Result<([u8; 8], usize), ErrorCode> {
    reader.seek(SeekFrom::Start(0)).map_err(|_| ErrorCode::OpenFailed)?;
    let mut head = [0u8; 8];
    let mut filled = 0;
    while filled < head.len() {
        let Some(slot) = head.get_mut(filled..) else { break };
        match reader.read(slot) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(ErrorCode::OpenFailed),
        }
    }
    reader.seek(SeekFrom::Start(0)).map_err(|_| ErrorCode::OpenFailed)?;
    Ok((head, filled))
}

fn read_mkv_subtitle_tracks<R: Read + Seek>(reader: R, track_id: u32) -> Result<TrackSet, ErrorCode> {
    let reader = SeekBuffered::new(reader).map_err(|_| ErrorCode::OpenFailed)?;
    let mut demux = MkvDemuxer::open(reader).map_err(mkv_subtitle_error)?;
    let scans = demux.read_subtitle_blocks_with_others(u64::from(track_id)).map_err(mkv_subtitle_error)?;
    let mut tracks = scans.into_iter().filter_map(|(number, scan)| {
        let track = demux.subtitle_tracks().iter().find(|t| t.track_number == number)?;
        Some((u32::try_from(number).ok()?, track_data(track, scan)))
    });
    let (_, primary) = tracks.next().ok_or(ErrorCode::UnsupportedSubtitle)?;
    Ok(TrackSet { primary, others: tracks.collect() })
}

fn track_data(track: &MkvSubtitleTrack, scan: SubtitleScan) -> TrackData {
    let blocks = scan
        .blocks
        .into_iter()
        .filter_map(|block| {
            let start_ms = u64::try_from(block.start_us).ok()? / 1_000;
            let duration_ms = block.duration_us.and_then(|d| u64::try_from(d).ok()).map_or(0, |d| d / 1_000);
            Some(TrackBlock { start_ms, duration_ms, data: block.data })
        })
        .collect();
    // Tout dépassement de plafond a déjà retourné `DemuxError::LimitExceeded` -> `ErrorCode::SubtitleTooLarge` sans
    // envoyer de `TrackData`. `scan.partial` ne couvre plus qu'un fichier tronqué ou un bloc isolé abîmé : on conserve
    // les répliques valides déjà lues (la vidéo est coupée au même endroit). L'utilisateur n'est pas prévenu car le
    // protocole IPC v8 n'a pas de drapeau « partiel » (à prévoir dans un lot futur si besoin).
    TrackData { codec: track.codec, codec_private: track.codec_private.clone(), blocks }
}

fn read_mp4_subtitle_track<R: Read + Seek>(reader: R, track_id: u32) -> Result<TrackData, ErrorCode> {
    let samples = crate::demux_mov_text::read_text_samples(reader, track_id).map_err(mov_subtitle_error)?;
    let blocks = samples
        .into_iter()
        .filter_map(|sample| {
            let start_us = u64::try_from(sample.start_us).ok()?;
            let duration_us =
                sample.end_us.checked_sub(sample.start_us).and_then(|d| u64::try_from(d).ok()).unwrap_or(0);
            Some(TrackBlock { start_ms: start_us / 1_000, duration_ms: duration_us / 1_000, data: sample.data })
        })
        .collect();
    Ok(TrackData { codec: Codec::Tx3g, codec_private: Vec::new(), blocks })
}

fn mkv_subtitle_error(error: MkvDemuxError) -> ErrorCode {
    match error {
        MkvDemuxError::Io(_) | MkvDemuxError::Cancelled => ErrorCode::OpenFailed,
        MkvDemuxError::UnsupportedContainer
        | MkvDemuxError::UnsupportedCodec
        | MkvDemuxError::UnsupportedProfile
        | MkvDemuxError::UnsupportedEncoding
        | MkvDemuxError::UnsupportedLacing
        | MkvDemuxError::NoVideoTrack => ErrorCode::UnsupportedSubtitle,
        MkvDemuxError::NestingTooDeep
        | MkvDemuxError::TooManyTracks
        | MkvDemuxError::IndexTooLarge
        | MkvDemuxError::PacketTooLarge
        | MkvDemuxError::CodecPrivateTooLarge
        | MkvDemuxError::HeaderStripTooLarge
        | MkvDemuxError::LimitExceeded => ErrorCode::LimitExceeded,
        MkvDemuxError::Truncated
        | MkvDemuxError::MalformedData
        | MkvDemuxError::InvalidDimensions
        | MkvDemuxError::InvalidTimestamp => ErrorCode::CorruptMedia,
    }
}

fn mov_subtitle_error(error: MovDemuxError) -> ErrorCode {
    match error {
        MovDemuxError::Io(_) => ErrorCode::OpenFailed,
        MovDemuxError::NotIsoBmff
        | MovDemuxError::FragmentedMov
        | MovDemuxError::UnsupportedEditList
        | MovDemuxError::UnsupportedCodec
        | MovDemuxError::UnsupportedSampleDescription => ErrorCode::UnsupportedSubtitle,
        MovDemuxError::TooManyBoxes
        | MovDemuxError::NestingTooDeep
        | MovDemuxError::MoovTooLarge
        | MovDemuxError::StblTooLarge
        | MovDemuxError::IndexTooLarge
        | MovDemuxError::CodecPrivateTooLarge
        | MovDemuxError::PacketTooLarge
        | MovDemuxError::TooManyTracks
        | MovDemuxError::DimensionOutOfRange
        | MovDemuxError::TimestampOutOfRange => ErrorCode::LimitExceeded,
        MovDemuxError::Truncated
        | MovDemuxError::InvalidBoxSize
        | MovDemuxError::BoxOverflow
        | MovDemuxError::BoxTooShort
        | MovDemuxError::DuplicateBox
        | MovDemuxError::MissingMoov
        | MovDemuxError::MissingVideoTrack
        | MovDemuxError::MissingCodecPrivate
        | MovDemuxError::IncompleteSampleTable
        | MovDemuxError::ZeroTimescale
        | MovDemuxError::InvalidDimensions
        | MovDemuxError::SampleOutOfBounds => ErrorCode::CorruptMedia,
    }
}

/// Ce que le principal a demandé en ouvrant.
struct Request {
    epoch: u32,
    file_handle: u64,
    track_id: u32,
    hint: Codec,
    /// Ouverture par l'ancien `Open` (T.2b) : le principal d'aujourd'hui ne connaît que `CorruptMedia` pour un fichier
    /// qui n'est pas du texte reconnu ; `OpenSubtitles` reçoit le code précis `UnsupportedSubtitle`.
    legacy: bool,
}

fn serve_core<R: Read, T: Into<TrackSet>>(
    input: &mut impl Incoming,
    output: &mut impl Write,
    open: impl FnOnce(u64) -> io::Result<R>,
    tracks: impl FnOnce(R, u32) -> Result<T, ErrorCode>,
) -> Result<(), ServeError> {
    let request = hello_and_open(input, output)?;
    let images = is_image_subtitle_codec(request.hint);
    // PGS est lu en fichier `.sup` et en piste conteneur ; VobSub uniquement sur piste conteneur
    // (une paire externe `.idx` + `.sub` n'est pas portée par un seul `file_handle`).
    if images && request.hint != Codec::Pgs && !(request.hint == Codec::VobSub && request.track_id != 0) {
        return fail(output, ErrorCode::UnsupportedSubtitle);
    }
    let reader = match open(request.file_handle) {
        Ok(reader) => reader,
        Err(_) => return fail(output, ErrorCode::OpenFailed),
    };
    let source = if request.track_id == 0 { Source::File(reader) } else { Source::Track(reader, request.track_id) };
    if images {
        return serve_windows(input, output, request.epoch, source, tracks);
    }
    let prepared = text_cues(source, tracks).and_then(|(cues, others)| Ok((wire_messages(&cues)?, others)));
    match prepared {
        Ok((messages, others)) => {
            let sent_total = wire_totals(&messages);
            for message in messages {
                send(output, &message)?;
            }
            if request.track_id != 0 {
                send_other_tracks(output, others, sent_total)?;
            }
            Ok(())
        }
        Err(code) => fail(output, report_code(code, request.legacy)),
    }
}

fn wire_messages(cues: &[Cue]) -> Result<Vec<Message>, ErrorCode> {
    check_cue_limits(cues)?;
    let messages = cue_messages(cues);
    check_wire_limits(&messages)?;
    Ok(messages)
}

/// (cues, octets de texte, fragments) d'une suite de lots.
fn wire_totals(messages: &[Message]) -> [usize; 3] {
    let mut totals = [0; 3];
    for message in messages {
        let Message::SubtitleCues { cues, .. } = message else { continue };
        totals[0] += cues.len();
        for span in cues.iter().flat_map(|cue| &cue.lines).flat_map(|line| &line.spans) {
            totals[1] += span.text.len();
            totals[2] += 1;
        }
    }
    totals
}

/// Les autres pistes, converties et libérées une à une (une seule en mémoire sous sa forme analysée), tant que les
/// plafonds d'ensemble le permettent. Une piste illisible est omise : la demander à part dira pourquoi.
fn send_other_tracks(
    output: &mut impl Write,
    others: Vec<(u32, TrackData)>,
    mut total: [usize; 3],
) -> Result<(), ServeError> {
    let caps = [MAX_SUBTITLE_SET_CUES, MAX_SUBTITLE_SET_BYTES, MAX_SUBTITLE_SET_SPANS];
    for (track_id, data) in others {
        let Ok(TrackCues::Text(cues)) = track_cues(&data) else { continue };
        drop(data);
        let Ok(messages) = wire_messages(&cues) else { continue };
        let added = wire_totals(&messages);
        let next = [total[0] + added[0], total[1] + added[1], total[2] + added[2]];
        if next.iter().zip(caps).any(|(value, cap)| *value > cap) {
            continue;
        }
        total = next;
        send(output, &Message::SubtitleNextTrack { track_id })?;
        for message in messages {
            send(output, &message)?;
        }
    }
    send(output, &Message::SubtitleTracksDone)
}

/// Le code d'erreur annoncé au principal. L'ancien `Open` (T.2b) ne connaît que `CorruptMedia` et `LimitExceeded` ;
/// `OpenSubtitles` reçoit les codes précis de la v8 : `UnsupportedSubtitle` et `SubtitleTooLarge`.
fn report_code(code: ErrorCode, legacy: bool) -> ErrorCode {
    match code {
        ErrorCode::UnsupportedSubtitle if legacy => ErrorCode::CorruptMedia,
        ErrorCode::LimitExceeded if !legacy => ErrorCode::SubtitleTooLarge,
        other => other,
    }
}

fn fail(output: &mut impl Write, code: ErrorCode) -> Result<(), ServeError> {
    send(output, &Message::Error { code })
}

/// Poignée de main puis ouverture : `Open` (SRT, T.2b) ou `OpenSubtitles` (v8). Le fichier n'est jamais atteint par un
/// chemin : seule la valeur de poignée est rendue.
fn hello_and_open(input: &mut impl Incoming, output: &mut impl Write) -> Result<Request, ServeError> {
    match input.next() {
        Ok(Message::Hello { role: Role::Main }) => {}
        Ok(other) => return Err(ServeError::Unexpected(other.kind())),
        Err(error @ ServeError::Ipc(IpcError::UnsupportedVersion(_))) => {
            // Annonce notre propre Hello pour qu'un principal d'une version future diagnostique l'incompatibilité.
            let _ = send(output, &Message::Hello { role: Role::Analyze });
            return Err(error);
        }
        Err(error) => return Err(error),
    }
    send(output, &Message::Hello { role: Role::Analyze })?;
    match input.next()? {
        Message::Open { epoch, file_handle, .. } => {
            Ok(Request { epoch, file_handle, track_id: 0, hint: Codec::Unknown, legacy: true })
        }
        Message::OpenSubtitles { epoch, file_handle, track_id, format_hint, .. } => {
            Ok(Request { epoch, file_handle, track_id, hint: format_hint, legacy: false })
        }
        other => Err(ServeError::Unexpected(other.kind())),
    }
}

/// D'où viennent les sous-titres : le fichier ouvert, ou une de ses pistes.
enum Source<R> {
    File(R),
    Track(R, u32),
}

/// Lit au plus `max` octets, plus un pour savoir que la source est trop longue (même sans fin).
fn read_bounded(reader: impl Read, max: usize) -> Result<Vec<u8>, ErrorCode> {
    let mut bytes = Vec::new();
    reader.take(max as u64 + 1).read_to_end(&mut bytes).map_err(|_| ErrorCode::OpenFailed)?;
    if bytes.len() > max {
        return Err(ErrorCode::LimitExceeded);
    }
    Ok(bytes)
}

/// Les cues de la piste d'une session texte : le contenu décide du format, et il doit être du texte. Avec elles, les
/// autres pistes du conteneur encore à convertir.
type TextCues = (Vec<Cue>, Vec<(u32, TrackData)>);

fn text_cues<R: Read, T: Into<TrackSet>>(
    source: Source<R>,
    tracks: impl FnOnce(R, u32) -> Result<T, ErrorCode>,
) -> Result<TextCues, ErrorCode> {
    match source {
        Source::File(reader) => {
            let bytes = read_bounded(reader, MAX_TEXT_BYTES)?;
            match detect_format(&bytes) {
                Some(format) if !format.is_image() => Ok((parse_text(format, &bytes)?, Vec::new())),
                _ => Err(ErrorCode::UnsupportedSubtitle),
            }
        }
        Source::Track(reader, track_id) => {
            let set = tracks(reader, track_id)?.into();
            match track_cues(&set.primary)? {
                TrackCues::Text(cues) => Ok((cues, set.others)),
                TrackCues::Images(_) => Err(ErrorCode::UnsupportedSubtitle),
            }
        }
    }
}

/// Les cues d'une session image : un flux `.sup` (le contenu doit être PGS) ou une piste image (PGS, VobSub MKV).
fn image_cues<R: Read, T: Into<TrackSet>>(
    source: Source<R>,
    tracks: impl FnOnce(R, u32) -> Result<T, ErrorCode>,
) -> Result<Vec<ImageCue>, ErrorCode> {
    match source {
        Source::File(reader) => {
            let bytes = read_bounded(reader, MAX_PGS_STREAM_BYTES)?;
            match detect_format(&bytes) {
                Some(SubtitleFormat::Pgs) => parse_images(&bytes),
                _ => Err(ErrorCode::UnsupportedSubtitle),
            }
        }
        Source::Track(reader, track_id) => match track_cues(&tracks(reader, track_id)?.into().primary)? {
            TrackCues::Images(cues) => Ok(cues),
            TrackCues::Text(_) => Err(ErrorCode::UnsupportedSubtitle),
        },
    }
}

/// Une fenêtre demandée : époque, début et fin en millisecondes.
type Window = (u32, i64, i64);

/// L'état d'une session image : l'époque courante et les fenêtres en attente.
struct Windows {
    epoch: u32,
    queue: VecDeque<Window>,
}

impl Windows {
    /// Lit ce qui est déjà arrivé et dit si une fenêtre d'une époque supérieure à `window_epoch` a pris la place.
    fn takes_over(&mut self, input: &mut impl Incoming, window_epoch: u32) -> Result<bool, ServeError> {
        while let Some(message) = input.poll()? {
            self.accept(message)?;
        }
        Ok(self.epoch != window_epoch)
    }

    /// Prend en compte un message du principal : seule une fenêtre est permise, d'une époque qui ne recule jamais ; une
    /// époque supérieure abandonne les fenêtres en attente.
    fn accept(&mut self, message: Message) -> Result<(), ServeError> {
        let Message::SubtitleWindow { epoch, from_ms, to_ms } = message else {
            return Err(ServeError::Unexpected(message.kind()));
        };
        if epoch < self.epoch {
            return Err(ServeError::Unexpected(Kind::SubtitleWindow));
        }
        if epoch > self.epoch {
            self.epoch = epoch;
            self.queue.clear();
        } else if self.queue.len() >= MAX_OUTSTANDING_WINDOWS {
            return Err(ServeError::Unexpected(Kind::SubtitleWindow));
        }
        self.queue.push_back((epoch, from_ms, to_ms));
        Ok(())
    }
}

fn serve_windows<R: Read, T: Into<TrackSet>>(
    input: &mut impl Incoming,
    output: &mut impl Write,
    epoch: u32,
    source: Source<R>,
    tracks: impl FnOnce(R, u32) -> Result<T, ErrorCode>,
) -> Result<(), ServeError> {
    let mut state = Windows { epoch, queue: VecDeque::new() };
    // Le décodage attend la première fenêtre : la lecture et l'analyse se font sous son échéance.
    let mut pending = Some((source, tracks));
    let mut cues: Option<Vec<ImageCue>> = None;
    loop {
        let Some((window_epoch, from_ms, to_ms)) = state.queue.pop_front() else {
            match input.next() {
                Ok(message) => state.accept(message)?,
                Err(ServeError::Disconnected) => return Ok(()),
                Err(error) => return Err(error),
            }
            continue;
        };
        if cues.is_none()
            && let Some((source, tracks)) = pending.take()
        {
            match image_cues(source, tracks) {
                Ok(decoded) => cues = Some(decoded),
                Err(code) => return fail(output, report_code(code, false)),
            }
        }
        let decoded = cues.as_deref().unwrap_or_default();
        let mut abandoned = false;
        'images: for image in select_window_images(decoded, from_ms, to_ms) {
            for message in image_messages(window_epoch, &image) {
                // Une fenêtre d'une époque supérieure arrivée entre deux messages abandonne celle-ci, même au milieu
                // d'une image : le principal compte chaque message périmé (64 au plus avant `StaleFlood`), une image de
                // 1080p en a jusqu'à 274.
                if state.takes_over(input, window_epoch)? {
                    abandoned = true;
                    break 'images;
                }
                send(output, &message)?;
            }
        }
        if !abandoned && !state.takes_over(input, window_epoch)? {
            send(output, &Message::SubtitleWindowDone { epoch: window_epoch, from_ms })?;
        }
    }
}
