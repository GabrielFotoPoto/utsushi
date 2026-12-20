//! Tests TDD du contrat IPC v6 (lot P.2b, `docs/LOT-PISTES-AUDIO.md`) : identifiant de piste du conteneur
//! (`TrackInfo::track_id`), `OpenAudio`, `SelectAudioTrack { epoch, track_id }` et `AudioTrackReply`.
use utsushi_ipc::limits::{MAX_FRAME_LEN, MAX_TRACKS};
use utsushi_ipc::{
    AudioRingInit, Codec, Container, ErrorCode, IpcError, Message, PROTOCOL_VERSION, Peer, ProbeInfo, Role, Session,
    Title, TrackInfo, TrackKind, Verdict, decode_frame, encode_frame,
};

fn aller_retour(msg: &Message) -> Message {
    let mut buf = Vec::new();
    encode_frame(msg, &mut buf).expect("encodage valide");
    decode_frame(&buf[4..]).expect("décodage valide")
}

fn audio_track(track_id: u32) -> TrackInfo {
    TrackInfo {
        kind: TrackKind::Audio,
        language: Some(*b"fra"),
        title: Title::sanitized("ZZ-TEST"),
        codec: Codec::Eac3,
        channels: 6,
        sample_rate: 48_000,
        default: true,
        track_id,
    }
}

fn streaming_audio_session() -> Session {
    let mut s = Session::new(Peer::Audio);
    s.send(&Message::Hello { role: Role::Main }).unwrap();
    s.receive(&Message::Hello { role: Role::Audio }).unwrap();
    s.send(&Message::OpenAudio { epoch: 1, file_handle: 0x10, start_us: 0, track_id: 2 }).unwrap();
    let init = AudioRingInit {
        epoch: 1,
        handle: 0x20,
        capacity_bytes: 64 * 1024,
        sample_rate: 48_000,
        channels: 2,
        decoder: "ZZ-TEST".to_string(),
    };
    s.receive(&Message::AudioRingInit(init)).unwrap();
    s
}

#[test]
fn given_v6_when_hello_of_another_version_then_refused() {
    assert_eq!(PROTOCOL_VERSION, 6);
    for bad in [0u16, 1, 4, 5, 7, u16::MAX] {
        let mut frame = vec![1];
        frame.extend_from_slice(b"UTSU");
        frame.extend_from_slice(&bad.to_le_bytes());
        frame.push(4);
        assert_eq!(decode_frame(&frame), Err(IpcError::UnsupportedVersion(bad)));
    }
}

#[test]
fn given_tracks_with_ids_when_probe_round_trips_then_ids_are_kept() {
    let probe = ProbeInfo {
        container: Container::Mkv,
        duration_ms: 1000,
        video: None,
        tracks: vec![audio_track(2), audio_track(0), audio_track(u32::MAX)],
        chapters: Vec::new(),
    };
    let msg = Message::Probe(probe);
    assert_eq!(aller_retour(&msg), msg);
}

#[test]
fn given_64_titled_tracks_when_probe_encoded_then_it_fits_the_probe_frame_limit() {
    let mut track = audio_track(1);
    track.title = Title::sanitized(&"é".repeat(32));
    let probe = ProbeInfo {
        container: Container::Mkv,
        duration_ms: 1,
        video: None,
        tracks: vec![track; usize::from(MAX_TRACKS)],
        chapters: Vec::new(),
    };
    let mut buf = Vec::new();
    encode_frame(&Message::Probe(probe), &mut buf).expect("encodage");
    assert!(buf.len() - 4 <= MAX_FRAME_LEN, "{}", buf.len());
}

#[test]
fn given_select_audio_track_when_round_trips_then_track_id_is_kept_and_zero_is_refused() {
    let msg = Message::SelectAudioTrack { epoch: 3, track_id: 7 };
    assert_eq!(aller_retour(&msg), msg);
    let zero = Message::SelectAudioTrack { epoch: 3, track_id: 0 };
    assert!(matches!(zero.validate(), Err(IpcError::InvalidField("track_id"))));
    let mut buf = Vec::new();
    assert!(encode_frame(&zero, &mut buf).is_err());
    // Trame forgée : track_id = 0 refusé aussi au décodage.
    let mut forged = vec![15u8]; // Kind::SelectAudioTrack
    forged.extend_from_slice(&3u32.to_le_bytes());
    forged.extend_from_slice(&0u32.to_le_bytes());
    assert!(decode_frame(&forged).is_err());
}

#[test]
fn given_open_audio_when_round_trips_then_fields_are_kept_and_bounds_apply() {
    let msg = Message::OpenAudio { epoch: 1, file_handle: 0x1A4, start_us: 5_000_000, track_id: 9 };
    assert_eq!(aller_retour(&msg), msg);
    for bad in [
        Message::OpenAudio { epoch: 1, file_handle: 0, start_us: 0, track_id: 1 },
        Message::OpenAudio { epoch: 1, file_handle: 0x10, start_us: -1, track_id: 1 },
        Message::OpenAudio { epoch: 1, file_handle: 0x10, start_us: 0, track_id: 0 },
    ] {
        assert!(bad.validate().is_err(), "{bad:?}");
    }
}

#[test]
fn given_audio_track_reply_when_round_trips_then_ok_and_refused_forms_are_kept() {
    let ok = Message::AudioTrackReply { epoch: 1, track_id: 2, code: None, sample_rate: 48_000, channels: 6 };
    assert_eq!(aller_retour(&ok), ok);
    let refused = Message::AudioTrackReply {
        epoch: 1,
        track_id: 2,
        code: Some(ErrorCode::UnsupportedAudio),
        sample_rate: 0,
        channels: 0,
    };
    assert_eq!(aller_retour(&refused), refused);
    // Un succès sans format, ou un refus avec format, est incohérent.
    assert!(
        Message::AudioTrackReply { epoch: 1, track_id: 2, code: None, sample_rate: 0, channels: 0 }.validate().is_err()
    );
    assert!(
        Message::AudioTrackReply {
            epoch: 1,
            track_id: 2,
            code: Some(ErrorCode::CorruptMedia),
            sample_rate: 48_000,
            channels: 2
        }
        .validate()
        .is_err()
    );
    assert!(
        Message::AudioTrackReply { epoch: 1, track_id: 0, code: None, sample_rate: 48_000, channels: 2 }
            .validate()
            .is_err()
    );
    assert!(
        Message::AudioTrackReply { epoch: 1, track_id: 2, code: None, sample_rate: 48_000, channels: 9 }
            .validate()
            .is_err()
    );
}

#[test]
fn given_audio_peer_when_open_audio_then_ring_init_then_select_and_reply_flow_in_the_session() {
    let mut s = streaming_audio_session();
    s.send(&Message::SelectAudioTrack { epoch: 1, track_id: 3 }).expect("sélection");
    let reply = Message::AudioTrackReply { epoch: 1, track_id: 3, code: None, sample_rate: 44_100, channels: 2 };
    assert_eq!(s.receive(&reply), Ok(Verdict::Deliver));
    // Réponse d'une époque périmée : ignorée sans fermer la session ; époque future : refus.
    let mut s = streaming_audio_session();
    s.send(&Message::Seek { epoch: 2, mode: utsushi_ipc::SeekMode::Precise, target_us: 0 }).unwrap();
    let stale = Message::AudioTrackReply { epoch: 1, track_id: 3, code: None, sample_rate: 44_100, channels: 2 };
    assert_eq!(s.receive(&stale), Ok(Verdict::Stale));
}

#[test]
fn given_a_session_not_for_audio_when_open_audio_or_select_or_reply_then_refused() {
    for peer in [Peer::Analyze, Peer::Decode] {
        let mut s = Session::new(peer);
        s.send(&Message::Hello { role: Role::Main }).unwrap();
        s.receive(&Message::Hello { role: peer_role(peer) }).unwrap();
        assert!(s.send(&Message::OpenAudio { epoch: 1, file_handle: 0x10, start_us: 0, track_id: 1 }).is_err());
        let reply = Message::AudioTrackReply { epoch: 1, track_id: 1, code: None, sample_rate: 48_000, channels: 2 };
        assert!(s.receive(&reply).is_err());
    }
}

fn peer_role(peer: Peer) -> Role {
    match peer {
        Peer::Analyze => Role::Analyze,
        Peer::Decode => Role::Decode,
        Peer::Audio => Role::Audio,
    }
}

#[test]
fn given_select_before_the_ring_init_or_with_a_future_epoch_when_sent_then_refused() {
    let mut s = Session::new(Peer::Audio);
    s.send(&Message::Hello { role: Role::Main }).unwrap();
    s.receive(&Message::Hello { role: Role::Audio }).unwrap();
    s.send(&Message::OpenAudio { epoch: 1, file_handle: 0x10, start_us: 0, track_id: 2 }).unwrap();
    assert!(s.send(&Message::SelectAudioTrack { epoch: 1, track_id: 3 }).is_err());
    let mut s = streaming_audio_session();
    assert!(s.send(&Message::SelectAudioTrack { epoch: 9, track_id: 3 }).is_err());
}

#[test]
fn given_open_audio_twice_when_sent_then_second_is_out_of_sequence() {
    let mut s = streaming_audio_session();
    assert!(s.send(&Message::OpenAudio { epoch: 2, file_handle: 0x10, start_us: 0, track_id: 2 }).is_err());
}
