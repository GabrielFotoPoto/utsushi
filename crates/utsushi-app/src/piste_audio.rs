//! Choix de la piste audio à l'ouverture et bascule automatique (lot R4, `docs/LOT-PISTES-AUDIO.md`).
//!
//! Règle (sans langue préférée, qui reste P.4) : la piste marquée par défaut si elle est lisible, sinon la première
//! piste lisible, sinon pas de son. Le principal évalue la sonde avec la règle partagée d'`utsushi-ipc`
//! (`audio_readability`) et démarre le fils audio sur la piste choisie (`OpenAudio`). Si le fils la refuse à
//! l'ouverture (cas que la sonde ne voit pas : PCE, HE-AAC multicanal, flux abîmé), la suivante est essayée, quatre
//! essais au plus. Un seul avis dit qu'une autre piste que celle par défaut joue ; rien n'est écrit sur disque.
use std::collections::VecDeque;

use utsushi_ipc::{Readability, TrackInfo, TrackKind, audio_readability};
use utsushi_ui::ErrorKind;

/// Nombre maximal d'essais d'ouverture (la première piste comprise) : borne le coût d'un fichier piégé.
pub const MAX_AUDIO_ATTEMPTS: usize = 4;

/// Une piste à essayer : son rang parmi les pistes de la sonde et son identifiant de conteneur (`None` : le fils
/// ouvre la piste par défaut, faute d'identifiant connu).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioCandidate {
    pub rank: usize,
    pub track_id: Option<u32>,
}

/// Résultat du choix : les pistes à essayer dans l'ordre, et ce qu'il faut dire à l'utilisateur.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioPlan {
    pub candidates: VecDeque<AudioCandidate>,
    /// La piste par défaut du fichier est illisible alors qu'une autre est jouée : un avis est dû.
    pub default_skipped: bool,
    /// Le fichier a des pistes audio mais aucune n'est lisible : pas de son, avis `UnsupportedAudio`.
    pub none_readable: bool,
}

/// Établit l'ordre d'essai des pistes audio de la sonde (non fiable : au plus 64 pistes).
pub fn plan_audio(tracks: &[TrackInfo]) -> AudioPlan {
    let audio: Vec<(usize, &TrackInfo)> =
        tracks.iter().enumerate().filter(|(_, t)| t.kind == TrackKind::Audio).collect();
    let default_rank = audio.iter().find(|(_, t)| t.default).or(audio.first()).map(|(rank, _)| *rank);
    let mut order: Vec<(usize, &TrackInfo)> = Vec::with_capacity(audio.len());
    order.extend(audio.iter().filter(|(rank, _)| Some(*rank) == default_rank));
    order.extend(audio.iter().filter(|(rank, _)| Some(*rank) != default_rank));

    let mut candidates = VecDeque::new();
    for (rank, track) in order {
        if candidates.len() >= MAX_AUDIO_ATTEMPTS {
            break;
        }
        if matches!(audio_readability(track.codec, track.channels, track.sample_rate), Readability::Unreadable(_)) {
            continue;
        }
        // Sans identifiant, seule la piste par défaut peut être demandée (le fils ouvre sa propre piste par défaut).
        let track_id = (track.track_id != 0).then_some(track.track_id);
        if track_id.is_none() && Some(rank) != default_rank {
            continue;
        }
        candidates.push_back(AudioCandidate { rank, track_id });
    }
    let default_skipped = candidates.front().is_some_and(|c| Some(c.rank) != default_rank);
    AudioPlan { none_readable: !audio.is_empty() && candidates.is_empty(), candidates, default_skipped }
}

/// Démarrage d'un fils audio : piste, position, pause et volume du moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioStart {
    pub track_id: Option<u32>,
    pub start_us: i64,
    pub paused: bool,
    pub volume: i32,
}

type Spawner<S> = Box<dyn FnMut(AudioStart) -> Result<S, ErrorKind>>;

/// État de la bascule automatique d'une ouverture : pistes restantes, avis dû, lanceur du fils audio.
pub struct AudioRetry<S> {
    remaining: VecDeque<AudioCandidate>,
    notice_due: bool,
    spawn: Spawner<S>,
}

impl<S> AudioRetry<S> {
    pub fn new(remaining: VecDeque<AudioCandidate>, notice_due: bool, spawn: Spawner<S>) -> Self {
        Self { remaining, notice_due, spawn }
    }

    /// Essaie les pistes restantes dans l'ordre jusqu'à ce qu'un fils démarre ; l'avis devient dû. `None` : plus rien
    /// à essayer.
    pub fn next(&mut self, start_us: i64, paused: bool, volume: i32) -> Option<S> {
        while let Some(candidate) = self.remaining.pop_front() {
            if let Ok(audio) = (self.spawn)(AudioStart { track_id: candidate.track_id, start_us, paused, volume }) {
                self.notice_due = true;
                return Some(audio);
            }
        }
        None
    }

    /// L'avis « une autre piste est lue » est dû et n'a pas encore été donné.
    pub fn notice_due(&self) -> bool {
        self.notice_due
    }

    /// L'avis a été donné : il ne le sera plus (un seul par ouverture).
    pub fn notice_given(&mut self) {
        self.notice_due = false;
    }

    pub fn remaining(&self) -> usize {
        self.remaining.len()
    }
}

/// Genre d'avis à donner quand le son démarre sur une autre piste que celle par défaut.
pub const SKIPPED_NOTICE: ErrorKind = ErrorKind::AudioTrackSkipped;

#[cfg(test)]
mod tests {
    use utsushi_ipc::{Codec, Title};

    use super::*;

    fn audio(codec: Codec, channels: u8, default: bool, track_id: u32) -> TrackInfo {
        TrackInfo {
            kind: TrackKind::Audio,
            language: None,
            title: Title::default(),
            codec,
            channels,
            sample_rate: 48_000,
            default,
            track_id,
            forced: false,
            hearing_impaired: false,
        }
    }

    fn ranks(plan: &AudioPlan) -> Vec<usize> {
        plan.candidates.iter().map(|c| c.rank).collect()
    }

    /// 3.1 GIVEN une piste par défaut illisible (Opus) puis une AAC stéréo WHEN on planifie THEN la 2 joue, avis dû.
    #[test]
    fn given_an_unreadable_default_track_when_planning_then_the_first_readable_one_plays_and_a_notice_is_due() {
        let plan = plan_audio(&[audio(Codec::Opus, 2, true, 1), audio(Codec::Aac, 2, false, 2)]);
        assert_eq!(ranks(&plan), [1]);
        assert!(plan.default_skipped && !plan.none_readable);
    }

    /// 3.2 GIVEN une piste par défaut lisible WHEN on planifie THEN elle est première, pas d'avis ; les autres suivent.
    #[test]
    fn given_a_readable_default_track_when_planning_then_it_comes_first_without_notice() {
        let plan = plan_audio(&[
            audio(Codec::Flac, 2, false, 1),
            audio(Codec::Aac, 2, true, 2),
            audio(Codec::Mp3, 2, false, 3),
        ]);
        assert_eq!(ranks(&plan), [1, 0, 2]);
        assert!(!plan.default_skipped);
        assert_eq!(plan.candidates[0].track_id, Some(2));
    }

    /// 3.3 GIVEN aucune piste lisible WHEN on planifie THEN rien à jouer, `none_readable`.
    #[test]
    fn given_no_readable_track_when_planning_then_nothing_to_play() {
        let plan = plan_audio(&[audio(Codec::Opus, 2, true, 1), audio(Codec::Alac, 2, false, 2)]);
        assert!(plan.candidates.is_empty() && plan.none_readable);
        let none = plan_audio(&[]);
        assert!(none.candidates.is_empty() && !none.none_readable && !none.default_skipped);
    }

    /// GIVEN aucune piste marquée par défaut WHEN on planifie THEN la première piste audio tient lieu de défaut.
    #[test]
    fn given_no_default_flag_when_planning_then_the_first_audio_track_is_the_default() {
        let plan = plan_audio(&[audio(Codec::Opus, 2, false, 1), audio(Codec::Flac, 2, false, 2)]);
        assert_eq!(ranks(&plan), [1]);
        assert!(plan.default_skipped);
    }

    /// Un identifiant inconnu (0) n'est utilisable que pour la piste par défaut ; ailleurs la piste est écartée.
    #[test]
    fn given_unknown_track_ids_when_planning_then_only_the_default_may_go_without_an_id() {
        let plan = plan_audio(&[
            audio(Codec::Flac, 2, true, 0),
            audio(Codec::Mp3, 2, false, 0),
            audio(Codec::Mp3, 2, false, 5),
        ]);
        assert_eq!(plan.candidates.iter().map(|c| c.track_id).collect::<Vec<_>>(), [None, Some(5)]);
    }

    /// Canaux ou fréquence inconnus : on n'écarte pas à tort (la règle rend « inconnu »).
    #[test]
    fn given_unknown_channels_when_planning_then_the_track_is_still_tried() {
        let plan = plan_audio(&[audio(Codec::Flac, 0, true, 1)]);
        assert_eq!(ranks(&plan), [0]);
    }

    /// 3.5 Hostile : 64 pistes, toutes illisibles sauf des lisibles tardives, ou toutes lisibles : au plus 4 essais.
    #[test]
    fn given_64_tracks_when_planning_then_at_most_four_attempts() {
        let all_readable: Vec<TrackInfo> = (1..=64).map(|i| audio(Codec::Flac, 2, i == 1, i)).collect();
        assert_eq!(plan_audio(&all_readable).candidates.len(), MAX_AUDIO_ATTEMPTS);
        let all_unreadable: Vec<TrackInfo> = (1..=64).map(|i| audio(Codec::Opus, 2, i == 1, i)).collect();
        assert!(plan_audio(&all_unreadable).none_readable);
        // La seule piste lisible arrive après 63 illisibles : elle est trouvée (les illisibles ne comptent pas).
        let mut late: Vec<TrackInfo> = (1..=63).map(|i| audio(Codec::Opus, 2, i == 1, i)).collect();
        late.push(audio(Codec::Flac, 2, false, 64));
        assert_eq!(ranks(&plan_audio(&late)), [63]);
    }

    /// Les pistes vidéo ou de sous-titres ne sont jamais candidates.
    #[test]
    fn given_non_audio_tracks_when_planning_then_they_are_ignored() {
        let mut video = audio(Codec::Flac, 2, true, 1);
        video.kind = TrackKind::Video;
        let plan = plan_audio(&[video, audio(Codec::Mp3, 2, false, 2)]);
        assert_eq!(ranks(&plan), [1]);
        assert!(!plan.default_skipped, "la piste par défaut est la première piste AUDIO");
    }

    fn retry(candidates: &[(usize, u32)], fail_ids: &'static [u32]) -> AudioRetry<u32> {
        let remaining = candidates.iter().map(|&(rank, id)| AudioCandidate { rank, track_id: Some(id) }).collect();
        AudioRetry::new(
            remaining,
            false,
            Box::new(move |start: AudioStart| match start.track_id {
                Some(id) if fail_ids.contains(&id) => Err(ErrorKind::AudioStopped),
                Some(id) => Ok(id),
                None => Ok(0),
            }),
        )
    }

    /// 3.4 GIVEN une première piste refusée à l'ouverture WHEN on bascule THEN la suivante démarre, l'avis devient dû.
    #[test]
    fn given_a_refused_track_when_falling_back_then_the_next_one_starts_and_the_notice_is_due() {
        let mut r = retry(&[(1, 12), (2, 13)], &[]);
        assert!(!r.notice_due());
        assert_eq!(r.next(500_000, false, 80), Some(12));
        assert!(r.notice_due());
        r.notice_given();
        assert!(!r.notice_due(), "un seul avis");
        assert_eq!(r.remaining(), 1);
    }

    /// 3.5 GIVEN des pistes que le lanceur refuse toutes WHEN on bascule THEN on s'arrête sans boucle, sans avis dû.
    #[test]
    fn given_every_spawn_failing_when_falling_back_then_it_gives_up_without_looping() {
        let mut r = retry(&[(1, 1), (2, 2), (3, 3)], &[1, 2, 3]);
        assert_eq!(r.next(0, false, 100), None);
        assert_eq!(r.remaining(), 0);
        assert!(!r.notice_due());
        assert_eq!(r.next(0, false, 100), None, "rien à réessayer");
    }

    /// Le lanceur reçoit la position, la pause et le volume du moment.
    #[test]
    fn given_a_fallback_when_spawning_then_position_pause_and_volume_are_passed() {
        use std::cell::RefCell;
        use std::rc::Rc;
        let seen: Rc<RefCell<Vec<AudioStart>>> = Rc::default();
        let log = Rc::clone(&seen);
        let mut r = AudioRetry::new(
            VecDeque::from([AudioCandidate { rank: 1, track_id: Some(9) }]),
            false,
            Box::new(move |start| {
                log.borrow_mut().push(start);
                Ok(())
            }),
        );
        assert!(r.next(1_250_000, true, 35).is_some());
        assert_eq!(*seen.borrow(), [AudioStart { track_id: Some(9), start_us: 1_250_000, paused: true, volume: 35 }]);
    }
}
