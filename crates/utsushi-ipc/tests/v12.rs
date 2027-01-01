//! Contrat IPC v12 (#7) : mesure de volume EBU R128 (`MeasureAudio` et `AudioLoudness`).

use utsushi_ipc::limits::{MAX_LOUDNESS_LUFS, MAX_TRUE_PEAK_DBTP, MIN_LOUDNESS_LUFS, MIN_TRUE_PEAK_DBTP};
use utsushi_ipc::{
    IpcError, Kind, Message, PROTOCOL_VERSION, Peer, Role, Session, State, Verdict, decode_frame, encode_frame,
};

fn round_trip(msg: &Message) -> Message {
    let mut bytes = Vec::new();
    encode_frame(msg, &mut bytes).expect("encodage valide");
    decode_frame(&bytes[4..]).expect("décodage valide")
}

#[test]
fn protocol_version_est_12() {
    assert_eq!(PROTOCOL_VERSION, 12);
}

#[test]
fn aller_retour_measure_audio_et_audio_loudness_aux_bornes() {
    let cases = [
        Message::MeasureAudio { epoch: 1, file_handle: 42, track_id: 0 },
        Message::MeasureAudio { epoch: 9, file_handle: 1, track_id: 7 },
        Message::AudioLoudness { epoch: 1, integrated_lufs: -18.25, true_peak_dbtp: -1.5 },
        Message::AudioLoudness { epoch: 2, integrated_lufs: MIN_LOUDNESS_LUFS, true_peak_dbtp: MIN_TRUE_PEAK_DBTP },
        Message::AudioLoudness { epoch: 3, integrated_lufs: MAX_LOUDNESS_LUFS, true_peak_dbtp: MAX_TRUE_PEAK_DBTP },
        Message::AudioLoudness { epoch: 4, integrated_lufs: -0.0, true_peak_dbtp: -0.0 },
    ];
    for msg in cases {
        assert_eq!(round_trip(&msg), msg);
    }
}

#[test]
fn audio_loudness_rejette_nan_infini_et_hors_bornes() {
    let bad_lufs = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -70.001, 0.001, -120.0, 50.0];
    for lufs in bad_lufs {
        let mut frame = vec![Kind::AudioLoudness as u8];
        frame.extend_from_slice(&1u32.to_le_bytes());
        frame.extend_from_slice(&lufs.to_le_bytes());
        frame.extend_from_slice(&(-1.0f32).to_le_bytes());
        assert_eq!(decode_frame(&frame), Err(IpcError::InvalidField("integrated_lufs")), "lufs={lufs}");
    }

    let bad_peaks = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -90.001, 20.001, -200.0, 100.0];
    for peak in bad_peaks {
        let mut frame = vec![Kind::AudioLoudness as u8];
        frame.extend_from_slice(&1u32.to_le_bytes());
        frame.extend_from_slice(&(-18.0f32).to_le_bytes());
        frame.extend_from_slice(&peak.to_le_bytes());
        assert_eq!(decode_frame(&frame), Err(IpcError::InvalidField("true_peak_dbtp")), "peak={peak}");
    }
}

#[test]
fn measure_audio_rejette_poignee_invalide_et_trames_tronquees() {
    for bad_handle in [0u64, u64::from(u32::MAX), u64::MAX] {
        let msg = Message::MeasureAudio { epoch: 1, file_handle: bad_handle, track_id: 0 };
        assert_eq!(msg.validate(), Err(IpcError::InvalidField("file_handle")));
    }

    // Trame AudioLoudness tronquée (12 octets au lieu de 13) ou avec octet en trop (14).
    let mut valid = Vec::new();
    encode_frame(&Message::AudioLoudness { epoch: 1, integrated_lufs: -20.0, true_peak_dbtp: -2.0 }, &mut valid)
        .expect("encode");
    let body = &valid[4..];
    assert_eq!(decode_frame(&body[..body.len() - 1]), Err(IpcError::Truncated));
    let mut trailing = body.to_vec();
    trailing.push(0);
    assert_eq!(decode_frame(&trailing), Err(IpcError::TrailingBytes(Kind::AudioLoudness)));
}

#[test]
fn session_audio_measure_suite_nominale_et_refus() {
    let mut session = Session::new(Peer::AudioMeasure);
    session.send(&Message::Hello { role: Role::Main }).expect("hello main");
    assert_eq!(session.receive(&Message::Hello { role: Role::Audio }), Ok(Verdict::Deliver));
    assert_eq!(session.state(), State::Idle);

    // Open classique refusé sur Peer::AudioMeasure.
    assert!(session.send(&Message::Open { epoch: 1, file_handle: 10, start_us: 0 }).is_err());

    // MeasureAudio passe en AwaitAudioLoudness.
    session.send(&Message::MeasureAudio { epoch: 1, file_handle: 10, track_id: 0 }).expect("measure");
    assert_eq!(session.state(), State::AwaitAudioLoudness);

    // AudioLoudness d'une autre époque ferme la session.
    let mut bad_epoch = session.clone();
    assert!(matches!(
        bad_epoch.receive(&Message::AudioLoudness { epoch: 2, integrated_lufs: -18.0, true_peak_dbtp: -1.0 }),
        Err(IpcError::EpochMismatch { expected: 1, got: 2 })
    ));
    assert_eq!(bad_epoch.state(), State::Closed);

    // Réponse valide -> Done ; un doublon est refusé.
    assert_eq!(
        session.receive(&Message::AudioLoudness { epoch: 1, integrated_lufs: -18.0, true_peak_dbtp: -1.0 }),
        Ok(Verdict::Deliver)
    );
    assert_eq!(session.state(), State::Done);
    assert!(
        session.receive(&Message::AudioLoudness { epoch: 1, integrated_lufs: -18.0, true_peak_dbtp: -1.0 }).is_err()
    );
}

#[test]
fn session_audio_classique_refuse_measure_audio_et_audio_loudness() {
    let mut session = Session::new(Peer::Audio);
    session.send(&Message::Hello { role: Role::Main }).expect("hello main");
    session.receive(&Message::Hello { role: Role::Audio }).expect("hello audio");
    assert!(session.send(&Message::MeasureAudio { epoch: 1, file_handle: 10, track_id: 0 }).is_err());
    assert!(
        session.receive(&Message::AudioLoudness { epoch: 1, integrated_lufs: -18.0, true_peak_dbtp: -1.0 }).is_err()
    );
}
