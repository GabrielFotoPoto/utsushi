//! Tests TDD du contrat IPC v9 et canal de paquets v2 (lot F.6b, `docs/IPC.md`) :
//! `Codec::Mpeg4Part2 = 22`, `StreamInit` acceptant uniquement `H264`, `Hevc` et `Mpeg4Part2`,
//! et versions exactes `PROTOCOL_VERSION = 9` et `PACKET_PROTOCOL_VERSION = 2` (D11).

use std::io::Cursor;

use utsushi_ipc::limits::MAX_DIMENSION;
use utsushi_ipc::packet::{
    MAX_CODEC_PRIVATE_LEN, MAX_PACKET_QUEUE_BYTES, MAX_PACKET_QUEUE_ITEMS, MAX_VIDEO_PACKET_LEN, PACKET_MAGIC,
    PACKET_PROTOCOL_VERSION, PacketError, PacketKind, PacketMessage, StreamInit, VideoPacket, decode_packet_frame,
    encode_packet_frame, nal_length_size_from_codec_private, read_packet_message_with_scratch_budget,
    write_packet_message,
};
use utsushi_ipc::{
    Codec, ColorMatrix, Container, IpcError, Message, PROTOCOL_VERSION, PixelFormat, ProbeInfo, Role, Rotation, Sar,
    Title, TrackInfo, TrackKind, VideoInfo, decode_frame, encode_frame,
};

fn aller_retour(msg: &Message) -> Message {
    let mut buf = Vec::new();
    encode_frame(msg, &mut buf).expect("encodage valide");
    decode_frame(&buf[4..]).expect("decodage valide")
}

fn sample_mpeg4_stream_init(epoch: u32) -> StreamInit {
    StreamInit {
        epoch,
        codec: Codec::Mpeg4Part2,
        width: 512,
        height: 272,
        matrix: ColorMatrix::Bt601,
        full_range: false,
        sar: Sar::new(1, 1),
        rotation: Rotation::Deg0,
        // En-tete VOL synthetique minimal (code de debut 00 00 01 20).
        codec_private: vec![0x00, 0x00, 0x01, 0x20, 0x00, 0x84, 0x5D, 0x4C],
    }
}

#[test]
fn given_hello_v8_when_decoded_then_unsupported_version_and_v9_succeeds() {
    const { assert!(PROTOCOL_VERSION >= 9) };
    for bad in [0u16, 7, 8, PROTOCOL_VERSION + 1, u16::MAX] {
        let mut frame = vec![1];
        frame.extend_from_slice(b"UTSU");
        frame.extend_from_slice(&bad.to_le_bytes());
        frame.push(Role::Analyze as u8);
        assert_eq!(decode_frame(&frame), Err(IpcError::UnsupportedVersion(bad)));
    }
    let hello = Message::Hello { role: Role::Decode };
    assert_eq!(aller_retour(&hello), hello);
}

#[test]
fn given_packet_hello_v1_when_decoded_then_unsupported_version_and_v2_succeeds() {
    assert_eq!(PACKET_PROTOCOL_VERSION, 2);
    for bad in [0u16, 1, 3, u16::MAX] {
        let mut frame = vec![PacketKind::Hello as u8];
        frame.extend_from_slice(&PACKET_MAGIC);
        frame.extend_from_slice(&bad.to_le_bytes());
        frame.push(Role::Analyze as u8);
        let err = decode_packet_frame(&frame).unwrap_err();
        assert_eq!(err, PacketError::UnsupportedVersion(bad));
        assert!(err.is_incompatible());
    }

    let hello = PacketMessage::Hello { role: Role::Analyze };
    let mut wire = Vec::new();
    encode_packet_frame(&hello, &mut wire).expect("encodage hello v2");
    let decoded = decode_packet_frame(&wire[4..]).expect("decodage hello v2");
    assert_eq!(decoded, hello);
}

#[test]
fn given_codec_mpeg4_part2_22_when_roundtripped_then_preserved_and_23_refused() {
    let probe = Message::Probe(ProbeInfo {
        container: Container::Avi,
        duration_ms: 3_000,
        video: Some(VideoInfo {
            width: 512,
            height: 272,
            codec: Codec::Mpeg4Part2,
            pixel_format: PixelFormat::Unknown,
            sar: None,
            rotation: Rotation::Deg0,
        }),
        tracks: vec![TrackInfo {
            kind: TrackKind::Video,
            language: None,
            title: Title::sanitized("ZZ-TEST Xvid"),
            codec: Codec::Mpeg4Part2,
            channels: 0,
            sample_rate: 0,
            default: true,
            track_id: 1,
            forced: false,
            hearing_impaired: false,
        }],
        chapters: vec![],
    });
    assert_eq!(aller_retour(&probe), probe);

    // Modifier le code fil de la video (22 -> 23) doit etre refuse.
    let mut wire = Vec::new();
    encode_frame(&probe, &mut wire).expect("encodage probe");
    // Trame sans prefixe 4 octets : [tag=3][container=9][dur 8B][has_video=1][w 4B][h 4B][codec=22]
    let codec_offset = 4 + 1 + 1 + 8 + 1 + 4 + 4;
    assert_eq!(wire[codec_offset], 22);
    wire[codec_offset] = 23;
    assert_eq!(decode_frame(&wire[4..]), Err(IpcError::InvalidField("codec")));
}

#[test]
fn given_stream_init_mpeg4_part2_when_validated_then_accepted_with_bounds_and_vp9_refused() {
    let valid = PacketMessage::StreamInit(sample_mpeg4_stream_init(1));
    let mut wire = Vec::new();
    encode_packet_frame(&valid, &mut wire).expect("encodage StreamInit Mpeg4Part2");
    assert_eq!(decode_packet_frame(&wire[4..]).expect("decodage StreamInit Mpeg4Part2"), valid);

    // Bornes identiques aux autres codecs : codec_private vide, > 64 Kio, width > MAX_DIMENSION.
    let mut empty_priv = sample_mpeg4_stream_init(1);
    empty_priv.codec_private.clear();
    assert_eq!(PacketMessage::StreamInit(empty_priv).validate(), Err(PacketError::InvalidField("codec_private")));

    let mut huge_priv = sample_mpeg4_stream_init(1);
    huge_priv.codec_private = vec![0xAA; MAX_CODEC_PRIVATE_LEN + 1];
    assert!(matches!(PacketMessage::StreamInit(huge_priv).validate(), Err(PacketError::FrameTooLarge { .. })));

    let mut huge_width = sample_mpeg4_stream_init(1);
    huge_width.width = MAX_DIMENSION + 1;
    assert_eq!(PacketMessage::StreamInit(huge_width).validate(), Err(PacketError::InvalidField("width")));

    // Codec hors liste blanche (ex. Vp9) toujours refuse.
    let mut vp9 = sample_mpeg4_stream_init(1);
    vp9.codec = Codec::Vp9;
    assert_eq!(PacketMessage::StreamInit(vp9).validate(), Err(PacketError::InvalidField("codec")));
}

/// Branche `Some(0)` de `read_video_packet_direct` (MPEG-4 Part 2 brut avec `scratch`) :
/// cas nominal, `data_len == 0`, `data_len > MAX_VIDEO_PACKET_LEN`, et `data_len` incoherent avec la trame.
#[test]
fn given_mpeg4_raw_branch_some_zero_when_read_with_scratch_then_nominal_and_bounds_enforced() {
    let init = sample_mpeg4_stream_init(1);
    assert_eq!(nal_length_size_from_codec_private(init.codec, &init.codec_private), Some(0));
    assert_eq!(nal_length_size_from_codec_private(Codec::Mpeg4Part2, &[]), None);

    let mut scratch = Vec::with_capacity(64);
    let budget = || (MAX_PACKET_QUEUE_ITEMS, MAX_PACKET_QUEUE_BYTES);

    // 1. Cas nominal Mpeg4Part2 (ex. N-VOP 7 octets) avec `Some(0)`.
    let pkt = PacketMessage::VideoPacket(VideoPacket {
        epoch: 1,
        pts_us: 33_367,
        dts_us: None,
        is_keyframe: false,
        discontinuity: false,
        data: vec![0x00, 0x00, 0x01, 0xB6, 0x50, 0x00, 0x1F],
    });
    let mut wire = Vec::new();
    write_packet_message(&mut wire, &pkt).unwrap();
    let got = read_packet_message_with_scratch_budget(&mut Cursor::new(wire), &mut scratch, budget, Some(0))
        .expect("lecture nominale Some(0)");
    assert_eq!(got, Some(pkt));

    // Helper : construit une trame VideoPacket brute avec `frame_len` et `data_len` choisis.
    let raw_video_frame = |frame_len: u32, data_len: u32, payload: &[u8]| -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&frame_len.to_le_bytes());
        out.push(PacketKind::VideoPacket as u8);
        out.extend_from_slice(&1u32.to_le_bytes()); // epoch
        out.extend_from_slice(&0i64.to_le_bytes()); // pts_us
        out.extend_from_slice(&0i64.to_le_bytes()); // dts_us
        out.push(0u8); // flags
        out.extend_from_slice(&data_len.to_le_bytes());
        out.extend_from_slice(payload);
        out
    };

    // 2. data_len nul (trame de 26 octets = en-tete sans charge) -> Truncated avant allocation.
    let zero_len = raw_video_frame(1 + 25, 0, &[]);
    assert_eq!(
        read_packet_message_with_scratch_budget(&mut Cursor::new(zero_len), &mut scratch, budget, Some(0)),
        Err(PacketError::Truncated)
    );

    // 3. data_len au-dessus de MAX_VIDEO_PACKET_LEN -> FrameTooLarge avant allocation.
    let oversized_frame_len = (1 + 25 + MAX_VIDEO_PACKET_LEN + 1) as u32;
    let mut huge = Vec::new();
    huge.extend_from_slice(&oversized_frame_len.to_le_bytes());
    huge.push(PacketKind::VideoPacket as u8);
    assert!(matches!(
        read_packet_message_with_scratch_budget(&mut Cursor::new(huge), &mut scratch, budget, Some(0)),
        Err(PacketError::FrameTooLarge { .. })
    ));

    // 4. data_len incoherent avec la trame (data_len > expected_data_len -> Truncated ;
    //    data_len < expected_data_len -> TrailingBytes).
    let too_big_data_len = raw_video_frame(1 + 25 + 4, 8, &[0xAA; 4]);
    assert_eq!(
        read_packet_message_with_scratch_budget(&mut Cursor::new(too_big_data_len), &mut scratch, budget, Some(0)),
        Err(PacketError::Truncated)
    );
    let too_small_data_len = raw_video_frame(1 + 25 + 4, 2, &[0xAA; 4]);
    assert_eq!(
        read_packet_message_with_scratch_budget(&mut Cursor::new(too_small_data_len), &mut scratch, budget, Some(0)),
        Err(PacketError::TrailingBytes(PacketKind::VideoPacket))
    );

    // 5. data_len superieur au budget restant (`remaining_bytes`) -> QueueLimitExceeded avant allocation.
    let over_budget = raw_video_frame(1 + 25 + 16, 16, &[0xAA; 16]);
    let small_budget = || (MAX_PACKET_QUEUE_ITEMS, 8usize);
    assert_eq!(
        read_packet_message_with_scratch_budget(&mut Cursor::new(over_budget), &mut scratch, small_budget, Some(0)),
        Err(PacketError::QueueLimitExceeded {
            queued_packets: MAX_PACKET_QUEUE_ITEMS,
            queued_bytes: MAX_PACKET_QUEUE_BYTES.saturating_add(16),
        })
    );
}
