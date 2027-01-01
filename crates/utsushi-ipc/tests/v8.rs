//! Tests TDD du contrat IPC v8 (lot ST.0, `docs/IPC.md`) : codecs de sous-titres, `OpenSubtitles`, cue stylée, images à
//! palette par fenêtres de temps, codes d'erreur. Un pair compromis ne peut ni dépasser les bornes ni sortir de la
//! séquence : la session se ferme sur la première violation.
use utsushi_ipc::limits::*;
use utsushi_ipc::{
    Codec, Container, ErrorCode, IpcError, Message, PROTOCOL_VERSION, Peer, ProbeInfo, Role, Session, SubtitleCue,
    SubtitleImageHeader, SubtitleLine, SubtitleSpan, Title, TrackInfo, TrackKind, Verdict, decode_frame, encode_frame,
};

fn aller_retour(msg: &Message) -> Message {
    let mut buf = Vec::new();
    encode_frame(msg, &mut buf).expect("encodage valide");
    decode_frame(&buf[4..]).expect("décodage valide")
}

fn refuse_a_l_encodage(msg: &Message) {
    let mut buf = Vec::new();
    assert!(encode_frame(msg, &mut buf).is_err(), "{msg:?} aurait dû être refusé");
}

// ---- 0.1 version -----------------------------------------------------------------------------------------------

#[test]
fn given_a_v7_hello_when_decoded_then_unsupported_version_and_two_v8_peers_shake_hands() {
    const { assert!(PROTOCOL_VERSION >= 8) };
    for bad in [0u16, 6, 7, 8, PROTOCOL_VERSION + 1, u16::MAX] {
        let mut frame = vec![1];
        frame.extend_from_slice(b"UTSU");
        frame.extend_from_slice(&bad.to_le_bytes());
        frame.push(2);
        assert_eq!(decode_frame(&frame), Err(IpcError::UnsupportedVersion(bad)));
    }
    let hello = Message::Hello { role: Role::Analyze };
    assert_eq!(aller_retour(&hello), hello);
}

// ---- 0.2 codecs ------------------------------------------------------------------------------------------------

#[test]
fn given_subtitle_codecs_when_a_probe_round_trips_then_the_values_are_kept_and_99_is_refused() {
    let codecs = [Codec::Srt, Codec::Ass, Codec::WebVtt, Codec::Tx3g, Codec::Pgs, Codec::VobSub];
    let tracks = codecs
        .iter()
        .enumerate()
        .map(|(i, &codec)| TrackInfo {
            kind: TrackKind::Subtitle,
            language: Some(*b"fra"),
            title: Title::sanitized("ZZ-TEST"),
            codec,
            channels: 0,
            sample_rate: 0,
            default: false,
            track_id: u32::try_from(i).unwrap() + 1,
            forced: false,
            hearing_impaired: false,
        })
        .collect();
    let probe = Message::Probe(ProbeInfo {
        container: Container::Mkv,
        duration_ms: 1000,
        video: None,
        tracks,
        chapters: Vec::new(),
    });
    assert_eq!(aller_retour(&probe), probe);
    // Valeurs de fil : Srt 16 ... VobSub 21 (après E-AC-3 = 15).
    let mut buf = Vec::new();
    encode_frame(&probe, &mut buf).unwrap();
    let wire: Vec<u8> = (0..codecs.len()).map(|i| 16 + i as u8).collect();
    for code in &wire {
        assert!(buf.contains(code));
    }
    // Un codec de valeur 99 : erreur typée au décodage (octet de codec d'`OpenSubtitles`, après 4+8+8+4 octets de champs).
    let mut buf = Vec::new();
    encode_frame(&open_subtitles(Codec::Srt, 0, 0), &mut buf).unwrap();
    let mut forged = buf[4..].to_vec();
    assert_eq!(forged[25], 16, "octet de codec Srt");
    forged[25] = 99;
    assert_eq!(decode_frame(&forged), Err(IpcError::InvalidField("codec")));
}

// ---- Codes d'erreur --------------------------------------------------------------------------------------------

#[test]
fn given_the_subtitle_error_codes_when_round_tripped_then_they_are_kept() {
    for code in [ErrorCode::UnsupportedSubtitle, ErrorCode::SubtitleTooLarge] {
        let msg = Message::Error { code };
        assert_eq!(aller_retour(&msg), msg);
    }
}

// ---- Cue stylée ------------------------------------------------------------------------------------------------

fn styled_cue(alignment: u8, truncated: bool, color: Option<u32>) -> SubtitleCue {
    SubtitleCue {
        start_ms: 1_000,
        end_ms: 2_500,
        alignment,
        truncated,
        lines: vec![SubtitleLine {
            spans: vec![SubtitleSpan { text: "ZZ-TEST".into(), bold: true, italic: false, underline: true, color }],
        }],
    }
}

#[test]
fn given_a_styled_cue_when_round_tripped_then_color_alignment_and_truncation_are_kept() {
    for (alignment, truncated, color) in [(0, false, None), (8, true, Some(0x00FF_8800)), (9, false, Some(0))] {
        let msg = Message::SubtitleCues { last: true, cues: vec![styled_cue(alignment, truncated, color)] };
        assert_eq!(aller_retour(&msg), msg);
    }
}

#[test]
fn given_a_hostile_cue_style_when_encoded_or_decoded_then_it_is_refused() {
    // Alignement hors 0..=9, couleur au-delà de 24 bits.
    refuse_a_l_encodage(&Message::SubtitleCues { last: true, cues: vec![styled_cue(10, false, None)] });
    refuse_a_l_encodage(&Message::SubtitleCues { last: true, cues: vec![styled_cue(0, false, Some(0x0100_0000))] });
    // Trame forgée : octet d'alignement 15, puis bits réservés.
    let msg = Message::SubtitleCues { last: true, cues: vec![styled_cue(0, false, None)] };
    let mut buf = Vec::new();
    encode_frame(&msg, &mut buf).unwrap();
    let mut forged = buf[4..].to_vec();
    // étiquette(1) + last(1) + compte(2) + début(8) + fin(8) = 20 : octet d'alignement et de coupure.
    assert_eq!(forged[20], 0);
    forged[20] = 0x0F;
    assert!(decode_frame(&forged).is_err(), "alignement 15 refusé au décodage");
    forged[20] = 0x20;
    assert!(decode_frame(&forged).is_err(), "bits réservés refusés au décodage");
    // Bit de couleur posé sans octets de couleur : un fragment d'un seul caractère finit la charge, la couleur mange
    // la longueur et le texte, la lecture manque d'octets.
    let court = Message::SubtitleCues {
        last: true,
        cues: vec![SubtitleCue {
            lines: vec![SubtitleLine {
                spans: vec![SubtitleSpan {
                    text: "Z".into(),
                    bold: false,
                    italic: false,
                    underline: false,
                    color: None,
                }],
            }],
            ..styled_cue(0, false, None)
        }],
    };
    let mut buf = Vec::new();
    encode_frame(&court, &mut buf).unwrap();
    let mut forged = buf[4..].to_vec();
    let style = forged.len() - 4;
    assert_eq!(forged[style], 0);
    forged[style] = 0b1000;
    assert_eq!(decode_frame(&forged), Err(IpcError::Truncated));
}

// ---- 0.3 OpenSubtitles -----------------------------------------------------------------------------------------

fn open_subtitles(codec: Codec, track_id: u32, aux_handle: u64) -> Message {
    Message::OpenSubtitles { epoch: 1, file_handle: 0x10, aux_handle, track_id, format_hint: codec }
}

fn ready(peer: Peer) -> Session {
    let mut s = Session::new(peer);
    s.send(&Message::Hello { role: Role::Main }).unwrap();
    let role = match peer {
        Peer::Analyze | Peer::Subtitles => Role::Analyze,
        Peer::Decode => Role::Decode,
        Peer::Audio | Peer::AudioMeasure => Role::Audio,
    };
    s.receive(&Message::Hello { role }).unwrap();
    s
}

#[test]
fn given_open_subtitles_when_round_tripped_then_fields_are_kept_and_bounds_apply() {
    let msg = open_subtitles(Codec::VobSub, 4, 0x20);
    assert_eq!(aller_retour(&msg), msg);
    assert_eq!(aller_retour(&open_subtitles(Codec::Unknown, 0, 0)), open_subtitles(Codec::Unknown, 0, 0));
    for bad in [
        Message::OpenSubtitles { epoch: 1, file_handle: 0, aux_handle: 0, track_id: 1, format_hint: Codec::Srt },
        Message::OpenSubtitles {
            epoch: 1,
            file_handle: 0x10,
            aux_handle: u64::from(u32::MAX),
            track_id: 1,
            format_hint: Codec::Srt,
        },
        // Un codec vidéo ou audio n'est pas un indice de sous-titres.
        open_subtitles(Codec::H264, 1, 0),
        open_subtitles(Codec::Aac, 1, 0),
    ] {
        assert!(bad.validate().is_err(), "{bad:?}");
    }
}

#[test]
fn given_open_subtitles_in_a_subtitles_session_when_sent_then_it_opens_like_open() {
    let mut text = ready(Peer::Subtitles);
    text.send(&open_subtitles(Codec::Srt, 0, 0)).expect("texte : comme Open");
    assert_eq!(text.state(), utsushi_ipc::State::AwaitCues);
    let cues = Message::SubtitleCues { last: true, cues: Vec::new() };
    assert_eq!(text.receive(&cues), Ok(Verdict::Deliver));

    let mut images = ready(Peer::Subtitles);
    images.send(&open_subtitles(Codec::Pgs, 3, 0)).expect("image : flux de fenêtres");
    assert_eq!(images.state(), utsushi_ipc::State::SubtitleImages);
    // Open reste valable pour un fichier externe en texte.
    let mut plain = ready(Peer::Subtitles);
    plain.send(&Message::Open { epoch: 1, file_handle: 0x10, start_us: 0 }).expect("Open v7 valable");
}

#[test]
fn given_open_subtitles_in_an_analyze_or_decode_or_audio_session_when_sent_then_out_of_sequence() {
    for peer in [Peer::Analyze, Peer::Decode, Peer::Audio] {
        let mut s = ready(peer);
        assert!(matches!(s.send(&open_subtitles(Codec::Srt, 0, 0)), Err(IpcError::OutOfSequence { .. })), "{peer:?}");
    }
    // Deux ouvertures : la seconde est hors séquence.
    let mut s = ready(Peer::Subtitles);
    s.send(&open_subtitles(Codec::Pgs, 3, 0)).unwrap();
    assert!(s.send(&open_subtitles(Codec::Pgs, 3, 0)).is_err());
}

// ---- Fenêtres et images ----------------------------------------------------------------------------------------

fn header(epoch: u32, start_ms: i64, end_ms: i64, width: u16, height: u16, palette_len: u16) -> SubtitleImageHeader {
    SubtitleImageHeader {
        epoch,
        start_ms,
        end_ms,
        x: 100,
        y: 900,
        width,
        height,
        canvas_width: 1920,
        canvas_height: 1080,
        palette_len,
        data_len: u32::from(width) * u32::from(height) + u32::from(palette_len) * 4,
    }
}

fn window(epoch: u32, from_ms: i64, to_ms: i64) -> Message {
    Message::SubtitleWindow { epoch, from_ms, to_ms }
}

fn data(epoch: u32, index: u16, len: usize) -> Message {
    Message::SubtitleImageData { epoch, index, bytes: vec![7; len] }
}

/// Envoie une image complète (en-tête puis morceaux de 15 Kio au plus).
fn deliver_image(s: &mut Session, h: SubtitleImageHeader) -> Result<(), IpcError> {
    let total = h.data_len as usize;
    let epoch = h.epoch;
    assert_eq!(s.receive(&Message::SubtitleImage(h))?, Verdict::Deliver);
    let (mut sent, mut index) = (0usize, 0u16);
    while sent < total {
        let n = (total - sent).min(MAX_IMAGE_CHUNK);
        assert_eq!(s.receive(&data(epoch, index, n))?, Verdict::Deliver);
        sent += n;
        index += 1;
    }
    Ok(())
}

fn image_session() -> Session {
    let mut s = ready(Peer::Subtitles);
    s.send(&open_subtitles(Codec::Pgs, 3, 0)).unwrap();
    s
}

#[test]
fn given_image_messages_when_round_tripped_then_everything_is_kept() {
    for msg in [
        window(1, 0, 30_000),
        Message::SubtitleImage(header(1, 1_000, 3_000, 700, 80, 16)),
        data(1, 3, MAX_IMAGE_CHUNK),
        Message::SubtitleWindowDone { epoch: 1, from_ms: 0 },
    ] {
        assert_eq!(aller_retour(&msg), msg);
    }
}

/// Un en-tête d'image tient dans une trame de contrôle (256 octets) ; un morceau de données dans une trame de 16 Kio.
#[test]
fn given_image_messages_when_encoded_then_headers_fit_the_control_frame_and_chunks_the_big_one() {
    let mut buf = Vec::new();
    encode_frame(&Message::SubtitleImage(header(1, 0, 1, 1, 1, 1)), &mut buf).unwrap();
    assert!(buf.len() - 4 <= MAX_CONTROL_FRAME_LEN);
    buf.clear();
    encode_frame(&data(1, 0, MAX_IMAGE_CHUNK), &mut buf).unwrap();
    assert!(buf.len() - 4 > MAX_CONTROL_FRAME_LEN && buf.len() - 4 <= MAX_FRAME_LEN);
}

/// 0.4 : un fils compromis ne peut pas annoncer une image hors bornes, ni une palette trop grande.
#[test]
fn given_hostile_image_headers_when_validated_then_they_are_refused() {
    let ok = header(1, 0, 1000, 100, 50, 16);
    assert!(Message::SubtitleImage(ok.clone()).validate().is_ok());
    let mut cases: Vec<(&str, SubtitleImageHeader)> = Vec::with_capacity(12);
    assert!(cases.is_empty());
    cases.push(("grande", SubtitleImageHeader { width: 60_000, height: 60_000, data_len: 100, ..ok.clone() }));
    cases.push(("palette", SubtitleImageHeader { palette_len: 300, ..ok.clone() }));
    cases.push(("palette vide", SubtitleImageHeader { palette_len: 0, ..ok.clone() }));
    cases.push(("largeur nulle", SubtitleImageHeader { width: 0, ..ok.clone() }));
    cases.push(("côté", SubtitleImageHeader { width: 4_097, data_len: 4_097 * 50 + 64, ..ok.clone() }));
    cases.push((
        "mégapixels",
        SubtitleImageHeader { width: 4_096, height: 2_049, data_len: 4_096 * 2_049 + 64, ..ok.clone() },
    ));
    cases.push(("longueur", SubtitleImageHeader { data_len: ok.data_len + 1, ..ok.clone() }));
    cases.push(("hors canevas", SubtitleImageHeader { x: 1_900, ..ok.clone() }));
    cases.push(("canevas", SubtitleImageHeader { canvas_width: 9_000, ..ok.clone() }));
    cases.push(("minutage", SubtitleImageHeader { start_ms: 10, end_ms: 10, ..ok.clone() }));
    cases.push(("durée", SubtitleImageHeader { end_ms: MAX_CUE_DURATION_MS + 1, ..ok.clone() }));
    cases.push(("négatif", SubtitleImageHeader { start_ms: -1, ..ok.clone() }));
    for (name, h) in cases {
        assert!(Message::SubtitleImage(h).validate().is_err(), "{name}");
    }
    assert!(data(1, 0, 0).validate().is_err(), "morceau vide");
    assert!(data(1, 0, MAX_IMAGE_CHUNK + 1).validate().is_err(), "morceau trop gros");
    for bad in
        [window(1, -1, 10), window(1, 10, 10), window(1, 0, MAX_SUBTITLE_WINDOW_MS + 1), window(1, 0, MAX_TIME_MS + 1)]
    {
        assert!(bad.validate().is_err(), "{bad:?}");
    }
}

#[test]
fn given_a_window_when_images_arrive_then_they_are_delivered_until_done() {
    let mut s = image_session();
    s.send(&window(1, 0, 30_000)).unwrap();
    deliver_image(&mut s, header(1, 1_000, 3_000, 700, 80, 16)).unwrap();
    deliver_image(&mut s, header(1, 5_000, 6_000, 10, 10, 2)).unwrap();
    assert_eq!(s.receive(&Message::SubtitleWindowDone { epoch: 1, from_ms: 0 }), Ok(Verdict::Deliver));
    // La fenêtre suivante peut partir.
    s.send(&window(1, 30_000, 60_000)).unwrap();
}

/// Au plus deux fenêtres d'avance : la troisième est refusée par l'émetteur.
#[test]
fn given_two_windows_in_flight_when_a_third_is_sent_then_it_is_refused() {
    let mut s = image_session();
    s.send(&window(1, 0, 30_000)).unwrap();
    s.send(&window(1, 30_000, 60_000)).unwrap();
    assert!(matches!(s.send(&window(1, 60_000, 90_000)), Err(IpcError::OutOfSequence { .. })));
    // Une fenêtre qui n'existe que dans une session d'images, jamais ailleurs.
    let mut text = ready(Peer::Subtitles);
    text.send(&open_subtitles(Codec::Srt, 0, 0)).unwrap();
    assert!(text.send(&window(1, 0, 30_000)).is_err());
}

/// Hostile : image sans fenêtre, hors fenêtre, deux en-têtes à la suite, `Done` incomplet ou sans fenêtre.
#[test]
fn given_images_out_of_sequence_when_received_then_the_session_closes() {
    let cases: Vec<(&str, Vec<Message>)> = vec![
        ("sans fenêtre", vec![Message::SubtitleImage(header(1, 0, 1000, 10, 10, 2))]),
        ("morceau seul", vec![window(1, 0, 30_000), data(1, 0, 10)]),
        (
            "hors de la fenêtre",
            vec![window(1, 10_000, 40_000), Message::SubtitleImage(header(1, 50_000, 52_000, 10, 10, 2))],
        ),
        (
            "deux en-têtes",
            vec![
                window(1, 0, 30_000),
                Message::SubtitleImage(header(1, 0, 1000, 10, 10, 2)),
                Message::SubtitleImage(header(1, 0, 1000, 10, 10, 2)),
            ],
        ),
        (
            "Done incomplet",
            vec![
                window(1, 0, 30_000),
                Message::SubtitleImage(header(1, 0, 1000, 10, 10, 2)),
                Message::SubtitleWindowDone { epoch: 1, from_ms: 0 },
            ],
        ),
        ("Done sans fenêtre", vec![Message::SubtitleWindowDone { epoch: 1, from_ms: 0 }]),
        ("Done d'une autre fenêtre", vec![window(1, 0, 30_000), Message::SubtitleWindowDone { epoch: 1, from_ms: 5 }]),
    ];
    for (name, steps) in cases {
        let mut s = image_session();
        let mut failed = false;
        for step in steps {
            let result = match &step {
                Message::SubtitleWindow { .. } => s.send(&step).map(|()| Verdict::Deliver),
                other => s.receive(other),
            };
            if result.is_err() {
                failed = true;
                break;
            }
        }
        assert!(failed, "{name} aurait dû être refusé");
        assert_eq!(
            s.receive(&Message::SubtitleWindowDone { epoch: 1, from_ms: 0 }),
            Err(IpcError::SessionClosed),
            "{name}"
        );
    }
}

/// Hostile : un morceau hors ordre, en trop, ou un octet de plus que la longueur annoncée.
#[test]
fn given_hostile_chunks_when_received_then_the_session_closes() {
    let start = |h: SubtitleImageHeader| {
        let mut s = image_session();
        s.send(&window(1, 0, 30_000)).unwrap();
        assert_eq!(s.receive(&Message::SubtitleImage(h)), Ok(Verdict::Deliver));
        s
    };
    let h = header(1, 0, 1000, 200, 100, 16); // 20 000 + 64 octets : deux morceaux
    assert_eq!(h.data_len, 20_064);
    // Hors ordre : l'index 1 avant l'index 0.
    assert!(matches!(start(h.clone()).receive(&data(1, 1, 100)), Err(IpcError::InvalidField(_))));
    // En trop : le premier morceau dépasse la longueur annoncée.
    let small = header(1, 0, 1000, 4, 4, 2); // 16 + 8 = 24 octets
    assert!(matches!(start(small.clone()).receive(&data(1, 0, 25)), Err(IpcError::InvalidField(_))));
    // Image complète puis un morceau de plus : pas d'image en cours.
    let mut s = start(small.clone());
    assert_eq!(s.receive(&data(1, 0, 24)), Ok(Verdict::Deliver));
    assert!(matches!(s.receive(&data(1, 1, 1)), Err(IpcError::OutOfSequence { .. })));
    // Un index répété.
    let mut s = start(h);
    assert_eq!(s.receive(&data(1, 0, MAX_IMAGE_CHUNK)), Ok(Verdict::Deliver));
    assert!(matches!(s.receive(&data(1, 0, 10)), Err(IpcError::InvalidField(_))));
}

/// 0.4 : plus de 16 images vivantes en même temps : session fermée.
#[test]
fn given_more_than_16_live_images_when_received_then_the_session_closes() {
    let mut s = image_session();
    s.send(&window(1, 0, 30_000)).unwrap();
    for i in 0..MAX_LIVE_IMAGES {
        deliver_image(&mut s, header(1, i as i64, 20_000, 4, 4, 2)).unwrap();
    }
    assert!(matches!(
        s.receive(&Message::SubtitleImage(header(1, 20, 20_000, 4, 4, 2))),
        Err(IpcError::InvalidField("live_images"))
    ));
}

/// Les images dont la fin est passée ne comptent plus comme vivantes.
#[test]
fn given_sequential_images_when_received_then_only_overlapping_ones_count_as_live() {
    let mut s = image_session();
    s.send(&window(1, 0, 30_000)).unwrap();
    for i in 0..100i64 {
        deliver_image(&mut s, header(1, i * 100, i * 100 + 50, 4, 4, 2)).unwrap();
    }
    assert_eq!(s.receive(&Message::SubtitleWindowDone { epoch: 1, from_ms: 0 }), Ok(Verdict::Deliver));
}

/// Plafonds par fenêtre : nombre d'images et octets cumulés.
#[test]
fn given_a_window_over_its_caps_when_received_then_the_session_closes() {
    let mut s = image_session();
    s.send(&window(1, 0, 30_000)).unwrap();
    let mut closed = false;
    for i in 0..(MAX_WINDOW_IMAGES as i64 + 1) {
        let h = header(1, i * 10, i * 10 + 5, 1, 1, 1);
        match s.receive(&Message::SubtitleImage(h)) {
            Ok(_) => {
                if s.receive(&data(1, 0, 5)).is_err() {
                    closed = true;
                    break;
                }
            }
            Err(IpcError::InvalidField(_)) => {
                closed = true;
                break;
            }
            Err(other) => panic!("{other:?}"),
        }
    }
    assert!(closed, "plus de {MAX_WINDOW_IMAGES} images dans une fenêtre");
    let mut s = image_session();
    s.send(&window(1, 0, 30_000)).unwrap();
    // 4 Mpx x 9 images dépassent 32 Mio cumulés.
    let big = header(1, 0, 1000, 4_096, 1_024, 256);
    let mut refused = false;
    for i in 0..10i64 {
        let h = SubtitleImageHeader { start_ms: i * 2000, end_ms: i * 2000 + 1000, ..big.clone() };
        if s.receive(&Message::SubtitleImage(h)).is_err() {
            refused = true;
            break;
        }
        let mut sent = 0usize;
        let mut index = 0u16;
        while sent < big.data_len as usize {
            let n = (big.data_len as usize - sent).min(MAX_IMAGE_CHUNK);
            assert!(s.receive(&data(1, index, n)).is_ok());
            sent += n;
            index += 1;
        }
    }
    assert!(refused, "32 Mio cumulés par fenêtre");
}

/// 0.5 : une fenêtre d'une nouvelle époque rend périmées les images de l'ancienne ; au plus 64 puis session fermée.
#[test]
fn given_a_new_epoch_window_when_old_images_arrive_then_they_are_stale_up_to_64_then_closed() {
    let mut s = image_session();
    s.send(&window(1, 0, 30_000)).unwrap();
    s.send(&window(2, 120_000, 150_000)).unwrap();
    for _ in 0..MAX_STALE_MESSAGES {
        assert_eq!(s.receive(&Message::SubtitleImage(header(1, 0, 1000, 4, 4, 2))), Ok(Verdict::Stale));
    }
    assert!(matches!(s.receive(&Message::SubtitleImage(header(1, 0, 1000, 4, 4, 2))), Err(IpcError::StaleFlood)));
}

/// Après un saut, les images et le `Done` de l'époque 1 sont jetés ; ceux de l'époque 2 sont livrés.
#[test]
fn given_a_new_epoch_when_images_of_both_epochs_arrive_then_old_ones_are_dropped_and_new_ones_delivered() {
    let mut s = image_session();
    s.send(&window(1, 0, 30_000)).unwrap();
    s.send(&window(2, 120_000, 150_000)).unwrap();
    assert_eq!(s.receive(&Message::SubtitleImage(header(1, 0, 1000, 4, 4, 2))), Ok(Verdict::Stale));
    assert_eq!(s.receive(&data(1, 0, 24)), Ok(Verdict::Stale));
    assert_eq!(s.receive(&Message::SubtitleWindowDone { epoch: 1, from_ms: 0 }), Ok(Verdict::Stale));
    deliver_image(&mut s, header(2, 121_000, 123_000, 4, 4, 2)).unwrap();
    assert_eq!(s.receive(&Message::SubtitleWindowDone { epoch: 2, from_ms: 120_000 }), Ok(Verdict::Deliver));
    // Une époque future jamais demandée : refus.
    assert!(matches!(
        s.receive(&Message::SubtitleImage(header(9, 0, 1000, 4, 4, 2))),
        Err(IpcError::EpochFromFuture { .. })
    ));
}

/// Une époque de fenêtre ne recule jamais.
#[test]
fn given_epochs_going_backwards_when_windows_are_sent_then_the_session_refuses() {
    let mut s = image_session();
    s.send(&window(3, 0, 30_000)).unwrap();
    assert!(matches!(s.send(&window(2, 0, 30_000)), Err(IpcError::EpochNotIncreasing { .. })));
}

/// Les messages d'images sont dans un seul sens : fils vers principal (sauf `SubtitleWindow`, principal vers fils).
#[test]
fn given_image_messages_in_the_wrong_direction_when_sent_or_received_then_refused() {
    let mut s = image_session();
    assert!(matches!(s.send(&Message::SubtitleImage(header(1, 0, 1000, 4, 4, 2))), Err(IpcError::WrongDirection(_))));
    assert!(matches!(s.send(&data(1, 0, 4)), Err(IpcError::WrongDirection(_))));
    assert!(matches!(s.send(&Message::SubtitleWindowDone { epoch: 1, from_ms: 0 }), Err(IpcError::WrongDirection(_))));
    let mut other = ready(Peer::Decode);
    assert!(other.receive(&Message::SubtitleWindowDone { epoch: 1, from_ms: 0 }).is_err());
    let mut s = image_session();
    assert!(s.receive(&window(1, 0, 1000)).is_err(), "SubtitleWindow reçue du fils : mauvais sens");
}

// ---- Revue Gemini de #254 ----------------------------------------------------------------------------------------

/// Bloquant 1 : une image intercalée qui recule dans le temps ne vide pas les images vivantes.
#[test]
fn given_an_image_starting_before_the_previous_one_when_received_then_the_session_closes() {
    let mut s = image_session();
    s.send(&window(1, 0, 30_000)).unwrap();
    deliver_image(&mut s, header(1, 29_000, 30_000, 4, 4, 2)).unwrap();
    assert_eq!(
        s.receive(&Message::SubtitleImage(header(1, 0, 10_000, 4, 4, 2))),
        Err(IpcError::InvalidField("image_order"))
    );
}

/// Bloquant 1 : le plafond des 16 images vivantes tient, et les images vivantes ne passent pas d'une fenêtre à l'autre
/// sans que les débuts repartent (la fin d'une fenêtre vide le compte).
#[test]
fn given_seventeen_simultaneous_images_when_received_then_the_seventeenth_is_refused() {
    let mut s = image_session();
    s.send(&window(1, 0, 30_000)).unwrap();
    for i in 0..MAX_LIVE_IMAGES as i64 {
        deliver_image(&mut s, header(1, i, 20_000, 4, 4, 2)).unwrap();
    }
    assert_eq!(
        s.receive(&Message::SubtitleImage(header(1, 16, 20_000, 4, 4, 2))),
        Err(IpcError::InvalidField("live_images"))
    );
}

#[test]
fn given_a_finished_window_when_the_next_one_starts_then_the_live_count_and_order_restart() {
    let mut s = image_session();
    s.send(&window(1, 0, 30_000)).unwrap();
    s.send(&window(1, 30_000, 60_000)).unwrap();
    for i in 0..MAX_LIVE_IMAGES as i64 {
        deliver_image(&mut s, header(1, 25_000 + i, 40_000, 4, 4, 2)).unwrap();
    }
    assert_eq!(s.receive(&Message::SubtitleWindowDone { epoch: 1, from_ms: 0 }), Ok(Verdict::Deliver));
    // Début plus ancien que la dernière image de la fenêtre précédente : permis, la nouvelle fenêtre repart.
    deliver_image(&mut s, header(1, 30_000, 31_000, 4, 4, 2)).unwrap();
}

/// Bloquant 2 : un morceau non final doit être plein ; un petit morceau répété ne peut pas inonder la session.
#[test]
fn given_a_short_non_final_chunk_when_received_then_the_session_closes() {
    let mut s = image_session();
    s.send(&window(1, 0, 30_000)).unwrap();
    let h = header(1, 1_000, 2_000, 700, 80, 16);
    assert!(h.data_len as usize > MAX_IMAGE_CHUNK);
    assert_eq!(s.receive(&Message::SubtitleImage(h)), Ok(Verdict::Deliver));
    assert_eq!(s.receive(&data(1, 0, 1)), Err(IpcError::InvalidField("image_chunk_size")));
}

#[test]
fn given_the_largest_image_when_chunked_then_the_chunk_count_stays_far_below_the_index_limit() {
    let h = SubtitleImageHeader { x: 0, y: 0, ..header(1, 1_000, 2_000, 1_024, 1_024, 256) };
    assert!(h.data_len.div_ceil(MAX_IMAGE_CHUNK as u32) < 1_000);
    let mut s = image_session();
    s.send(&window(1, 0, 30_000)).unwrap();
    deliver_image(&mut s, h).unwrap();
}

/// Bloquant 3 : des sauts répétés ne cumulent pas le compte de messages périmés d'un fils honnête.
#[test]
fn given_many_seeks_each_followed_by_a_few_stale_messages_when_received_then_the_child_is_not_killed() {
    let mut s = image_session();
    for epoch in 1..=40u32 {
        s.send(&window(epoch, 0, 30_000)).unwrap();
        if epoch > 1 {
            for _ in 0..3 {
                assert_eq!(s.receive(&data(epoch - 1, 0, 4)), Ok(Verdict::Stale));
            }
        }
    }
}

/// Bloquant 4 : la poignée auxiliaire est distincte du fichier.
#[test]
fn given_an_aux_handle_equal_to_the_file_handle_when_validated_then_it_is_refused() {
    let same = Message::OpenSubtitles {
        epoch: 1,
        file_handle: 0x10,
        aux_handle: 0x10,
        track_id: 0,
        format_hint: Codec::VobSub,
    };
    assert_eq!(same.validate(), Err(IpcError::InvalidField("aux_handle")));
}

/// Mineur : le principal revalide l'alignement, la couleur et garde la troncature d'une cue venue du fils.
#[test]
fn given_a_cue_with_hostile_alignment_and_color_when_revalidated_then_they_are_neutralised() {
    use utsushi_ipc::subtitle::revalidate_cues;
    let mut cue = styled_cue(200, true, Some(0x0100_0000));
    let kept = revalidate_cues(vec![cue.clone()]);
    assert_eq!((kept[0].alignment, kept[0].truncated), (0, true));
    assert_eq!(kept[0].lines[0].spans[0].color, None);
    cue.alignment = 9;
    cue.lines[0].spans[0].color = Some(0xFF_FFFF);
    let kept = revalidate_cues(vec![cue]);
    assert_eq!((kept[0].alignment, kept[0].lines[0].spans[0].color), (9, Some(0xFF_FFFF)));
}
