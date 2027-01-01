//! Délais de la supervision (C13), sans horloge ni processus : le temps est un paramètre, ce qui rend
//! chaque délai testable à la milliseconde. Le chien de garde observe les messages que la `Session`
//! vient d'accepter et décide quelle échéance court ; il ne décide jamais de tuer, il dit seulement
//! laquelle est dépassée.
//!
//! - poignée de main : le fils doit répondre `Hello` ;
//! - sonde (analyse) : une sonde doit arriver ;
//! - image (décodage) : tant que le principal **attend** une image (pool pas encore annoncé, ou au moins
//!   un emplacement libre), une image doit arriver avant `frame` ; un pool plein ou un `Eos` suspend ce délai
//!   (pause de l'utilisateur) ;
//! - fence : chaque `FrameReady` démarre un délai `fence` ; le rendu signale la fence dès que le GPU l'a
//!   atteinte (`fence_signaled`), indépendamment de l'affichage.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use utsushi_ipc::{Message, Peer, Session, State};

use crate::failure::Failure;

/// Délais de la supervision. Les valeurs par défaut sont celles de C13.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    /// Entre l'envoi du `Hello` du principal et celui du fils.
    pub handshake: Duration,
    /// Entre l'`Open` et la sonde (analyse).
    pub probe: Duration,
    /// Sans image alors que le principal en attend une (décodage).
    pub frame: Duration,
    /// Entre un `FrameReady` et la signalisation de sa fence.
    pub fence: Duration,
    /// Entre une fenêtre d'images de sous-titres demandée et sa réponse complète (`SubtitleWindowDone`) : une échéance
    /// par fenêtre, qui part quand la fenêtre devient la première en attente.
    pub subtitle_window: Duration,
    /// Entre l'envoi de `MeasureAudio` et la réception de `AudioLoudness` (30 s par défaut, #7).
    pub audio_measure: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Timeouts {
            handshake: Duration::from_secs(10),
            // Garde-fou supervision (disque lent / antivirus, docs/PROCESSUS.md:28,33), distinct du budget CPU sonde <= 100 ms (CF3).
            probe: Duration::from_secs(10),
            frame: Duration::from_secs(20),
            fence: Duration::from_secs(2),
            subtitle_window: Duration::from_secs(2),
            audio_measure: utsushi_ipc::limits::AUDIO_MEASURE_TIMEOUT,
        }
    }
}

/// Ce qui vient de se passer sur la session, après qu'elle a accepté le message.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Trigger<'a> {
    Sent(&'a Message),
    /// Message reçu et livré (jamais un message périmé : il est jeté sans effet).
    Received(&'a Message),
}

#[derive(Debug)]
pub(crate) struct Watchdog {
    peer: Peer,
    timeouts: Timeouts,
    phase: Option<(Instant, Failure)>,
    fences: VecDeque<(u64, Instant)>,
    /// Le décodeur est en mode pas à pas (`Step`) : il ne livre qu'une image par `Step`, donc un emplacement libre
    /// ne signifie plus qu'une image doit suivre toute seule.
    stepping: bool,
    /// Une sélection de piste audio attend sa réponse : un bloc déjà en vol ne lève pas le délai.
    select_pending: bool,
    /// Fenêtres d'images de sous-titres en attente de réponse, époque des fenêtres et échéance de la première.
    windows: usize,
    window_epoch: u32,
    window_deadline: Option<Instant>,
}

impl Watchdog {
    pub(crate) fn new(peer: Peer, timeouts: Timeouts) -> Watchdog {
        Watchdog {
            peer,
            timeouts,
            phase: None,
            fences: VecDeque::new(),
            stepping: false,
            select_pending: false,
            windows: 0,
            window_epoch: 0,
            window_deadline: None,
        }
    }

    /// À appeler après chaque message accepté par `session`.
    pub(crate) fn observe(&mut self, trigger: Trigger<'_>, session: &Session, now: Instant) {
        match trigger {
            Trigger::Sent(Message::Hello { .. }) => self.arm(now, self.timeouts.handshake, Failure::HandshakeTimeout),
            Trigger::Sent(Message::Open { .. } | Message::OpenAudio { .. } | Message::Seek { .. }) => {
                // Un seek rend tous les emplacements et quitte le mode pas à pas : les fences de l'ancienne époque ne comptent plus.
                self.fences.clear();
                self.stepping = false;
                // L'attente d'une réponse de sélection survit au `Seek` : le fils répond sous l'ancienne époque, et la
                // session refuse tout bloc de la nouvelle avant cette réponse. Seuls `Open` et `OpenAudio` repartent à zéro.
                if matches!(trigger, Trigger::Sent(Message::Open { .. } | Message::OpenAudio { .. })) {
                    self.select_pending = false;
                }
                match self.peer {
                    Peer::Analyze | Peer::Subtitles => self.arm(now, self.timeouts.probe, Failure::ProbeTimeout),
                    Peer::Decode | Peer::Audio => self.arm(now, self.timeouts.frame, Failure::NoFrame),
                    Peer::AudioMeasure => self.arm(now, self.timeouts.audio_measure, Failure::AudioMeasureTimeout),
                }
            }
            Trigger::Sent(Message::MeasureAudio { .. }) => {
                self.arm(now, self.timeouts.audio_measure, Failure::AudioMeasureTimeout);
            }
            // Sous-titres en images (v8) : pas de sonde attendue, mais une échéance par fenêtre demandée.
            Trigger::Sent(Message::OpenSubtitles { format_hint, .. }) => {
                if !utsushi_ipc::is_image_subtitle_codec(*format_hint) {
                    self.arm(now, self.timeouts.probe, Failure::ProbeTimeout);
                }
            }
            Trigger::Sent(Message::SubtitleWindow { epoch, .. }) => {
                if *epoch != self.window_epoch {
                    // Un saut : les fenêtres de l'ancienne époque sont abandonnées avec leur échéance.
                    self.window_epoch = *epoch;
                    self.windows = 0;
                    self.window_deadline = None;
                }
                self.windows += 1;
                if self.window_deadline.is_none() {
                    self.window_deadline = Some(now + self.timeouts.subtitle_window);
                }
            }
            Trigger::Received(Message::SubtitleWindowDone { .. }) => {
                self.windows = self.windows.saturating_sub(1);
                // La fenêtre suivante, si elle attend, repart pour toute la durée.
                self.window_deadline = (self.windows > 0).then_some(now + self.timeouts.subtitle_window);
            }
            Trigger::Sent(Message::Step { .. }) => {
                self.stepping = true;
                if session.state() == State::Streaming {
                    self.arm(now, self.timeouts.frame, Failure::NoFrame);
                }
            }
            Trigger::Sent(Message::FrameRelease { .. }) => {
                if !self.stepping && self.phase.is_none() && expecting_frame(session) {
                    self.arm(now, self.timeouts.frame, Failure::NoFrame);
                }
            }
            Trigger::Received(Message::FrameReady { fence_val, .. }) => {
                self.fences.push_back((*fence_val, now + self.timeouts.fence));
                self.rearm_for_frames(session, now);
            }
            Trigger::Received(Message::PoolInit(_)) => self.rearm_for_frames(session, now),
            Trigger::Received(Message::AudioRingInit(_)) => {
                if session.state() == State::Streaming {
                    self.arm(now, self.timeouts.frame, Failure::NoFrame);
                }
            }
            // Sélection de piste : le fils doit répondre (même si le principal tient un bloc en pause, il lit la
            // sélection en attendant sa libération) ; sans réponse il est bloqué.
            Trigger::Sent(Message::SelectAudioTrack { .. }) => {
                self.select_pending = true;
                self.arm(now, self.timeouts.frame, Failure::NoFrame);
            }
            Trigger::Received(Message::AudioTrackReply { .. }) => {
                self.select_pending = false;
                self.phase = None;
                // Aucun bloc tenu par le principal : le fils doit livrer le suivant.
                if session.state() == State::Streaming && session.audio_pending_count() == 0 {
                    self.arm(now, self.timeouts.frame, Failure::NoFrame);
                }
            }
            // Le principal tient le bloc : le fils n'a rien à livrer avant qu'il soit rendu (pause, sortie pleine).
            Trigger::Received(Message::AudioBlockReady { .. }) => {
                if !self.select_pending {
                    self.phase = None;
                }
            }
            // Bloc rendu : le fils doit livrer le suivant (ou la fin du flux, qui lève le délai).
            Trigger::Sent(Message::AudioBlockRelease { .. }) => {
                if session.state() == State::Streaming {
                    self.arm(now, self.timeouts.frame, Failure::NoFrame);
                }
            }
            // Après `Eos` le fils répond encore à une sélection en attente (refus typé) : le délai de la réponse reste.
            Trigger::Received(Message::Eos { .. }) => {
                if !self.select_pending {
                    self.phase = None;
                }
            }
            Trigger::Received(Message::Hello { .. } | Message::Probe(_) | Message::AudioLoudness { .. }) => {
                self.phase = None;
            }
            // Lots de cues : l'échéance est **globale** (posée à l'`Open`, jamais réarmée par un lot : un fils qui envoie des
            // lots au compte-gouttes ne la prolonge pas) ; elle est levée au dernier lot.
            // v10 : pour une piste intégrée, les autres pistes suivent sous la même échéance, levée par
            // `SubtitleTracksDone`.
            Trigger::Received(Message::SubtitleCues { last: true, .. }) if session.state() == State::Done => {
                self.phase = None;
            }
            Trigger::Received(Message::SubtitleTracksDone) => self.phase = None,
            Trigger::Received(Message::Error { .. }) => {
                self.windows = 0;
                self.window_deadline = None;
                self.select_pending = false;
                self.phase = None;
                self.fences.clear();
            }
            Trigger::Sent(_) | Trigger::Received(_) => {}
        }
    }

    /// Le GPU a atteint `fence_val` : cette fence et les précédentes ne sont plus surveillées.
    pub(crate) fn fence_signaled(&mut self, fence_val: u64) {
        self.fences.retain(|(fence, _)| *fence > fence_val);
    }

    /// Prochaine échéance, pour borner une attente.
    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        let fence = self.fences.front().map(|(_, at)| *at);
        let phase = self.phase.as_ref().map(|(at, _)| *at);
        fence.into_iter().chain(phase).chain(self.window_deadline).min()
    }

    /// La défaillance de la première échéance dépassée à `now`, s'il y en a une.
    pub(crate) fn expired(&self, now: Instant) -> Option<Failure> {
        if self.window_deadline.is_some_and(|at| at <= now) {
            return Some(Failure::SubtitleWindowTimeout);
        }
        let fence = self.fences.iter().find(|(_, at)| *at <= now).map(|_| Failure::FenceTimeout);
        let phase = self.phase.as_ref().filter(|(at, _)| *at <= now).map(|(_, failure)| failure.clone());
        match (fence, phase) {
            (Some(fence), Some(phase)) => {
                // Les deux sont dépassées : la plus ancienne est la cause.
                let fence_at = self.fences.iter().map(|(_, at)| *at).min();
                let phase_at = self.phase.as_ref().map(|(at, _)| *at);
                if fence_at <= phase_at { Some(fence) } else { Some(phase) }
            }
            (fence, phase) => fence.or(phase),
        }
    }

    fn arm(&mut self, now: Instant, after: Duration, failure: Failure) {
        self.phase = Some((now + after, failure));
    }

    fn rearm_for_frames(&mut self, session: &Session, now: Instant) {
        self.phase = None;
        if !self.stepping && expecting_frame(session) {
            self.arm(now, self.timeouts.frame, Failure::NoFrame);
        }
    }
}

/// Le principal attend-il une image ? Oui tant que le pool n'est pas annoncé ou qu'un emplacement est libre.
fn expecting_frame(session: &Session) -> bool {
    match session.state() {
        State::AwaitPoolInit => true,
        State::Streaming => session.held_count() < session.pool_len(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use utsushi_ipc::{ColorMatrix, Container, ErrorCode, PoolInit, ProbeInfo, Role};

    use super::*;

    const SLOTS: usize = 2;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn millis(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Session et chien de garde avancés ensemble, comme le fait le superviseur.
    struct Rig {
        session: Session,
        dog: Watchdog,
        start: Instant,
    }

    impl Rig {
        fn new(peer: Peer) -> Rig {
            let session = Session::new(peer);
            Rig { session, dog: Watchdog::new(peer, Timeouts::default()), start: Instant::now() }
        }

        fn at(&self, offset: Duration) -> Instant {
            self.start + offset
        }

        fn send(&mut self, msg: Message, at: Duration) {
            self.session.send(&msg).expect("envoi accepté");
            self.dog.observe(Trigger::Sent(&msg), &self.session, self.at(at));
        }

        fn receive(&mut self, msg: Message, at: Duration) {
            self.session.receive(&msg).expect("réception acceptée");
            self.dog.observe(Trigger::Received(&msg), &self.session, self.at(at));
        }

        fn failure_at(&self, at: Duration) -> Option<Failure> {
            self.dog.expired(self.at(at))
        }

        /// Poignées de main puis `Open` à t = 0 ; le pool n'est pas encore annoncé.
        fn decoder_opened() -> Rig {
            let mut rig = Rig::new(Peer::Decode);
            rig.send(Message::Hello { role: Role::Main }, secs(0));
            rig.receive(Message::Hello { role: Role::Decode }, secs(0));
            rig.send(Message::Open { epoch: 1, file_handle: 77, start_us: 0 }, secs(0));
            rig
        }

        fn decoder_streaming() -> Rig {
            let mut rig = Rig::decoder_opened();
            rig.receive(Message::PoolInit(pool(1)), secs(1));
            rig
        }

        fn frame(&mut self, slot: u32, fence_val: u64, at: Duration) {
            self.receive(Message::FrameReady { epoch: 1, slot, fence_val, pts_us: 0 }, at);
        }
    }

    fn pool(epoch: u32) -> PoolInit {
        PoolInit {
            epoch,
            luid: 1,
            width: 64,
            height: 64,
            matrix: ColorMatrix::Bt709,
            full_range: false,
            pixel_format: utsushi_ipc::PixelFormat::Nv12,
            sar: None,
            rotation: utsushi_ipc::Rotation::Deg0,
            handles: (0..SLOTS as u64).map(|i| 100 + i).collect(),
            fence: 200,
            decoder: "Test".into(),
        }
    }

    #[test]
    fn default_timeouts_are_those_of_c13() {
        let t = Timeouts::default();
        assert_eq!(t.frame, secs(20));
        assert_eq!(t.fence, secs(2));
    }

    // GIVEN un fils qui ne répond pas à la poignée de main WHEN le délai est dépassé THEN HandshakeTimeout.
    #[test]
    fn silent_handshake_expires() {
        let mut rig = Rig::new(Peer::Decode);
        rig.send(Message::Hello { role: Role::Main }, secs(0));
        assert_eq!(rig.failure_at(secs(9)), None);
        assert_eq!(rig.failure_at(secs(10)), Some(Failure::HandshakeTimeout));
    }

    // GIVEN une poignée de main faite WHEN aucun Open n'est envoyé THEN rien n'expire (le principal n'attend rien).
    #[test]
    fn idle_session_never_expires() {
        let mut rig = Rig::new(Peer::Decode);
        rig.send(Message::Hello { role: Role::Main }, secs(0));
        rig.receive(Message::Hello { role: Role::Decode }, secs(1));
        assert_eq!(rig.failure_at(secs(3600)), None);
        assert_eq!(rig.dog.next_deadline(), None);
    }

    // GIVEN une analyse de sous-titres WHEN des lots arrivent au compte-gouttes THEN l'échéance posée à l'Open expire quand
    // même (jamais réarmée par un lot) ; le dernier lot, arrivé à temps, la lève.
    #[test]
    fn subtitle_deadline_is_global_and_not_extended_by_slow_batches() {
        let lot = |last| Message::SubtitleCues { last, cues: vec![utsushi_ipc::SubtitleCue::new(0, 1, vec![])] };
        let mut rig = Rig::new(Peer::Subtitles);
        rig.send(Message::Hello { role: Role::Main }, secs(0));
        rig.receive(Message::Hello { role: Role::Analyze }, secs(0));
        rig.send(Message::Open { epoch: 1, file_handle: 77, start_us: 0 }, secs(1));
        for t in [3, 6, 9] {
            rig.receive(lot(false), secs(t));
        }
        assert_eq!(rig.failure_at(secs(10)), None);
        assert_eq!(rig.failure_at(secs(11)), Some(Failure::ProbeTimeout), "les lots lents ne prolongent rien");
    }

    #[test]
    fn subtitle_last_batch_in_time_lifts_the_deadline() {
        let lot = |last| Message::SubtitleCues { last, cues: vec![utsushi_ipc::SubtitleCue::new(0, 1, vec![])] };
        let mut rig = Rig::new(Peer::Subtitles);
        rig.send(Message::Hello { role: Role::Main }, secs(0));
        rig.receive(Message::Hello { role: Role::Analyze }, secs(0));
        rig.send(Message::Open { epoch: 1, file_handle: 77, start_us: 0 }, secs(1));
        rig.receive(lot(false), secs(5));
        rig.receive(lot(true), secs(9));
        assert_eq!(rig.failure_at(secs(3600)), None);
    }

    // GIVEN une piste intégrée (v10) WHEN la piste choisie est arrivée THEN l'échéance couvre encore les autres pistes, et
    // `SubtitleTracksDone` la lève.
    #[test]
    fn subtitle_extra_tracks_stay_under_the_deadline_until_done() {
        let lot = || Message::SubtitleCues { last: true, cues: vec![] };
        let open = Message::OpenSubtitles {
            epoch: 1,
            file_handle: 77,
            aux_handle: 0,
            track_id: 3,
            format_hint: utsushi_ipc::Codec::Srt,
        };
        for done in [false, true] {
            let mut rig = Rig::new(Peer::Subtitles);
            rig.send(Message::Hello { role: Role::Main }, secs(0));
            rig.receive(Message::Hello { role: Role::Analyze }, secs(0));
            rig.send(open.clone(), secs(1));
            rig.receive(lot(), secs(5));
            if done {
                rig.receive(Message::SubtitleTracksDone, secs(6));
            }
            assert_eq!(rig.failure_at(secs(3600)).is_none(), done);
        }
    }

    // GIVEN un Open d'analyse sans sonde WHEN 10 s passent THEN ProbeTimeout ; avec la sonde, plus rien.
    #[test]
    fn probe_deadline() {
        let mut rig = Rig::new(Peer::Analyze);
        rig.send(Message::Hello { role: Role::Main }, secs(0));
        rig.receive(Message::Hello { role: Role::Analyze }, secs(0));
        rig.send(Message::Open { epoch: 1, file_handle: 77, start_us: 0 }, secs(1));
        assert_eq!(rig.failure_at(secs(10)), None);
        assert_eq!(rig.failure_at(secs(11)), Some(Failure::ProbeTimeout));
        let probe = ProbeInfo {
            container: Container::Mp4,
            duration_ms: 1,
            video: None,
            tracks: Vec::new(),
            chapters: Vec::new(),
        };
        rig.receive(Message::Probe(probe), secs(5));
        assert_eq!(rig.failure_at(secs(3600)), None);
    }

    // GIVEN un décodage sans aucune image WHEN 20 s passent après l'Open THEN NoFrame (C13).
    #[test]
    fn no_pool_within_frame_timeout() {
        let rig = Rig::decoder_opened();
        assert_eq!(rig.failure_at(secs(19)), None);
        assert_eq!(rig.failure_at(secs(20)), Some(Failure::NoFrame));
    }

    // GIVEN un pool annoncé mais aucune image WHEN 20 s passent après le PoolInit THEN NoFrame.
    #[test]
    fn no_frame_after_pool_init() {
        let rig = Rig::decoder_streaming();
        assert_eq!(rig.failure_at(secs(20)), None, "le délai repart au PoolInit (t = 1 s)");
        assert_eq!(rig.failure_at(secs(21)), Some(Failure::NoFrame));
    }

    // GIVEN des images qui arrivent régulièrement WHEN chacune relance le délai THEN NoFrame seulement 20 s après la dernière.
    #[test]
    fn each_frame_restarts_the_delay() {
        let mut rig = Rig::decoder_streaming();
        rig.frame(0, 1, secs(10));
        rig.send(Message::FrameRelease { epoch: 1, slot: 0, fence_val: 1 }, secs(10));
        rig.dog.fence_signaled(1);
        assert_eq!(rig.failure_at(secs(29)), None);
        assert_eq!(rig.failure_at(secs(30)), Some(Failure::NoFrame));
    }

    // GIVEN un pool plein (pause : le principal ne rend rien) WHEN une heure passe THEN aucun NoFrame ;
    // WHEN un emplacement est rendu THEN le délai repart.
    #[test]
    fn full_pool_suspends_the_frame_delay_until_a_release() {
        let mut rig = Rig::decoder_streaming();
        rig.frame(0, 1, secs(2));
        rig.frame(1, 2, secs(2));
        rig.dog.fence_signaled(2);
        assert_eq!(rig.failure_at(secs(3600)), None);
        rig.send(Message::FrameRelease { epoch: 1, slot: 0, fence_val: 1 }, secs(3600));
        assert_eq!(rig.failure_at(secs(3619)), None);
        assert_eq!(rig.failure_at(secs(3620)), Some(Failure::NoFrame));
    }

    // GIVEN un Eos WHEN du temps passe THEN plus de délai d'image.
    #[test]
    fn end_of_stream_suspends_the_frame_delay() {
        let mut rig = Rig::decoder_streaming();
        rig.receive(Message::Eos { epoch: 1 }, secs(3));
        assert_eq!(rig.failure_at(secs(3600)), None);
    }

    // GIVEN un seek (nouvel Open) WHEN le fils ne produit rien THEN NoFrame 20 s après le seek.
    #[test]
    fn seek_restarts_the_frame_delay_and_forgets_old_fences() {
        let mut rig = Rig::decoder_streaming();
        rig.frame(0, 1, secs(2));
        rig.send(Message::Seek { epoch: 2, mode: utsushi_ipc::SeekMode::Precise, target_us: 5 }, secs(100));
        assert_eq!(rig.failure_at(secs(100)), None, "la fence 1 de l'ancienne époque n'est plus surveillée");
        assert_eq!(rig.failure_at(secs(119)), None);
        assert_eq!(rig.failure_at(secs(120)), Some(Failure::NoFrame));
    }

    // GIVEN un FrameReady dont la fence n'est pas signalée WHEN 2 s passent THEN FenceTimeout (C13).
    #[test]
    fn unsignaled_fence_expires_after_two_seconds() {
        let mut rig = Rig::decoder_streaming();
        rig.frame(0, 1, secs(5));
        assert_eq!(rig.failure_at(millis(6999)), None);
        assert_eq!(rig.failure_at(secs(7)), Some(Failure::FenceTimeout));
    }

    // GIVEN une fence signalée à temps WHEN le délai passe THEN rien ; signaler N libère aussi les fences précédentes.
    #[test]
    fn signaled_fence_is_forgotten_with_the_previous_ones() {
        let mut rig = Rig::decoder_streaming();
        rig.frame(0, 1, secs(5));
        rig.frame(1, 2, secs(5));
        rig.dog.fence_signaled(2);
        assert_eq!(rig.failure_at(secs(60)), None);
        assert_eq!(rig.dog.next_deadline(), None);
    }

    // GIVEN deux fences dont seule la première est signalée WHEN la seconde dépasse son délai THEN FenceTimeout.
    #[test]
    fn a_later_fence_is_still_watched() {
        let mut rig = Rig::decoder_streaming();
        rig.frame(0, 1, secs(5));
        rig.dog.fence_signaled(1);
        rig.frame(1, 2, secs(6));
        assert_eq!(rig.failure_at(millis(7999)), None);
        assert_eq!(rig.failure_at(secs(8)), Some(Failure::FenceTimeout));
    }

    // GIVEN une fence et un délai d'image dépassés WHEN on regarde THEN la plus ancienne est la cause.
    #[test]
    fn the_oldest_expired_deadline_is_the_cause() {
        let mut rig = Rig::decoder_streaming();
        rig.frame(0, 1, secs(2));
        assert_eq!(rig.failure_at(secs(3600)), Some(Failure::FenceTimeout));
        rig.dog.fence_signaled(1);
        assert_eq!(rig.failure_at(secs(3600)), Some(Failure::NoFrame));
    }

    // GIVEN le mode image par image (`Step`) WHEN le décodeur livre son unique image THEN le délai d'image est
    // suspendu bien que le pool ait des emplacements libres ; WHEN un autre `Step` (ou un `Seek`) est envoyé THEN le
    // délai repart.
    #[test]
    fn step_arms_for_one_frame_then_suspends_the_frame_delay() {
        let mut rig = Rig::decoder_streaming();
        rig.send(Message::Step { epoch: 1 }, secs(2));
        assert_eq!(rig.failure_at(secs(21)), None, "délai de 20 s à partir du Step");
        assert_eq!(rig.failure_at(secs(22)), Some(Failure::NoFrame));
        // L'image demandée arrive et est rendue : le pool est vide, mais aucun NoFrame ne court (mode pas à pas).
        rig.frame(0, 1, secs(5));
        rig.dog.fence_signaled(1);
        rig.send(Message::FrameRelease { epoch: 1, slot: 0, fence_val: 1 }, secs(5));
        assert_eq!(rig.failure_at(secs(3600)), None, "en pause image par image, le délai d'image est suspendu");
        // Un second Step réarme le délai pour l'image suivante.
        rig.send(Message::Step { epoch: 1 }, secs(3600));
        assert_eq!(rig.failure_at(secs(3619)), None);
        assert_eq!(rig.failure_at(secs(3620)), Some(Failure::NoFrame));
    }

    // GIVEN un pool plein en pause WHEN le premier `Step` est envoyé puis un emplacement est rendu THEN `NoFrame` est
    // armé dès le `Step` (C15) et suspendu une fois l'image due livrée.
    #[test]
    fn step_with_full_pool_arms_the_frame_delay() {
        let mut rig = Rig::decoder_streaming();
        rig.frame(0, 1, secs(2));
        rig.frame(1, 2, secs(2));
        rig.dog.fence_signaled(2);
        assert_eq!(rig.failure_at(secs(100)), None);

        rig.send(Message::Step { epoch: 1 }, secs(100));
        rig.send(Message::FrameRelease { epoch: 1, slot: 0, fence_val: 1 }, secs(100));
        assert_eq!(rig.failure_at(secs(119)), None);
        assert_eq!(rig.failure_at(secs(120)), Some(Failure::NoFrame));

        rig.frame(0, 3, secs(105));
        rig.dog.fence_signaled(3);
        assert_eq!(rig.failure_at(secs(3600)), None);
    }

    // GIVEN la fin du flux atteinte (`Eos`) WHEN `Step` est envoyé (C67) THEN aucun délai d'image ne repart.
    #[test]
    fn step_after_end_of_stream_does_not_arm_the_frame_delay() {
        let mut rig = Rig::decoder_streaming();
        rig.receive(Message::Eos { epoch: 1 }, secs(3));
        rig.send(Message::Step { epoch: 1 }, secs(10));
        assert_eq!(rig.failure_at(secs(3600)), None);
    }

    // GIVEN une erreur annoncée par le fils WHEN elle est livrée THEN plus aucune échéance (le fils est tué à part).
    #[test]
    fn child_error_clears_all_deadlines() {
        let mut rig = Rig::decoder_streaming();
        rig.frame(0, 1, secs(2));
        let error = Message::Error { code: ErrorCode::Internal };
        rig.session.receive(&error).expect("Error est livré");
        rig.dog.observe(Trigger::Received(&error), &rig.session, rig.at(secs(3)));
        assert_eq!(rig.dog.next_deadline(), None);
    }

    // GIVEN la prochaine échéance WHEN deux sont armées THEN c'est la plus proche (borne d'attente du superviseur).
    #[test]
    fn next_deadline_is_the_earliest() {
        let mut rig = Rig::decoder_streaming();
        rig.frame(0, 1, secs(5));
        assert_eq!(rig.dog.next_deadline(), Some(rig.at(secs(7))));
    }

    /// Fils audio ouvert, `AudioRingInit` reçu à t = 1 s : le fils doit livrer un premier bloc.
    fn audio_streaming() -> Rig {
        let mut rig = Rig::new(Peer::Audio);
        rig.send(Message::Hello { role: Role::Main }, secs(0));
        rig.receive(Message::Hello { role: Role::Audio }, secs(0));
        rig.send(Message::Open { epoch: 1, file_handle: 77, start_us: 0 }, secs(0));
        let init = Message::AudioRingInit(utsushi_ipc::AudioRingInit {
            epoch: 1,
            handle: 5,
            capacity_bytes: 65_536,
            sample_rate: 48_000,
            channels: 2,
            decoder: "Test".into(),
        });
        rig.receive(init, secs(1));
        rig
    }

    // GIVEN un `OpenAudio` WHEN le fils ne répond rien pendant 20 s THEN NoFrame.
    #[test]
    fn audio_child_silent_after_open_audio_expires() {
        let mut rig = Rig::new(Peer::Audio);
        rig.send(Message::Hello { role: Role::Main }, secs(0));
        rig.receive(Message::Hello { role: Role::Audio }, secs(0));
        rig.send(Message::OpenAudio { epoch: 1, file_handle: 77, start_us: 0, track_id: 2 }, secs(0));
        assert_eq!(rig.failure_at(secs(19)), None);
        assert_eq!(rig.failure_at(secs(20)), Some(Failure::NoFrame));
    }

    // GIVEN une sélection de piste envoyée pendant une pause (bloc tenu) WHEN le fils ne répond pas THEN NoFrame ;
    // GIVEN sa réponse WHEN le bloc reste tenu THEN plus aucun délai.
    #[test]
    fn audio_select_track_during_a_pause_is_watched_until_the_reply() {
        let mut rig = audio_streaming();
        rig.receive(Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 960, pts_us: 0 }, secs(2));
        rig.send(Message::SelectAudioTrack { epoch: 1, track_id: 3 }, secs(100));
        assert_eq!(rig.failure_at(secs(119)), None);
        assert_eq!(rig.failure_at(secs(120)), Some(Failure::NoFrame));
        let reply = Message::AudioTrackReply { epoch: 1, track_id: 3, code: None, sample_rate: 48_000, channels: 2 };
        rig.receive(reply, secs(101));
        assert_eq!(rig.failure_at(secs(3600)), None, "bloc tenu par le principal : pas d'attente du fils");
    }

    // GIVEN une réponse alors que le principal ne tient aucun bloc WHEN le fils ne livre plus THEN NoFrame.
    #[test]
    fn audio_reply_without_a_held_block_restarts_the_frame_delay() {
        let mut rig = audio_streaming();
        rig.receive(Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 960, pts_us: 0 }, secs(2));
        rig.send(Message::AudioBlockRelease { epoch: 1, offset_bytes: 0, frames: 960 }, secs(3));
        rig.send(Message::SelectAudioTrack { epoch: 1, track_id: 3 }, secs(4));
        let reply = Message::AudioTrackReply { epoch: 1, track_id: 3, code: None, sample_rate: 48_000, channels: 2 };
        rig.receive(reply, secs(5));
        assert_eq!(rig.failure_at(secs(24)), None);
        assert_eq!(rig.failure_at(secs(25)), Some(Failure::NoFrame));
    }

    // GIVEN une sélection de piste envoyée puis un bloc déjà en vol WHEN la réponse n'arrive pas THEN NoFrame (le bloc ne
    // lève pas le délai) ; GIVEN la réponse WHEN le bloc reste tenu THEN plus de délai.
    #[test]
    fn audio_block_in_flight_after_a_select_does_not_cancel_the_wait_for_the_reply() {
        let mut rig = audio_streaming();
        rig.send(Message::SelectAudioTrack { epoch: 1, track_id: 3 }, secs(10));
        rig.receive(Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 960, pts_us: 0 }, secs(11));
        assert_eq!(rig.failure_at(secs(29)), None);
        assert_eq!(rig.failure_at(secs(30)), Some(Failure::NoFrame), "le bloc en vol n'a pas levé le délai");
        let reply = Message::AudioTrackReply { epoch: 1, track_id: 3, code: None, sample_rate: 48_000, channels: 2 };
        rig.receive(reply, secs(12));
        assert_eq!(rig.failure_at(secs(3600)), None);
    }

    // GIVEN une sélection en attente WHEN un seek change d'époque THEN l'attente de la réponse survit (la session refuse
    // les blocs de la nouvelle époque avant elle) ; la réponse d'ancienne époque la lève.
    #[test]
    fn audio_seek_during_a_select_keeps_the_pending_reply_wait_until_the_old_epoch_reply() {
        let mut rig = audio_streaming();
        rig.receive(Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 960, pts_us: 0 }, secs(2));
        rig.send(Message::SelectAudioTrack { epoch: 1, track_id: 3 }, secs(10));
        rig.send(Message::Seek { epoch: 2, mode: utsushi_ipc::SeekMode::Precise, target_us: 0 }, secs(11));
        assert_eq!(rig.failure_at(secs(30)), None);
        assert_eq!(rig.failure_at(secs(31)), Some(Failure::NoFrame), "pas de réponse : le fils est bloqué");
        let reply = Message::AudioTrackReply { epoch: 1, track_id: 3, code: None, sample_rate: 48_000, channels: 2 };
        rig.receive(reply, secs(12));
        rig.receive(Message::AudioBlockReady { epoch: 2, offset_bytes: 0, frames: 960, pts_us: 0 }, secs(13));
        assert_eq!(rig.failure_at(secs(3600)), None, "bloc tenu par le principal après la réponse");
    }

    // GIVEN une sélection de piste en attente WHEN `Eos` arrive THEN le fils répond encore : le délai de la réponse
    // reste armé ; la réponse le lève.
    #[test]
    fn audio_end_of_stream_during_a_select_keeps_the_reply_wait() {
        let mut rig = audio_streaming();
        rig.receive(Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 960, pts_us: 0 }, secs(2));
        rig.send(Message::AudioBlockRelease { epoch: 1, offset_bytes: 0, frames: 960 }, secs(3));
        rig.send(Message::SelectAudioTrack { epoch: 1, track_id: 3 }, secs(4));
        rig.receive(Message::Eos { epoch: 1 }, secs(5));
        assert_eq!(rig.failure_at(secs(23)), None);
        assert_eq!(rig.failure_at(secs(24)), Some(Failure::NoFrame), "la réponse n'est jamais venue");
        let reply = Message::AudioTrackReply {
            epoch: 1,
            track_id: 3,
            code: Some(utsushi_ipc::ErrorCode::NotSupported),
            sample_rate: 0,
            channels: 0,
        };
        rig.receive(reply, secs(6));
        assert_eq!(rig.failure_at(secs(3600)), None);
    }

    // GIVEN un bloc PCM tenu par le principal pendant une pause WHEN plus de 20 s passent THEN aucun NoFrame.
    #[test]
    fn audio_block_held_by_the_main_process_during_a_pause_never_expires() {
        let mut rig = audio_streaming();
        rig.receive(Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 960, pts_us: 0 }, secs(2));
        assert_eq!(rig.failure_at(secs(3600)), None);
    }

    // GIVEN un bloc PCM rendu WHEN le fils ne livre rien pendant 20 s THEN NoFrame.
    #[test]
    fn audio_child_silent_after_a_release_expires() {
        let mut rig = audio_streaming();
        rig.receive(Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 960, pts_us: 0 }, secs(2));
        rig.send(Message::AudioBlockRelease { epoch: 1, offset_bytes: 0, frames: 960 }, secs(3000));
        assert_eq!(rig.failure_at(secs(3019)), None);
        assert_eq!(rig.failure_at(secs(3020)), Some(Failure::NoFrame));
    }

    // GIVEN un bloc PCM rendu puis la fin du flux WHEN une heure passe THEN aucun NoFrame.
    #[test]
    fn audio_end_of_stream_after_a_release_clears_the_delay() {
        let mut rig = audio_streaming();
        rig.receive(Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 960, pts_us: 0 }, secs(2));
        rig.send(Message::AudioBlockRelease { epoch: 1, offset_bytes: 0, frames: 960 }, secs(3));
        rig.receive(Message::Eos { epoch: 1 }, secs(4));
        assert_eq!(rig.failure_at(secs(3600)), None);
    }

    fn images_opened() -> Rig {
        let mut rig = Rig::new(Peer::Subtitles);
        rig.send(Message::Hello { role: Role::Main }, secs(0));
        rig.receive(Message::Hello { role: Role::Analyze }, secs(0));
        rig.send(
            Message::OpenSubtitles {
                epoch: 1,
                file_handle: 77,
                aux_handle: 0,
                track_id: 3,
                format_hint: utsushi_ipc::Codec::Pgs,
            },
            secs(0),
        );
        rig
    }

    fn window(epoch: u32, from_ms: i64) -> Message {
        Message::SubtitleWindow { epoch, from_ms, to_ms: from_ms + 30_000 }
    }

    // GIVEN des sous-titres en images ouverts WHEN aucune fenêtre n'est demandée THEN aucune échéance, même après une heure.
    #[test]
    fn image_subtitles_without_a_window_never_expire() {
        let rig = images_opened();
        assert_eq!(rig.failure_at(secs(3600)), None);
    }

    // GIVEN une fenêtre demandée WHEN le fils ne répond pas en 2 s THEN SubtitleWindowTimeout ; pas avant.
    #[test]
    fn a_silent_window_expires_after_two_seconds() {
        let mut rig = images_opened();
        rig.send(window(1, 0), secs(10));
        assert_eq!(rig.failure_at(secs(11)), None);
        assert_eq!(rig.failure_at(secs(12)), Some(Failure::SubtitleWindowTimeout));
    }

    // GIVEN une fenêtre terminée WHEN plus rien n'est en attente THEN l'échéance est levée.
    #[test]
    fn a_finished_window_clears_the_deadline() {
        let mut rig = images_opened();
        rig.send(window(1, 0), secs(10));
        rig.receive(Message::SubtitleWindowDone { epoch: 1, from_ms: 0 }, secs(11));
        assert_eq!(rig.failure_at(secs(3600)), None);
    }

    // GIVEN deux fenêtres WHEN la première se termine THEN la seconde repart pour 2 s pleines.
    #[test]
    fn the_second_window_gets_a_full_delay_when_the_first_finishes() {
        let mut rig = images_opened();
        rig.send(window(1, 0), secs(10));
        rig.send(window(1, 30_000), secs(10));
        rig.receive(Message::SubtitleWindowDone { epoch: 1, from_ms: 0 }, millis(11_500));
        assert_eq!(rig.failure_at(millis(13_000)), None);
        assert_eq!(rig.failure_at(millis(13_500)), Some(Failure::SubtitleWindowTimeout));
    }

    // GIVEN une fenêtre en attente WHEN un saut (époque supérieure) THEN l'échéance repart de la nouvelle fenêtre seule.
    #[test]
    fn a_seek_abandons_the_old_windows_and_their_deadline() {
        let mut rig = images_opened();
        rig.send(window(1, 0), secs(10));
        rig.send(window(2, 600_000), millis(11_500));
        assert_eq!(rig.failure_at(millis(13_000)), None, "l'ancienne échéance est abandonnée");
        assert_eq!(rig.failure_at(millis(13_500)), Some(Failure::SubtitleWindowTimeout));
    }

    // GIVEN un sous-titre texte ouvert par OpenSubtitles WHEN la sonde tarde THEN ProbeTimeout, comme avec Open.
    #[test]
    fn text_subtitles_opened_with_open_subtitles_keep_the_probe_deadline() {
        let mut rig = Rig::new(Peer::Subtitles);
        rig.send(Message::Hello { role: Role::Main }, secs(0));
        rig.receive(Message::Hello { role: Role::Analyze }, secs(0));
        rig.send(
            Message::OpenSubtitles {
                epoch: 1,
                file_handle: 77,
                aux_handle: 0,
                track_id: 0,
                format_hint: utsushi_ipc::Codec::Srt,
            },
            secs(0),
        );
        assert_eq!(rig.failure_at(secs(3600)), Some(Failure::ProbeTimeout));
    }

    // GIVEN une mesure de volume envoyée WHEN 30 s passent sans réponse THEN AudioMeasureTimeout ; la réponse la lève.
    #[test]
    fn audio_measure_deadline_is_30s_and_cleared_by_reply() {
        let mut rig = Rig::new(Peer::AudioMeasure);
        rig.send(Message::Hello { role: Role::Main }, secs(0));
        rig.receive(Message::Hello { role: Role::Audio }, secs(0));
        rig.send(Message::MeasureAudio { epoch: 1, file_handle: 77, track_id: 0 }, secs(1));
        assert_eq!(rig.failure_at(secs(30)), None);
        assert_eq!(rig.failure_at(secs(31)), Some(Failure::AudioMeasureTimeout));
        rig.receive(Message::AudioLoudness { epoch: 1, integrated_lufs: -18.0, true_peak_dbtp: -1.5 }, secs(5));
        assert_eq!(rig.failure_at(secs(3600)), None);
    }
}
