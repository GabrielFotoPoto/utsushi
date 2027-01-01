//! Automate d'états de la session entre le principal et un fils (analyse ou décodage).
//!
//! Il est tenu par le principal, qui y fait passer chaque message qu'il envoie ([`Session::send`]) et
//! chaque message qu'il reçoit ([`Session::receive`]). Un message valide mais hors séquence est refusé ;
//! après un refus à la réception, la session est fermée et l'appelant arrête le fils (C15).
//!
//! Déroulement d'un décodeur : `Hello` (principal), `Hello` (fils), `Open`, `PoolInit`, puis des
//! `FrameReady` et des `FrameRelease`, `Eos`. Un seek est un `Seek` d'époque supérieure : les emplacements
//! sont rendus et les messages de l'ancienne époque encore en route sont jetés ([`Verdict::Stale`]). Un
//! analyseur : `Hello`, `Hello`, `Open`, `Probe`.

use crate::error::IpcError;
use std::collections::VecDeque;

use crate::limits::{
    MAX_AUDIO_PENDING_BLOCKS, MAX_IMAGE_CHUNK, MAX_LIVE_IMAGES, MAX_OUTSTANDING_WINDOWS, MAX_POOL_SLOTS,
    MAX_STALE_MESSAGES, MAX_SUBTITLE_BATCHES, MAX_SUBTITLE_BYTES, MAX_SUBTITLE_CUES, MAX_SUBTITLE_EXTRA_TRACKS,
    MAX_SUBTITLE_SET_BYTES, MAX_SUBTITLE_SET_CUES, MAX_SUBTITLE_SET_SPANS, MAX_SUBTITLE_SPANS, MAX_WINDOW_IMAGE_BYTES,
    MAX_WINDOW_IMAGES,
};
use crate::message::{Kind, Message, Role, SubtitleCue, SubtitleImageHeader, is_image_subtitle_codec};

/// Le fils que la session surveille.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Peer {
    Analyze,
    Decode,
    Audio,
    /// Mesure de volume EBU R128 dans un second processus son confiné (#7) : `MeasureAudio`, puis `AudioLoudness`.
    AudioMeasure,
    /// Analyse d'un fichier de sous-titres (lot T.2a) : `Open`, puis des lots de cues jusqu'à `last`.
    Subtitles,
}

impl Peer {
    fn role(self) -> Role {
        match self {
            Peer::Analyze | Peer::Subtitles => Role::Analyze,
            Peer::Decode => Role::Decode,
            Peer::Audio | Peer::AudioMeasure => Role::Audio,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Le principal n'a pas encore envoyé sa poignée de main.
    AwaitMainHello,
    AwaitPeerHello,
    /// Poignées de main échangées, aucun `Open` envoyé.
    Idle,
    /// Analyse : `Open` envoyé, la sonde est attendue.
    AwaitProbe,
    /// Analyse de sous-titres : `Open` envoyé, des lots de cues sont attendus jusqu'à `last`.
    AwaitCues,
    /// Piste intégrée (v10) : ses cues sont reçues, une autre piste ou `SubtitleTracksDone` est attendu.
    AwaitNextTrack,
    /// Sous-titres en images (v8) : `OpenSubtitles` avec un indice image envoyé ; le principal demande des fenêtres de temps
    /// et le fils répond des images à palette par morceaux, jusqu'à la fermeture de la session.
    SubtitleImages,
    /// Analyse : sonde reçue (ou dernier lot de cues), session terminée.
    Done,
    /// Décodage : `Open` envoyé, le pool est attendu.
    AwaitPoolInit,
    /// Décodage audio : `Open` envoyé, l'annonce du tampon circulaire PCM est attendue.
    AwaitAudioRingInit,
    /// Mesure de volume : `MeasureAudio` envoyé, la mesure `AudioLoudness` est attendue.
    AwaitAudioLoudness,
    Streaming,
    /// Décodage : `Eos` reçu pour l'époque courante (le principal peut encore rendre des emplacements).
    EndOfStream,
    /// Erreur du fils ou violation : plus aucun message ne passe.
    Closed,
}

/// Sort d'un message reçu et accepté.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// À traiter.
    Deliver,
    /// Message d'une époque antérieure (déjà en route au moment d'un seek) : à jeter sans effet.
    Stale,
}

#[derive(Debug, Clone)]
pub struct Session {
    peer: Peer,
    state: State,
    epoch: Option<u32>,
    pool_len: usize,
    /// Pour chaque emplacement tenu par le principal : la fence de l'image annoncée.
    held: [Option<u64>; MAX_POOL_SLOTS],
    last_fence: u64,
    stale: u32,
    audio_ring_bytes: u32,
    audio_channels: u8,
    /// Sélection de piste envoyée et pas encore répondue : (époque, identifiant). Un saut ne l'efface pas : le fils
    /// honnête répond sous l'époque de la sélection avant de passer à la suivante.
    audio_select_pending: Option<(u32, u32)>,
    /// Blocs PCM annoncés `(offset_bytes, frames)` en attente de `AudioBlockRelease` (borné à `MAX_AUDIO_PENDING_BLOCKS`).
    /// Blocs audio en attente de libération : (décalage, trames, canaux du format en vigueur à leur arrivée).
    audio_pending: Vec<(u32, u32, u8)>,
    /// Cues de sous-titres reçues dans la session (borné à `MAX_SUBTITLE_CUES`).
    cue_total: usize,
    batch_total: usize,
    byte_total: usize,
    span_total: usize,
    /// Piste intégrée demandée (0 : fichier externe) et autres pistes déjà annoncées (v10).
    primary_track: u32,
    extra_tracks: Vec<u32>,
    /// Totaux de toutes les pistes de la session : cues, octets, fragments.
    set_totals: [usize; 3],
    /// Fenêtres d'images demandées et pas encore terminées : (époque, début, fin), dans l'ordre d'envoi.
    windows: VecDeque<(u32, i64, i64)>,
    /// Image en cours de réception : en-tête, octets déjà reçus, prochain numéro de morceau.
    image_in_progress: Option<(SubtitleImageHeader, u32, u16)>,
    /// Images et octets de la fenêtre en cours, et fins des images encore affichées (plafond d'images vivantes).
    window_images: usize,
    window_bytes: usize,
    live_ends: Vec<i64>,
    /// Début de la dernière image de la fenêtre : les débuts ne reculent pas (sinon le plafond des images vivantes se contourne).
    last_image_start: i64,
}

impl Session {
    pub fn new(peer: Peer) -> Session {
        Session {
            peer,
            state: State::AwaitMainHello,
            epoch: None,
            pool_len: 0,
            held: [None; MAX_POOL_SLOTS],
            last_fence: 0,
            stale: 0,
            audio_ring_bytes: 0,
            audio_channels: 0,
            audio_select_pending: None,
            audio_pending: Vec::new(),
            primary_track: 0,
            extra_tracks: Vec::new(),
            set_totals: [0; 3],
            cue_total: 0,
            batch_total: 0,
            byte_total: 0,
            span_total: 0,
            windows: VecDeque::new(),
            image_in_progress: None,
            window_images: 0,
            window_bytes: 0,
            live_ends: Vec::new(),
            last_image_start: i64::MIN,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// Époque du dernier `Open` accepté.
    pub fn epoch(&self) -> Option<u32> {
        self.epoch
    }

    pub fn pool_len(&self) -> usize {
        self.pool_len
    }

    /// Nombre d'emplacements que le principal tient (images reçues et pas encore rendues).
    pub fn held_count(&self) -> usize {
        self.held.iter().flatten().count()
    }

    /// Le fils auquel cette session parle.
    pub fn peer(&self) -> Peer {
        self.peer
    }

    /// Nombre de blocs PCM audio actuellement en attente de `AudioBlockRelease`.
    pub fn audio_pending_count(&self) -> usize {
        self.audio_pending.len()
    }

    /// Ferme la session. À appeler quand `read_message` échoue (longueur, étiquette, troncature, rupture
    /// du tube) : toute erreur de décodage arrête le fils (C15), comme un refus de `receive`.
    pub fn close(&mut self) {
        self.state = State::Closed;
    }

    /// Message du principal vers le fils. Un refus ne change rien et le message ne doit pas être émis.
    pub fn send(&mut self, msg: &Message) -> Result<(), IpcError> {
        if self.state == State::Closed {
            return Err(IpcError::SessionClosed);
        }
        msg.validate()?;
        match msg {
            Message::Hello { role: Role::Main } if self.state == State::AwaitMainHello => {
                self.state = State::AwaitPeerHello;
                Ok(())
            }
            Message::Open { epoch, .. } if self.peer != Peer::AudioMeasure => self.send_open(*epoch),
            Message::Open { .. } => Err(self.out_of_sequence(msg)),
            Message::OpenAudio { epoch, .. } if self.peer == Peer::Audio => self.send_open(*epoch),
            Message::OpenAudio { .. } => Err(self.out_of_sequence(msg)),
            Message::MeasureAudio { epoch, .. } if self.peer == Peer::AudioMeasure && self.state == State::Idle => {
                self.epoch = Some(*epoch);
                self.state = State::AwaitAudioLoudness;
                Ok(())
            }
            Message::MeasureAudio { .. } => Err(self.out_of_sequence(msg)),
            Message::OpenSubtitles { epoch, format_hint, track_id, .. } if self.peer == Peer::Subtitles => {
                self.send_open_subtitles(*epoch, is_image_subtitle_codec(*format_hint))?;
                self.primary_track = *track_id;
                Ok(())
            }
            Message::OpenSubtitles { .. } => Err(self.out_of_sequence(msg)),
            Message::SubtitleWindow { epoch, from_ms, to_ms }
                if self.peer == Peer::Subtitles && self.state == State::SubtitleImages =>
            {
                self.send_window(*epoch, *from_ms, *to_ms)
            }
            Message::SubtitleWindow { .. } => Err(self.out_of_sequence(msg)),
            Message::Seek { epoch, .. } => self.send_seek(*epoch),
            Message::Step { epoch } if self.peer == Peer::Decode => self.send_in_epoch(msg, *epoch),
            Message::Step { .. } => Err(self.out_of_sequence(msg)),
            Message::Stats { epoch } | Message::Rate { epoch, .. } => self.send_in_epoch(msg, *epoch),
            Message::SelectAudioTrack { epoch, track_id } if self.peer == Peer::Audio => {
                self.send_in_epoch(msg, *epoch)?;
                if self.audio_select_pending.is_some() {
                    return Err(self.out_of_sequence(msg));
                }
                self.audio_select_pending = Some((*epoch, *track_id));
                Ok(())
            }
            Message::SelectAudioTrack { .. } => Err(self.out_of_sequence(msg)),
            Message::AudioBlockRelease { epoch, offset_bytes, frames } if self.peer == Peer::Audio => {
                self.send_audio_release(*epoch, *offset_bytes, *frames)
            }
            Message::AudioBlockRelease { .. } => Err(self.out_of_sequence(msg)),
            Message::FrameRelease { epoch, slot, fence_val } if self.peer == Peer::Decode => {
                self.send_release(*epoch, *slot, *fence_val)
            }
            Message::FrameRelease { .. } => Err(self.out_of_sequence(msg)),
            Message::Hello { role: Role::Main } => Err(self.out_of_sequence(msg)),
            Message::Hello { .. }
            | Message::Probe(_)
            | Message::PoolInit(_)
            | Message::FrameReady { .. }
            | Message::Eos { .. }
            | Message::Error { .. }
            | Message::StatsReply { .. }
            | Message::AudioRingInit(_)
            | Message::AudioTrackReply { .. }
            | Message::AudioBlockReady { .. }
            | Message::SubtitleCues { .. }
            | Message::SubtitleImage(_)
            | Message::SubtitleImageData { .. }
            | Message::SubtitleWindowDone { .. }
            | Message::SubtitleNextTrack { .. }
            | Message::SubtitleTracksDone
            | Message::AudioLoudness { .. } => Err(IpcError::WrongDirection(msg.kind())),
        }
    }

    /// Message du fils vers le principal. Une erreur ferme la session : l'appelant arrête le fils.
    pub fn receive(&mut self, msg: &Message) -> Result<Verdict, IpcError> {
        if self.state == State::Closed {
            return Err(IpcError::SessionClosed);
        }
        let result = msg.validate().and_then(|()| self.receive_checked(msg));
        if result.is_err() {
            self.state = State::Closed;
        }
        result
    }

    fn receive_checked(&mut self, msg: &Message) -> Result<Verdict, IpcError> {
        match msg {
            Message::Error { .. } => {
                self.state = State::Closed;
                Ok(Verdict::Deliver)
            }
            Message::Hello { role } if self.state == State::AwaitPeerHello => {
                if *role != self.peer.role() {
                    return Err(IpcError::RoleMismatch);
                }
                self.state = State::Idle;
                Ok(Verdict::Deliver)
            }
            Message::Probe(_) if self.peer == Peer::Analyze && self.state == State::AwaitProbe => {
                self.state = State::Done;
                Ok(Verdict::Deliver)
            }
            Message::SubtitleCues { last, cues } if self.peer == Peer::Subtitles && self.state == State::AwaitCues => {
                self.accept_cues(cues)?;
                if *last {
                    self.state = if self.primary_track == 0 { State::Done } else { State::AwaitNextTrack };
                }
                Ok(Verdict::Deliver)
            }
            Message::SubtitleNextTrack { track_id }
                if self.peer == Peer::Subtitles && self.state == State::AwaitNextTrack =>
            {
                self.accept_next_track(*track_id)?;
                Ok(Verdict::Deliver)
            }
            Message::SubtitleTracksDone if self.peer == Peer::Subtitles && self.state == State::AwaitNextTrack => {
                self.state = State::Done;
                Ok(Verdict::Deliver)
            }
            Message::SubtitleImage(header) if self.peer == Peer::Subtitles && self.state == State::SubtitleImages => {
                self.receive_image_header(header)
            }
            Message::SubtitleImageData { epoch, index, bytes }
                if self.peer == Peer::Subtitles && self.state == State::SubtitleImages =>
            {
                self.receive_image_chunk(*epoch, *index, bytes.len())
            }
            Message::SubtitleWindowDone { epoch, from_ms }
                if self.peer == Peer::Subtitles && self.state == State::SubtitleImages =>
            {
                self.receive_window_done(*epoch, *from_ms)
            }
            Message::PoolInit(pool) if self.peer == Peer::Decode && self.state == State::AwaitPoolInit => {
                let current = self.epoch.unwrap_or_default();
                if pool.epoch != current {
                    return Err(IpcError::EpochMismatch { expected: current, got: pool.epoch });
                }
                self.pool_len = pool.handles.len();
                self.state = State::Streaming;
                Ok(Verdict::Deliver)
            }
            Message::AudioRingInit(ring) if self.peer == Peer::Audio && self.state == State::AwaitAudioRingInit => {
                let current = self.epoch.unwrap_or_default();
                if ring.epoch != current {
                    return Err(IpcError::EpochMismatch { expected: current, got: ring.epoch });
                }
                self.audio_ring_bytes = ring.capacity_bytes;
                self.audio_channels = ring.channels;
                self.state = State::Streaming;
                Ok(Verdict::Deliver)
            }
            Message::AudioLoudness { epoch, .. }
                if self.peer == Peer::AudioMeasure && self.state == State::AwaitAudioLoudness =>
            {
                let current = self.epoch.unwrap_or_default();
                if *epoch != current {
                    return Err(IpcError::EpochMismatch { expected: current, got: *epoch });
                }
                self.state = State::Done;
                Ok(Verdict::Deliver)
            }
            Message::FrameReady { epoch, slot, fence_val, .. } if self.peer == Peer::Decode && self.is_streaming() => {
                if self.is_stale(*epoch)? {
                    return self.count_stale();
                }
                self.accept_frame(*slot, *fence_val)
            }
            Message::AudioBlockReady { epoch, offset_bytes, frames, .. }
                if self.peer == Peer::Audio && self.is_streaming() =>
            {
                // Un fils honnête répond à la sélection avant de passer à une époque plus récente.
                if self.audio_select_pending.is_some_and(|(pending_epoch, _)| *epoch > pending_epoch) {
                    return Err(self.out_of_sequence(msg));
                }
                if self.is_stale(*epoch)? {
                    return self.count_stale();
                }
                self.accept_audio_block(*offset_bytes, *frames)
            }
            Message::AudioTrackReply { epoch, track_id, code, channels, .. }
                if self.peer == Peer::Audio && self.is_streaming() =>
            {
                // Seule la réponse exacte à la sélection envoyée est livrée, une seule fois ; elle peut venir d'avant un
                // saut (le fils répond sous l'époque où il a reçu la sélection, et le format du tampon a changé quand
                // même). Toute autre réponse (non sollicitée, doublon, autre piste ou époque) ferme la session.
                let current = self.epoch.unwrap_or_default();
                if *epoch > current {
                    return Err(IpcError::EpochFromFuture { current, got: *epoch });
                }
                if self.audio_select_pending != Some((*epoch, *track_id)) {
                    return Err(self.out_of_sequence(msg));
                }
                self.audio_select_pending = None;
                // Une bascule réussie change le format des blocs suivants : les bornes se calculent avec les
                // nouveaux canaux ; les blocs déjà en vol gardent les leurs (voir `audio_pending`).
                if code.is_none() {
                    self.audio_channels = *channels;
                }
                Ok(Verdict::Deliver)
            }
            Message::Eos { epoch } if self.is_streaming() => {
                if self.audio_select_pending.is_some_and(|(pending_epoch, _)| *epoch > pending_epoch) {
                    return Err(self.out_of_sequence(msg));
                }
                if self.is_stale(*epoch)? {
                    return self.count_stale();
                }
                if self.state == State::EndOfStream {
                    return Err(self.out_of_sequence(msg));
                }
                self.state = State::EndOfStream;
                Ok(Verdict::Deliver)
            }
            Message::StatsReply { epoch, .. } if self.is_streaming() => {
                if self.is_stale(*epoch)? {
                    return self.count_stale();
                }
                Ok(Verdict::Deliver)
            }
            Message::Open { .. }
            | Message::OpenAudio { .. }
            | Message::MeasureAudio { .. }
            | Message::OpenSubtitles { .. }
            | Message::SubtitleWindow { .. }
            | Message::FrameRelease { .. }
            | Message::Seek { .. }
            | Message::Step { .. }
            | Message::Rate { .. }
            | Message::Stats { .. }
            | Message::SelectAudioTrack { .. }
            | Message::AudioBlockRelease { .. } => Err(IpcError::WrongDirection(msg.kind())),
            _ => Err(self.out_of_sequence(msg)),
        }
    }

    /// Ouverture d'une session de sous-titres (v8) : un indice image ouvre un flux de fenêtres, le reste attend des cues.
    fn send_open_subtitles(&mut self, epoch: u32, images: bool) -> Result<(), IpcError> {
        match self.state {
            State::Idle => {
                self.epoch = Some(epoch);
                self.state = if images { State::SubtitleImages } else { State::AwaitCues };
                Ok(())
            }
            state => Err(IpcError::OutOfSequence { message: Kind::OpenSubtitles, state }),
        }
    }

    /// Une fenêtre d'images : de l'époque courante (au plus deux en attente) ou d'une époque supérieure (saut : les
    /// fenêtres en cours sont abandonnées, leurs images encore en route seront jetées comme périmées).
    fn send_window(&mut self, epoch: u32, from_ms: i64, to_ms: i64) -> Result<(), IpcError> {
        let current = self.epoch.unwrap_or_default();
        if epoch < current {
            return Err(IpcError::EpochNotIncreasing { current, got: epoch });
        }
        if epoch > current {
            self.epoch = Some(epoch);
            self.windows.clear();
            self.image_in_progress = None;
            self.window_images = 0;
            self.window_bytes = 0;
            self.live_ends.clear();
            self.last_image_start = i64::MIN;
            // Un saut repart à zéro : le compte des messages périmés ne cumule pas les sauts d'un fils honnête.
            self.stale = 0;
        } else if self.windows.len() >= MAX_OUTSTANDING_WINDOWS {
            return Err(IpcError::OutOfSequence { message: Kind::SubtitleWindow, state: self.state });
        }
        self.windows.push_back((epoch, from_ms, to_ms));
        Ok(())
    }

    /// Époque d'un message d'image : périmée (jetée, comptée), future (refusée) ou courante.
    fn image_epoch(&mut self, epoch: u32) -> Result<Option<Verdict>, IpcError> {
        if self.is_stale(epoch)? {
            return self.count_stale().map(Some);
        }
        Ok(None)
    }

    fn receive_image_header(&mut self, header: &SubtitleImageHeader) -> Result<Verdict, IpcError> {
        if let Some(verdict) = self.image_epoch(header.epoch)? {
            return Ok(verdict);
        }
        let kind = Kind::SubtitleImage;
        let Some(&(_, from_ms, to_ms)) = self.windows.front() else {
            return Err(IpcError::OutOfSequence { message: kind, state: self.state });
        };
        if self.image_in_progress.is_some() {
            return Err(IpcError::OutOfSequence { message: kind, state: self.state });
        }
        // L'image doit s'afficher dans la fenêtre demandée.
        if header.end_ms <= from_ms || header.start_ms >= to_ms {
            return Err(IpcError::InvalidField("image_window"));
        }
        self.window_images += 1;
        self.window_bytes += header.data_len as usize;
        if self.window_images > MAX_WINDOW_IMAGES || self.window_bytes > MAX_WINDOW_IMAGE_BYTES {
            return Err(IpcError::InvalidField("window_images"));
        }
        if header.start_ms < self.last_image_start {
            return Err(IpcError::InvalidField("image_order"));
        }
        self.last_image_start = header.start_ms;
        self.live_ends.retain(|end| *end > header.start_ms);
        if self.live_ends.len() >= MAX_LIVE_IMAGES {
            return Err(IpcError::InvalidField("live_images"));
        }
        self.image_in_progress = Some((header.clone(), 0, 0));
        Ok(Verdict::Deliver)
    }

    fn receive_image_chunk(&mut self, epoch: u32, index: u16, len: usize) -> Result<Verdict, IpcError> {
        if let Some(verdict) = self.image_epoch(epoch)? {
            return Ok(verdict);
        }
        let Some((header, received, next_index)) = self.image_in_progress.as_mut() else {
            return Err(IpcError::OutOfSequence { message: Kind::SubtitleImageData, state: self.state });
        };
        if index != *next_index {
            return Err(IpcError::InvalidField("image_chunk_index"));
        }
        let total = received.saturating_add(u32::try_from(len).unwrap_or(u32::MAX));
        if total > header.data_len {
            return Err(IpcError::InvalidField("image_chunk_overflow"));
        }
        // Tout morceau non final est plein : le nombre de morceaux est borné par la longueur annoncée (jamais 65 535).
        if total < header.data_len && len != MAX_IMAGE_CHUNK {
            return Err(IpcError::InvalidField("image_chunk_size"));
        }
        *received = total;
        *next_index += 1;
        if total == header.data_len {
            self.live_ends.push(header.end_ms);
            self.image_in_progress = None;
        }
        Ok(Verdict::Deliver)
    }

    fn receive_window_done(&mut self, epoch: u32, from_ms: i64) -> Result<Verdict, IpcError> {
        if let Some(verdict) = self.image_epoch(epoch)? {
            return Ok(verdict);
        }
        let kind = Kind::SubtitleWindowDone;
        if self.image_in_progress.is_some() {
            return Err(IpcError::InvalidField("image_incomplete"));
        }
        match self.windows.front() {
            Some(&(_, from, _)) if from == from_ms => {
                self.windows.pop_front();
                self.window_images = 0;
                self.window_bytes = 0;
                self.live_ends.clear();
                self.last_image_start = i64::MIN;
                Ok(Verdict::Deliver)
            }
            Some(_) => Err(IpcError::InvalidField("window_done")),
            None => Err(IpcError::OutOfSequence { message: kind, state: self.state }),
        }
    }

    /// Plafonds globaux de la session de sous-titres : cues, lots, octets de texte et fragments cumulés.
    fn accept_cues(&mut self, cues: &[SubtitleCue]) -> Result<(), IpcError> {
        let spans: usize = cues.iter().flat_map(|cue| &cue.lines).map(|line| line.spans.len()).sum();
        let bytes: usize =
            cues.iter().flat_map(|cue| &cue.lines).flat_map(|line| &line.spans).map(|span| span.text.len()).sum();
        self.batch_total += 1;
        self.cue_total += cues.len();
        self.byte_total += bytes;
        self.span_total += spans;
        for (total, added) in self.set_totals.iter_mut().zip([cues.len(), bytes, spans]) {
            *total += added;
        }
        let [set_cues, set_bytes, set_spans] = self.set_totals;
        for (over, field) in [
            (set_cues > MAX_SUBTITLE_SET_CUES, "set_cues"),
            (set_bytes > MAX_SUBTITLE_SET_BYTES, "set_bytes"),
            (set_spans > MAX_SUBTITLE_SET_SPANS, "set_spans"),
            (self.batch_total > MAX_SUBTITLE_BATCHES, "batches"),
            (self.cue_total > MAX_SUBTITLE_CUES, "cues"),
            (self.byte_total > MAX_SUBTITLE_BYTES, "bytes"),
            (self.span_total > MAX_SUBTITLE_SPANS, "spans"),
        ] {
            if over {
                return Err(IpcError::InvalidField(field));
            }
        }
        Ok(())
    }

    /// Une autre piste (v10) : ni la piste choisie ni une piste déjà reçue, en nombre borné. Ses plafonds de piste
    /// repartent de zéro, ceux de l'ensemble continuent.
    fn accept_next_track(&mut self, track_id: u32) -> Result<(), IpcError> {
        if track_id == self.primary_track
            || self.extra_tracks.contains(&track_id)
            || self.extra_tracks.len() >= MAX_SUBTITLE_EXTRA_TRACKS
        {
            return Err(IpcError::InvalidField("track_id"));
        }
        self.extra_tracks.push(track_id);
        (self.batch_total, self.cue_total, self.byte_total, self.span_total) = (0, 0, 0, 0);
        self.state = State::AwaitCues;
        Ok(())
    }

    fn is_streaming(&self) -> bool {
        matches!(self.state, State::Streaming | State::EndOfStream)
    }

    /// `Ok(true)` : époque antérieure ; `Ok(false)` : époque courante ; erreur : époque postérieure.
    fn is_stale(&self, epoch: u32) -> Result<bool, IpcError> {
        let current = self.epoch.unwrap_or_default();
        match epoch.cmp(&current) {
            std::cmp::Ordering::Less => Ok(true),
            std::cmp::Ordering::Equal => Ok(false),
            std::cmp::Ordering::Greater => Err(IpcError::EpochFromFuture { current, got: epoch }),
        }
    }

    fn count_stale(&mut self) -> Result<Verdict, IpcError> {
        self.stale += 1;
        if self.stale > MAX_STALE_MESSAGES {
            return Err(IpcError::StaleFlood);
        }
        Ok(Verdict::Stale)
    }

    fn accept_frame(&mut self, slot: u32, fence_val: u64) -> Result<Verdict, IpcError> {
        if self.state == State::EndOfStream {
            return Err(IpcError::OutOfSequence { message: Kind::FrameReady, state: self.state });
        }
        let entry = self.held.get_mut(slot as usize).filter(|_| (slot as usize) < self.pool_len);
        let Some(entry) = entry else {
            return Err(IpcError::SlotOutOfPool { slot, pool_len: self.pool_len });
        };
        if entry.is_some() {
            return Err(IpcError::SlotBusy(slot));
        }
        if fence_val <= self.last_fence {
            return Err(IpcError::FenceRegression { last: self.last_fence, got: fence_val });
        }
        *entry = Some(fence_val);
        self.last_fence = fence_val;
        Ok(Verdict::Deliver)
    }

    /// Premier `Open` de la session, seul message qui donne le fichier. Un second `Open` est hors séquence : un
    /// déplacement dans le fichier est un `Seek`.
    fn send_open(&mut self, epoch: u32) -> Result<(), IpcError> {
        match self.state {
            State::Idle => {
                self.epoch = Some(epoch);
                self.state = match self.peer {
                    Peer::Analyze => State::AwaitProbe,
                    Peer::Decode => State::AwaitPoolInit,
                    Peer::Audio => State::AwaitAudioRingInit,
                    Peer::AudioMeasure => State::AwaitAudioLoudness,
                    Peer::Subtitles => State::AwaitCues,
                };
                Ok(())
            }
            state => Err(IpcError::OutOfSequence { message: Kind::Open, state }),
        }
    }

    /// `Seek` : seulement une fois le pool annoncé, sous une époque strictement supérieure.
    fn send_seek(&mut self, epoch: u32) -> Result<(), IpcError> {
        if !self.is_streaming() {
            return Err(IpcError::OutOfSequence { message: Kind::Seek, state: self.state });
        }
        let current = self.epoch.unwrap_or_default();
        if epoch <= current {
            return Err(IpcError::EpochNotIncreasing { current, got: epoch });
        }
        self.epoch = Some(epoch);
        // Les emplacements sont rendus sans `FrameRelease` : le principal doit avoir cessé de lire
        // les textures tenues avant d'émettre ce `Seek` (à respecter par le rendu, sous-lot 1.6).
        self.held = [None; MAX_POOL_SLOTS];
        self.audio_pending.clear();
        self.stale = 0;
        self.state = State::Streaming;
        Ok(())
    }

    /// `Step` (image par image, 2.9), `Rate` (réservé, le fils le refuse tant qu'il ne l'exécute pas) et `Stats`
    /// (débit, 2.16, répondu par `StatsReply`) : en cours de lecture, sous l'époque courante.
    fn send_in_epoch(&self, msg: &Message, epoch: u32) -> Result<(), IpcError> {
        if !self.is_streaming() {
            return Err(self.out_of_sequence(msg));
        }
        let current = self.epoch.unwrap_or_default();
        if epoch != current {
            return Err(IpcError::EpochMismatch { expected: current, got: epoch });
        }
        Ok(())
    }

    fn send_release(&mut self, epoch: u32, slot: u32, fence_val: u64) -> Result<(), IpcError> {
        if !self.is_streaming() {
            return Err(IpcError::OutOfSequence { message: Kind::FrameRelease, state: self.state });
        }
        let current = self.epoch.unwrap_or_default();
        if epoch != current {
            return Err(IpcError::EpochMismatch { expected: current, got: epoch });
        }
        if slot as usize >= self.pool_len {
            return Err(IpcError::SlotOutOfPool { slot, pool_len: self.pool_len });
        }
        match self.held[slot as usize] {
            None => Err(IpcError::SlotNotHeld(slot)),
            Some(held_fence) if held_fence != fence_val => Err(IpcError::FenceMismatch { slot }),
            Some(_) => {
                self.held[slot as usize] = None;
                Ok(())
            }
        }
    }

    fn accept_audio_block(&mut self, offset_bytes: u32, frames: u32) -> Result<Verdict, IpcError> {
        if self.state == State::EndOfStream {
            return Err(IpcError::OutOfSequence { message: Kind::AudioBlockReady, state: self.state });
        }
        self.check_audio_block(offset_bytes, frames, self.audio_channels)?;
        if self.audio_pending.len() >= MAX_AUDIO_PENDING_BLOCKS {
            return Err(IpcError::AudioQueueFull);
        }
        self.audio_pending.push((offset_bytes, frames, self.audio_channels));
        Ok(Verdict::Deliver)
    }

    fn send_audio_release(&mut self, epoch: u32, offset_bytes: u32, frames: u32) -> Result<(), IpcError> {
        if !self.is_streaming() {
            return Err(IpcError::OutOfSequence { message: Kind::AudioBlockRelease, state: self.state });
        }
        let current = self.epoch.unwrap_or_default();
        if epoch != current {
            return Err(IpcError::EpochMismatch { expected: current, got: epoch });
        }
        let Some(pos) = self.audio_pending.iter().position(|&(o, f, _)| (o, f) == (offset_bytes, frames)) else {
            return Err(IpcError::AudioBlockNotPending { offset_bytes, frames });
        };
        // Les bornes sont celles du format du bloc, pas du format courant (bascule de piste en cours).
        let (_, _, channels) = self.audio_pending[pos];
        self.check_audio_block(offset_bytes, frames, channels)?;
        self.audio_pending.remove(pos);
        Ok(())
    }

    fn check_audio_block(&self, offset_bytes: u32, frames: u32, channels: u8) -> Result<(), IpcError> {
        let bytes = u64::from(frames).checked_mul(u64::from(channels)).and_then(|n| n.checked_mul(4));
        let end = bytes.and_then(|n| u64::from(offset_bytes).checked_add(n));
        match end {
            Some(end) if end <= u64::from(self.audio_ring_bytes) => Ok(()),
            _ => Err(IpcError::InvalidField("audio_block")),
        }
    }

    fn out_of_sequence(&self, msg: &Message) -> IpcError {
        IpcError::OutOfSequence { message: msg.kind(), state: self.state }
    }
}
