//! Tests TDD du contrat IPC v9 et canal de paquets v2 (lot F.6b, `docs/IPC.md`) :
//! `Codec::Mpeg4Part2 = 22`, `StreamInit` acceptant uniquement `H264`, `Hevc` et `Mpeg4Part2`,
//! et versions exactes `PROTOCOL_VERSION = 9` et `PACKET_PROTOCOL_VERSION = 2` (D11).

use utsushi_ipc::limits::MAX_DIMENSION;
use utsushi_ipc::packet::{
    MAX_CODEC_PRIVATE_LEN, PACKET_MAGIC, PACKET_PROTOCOL_VERSION, PacketError, PacketKind, PacketMessage, StreamInit,
    decode_packet_frame, encode_packet_frame,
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
    assert_eq!(PROTOCOL_VERSION, 9);
    for bad in [0u16, 7, 8, 10, u16::MAX] {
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
