//! Lot S-a (IPC v10) : les autres pistes texte suivent la piste choisie. Un fils compromis ne peut ni les réclamer hors
//! de propos, ni les répéter, ni dépasser les plafonds d'ensemble : la session se ferme.

use utsushi_ipc::limits::*;
use utsushi_ipc::{
    Codec, IpcError, Message, PROTOCOL_VERSION, Peer, Role, Session, SubtitleCue, SubtitleLine, SubtitleSpan,
    decode_frame, encode_frame,
};

fn cues(count: usize, text_len: usize, last: bool) -> Message {
    let line = SubtitleLine { spans: vec![SubtitleSpan::plain(&"a".repeat(text_len))] };
    let cue = SubtitleCue::new(0, 1, vec![line]);
    Message::SubtitleCues { last, cues: vec![cue; count] }
}

fn next(track_id: u32) -> Message {
    Message::SubtitleNextTrack { track_id }
}

fn opened(track_id: u32) -> Session {
    let mut session = Session::new(Peer::Subtitles);
    session.send(&Message::Hello { role: Role::Main }).unwrap();
    session.receive(&Message::Hello { role: Role::Analyze }).unwrap();
    session
        .send(&Message::OpenSubtitles { epoch: 1, file_handle: 7, aux_handle: 0, track_id, format_hint: Codec::Srt })
        .unwrap();
    session
}

#[test]
fn given_the_new_messages_when_encoded_then_they_round_trip_and_bad_fields_are_refused() {
    const { assert!(PROTOCOL_VERSION >= 10) };
    for message in [next(4), Message::SubtitleTracksDone] {
        let mut frame = Vec::new();
        encode_frame(&message, &mut frame).unwrap();
        assert_eq!(decode_frame(&frame[4..]), Ok(message));
    }
    assert!(encode_frame(&next(0), &mut Vec::new()).is_err());
}

#[test]
fn given_a_track_session_when_extra_tracks_follow_then_the_sequence_is_enforced() {
    let mut session = opened(3);
    session.receive(&cues(1, 3, true)).unwrap();
    session.receive(&next(2)).unwrap();
    session.receive(&cues(1, 3, false)).unwrap();
    session.receive(&cues(1, 3, true)).unwrap();
    session.receive(&Message::SubtitleTracksDone).unwrap();
    assert!(session.receive(&next(5)).is_err(), "plus rien après la fin");
}

#[test]
fn given_hostile_extra_tracks_when_received_then_the_session_refuses_them() {
    let after_primary = |track_id| {
        let mut session = opened(track_id);
        session.receive(&cues(1, 3, true)).unwrap();
        session
    };
    // Avant la fin de la piste choisie, ou pour un fichier externe (track 0).
    assert!(opened(3).receive(&next(2)).is_err());
    assert!(opened(3).receive(&Message::SubtitleTracksDone).is_err());
    assert!(after_primary(0).receive(&next(2)).is_err());
    // La piste choisie, une piste répétée, des cues sans piste annoncée.
    assert!(after_primary(3).receive(&next(3)).is_err());
    let mut session = after_primary(3);
    session.receive(&next(2)).unwrap();
    session.receive(&cues(1, 3, true)).unwrap();
    assert!(session.receive(&next(2)).is_err());
    assert!(after_primary(3).receive(&cues(1, 3, true)).is_err());
    // Plus de pistes que la borne.
    let mut session = after_primary(1);
    for id in 0..MAX_SUBTITLE_EXTRA_TRACKS as u32 {
        session.receive(&next(id + 2)).unwrap();
        session.receive(&cues(0, 0, true)).unwrap();
    }
    assert!(session.receive(&next(1_000)).is_err());
}

#[test]
fn given_extra_tracks_when_their_total_exceeds_the_set_caps_then_the_session_closes() {
    // Cues : chaque piste reste sous le plafond d'une piste, l'ensemble le dépasse.
    let mut session = opened(1);
    let mut refused = None;
    'tracks: for id in 0..4u32 {
        if id > 0 {
            session.receive(&next(id + 1)).unwrap();
        }
        for batch in 0..100 {
            let message = cues(MAX_CUES_PER_FRAME.min(500), 1, batch == 99);
            if let Err(error) = session.receive(&message) {
                refused = Some(error);
                break 'tracks;
            }
        }
    }
    assert_eq!(refused, Some(IpcError::InvalidField("set_cues")));
    assert_eq!(MAX_SUBTITLE_SET_CUES, 100_000);
    assert_eq!(MAX_SUBTITLE_SET_BYTES, 16 * 1024 * 1024);
}

/// Une ouverture refusée (hors séquence) ne change rien : la piste choisie reste celle de l'ouverture acceptée.
#[test]
fn given_a_refused_second_open_when_extra_tracks_follow_then_the_primary_track_is_unchanged() {
    let mut session = opened(3);
    let again =
        Message::OpenSubtitles { epoch: 2, file_handle: 7, aux_handle: 0, track_id: 4, format_hint: Codec::Srt };
    assert!(matches!(session.send(&again), Err(IpcError::OutOfSequence { .. })));
    session.receive(&cues(1, 3, true)).unwrap();
    session.receive(&next(4)).expect("la piste 4 est une autre piste");
    session.receive(&cues(1, 3, true)).unwrap();
    assert!(session.receive(&next(3)).is_err(), "la piste 3 reste la piste choisie");
}
