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
        forced: false,
        hearing_impaired: false,
    }
}

fn streaming_audio_session() -> Session {
    streaming_audio_session_with(2)
}

fn streaming_audio_session_with(channels: u8) -> Session {
    let mut s = Session::new(Peer::Audio);
    s.send(&Message::Hello { role: Role::Main }).unwrap();
    s.receive(&Message::Hello { role: Role::Audio }).unwrap();
    s.send(&Message::OpenAudio { epoch: 1, file_handle: 0x10, start_us: 0, track_id: 2 }).unwrap();
    let init = AudioRingInit {
        epoch: 1,
        handle: 0x20,
        capacity_bytes: 64 * 1024,
        sample_rate: 48_000,
        channels,
        decoder: "ZZ-TEST".to_string(),
    };
    s.receive(&Message::AudioRingInit(init)).unwrap();
    s
}

#[test]
fn given_v6_when_hello_of_another_version_then_refused() {
    // Le contrat v6 (P.2b) vit toujours ; la version courante est la 7 (T.2a), qui refuse donc un Hello v6.
    const { assert!(PROTOCOL_VERSION >= 6) };
    for bad in [0u16, 1, 4, 5, 6, PROTOCOL_VERSION + 1, u16::MAX] {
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
        tracks: (1..=u32::from(MAX_TRACKS)).map(|id| TrackInfo { track_id: id, ..track.clone() }).collect(),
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
    s.send(&Message::SelectAudioTrack { epoch: 1, track_id: 3 }).unwrap();
    s.send(&Message::Seek { epoch: 2, mode: utsushi_ipc::SeekMode::Precise, target_us: 0 }).unwrap();
    let older = Message::AudioTrackReply { epoch: 1, track_id: 3, code: None, sample_rate: 44_100, channels: 2 };
    assert_eq!(s.receive(&older), Ok(Verdict::Deliver), "la réponse d'avant le saut est livrée : le format a changé");
    // Réponse d'une époque future : refus et fermeture de la session.
    let mut s = streaming_audio_session();
    s.send(&Message::SelectAudioTrack { epoch: 1, track_id: 3 }).unwrap();
    let future = Message::AudioTrackReply { epoch: 3, track_id: 3, code: None, sample_rate: 44_100, channels: 2 };
    assert!(matches!(s.receive(&future), Err(IpcError::EpochFromFuture { current: 1, got: 3 })));
}

fn reply(channels: u8) -> Message {
    Message::AudioTrackReply { epoch: 1, track_id: 3, code: None, sample_rate: 48_000, channels }
}

/// Un bloc de `frames` trames tout au bout du tampon de 64 Kio, à `channels` canaux.
fn last_block(channels: u32, frames: u32) -> (u32, u32) {
    (64 * 1024 - frames * channels * 4, frames)
}

/// GIVEN un tampon annoncé en mono WHEN la bascule passe en stéréo THEN un bloc stéréo qui déborde du tampon est refusé
/// (bornes réelles) et un bloc stéréo valide accepté ; refus de bloc = session fermée.
#[test]
fn given_mono_to_stereo_switch_when_a_block_overflows_the_ring_then_it_is_refused() {
    let mut s = streaming_audio_session_with(1);
    s.send(&Message::SelectAudioTrack { epoch: 1, track_id: 3 }).unwrap();
    assert_eq!(s.receive(&reply(2)), Ok(Verdict::Deliver));
    // Valide en mono (4 octets par trame) mais hors tampon en stéréo.
    let (offset, frames) = (64 * 1024 - 960 * 4, 960);
    let block = Message::AudioBlockReady { epoch: 1, offset_bytes: offset, frames, pts_us: 0 };
    assert!(matches!(s.receive(&block), Err(IpcError::InvalidField("audio_block"))));
    let mut s = streaming_audio_session_with(1);
    s.send(&Message::SelectAudioTrack { epoch: 1, track_id: 3 }).unwrap();
    s.receive(&reply(2)).unwrap();
    let (offset, frames) = last_block(2, 960);
    let ok = Message::AudioBlockReady { epoch: 1, offset_bytes: offset, frames, pts_us: 0 };
    assert_eq!(s.receive(&ok), Ok(Verdict::Deliver));
}

/// GIVEN une lecture stéréo WHEN la bascule passe en mono THEN un bloc mono valide près de la fin du tampon est accepté,
/// et le bloc stéréo encore en vol se libère avec son propre format pendant et après la bascule.
#[test]
fn given_stereo_to_mono_switch_when_blocks_are_in_flight_then_each_block_keeps_its_own_format() {
    let mut s = streaming_audio_session_with(2);
    let (old_offset, old_frames) = last_block(2, 960);
    let old = Message::AudioBlockReady { epoch: 1, offset_bytes: old_offset, frames: old_frames, pts_us: 0 };
    assert_eq!(s.receive(&old), Ok(Verdict::Deliver));
    s.send(&Message::SelectAudioTrack { epoch: 1, track_id: 3 }).unwrap();
    assert_eq!(s.receive(&reply(1)), Ok(Verdict::Deliver));
    // Bloc mono valide près de la fin du tampon : accepté (il serait refusé avec l'ancien nombre de canaux).
    let mono = Message::AudioBlockReady { epoch: 1, offset_bytes: 64 * 1024 - 1500 * 4, frames: 1500, pts_us: 20_000 };
    assert_eq!(s.receive(&mono), Ok(Verdict::Deliver));
    // Libérations : l'ancien bloc stéréo (format d'origine) puis le bloc mono.
    s.send(&Message::AudioBlockRelease { epoch: 1, offset_bytes: old_offset, frames: old_frames })
        .expect("ancien bloc");
    s.send(&Message::AudioBlockRelease { epoch: 1, offset_bytes: 64 * 1024 - 1500 * 4, frames: 1500 })
        .expect("bloc mono");
    assert_eq!(s.audio_pending_count(), 0);
}

/// GIVEN une réponse de refus WHEN elle arrive THEN le format du tampon ne change pas.
#[test]
fn given_a_refused_selection_when_the_reply_arrives_then_the_block_format_is_unchanged() {
    let mut s = streaming_audio_session_with(2);
    s.send(&Message::SelectAudioTrack { epoch: 1, track_id: 3 }).unwrap();
    let refused = Message::AudioTrackReply {
        epoch: 1,
        track_id: 3,
        code: Some(ErrorCode::UnsupportedAudio),
        sample_rate: 0,
        channels: 0,
    };
    assert_eq!(s.receive(&refused), Ok(Verdict::Deliver));
    let mono_only_fits =
        Message::AudioBlockReady { epoch: 1, offset_bytes: 64 * 1024 - 960 * 4, frames: 960, pts_us: 0 };
    assert!(matches!(s.receive(&mono_only_fits), Err(IpcError::InvalidField("audio_block"))));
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
        Peer::Audio | Peer::AudioMeasure => Role::Audio,
        Peer::Subtitles => Role::Analyze,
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

/// Hostile : deux pistes d'un même identifiant non nul rendent la sonde invalide ; zéro (inconnu) peut se répéter ;
/// `forget_duplicate_track_ids` remet à zéro toutes les pistes en doublon.
#[test]
fn given_duplicate_track_ids_when_validated_then_refused_and_forgettable() {
    let probe = |ids: [u32; 3]| ProbeInfo {
        container: Container::Mkv,
        duration_ms: 1,
        video: None,
        tracks: ids.iter().map(|&id| audio_track(id)).collect(),
        chapters: Vec::new(),
    };
    assert!(Message::Probe(probe([2, 3, 2])).validate().is_err());
    assert!(Message::Probe(probe([0, 0, 5])).validate().is_ok());
    let mut p = probe([2, 3, 2]);
    utsushi_ipc::forget_duplicate_track_ids(&mut p.tracks);
    let ids: Vec<u32> = p.tracks.iter().map(|t| t.track_id).collect();
    assert_eq!(ids, [0, 3, 0]);
    assert!(Message::Probe(p).validate().is_ok());
}

// --- Revue #236 : une réponse de sélection n'est livrée que si elle répond à la sélection envoyée -----------------

fn select(s: &mut Session, epoch: u32, track_id: u32) {
    s.send(&Message::SelectAudioTrack { epoch, track_id }).expect("sélection");
}

fn ok_reply(epoch: u32, track_id: u32, channels: u8) -> Message {
    Message::AudioTrackReply { epoch, track_id, code: None, sample_rate: 48_000, channels }
}

/// Hostile : une réponse non sollicitée ferme la session et ne change pas le format des blocs.
#[test]
fn given_an_unsolicited_track_reply_when_received_then_the_session_closes_without_changing_the_format() {
    let mut s = streaming_audio_session_with(2);
    assert!(matches!(s.receive(&ok_reply(1, 3, 6)), Err(IpcError::OutOfSequence { .. })));
    assert_eq!(s.receive(&ok_reply(1, 3, 6)), Err(IpcError::SessionClosed), "session fermée");
}

/// Hostile : une seconde réponse (doublon) à une seule sélection est refusée.
#[test]
fn given_a_duplicated_track_reply_when_received_then_the_second_one_is_refused() {
    let mut s = streaming_audio_session_with(2);
    select(&mut s, 1, 3);
    assert_eq!(s.receive(&ok_reply(1, 3, 1)), Ok(Verdict::Deliver));
    assert!(matches!(s.receive(&ok_reply(1, 3, 6)), Err(IpcError::OutOfSequence { .. })));
}

/// Hostile : une réponse d'une autre piste ou d'une autre époque que celles de la sélection est refusée.
#[test]
fn given_a_reply_for_another_track_or_epoch_when_received_then_it_is_refused() {
    for (epoch, track_id) in [(1u32, 9u32), (0, 3)] {
        let mut s = streaming_audio_session_with(2);
        select(&mut s, 1, 3);
        assert!(s.receive(&ok_reply(epoch, track_id, 1)).is_err(), "({epoch}, {track_id})");
    }
    let mut s = streaming_audio_session_with(2);
    select(&mut s, 1, 3);
    assert!(matches!(s.receive(&ok_reply(5, 3, 1)), Err(IpcError::EpochFromFuture { current: 1, got: 5 })));
}

/// Une seconde sélection avant la réponse à la première est refusée par l'émetteur.
#[test]
fn given_a_select_in_flight_when_another_is_sent_then_it_is_refused() {
    let mut s = streaming_audio_session_with(2);
    select(&mut s, 1, 3);
    assert!(s.send(&Message::SelectAudioTrack { epoch: 1, track_id: 4 }).is_err());
}

/// Un fils honnête répond avant de passer à la nouvelle époque : un bloc ou un `Eos` d'époque 2 avant la réponse
/// d'époque 1 est refusé ; après la réponse, tout reprend.
#[test]
fn given_a_select_in_flight_across_a_seek_when_a_newer_epoch_block_arrives_first_then_it_is_refused() {
    let block = |epoch| Message::AudioBlockReady { epoch, offset_bytes: 0, frames: 480, pts_us: 0 };
    let mut s = streaming_audio_session_with(2);
    select(&mut s, 1, 3);
    s.send(&Message::Seek { epoch: 2, mode: utsushi_ipc::SeekMode::Precise, target_us: 0 }).unwrap();
    assert_eq!(s.receive(&block(1)), Ok(Verdict::Stale), "un bloc de l'ancienne époque est jeté");
    assert!(matches!(s.receive(&block(2)), Err(IpcError::OutOfSequence { .. })));
    let mut s = streaming_audio_session_with(2);
    select(&mut s, 1, 3);
    s.send(&Message::Seek { epoch: 2, mode: utsushi_ipc::SeekMode::Precise, target_us: 0 }).unwrap();
    assert!(matches!(s.receive(&Message::Eos { epoch: 2 }), Err(IpcError::OutOfSequence { .. })));
    let mut s = streaming_audio_session_with(2);
    select(&mut s, 1, 3);
    s.send(&Message::Seek { epoch: 2, mode: utsushi_ipc::SeekMode::Precise, target_us: 0 }).unwrap();
    assert_eq!(s.receive(&ok_reply(1, 3, 1)), Ok(Verdict::Deliver));
    assert_eq!(s.receive(&block(2)), Ok(Verdict::Deliver));
}
