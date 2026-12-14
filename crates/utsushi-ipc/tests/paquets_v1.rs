//! Tests du contrat canal de paquets v1 (`utsushi-analyze` -> `utsushi-decode`, sous-lot F.2a, CF2a-2).

use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use utsushi_ipc::packet::{
    MAX_CODEC_PRIVATE_LEN, MAX_PACKET_QUEUE_ITEMS, MAX_VIDEO_PACKET_LEN, PACKET_MAGIC, PACKET_PROTOCOL_VERSION,
    PacketError, PacketKind, PacketMessage, PacketQueue, PacketSession, PacketState, StreamInit, VideoPacket,
    decode_packet_frame, encode_packet_frame, packet_channel, read_packet_message, read_packet_message_bounded,
    write_packet_message,
};
use utsushi_ipc::{Codec, ColorMatrix, ErrorCode, Role, Rotation, Sar};

fn sample_stream_init(epoch: u32) -> StreamInit {
    StreamInit {
        epoch,
        codec: Codec::H264,
        width: 1920,
        height: 1080,
        matrix: ColorMatrix::Bt709,
        full_range: false,
        sar: Sar::new(1, 1),
        rotation: Rotation::Deg0,
        codec_private: vec![0x01, 0x64, 0x00, 0x28, 0xFF, 0xE1, 0x00, 0x04, 0x67, 0x64, 0x00, 0x28],
    }
}

fn sample_video_packet(epoch: u32, pts_us: i64, size: usize) -> VideoPacket {
    VideoPacket { epoch, pts_us, dts_us: Some(pts_us), is_keyframe: true, discontinuity: false, data: vec![0xAA; size] }
}

#[test]
fn given_valid_v1_messages_when_roundtripped_then_identical() {
    let messages = vec![
        PacketMessage::Hello { role: Role::Analyze },
        PacketMessage::Hello { role: Role::Decode },
        PacketMessage::StreamInit(sample_stream_init(1)),
        PacketMessage::VideoPacket(sample_video_packet(1, 33_333, 128)),
        PacketMessage::VideoPacket(VideoPacket {
            epoch: 1,
            pts_us: 66_666,
            dts_us: None,
            is_keyframe: false,
            discontinuity: true,
            data: vec![0x01, 0x02, 0x03],
        }),
        PacketMessage::Credit { epoch: 1, packets: 8, bytes: 1024 * 1024 },
        PacketMessage::Cancel { epoch: 1 },
        PacketMessage::Eos { epoch: 1 },
        PacketMessage::Error { code: ErrorCode::CorruptMedia },
    ];

    let mut wire = Vec::new();
    for msg in &messages {
        write_packet_message(&mut wire, msg).expect("ecriture message valide");
    }

    let mut reader = Cursor::new(wire);
    for expected in &messages {
        let decoded = read_packet_message(&mut reader).expect("lecture valide").expect("message present");
        assert_eq!(&decoded, expected);
    }
    assert_eq!(read_packet_message(&mut reader).expect("fin propre"), None);
}

/// CF2a-2 : version differente de v1 -> rejet avant utilisation (`UnsupportedVersion` / `Incompatible`).
#[test]
fn given_non_v1_hello_when_decoded_then_rejected_as_incompatible() {
    for bad_version in [0u16, 2u16, 3u16, u16::MAX] {
        let mut frame = Vec::new();
        frame.push(PacketKind::Hello as u8);
        frame.extend_from_slice(&PACKET_MAGIC);
        frame.extend_from_slice(&bad_version.to_le_bytes());
        frame.push(Role::Analyze as u8);

        let err = decode_packet_frame(&frame).unwrap_err();
        assert_eq!(err, PacketError::UnsupportedVersion(bad_version));
        assert!(err.is_incompatible());
    }

    // Mauvais marqueur (celui du tube de controle UTSU) -> BadMagic / Incompatible.
    let mut wrong_magic = Vec::new();
    wrong_magic.push(PacketKind::Hello as u8);
    wrong_magic.extend_from_slice(b"UTSU");
    wrong_magic.extend_from_slice(&PACKET_PROTOCOL_VERSION.to_le_bytes());
    wrong_magic.push(Role::Analyze as u8);

    let err = decode_packet_frame(&wrong_magic).unwrap_err();
    assert_eq!(err, PacketError::BadMagic);
    assert!(err.is_incompatible());
}

/// CF2a-2 : CodecPrivate > 64 Kio -> rejete avant allocation (`FrameTooLarge` / `LimitExceeded`).
#[test]
fn given_codec_private_over_64kib_when_read_then_rejected_before_allocation() {
    let oversized_len = (1 + 24 + MAX_CODEC_PRIVATE_LEN + 1) as u32;
    let mut wire = Vec::new();
    wire.extend_from_slice(&oversized_len.to_le_bytes());
    wire.push(PacketKind::StreamInit as u8);
    // Aucune charge ne suit : le rejet doit avoir lieu avant toute lecture/allocation de charge.

    let err = read_packet_message(&mut Cursor::new(wire)).unwrap_err();
    assert!(matches!(err, PacketError::FrameTooLarge { .. }));
    assert_eq!(err.to_error_code(), ErrorCode::LimitExceeded);
}

/// CF2a-2 : paquet video > 16 Mio -> rejete avant allocation (`FrameTooLarge` / `LimitExceeded`).
#[test]
fn given_video_packet_over_16mib_when_read_then_rejected_before_allocation() {
    let oversized_len = (1 + 25 + MAX_VIDEO_PACKET_LEN + 1) as u32;
    let mut wire = Vec::new();
    wire.extend_from_slice(&oversized_len.to_le_bytes());
    wire.push(PacketKind::VideoPacket as u8);

    let err = read_packet_message(&mut Cursor::new(wire)).unwrap_err();
    assert!(matches!(err, PacketError::FrameTooLarge { .. }));
    assert_eq!(err.to_error_code(), ErrorCode::LimitExceeded);
}

/// CF2a-2 : depassement de file (64 paquets ou 32 Mio) -> rejete (`QueueLimitExceeded` / `LimitExceeded`).
#[test]
fn given_queue_overflow_packets_or_bytes_when_enqueued_or_read_then_rejected_as_limit_exceeded() {
    // 1. Depassement du nombre de paquets (> 64).
    let mut q = PacketQueue::new();
    for i in 0..MAX_PACKET_QUEUE_ITEMS {
        q.push(sample_video_packet(1, i as i64 * 1000, 16)).expect("dans la limite des 64 paquets");
    }
    let err = q.push(sample_video_packet(1, 999_000, 16)).unwrap_err();
    assert!(matches!(err, PacketError::QueueLimitExceeded { .. }));
    assert_eq!(err.to_error_code(), ErrorCode::LimitExceeded);

    // 2. Depassement du budget memoire (> 32 Mio).
    let mut q_bytes = PacketQueue::new();
    q_bytes.push(sample_video_packet(1, 0, MAX_VIDEO_PACKET_LEN)).expect("16 Mio OK");
    q_bytes.push(sample_video_packet(1, 1000, MAX_VIDEO_PACKET_LEN)).expect("32 Mio OK");
    let err = q_bytes.push(sample_video_packet(1, 2000, 1)).unwrap_err();
    assert!(matches!(err, PacketError::QueueLimitExceeded { .. }));
    assert_eq!(err.to_error_code(), ErrorCode::LimitExceeded);

    // 3. Rejet avant allocation sur le fil via read_packet_message_bounded (octets et places, tous types).
    let declared_payload = 4096usize;
    let frame_len = (1 + 25 + declared_payload) as u32;
    let mut wire = Vec::new();
    wire.extend_from_slice(&frame_len.to_le_bytes());
    wire.push(PacketKind::VideoPacket as u8);
    let err = read_packet_message_bounded(&mut Cursor::new(wire), 1, 1024).unwrap_err();
    assert!(matches!(err, PacketError::QueueLimitExceeded { .. }));
    assert_eq!(err.to_error_code(), ErrorCode::LimitExceeded);

    // 4. Rejet avant allocation quand il n'y a plus de place disponible (remaining_items == 0), meme sur StreamInit/Eos.
    let mut eos_wire = Vec::new();
    write_packet_message(&mut eos_wire, &PacketMessage::Eos { epoch: 1 }).expect("ecriture eos");
    let err = read_packet_message_bounded(&mut Cursor::new(eos_wire), 0, 1024 * 1024).unwrap_err();
    assert!(matches!(err, PacketError::QueueLimitExceeded { .. }));
    assert_eq!(err.to_error_code(), ErrorCode::LimitExceeded);

    // 5. Rejet avant allocation d'un StreamInit dont CodecPrivate depasse remaining_bytes.
    let init_frame_len = (1 + 24 + 4096) as u32;
    let mut init_wire = Vec::new();
    init_wire.extend_from_slice(&init_frame_len.to_le_bytes());
    init_wire.push(PacketKind::StreamInit as u8);
    let err = read_packet_message_bounded(&mut Cursor::new(init_wire), 1, 1024).unwrap_err();
    assert!(matches!(err, PacketError::QueueLimitExceeded { .. }));
    assert_eq!(err.to_error_code(), ErrorCode::LimitExceeded);
}

/// CF2a-2 : la file du canal borne TOUS les types de trames (StreamInit + CodecPrivate, Eos, Credit, etc.).
#[test]
fn given_stream_init_flood_when_sent_on_channel_then_bounded_by_items_and_bytes() {
    let (tx, rx) = packet_channel(1);
    let big_init = || {
        let mut init = sample_stream_init(1);
        init.codec_private = vec![0x01; 1024];
        PacketMessage::StreamInit(init)
    };
    for _ in 0..MAX_PACKET_QUEUE_ITEMS {
        tx.send(big_init()).expect("dans la limite des 64 trames");
    }
    assert_eq!(rx.queued_packets(), MAX_PACKET_QUEUE_ITEMS);
    assert_eq!(rx.queued_bytes(), MAX_PACKET_QUEUE_ITEMS * 1024);

    let unblocked = Arc::new(AtomicBool::new(false));
    let unblocked_clone = Arc::clone(&unblocked);
    let tx_blocked = tx.clone();
    let producer = thread::spawn(move || {
        let res = tx_blocked.send(big_init());
        unblocked_clone.store(true, Ordering::SeqCst);
        res
    });

    thread::sleep(std::time::Duration::from_millis(20));
    assert!(!unblocked.load(Ordering::SeqCst), "le 65e StreamInit doit bloquer par contre-pression");

    let _ = rx.recv().expect("depile un StreamInit").expect("non ferme");
    producer.join().expect("thread producteur").expect("debloque apres reception");
    assert!(unblocked.load(Ordering::SeqCst));
}

/// CF2a-2 : un prefixe NALU depassant le paquet est rejete avant d'allouer ou copier le reste du paquet.
#[test]
fn given_invalid_nalu_length_on_wire_when_read_validated_then_rejected_before_allocating_packet() {
    // Paquet annoncant 4 Mio sur le fil, mais le flux s'arrete juste apres le 1er prefixe NALU (4 octets)
    // qui annonce 64 Mio (> 4 Mio) : le lecteur doit rejeter InvalidNalu avant de lire ou allouer 4 Mio.
    let declared_data_len = 4 * 1024 * 1024usize;
    let frame_len = (1 + 25 + declared_data_len) as u32;
    let mut wire = Vec::new();
    wire.extend_from_slice(&frame_len.to_le_bytes());
    wire.push(PacketKind::VideoPacket as u8);
    wire.extend_from_slice(&1u32.to_le_bytes()); // epoch
    wire.extend_from_slice(&0i64.to_le_bytes()); // pts_us
    wire.extend_from_slice(&0i64.to_le_bytes()); // dts_us
    wire.push(0x05); // keyframe | has_dts
    wire.extend_from_slice(&(declared_data_len as u32).to_le_bytes());
    wire.extend_from_slice(&(64 * 1024 * 1024u32).to_be_bytes()); // 1er NALU = 64 Mio > 4 Mio

    let err = utsushi_ipc::packet::read_packet_message_validated(
        &mut Cursor::new(wire),
        MAX_PACKET_QUEUE_ITEMS,
        utsushi_ipc::packet::MAX_PACKET_QUEUE_BYTES,
        Some(4),
    )
    .unwrap_err();
    assert_eq!(err, PacketError::InvalidNalu);
    assert_eq!(err.to_error_code(), ErrorCode::CorruptMedia);

    // 2e cas : 1er NALU de 4 octets valide, puis 2e prefixe NALU annoncant 64 Mio dans un paquet de 4 Mio,
    // suivi de rien : rejete avant d'allouer les 4 Mio.
    let mut wire2 = Vec::new();
    wire2.extend_from_slice(&frame_len.to_le_bytes());
    wire2.push(PacketKind::VideoPacket as u8);
    wire2.extend_from_slice(&1u32.to_le_bytes());
    wire2.extend_from_slice(&0i64.to_le_bytes());
    wire2.extend_from_slice(&0i64.to_le_bytes());
    wire2.push(0x05);
    wire2.extend_from_slice(&(declared_data_len as u32).to_le_bytes());
    wire2.extend_from_slice(&4u32.to_be_bytes()); // 1er NALU = 4 octets
    wire2.extend_from_slice(&[0x65, 0x01, 0x02, 0x03]);
    wire2.extend_from_slice(&(64 * 1024 * 1024u32).to_be_bytes()); // 2e NALU = 64 Mio > reste

    let err = utsushi_ipc::packet::read_packet_message_validated(
        &mut Cursor::new(wire2),
        MAX_PACKET_QUEUE_ITEMS,
        utsushi_ipc::packet::MAX_PACKET_QUEUE_BYTES,
        Some(4),
    )
    .unwrap_err();
    assert_eq!(err, PacketError::InvalidNalu);
    assert_eq!(err.to_error_code(), ErrorCode::CorruptMedia);
}

/// Contre-pression et fermeture propre sur annulation ou changement d'epoque.
#[test]
fn given_bounded_channel_when_full_then_backpressure_blocks_and_cancel_unblocks_cleanly() {
    let (tx, rx) = packet_channel(1);
    for i in 0..MAX_PACKET_QUEUE_ITEMS {
        tx.send(PacketMessage::VideoPacket(sample_video_packet(1, i as i64 * 1000, 32)))
            .expect("remplissage jusqu'a 64 paquets");
    }

    let unblocked = Arc::new(AtomicBool::new(false));
    let unblocked_clone = Arc::clone(&unblocked);
    let tx_blocked = tx.clone();
    let producer = thread::spawn(move || {
        let res = tx_blocked.send(PacketMessage::VideoPacket(sample_video_packet(1, 999_000, 32)));
        unblocked_clone.store(true, Ordering::SeqCst);
        res
    });

    // Libere un emplacement -> le producteur doit avancer.
    let first = rx.recv().expect("premier paquet").expect("non ferme");
    assert!(matches!(first, PacketMessage::VideoPacket(p) if p.pts_us == 0));
    producer.join().expect("thread producteur").expect("envoi debloque par contre-pression");
    assert!(unblocked.load(Ordering::SeqCst));

    // Changement d'epoque purge les anciens paquets.
    rx.advance_epoch(2);
    assert_eq!(rx.queued_packets(), 0);
    assert_eq!(rx.queued_bytes(), 0);

    // Annulation reveille et ferme proprement.
    rx.cancel();
    assert_eq!(tx.send(PacketMessage::Eos { epoch: 2 }), Err(PacketError::Cancelled));
    assert_eq!(rx.recv(), Ok(None));
}

#[test]
fn given_packet_session_when_out_of_sequence_or_wrong_role_then_rejected() {
    let mut session = PacketSession::new();
    assert_eq!(session.state(), PacketState::AwaitHello);

    // VideoPacket avant Hello -> OutOfSequence.
    let err = session.receive(&PacketMessage::VideoPacket(sample_video_packet(1, 0, 8))).unwrap_err();
    assert!(matches!(err, PacketError::OutOfSequence { message: PacketKind::VideoPacket, .. }));
    assert_eq!(session.state(), PacketState::Closed);

    // Session nominale.
    let mut session = PacketSession::new();
    session.receive(&PacketMessage::Hello { role: Role::Analyze }).expect("hello");
    assert_eq!(session.state(), PacketState::AwaitStreamInit);
    session.receive(&PacketMessage::StreamInit(sample_stream_init(1))).expect("stream init");
    assert_eq!(session.state(), PacketState::Streaming);
    session.receive(&PacketMessage::VideoPacket(sample_video_packet(1, 0, 16))).expect("packet");
    session.receive(&PacketMessage::Eos { epoch: 1 }).expect("eos");
    assert_eq!(session.state(), PacketState::EndOfStream);

    // Nouvelle epoque apres seek (epoque strictement superieure).
    session.receive(&PacketMessage::StreamInit(sample_stream_init(2))).expect("stream init epoque 2");
    assert_eq!(session.state(), PacketState::Streaming);

    // Encodage d'un codec non autorise en v1 (Vp9) -> InvalidField.
    let mut bad_init = sample_stream_init(2);
    bad_init.codec = Codec::Vp9;
    let mut buf = Vec::new();
    assert_eq!(
        encode_packet_frame(&PacketMessage::StreamInit(bad_init), &mut buf),
        Err(PacketError::InvalidField("codec"))
    );
}
