//! Tests TDD du contrat IPC v4 (lot son S.1 : CS1, CS2).
//! Vérifie la version 4 sans négociation, les champs audio bornés de `TrackInfo`,
//! `StatsReply.audio_bitrate_bps`, les messages audio (`AudioRingInit`, `AudioBlockReady`,
//! `AudioBlockRelease`, `SelectAudioTrack`) et l'automate `Session` pour `Peer::Audio`.

use utsushi_ipc::{
    AudioRingInit, Codec, Container, ErrorCode, IpcError, Kind, Message, Peer, ProbeInfo, Role, SeekMode, Session,
    State, Title, TrackInfo, TrackKind, Verdict, decode_frame, encode_frame, limits::*,
};

fn aller_retour(msg: &Message) -> Message {
    let mut buf = Vec::new();
    encode_frame(msg, &mut buf).expect("encodage valide");
    let len = u32::from_le_bytes(buf[..4].try_into().unwrap()) as usize;
    assert_eq!(len, buf.len() - 4);
    decode_frame(&buf[4..]).expect("decodage valide")
}

#[test]
fn version_v4_sans_negociation() {
    // Une trame Hello annonçant la version 3 (ancienne) ou 5 (future) est refusée (CS2).
    for bad_ver in [0u16, 1, 2, 3, 4, 5, 6, 7, 8, utsushi_ipc::PROTOCOL_VERSION + 1, u16::MAX] {
        let mut frame = Vec::new();
        frame.push(1); // Kind::Hello
        frame.extend_from_slice(b"UTSU");
        frame.extend_from_slice(&bad_ver.to_le_bytes());
        frame.push(4); // Role::Audio
        assert_eq!(decode_frame(&frame), Err(IpcError::UnsupportedVersion(bad_ver)));
    }
}

#[test]
fn aller_retour_messages_audio_v4() {
    let msgs = [
        Message::Hello { role: Role::Audio },
        Message::StatsReply { epoch: 2, video_bitrate_bps: 4_000_000, audio_bitrate_bps: 320_000 },
        Message::AudioRingInit(AudioRingInit {
            epoch: 1,
            handle: 0x1234,
            capacity_bytes: 256 * 1024,
            sample_rate: 48_000,
            channels: 2,
            decoder: "synth-pcm".to_string(),
        }),
        Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 960, pts_us: 20_000 },
        Message::AudioBlockRelease { epoch: 1, offset_bytes: 0, frames: 960 },
        Message::SelectAudioTrack { epoch: 1, track_id: 2 },
        Message::Probe(ProbeInfo {
            container: Container::Flac,
            duration_ms: 120_000,
            video: None,
            tracks: vec![TrackInfo {
                kind: TrackKind::Audio,
                language: Some(*b"fra"),
                title: Title::sanitized("Piste 1"),
                codec: Codec::Flac,
                channels: 6,
                sample_rate: 48_000,
                default: true,
                track_id: 0,
                forced: false,
                hearing_impaired: false,
            }],
            chapters: vec![],
        }),
    ];
    for msg in &msgs {
        assert_eq!(&aller_retour(msg), msg);
    }
}

#[test]
fn cs2_bornes_audio_rejetees() {
    let base = AudioRingInit {
        epoch: 1,
        handle: 0x42,
        capacity_bytes: 65_536,
        sample_rate: 48_000,
        channels: 2,
        decoder: "synth".to_string(),
    };

    // sample_rate hors [8000, 384000]
    for bad_rate in [0, 7_999, 384_001, u32::MAX] {
        let m = Message::AudioRingInit(AudioRingInit { sample_rate: bad_rate, ..base.clone() });
        assert_eq!(m.validate(), Err(IpcError::InvalidField("sample_rate")));
    }
    // channels == 0 ou > 8
    for bad_ch in [0u8, 9, 255] {
        let m = Message::AudioRingInit(AudioRingInit { channels: bad_ch, ..base.clone() });
        assert_eq!(m.validate(), Err(IpcError::InvalidField("channels")));
    }
    // capacity_bytes == 0 ou > 4 Mio
    for bad_cap in [0u32, MAX_AUDIO_RING_BYTES + 1, u32::MAX] {
        let m = Message::AudioRingInit(AudioRingInit { capacity_bytes: bad_cap, ..base.clone() });
        assert_eq!(m.validate(), Err(IpcError::InvalidField("capacity_bytes")));
    }
    // TrackInfo audio hors bornes
    let bad_track_ch = ProbeInfo {
        container: Container::Mp4,
        duration_ms: 1000,
        video: None,
        tracks: vec![TrackInfo {
            kind: TrackKind::Audio,
            language: None,
            title: Title::default(),
            codec: Codec::Aac,
            channels: 9,
            sample_rate: 48_000,
            default: false,
            track_id: 0,
            forced: false,
            hearing_impaired: false,
        }],
        chapters: vec![],
    };
    assert_eq!(Message::Probe(bad_track_ch).validate(), Err(IpcError::InvalidField("channels")));

    let bad_track_sr = ProbeInfo {
        container: Container::Mp4,
        duration_ms: 1000,
        video: None,
        tracks: vec![TrackInfo {
            kind: TrackKind::Audio,
            language: None,
            title: Title::default(),
            codec: Codec::Aac,
            channels: 2,
            sample_rate: 4_000,
            default: false,
            track_id: 0,
            forced: false,
            hearing_impaired: false,
        }],
        chapters: vec![],
    };
    assert_eq!(Message::Probe(bad_track_sr).validate(), Err(IpcError::InvalidField("sample_rate")));

    // SelectAudioTrack hors MAX_TRACKS
    assert_eq!(Message::SelectAudioTrack { epoch: 1, track_id: 0 }.validate(), Err(IpcError::InvalidField("track_id")));
}

#[test]
fn session_peer_audio_cycle_complet() {
    let mut s = Session::new(Peer::Audio);
    assert_eq!(s.state(), State::AwaitMainHello);

    s.send(&Message::Hello { role: Role::Main }).unwrap();
    assert_eq!(s.receive(&Message::Hello { role: Role::Audio }), Ok(Verdict::Deliver));
    assert_eq!(s.state(), State::Idle);

    s.send(&Message::Open { epoch: 1, file_handle: 0x10, start_us: 0 }).unwrap();
    assert_eq!(s.state(), State::AwaitAudioRingInit);

    let ring = AudioRingInit {
        epoch: 1,
        handle: 0x20,
        capacity_bytes: 65_536,
        sample_rate: 48_000,
        channels: 2,
        decoder: "synth-pcm".to_string(),
    };
    assert_eq!(s.receive(&Message::AudioRingInit(ring)), Ok(Verdict::Deliver));
    assert_eq!(s.state(), State::Streaming);

    // Bloc valide (offset 0, 960 frames * 2 ch * 4 octets = 7680 <= 65536)
    assert_eq!(
        s.receive(&Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 960, pts_us: 0 }),
        Ok(Verdict::Deliver)
    );
    s.send(&Message::AudioBlockRelease { epoch: 1, offset_bytes: 0, frames: 960 }).unwrap();
    s.send(&Message::SelectAudioTrack { epoch: 1, track_id: 1 }).unwrap();
    s.send(&Message::Seek { epoch: 2, mode: SeekMode::Precise, target_us: 500_000 }).unwrap();
    // Message d'époque 1 périmé après seek
    assert_eq!(
        s.receive(&Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 960, pts_us: 20_000 }),
        Ok(Verdict::Stale)
    );
    // Le fils répond à la sélection (époque 1) avant de passer à l'époque 2.
    let reply = Message::AudioTrackReply {
        epoch: 1,
        track_id: 1,
        code: Some(ErrorCode::NotSupported),
        sample_rate: 0,
        channels: 0,
    };
    assert_eq!(s.receive(&reply), Ok(Verdict::Deliver));
    assert_eq!(s.receive(&Message::Eos { epoch: 2 }), Ok(Verdict::Deliver));
    assert_eq!(s.state(), State::EndOfStream);

    // Un bloc qui déborde la capacité du tampon ferme la session
    let mut s2 = Session::new(Peer::Audio);
    s2.send(&Message::Hello { role: Role::Main }).unwrap();
    s2.receive(&Message::Hello { role: Role::Audio }).unwrap();
    s2.send(&Message::Open { epoch: 1, file_handle: 0x10, start_us: 0 }).unwrap();
    s2.receive(&Message::AudioRingInit(AudioRingInit {
        epoch: 1,
        handle: 0x20,
        capacity_bytes: 4096,
        sample_rate: 48_000,
        channels: 2,
        decoder: "synth".to_string(),
    }))
    .unwrap();
    let err = s2.receive(&Message::AudioBlockReady { epoch: 1, offset_bytes: 4000, frames: 100, pts_us: 0 });
    assert_eq!(err, Err(IpcError::InvalidField("audio_block")));
    assert_eq!(s2.state(), State::Closed);

    // Error ferme proprement la session
    let mut s3 = Session::new(Peer::Audio);
    s3.send(&Message::Hello { role: Role::Main }).unwrap();
    s3.receive(&Message::Hello { role: Role::Audio }).unwrap();
    assert_eq!(s3.receive(&Message::Error { code: ErrorCode::UnsupportedFormat }), Ok(Verdict::Deliver));
    assert_eq!(s3.state(), State::Closed);
    assert_eq!(s3.send(&Message::Open { epoch: 1, file_handle: 0x10, start_us: 0 }), Err(IpcError::SessionClosed));
    assert_eq!(
        Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 1, pts_us: 0 }.kind(),
        Kind::AudioBlockReady
    );
}

fn open_audio_session() -> Session {
    let mut s = Session::new(Peer::Audio);
    s.send(&Message::Hello { role: Role::Main }).unwrap();
    s.receive(&Message::Hello { role: Role::Audio }).unwrap();
    s.send(&Message::Open { epoch: 1, file_handle: 0x10, start_us: 0 }).unwrap();
    s.receive(&Message::AudioRingInit(AudioRingInit {
        epoch: 1,
        handle: 0x20,
        capacity_bytes: 65_536,
        sample_rate: 48_000,
        channels: 2,
        decoder: "synth-pcm".to_string(),
    }))
    .unwrap();
    s
}

#[test]
fn session_audio_rafale_au_dela_de_la_borne() {
    let mut s = open_audio_session();
    for i in 0..MAX_AUDIO_PENDING_BLOCKS {
        let offset = ((i as u32) * 1024) % 65_536;
        assert_eq!(
            s.receive(&Message::AudioBlockReady {
                epoch: 1,
                offset_bytes: offset,
                frames: 128,
                pts_us: (i as i64) * 10_000,
            }),
            Ok(Verdict::Deliver)
        );
    }
    assert_eq!(s.audio_pending_count(), MAX_AUDIO_PENDING_BLOCKS);
    // Un bloc supplémentaire sans AudioBlockRelease dépasse la borne et ferme la session.
    let err = s.receive(&Message::AudioBlockReady {
        epoch: 1,
        offset_bytes: 0,
        frames: 128,
        pts_us: (MAX_AUDIO_PENDING_BLOCKS as i64) * 10_000,
    });
    assert_eq!(err, Err(IpcError::AudioQueueFull));
    assert_eq!(s.state(), State::Closed);
}

#[test]
fn session_audio_liberation_bloc_inconnu_ou_deja_libere() {
    let mut s = open_audio_session();

    // Libération d'un bloc jamais annoncé -> refusée, la session reste active.
    assert_eq!(
        s.send(&Message::AudioBlockRelease { epoch: 1, offset_bytes: 0, frames: 960 }),
        Err(IpcError::AudioBlockNotPending { offset_bytes: 0, frames: 960 })
    );
    assert_eq!(s.state(), State::Streaming);

    // Annonce d'un bloc puis libération valide.
    assert_eq!(
        s.receive(&Message::AudioBlockReady { epoch: 1, offset_bytes: 1024, frames: 960, pts_us: 0 }),
        Ok(Verdict::Deliver)
    );
    assert_eq!(s.audio_pending_count(), 1);
    // Libération avec mauvais offset ou mauvais frames -> refusée.
    assert_eq!(
        s.send(&Message::AudioBlockRelease { epoch: 1, offset_bytes: 0, frames: 960 }),
        Err(IpcError::AudioBlockNotPending { offset_bytes: 0, frames: 960 })
    );
    assert_eq!(
        s.send(&Message::AudioBlockRelease { epoch: 1, offset_bytes: 1024, frames: 480 }),
        Err(IpcError::AudioBlockNotPending { offset_bytes: 1024, frames: 480 })
    );
    assert_eq!(s.audio_pending_count(), 1);

    // Libération exacte -> acceptée.
    assert_eq!(s.send(&Message::AudioBlockRelease { epoch: 1, offset_bytes: 1024, frames: 960 }), Ok(()));
    assert_eq!(s.audio_pending_count(), 0);

    // Seconde libération du même bloc (déjà libéré) -> refusée.
    assert_eq!(
        s.send(&Message::AudioBlockRelease { epoch: 1, offset_bytes: 1024, frames: 960 }),
        Err(IpcError::AudioBlockNotPending { offset_bytes: 1024, frames: 960 })
    );
}
