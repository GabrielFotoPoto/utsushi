//! Tests du service du fils de sous-titres en protocole v8 (lot ST.9), sans processus : des tampons en mémoire tiennent
//! lieu de tubes. Critères 9.1 à 9.5 (la partie « piste d'un conteneur » passe par une source de blocs factice : le
//! lecteur MKV est ST.7, le lecteur MP4 ST.8). Données fictives `ZZ-TEST` uniquement.

use std::io::{self, Cursor, Read};
use std::sync::mpsc::{Receiver, Sender, channel};

use utsushi_analyze::subtitles::dispatch::{SubtitleFormat, TrackBlock, TrackData, detect_format};
use utsushi_analyze::subtitles::image::{ImageCue, PalettedImage, Rgba, SubtitleRect};
use utsushi_analyze::subtitles::transport::select_window_images;
use utsushi_analyze::{ServeError, serve_subtitles, serve_subtitles_session, serve_subtitles_tracks};
use utsushi_ipc::limits::{MAX_IMAGE_CHUNK, MAX_LIVE_IMAGES, MAX_WINDOW_IMAGE_BYTES, MAX_WINDOW_IMAGES};
use utsushi_ipc::{
    Codec, ErrorCode, Kind, Message, Peer, Role, Session, Verdict, encode_frame, read_message, write_message,
};

// ---- Aides ---------------------------------------------------------------------------------------------------

fn frames(messages: &[Message]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for message in messages {
        encode_frame(message, &mut bytes).expect("trame valide");
    }
    bytes
}

fn sent(output: &[u8]) -> Vec<Message> {
    let mut reader = output;
    let mut messages = Vec::new();
    while let Some(message) = read_message(&mut reader).expect("sortie lisible") {
        messages.push(message);
    }
    messages
}

fn hello() -> Message {
    Message::Hello { role: Role::Main }
}

fn open_subtitles(hint: Codec, track_id: u32) -> Message {
    Message::OpenSubtitles { epoch: 1, file_handle: 7, aux_handle: 0, track_id, format_hint: hint }
}

fn window(epoch: u32, from_ms: i64, to_ms: i64) -> Message {
    Message::SubtitleWindow { epoch, from_ms, to_ms }
}

const SRT: &str =
    "1\n00:00:01,000 --> 00:00:02,500\nZZ-TEST premiere\n\n2\n00:00:03,000 --> 00:00:04,000\nZZ-TEST seconde\n";
const VTT: &str = "WEBVTT\n\n00:01.000 --> 00:02.500\nZZ-TEST <b>gras</b>\n";
const ASS: &str = "[Script Info]\nScriptType: v4.00+\n\n[V4+ Styles]\n\
Format: Name, PrimaryColour, Bold, Italic, Underline, Alignment\n\
Style: Default, &H00FFFFFF, 0, 0, 0, 2\n\n\
[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\an8\\c&H0000FF&}ZZ-TEST haut rouge\n";

/// Sert une session en mémoire : tout ce que le principal enverra, le fichier, puis ce que le fils a répondu.
fn serve(messages: &[Message], file: Vec<u8>) -> (Result<(), ServeError>, Vec<Message>) {
    let input = frames(messages);
    let mut output = Vec::new();
    let result = serve_subtitles(&mut input.as_slice(), &mut output, |_| Ok(Cursor::new(file)));
    (result, sent(&output))
}

fn cues_of(messages: &[Message]) -> Vec<utsushi_ipc::SubtitleCue> {
    messages
        .iter()
        .filter_map(|m| match m {
            Message::SubtitleCues { cues, .. } => Some(cues.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

// ---- Construction d'un flux PGS (.sup) synthétique ------------------------------------------------------------------

fn sup_segment(pts_ms: u64, seg_type: u8, payload: &[u8]) -> Vec<u8> {
    let pts = u32::try_from(pts_ms * 90).unwrap();
    let mut out = b"PG".to_vec();
    out.extend_from_slice(&pts.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.push(seg_type);
    out.extend_from_slice(&u16::try_from(payload.len()).unwrap().to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn pcs(canvas: (u16, u16), comp: u16, state: u8, object: Option<(u16, u16)>) -> Vec<u8> {
    let mut p = Vec::new();
    p.extend_from_slice(&canvas.0.to_be_bytes());
    p.extend_from_slice(&canvas.1.to_be_bytes());
    p.push(0x10);
    p.extend_from_slice(&comp.to_be_bytes());
    p.push(state);
    p.push(0x00);
    p.push(0);
    match object {
        None => p.push(0),
        Some((x, y)) => {
            p.push(1);
            p.extend_from_slice(&0u16.to_be_bytes());
            p.push(0);
            p.push(0x00);
            p.extend_from_slice(&x.to_be_bytes());
            p.extend_from_slice(&y.to_be_bytes());
        }
    }
    p
}

fn rle_solid(width: u16, height: u16, color: u8) -> Vec<u8> {
    let mut out = Vec::new();
    for _ in 0..height {
        out.push(0x00);
        if width <= 63 {
            out.push(0x80 | u8::try_from(width).unwrap());
        } else {
            out.push(0xC0 | u8::try_from(width >> 8).unwrap());
            out.push(u8::try_from(width & 0xFF).unwrap());
        }
        out.push(color);
        out.extend_from_slice(&[0x00, 0x00]);
    }
    out
}

/// Un flux `.sup` de `count` sous-titres d'une image 8 x 4, le n-ième de `2 000 * n + 1 000` à `2 000 * n + 2 500` ms.
fn sup_stream(count: u64) -> Vec<u8> {
    sup_stream_sized(count, 8, 4)
}

/// Comme [`sup_stream`] avec des images de `width` x `height` pixels.
fn sup_stream_sized(count: u64, width: u16, height: u16) -> Vec<u8> {
    let mut stream = Vec::new();
    for n in 0..count {
        let start = 2_000 * n + 1_000;
        let wds = {
            let mut w = vec![1u8, 0];
            for v in [100u16, 100, width, height] {
                w.extend_from_slice(&v.to_be_bytes());
            }
            w
        };
        let rle = rle_solid(width, height, 1);
        let mut ods = Vec::new();
        ods.extend_from_slice(&0u16.to_be_bytes());
        ods.push(0);
        ods.push(0xC0);
        let total = 4 + rle.len();
        ods.extend_from_slice(&[(total >> 16) as u8, (total >> 8) as u8, total as u8]);
        ods.extend_from_slice(&width.to_be_bytes());
        ods.extend_from_slice(&height.to_be_bytes());
        ods.extend_from_slice(&rle);
        let pds = [0u8, 0, 0, 16, 128, 128, 0, 1, 235, 128, 128, 255];
        stream.extend_from_slice(&sup_segment(
            start,
            0x16,
            &pcs((1920, 1080), 2 * n as u16 + 1, 0x80, Some((100, 100))),
        ));
        stream.extend_from_slice(&sup_segment(start, 0x17, &wds));
        stream.extend_from_slice(&sup_segment(start, 0x14, &pds));
        stream.extend_from_slice(&sup_segment(start, 0x15, &ods));
        stream.extend_from_slice(&sup_segment(start, 0x80, &[]));
        stream.extend_from_slice(&sup_segment(start + 1_500, 0x16, &pcs((1920, 1080), 2 * n as u16 + 2, 0x00, None)));
        stream.extend_from_slice(&sup_segment(start + 1_500, 0x80, &[]));
    }
    stream
}

/// Fait passer les réponses du fils par l'automate du principal : tout doit être livré, rien refusé.
fn principal_accepts(open: &Message, windows: &[Message], replies: &[Message]) {
    let mut principal = Session::new(Peer::Subtitles);
    principal.send(&hello()).unwrap();
    for message in replies {
        if let Message::Hello { .. } = message {
            principal.receive(message).unwrap();
            principal.send(open).unwrap();
            for w in windows {
                principal.send(w).unwrap();
            }
        } else {
            assert_eq!(principal.receive(message), Ok(Verdict::Deliver), "{:?}", message.kind());
        }
    }
}

// ---- 9.2 : le contenu décide du format ---------------------------------------------------------------------------

/// 9.2 GIVEN SRT, WebVTT, ASS et .sup WHEN détectés THEN le contenu décide, jamais un nom ; inconnu : aucun format.
#[test]
fn given_file_contents_when_detected_then_the_content_decides_the_format() {
    assert_eq!(detect_format(SRT.as_bytes()), Some(SubtitleFormat::Srt));
    assert_eq!(detect_format(VTT.as_bytes()), Some(SubtitleFormat::WebVtt));
    assert_eq!(detect_format(ASS.as_bytes()), Some(SubtitleFormat::Ass));
    assert_eq!(detect_format(&sup_stream(1)), Some(SubtitleFormat::Pgs));
    let mut with_bom = vec![0xEF, 0xBB, 0xBF];
    with_bom.extend_from_slice(VTT.as_bytes());
    assert_eq!(detect_format(&with_bom), Some(SubtitleFormat::WebVtt));
    // SSA d'ancienne génération : seulement la section `[V4 Styles]`.
    assert_eq!(detect_format(b"[Script Info]\nScriptType: v4.00\n\n[V4 Styles]\n"), Some(SubtitleFormat::Ass));
    for unknown in [&b""[..], b"ZZ-TEST au hasard\nrien de connu\n", &[0u8, 1, 2, 3, 255, 254, 253][..]] {
        assert_eq!(detect_format(unknown), None);
    }
}

/// 9.2 GIVEN un contenu ASS dans « ZZ-TEST-faux.srt » (indice Srt) WHEN ouvert THEN lu comme ASS, avec alignement et
/// couleur transmis.
#[test]
fn given_ass_content_with_a_srt_hint_when_opened_then_it_is_read_as_ass_with_style() {
    let (result, replies) = serve(&[hello(), open_subtitles(Codec::Srt, 0)], ASS.as_bytes().to_vec());
    assert!(result.is_ok(), "{result:?}");
    let cues = cues_of(&replies);
    assert_eq!(cues.len(), 1);
    assert_eq!((cues[0].start_ms, cues[0].end_ms), (1_000, 3_000));
    assert_eq!(cues[0].alignment, 8, "\\an8 transmis");
    assert_eq!(cues[0].lines[0].spans[0].color, Some(0xFF0000), "couleur 0xRRGGBB (ASS BGR 0000FF = rouge)");
    principal_accepts(&open_subtitles(Codec::Srt, 0), &[], &replies);
}

/// 9.2 GIVEN du WebVTT sans indice et un SRT avec l'ancien `Open` WHEN ouverts THEN lus par le contenu.
#[test]
fn given_vtt_with_an_unknown_hint_and_srt_with_the_legacy_open_when_opened_then_both_are_served() {
    let (result, replies) = serve(&[hello(), open_subtitles(Codec::Unknown, 0)], VTT.as_bytes().to_vec());
    assert!(result.is_ok());
    let cues = cues_of(&replies);
    assert_eq!(cues.len(), 1);
    assert!(cues[0].lines[0].spans.iter().any(|s| s.bold && s.text == "gras"));

    let legacy = Message::Open { epoch: 1, file_handle: 7, start_us: 0 };
    let (result, replies) = serve(&[hello(), legacy], SRT.as_bytes().to_vec());
    assert!(result.is_ok());
    assert_eq!(cues_of(&replies).len(), 2);
}

/// 9.2 GIVEN un contenu inconnu, ou un format incompatible avec le type de session WHEN ouvert THEN `Error`
/// `UnsupportedSubtitle`, aucun extrait du fichier.
#[test]
fn given_unknown_or_mismatched_content_when_opened_then_unsupported_subtitle() {
    let hostile = b"ZZ-TEST-SECRET inconnu\nrien\n".to_vec();
    let (result, replies) = serve(&[hello(), open_subtitles(Codec::Srt, 0)], hostile);
    assert!(result.is_ok());
    assert_eq!(replies[1], Message::Error { code: ErrorCode::UnsupportedSubtitle });

    // Un .sup dans une session texte : le principal attend des cues, jamais des images.
    let (_, replies) = serve(&[hello(), open_subtitles(Codec::Srt, 0)], sup_stream(1));
    assert_eq!(replies[1], Message::Error { code: ErrorCode::UnsupportedSubtitle });

    // Du texte dans une session image : la réponse vient à la première fenêtre.
    let (_, replies) = serve(&[hello(), open_subtitles(Codec::Pgs, 0), window(1, 0, 30_000)], SRT.as_bytes().to_vec());
    assert_eq!(replies.last(), Some(&Message::Error { code: ErrorCode::UnsupportedSubtitle }));

    // VobSub n'est pas encore lu : refus typé dès l'ouverture, sans attendre de fenêtre.
    let (_, replies) = serve(&[hello(), open_subtitles(Codec::VobSub, 0)], Vec::new());
    assert_eq!(replies[1], Message::Error { code: ErrorCode::UnsupportedSubtitle });
}

/// Hostile : un fichier trop gros ou illisible reste une erreur typée ; la borne tient sur une source sans fin.
#[test]
fn given_oversized_or_unreadable_files_when_opened_then_typed_errors_and_bounded_reads() {
    struct Endless;
    impl Read for Endless {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            buf.fill(b'0');
            Ok(buf.len())
        }
    }
    let input = frames(&[hello(), open_subtitles(Codec::Srt, 0)]);
    let mut output = Vec::new();
    let result = serve_subtitles(&mut input.as_slice(), &mut output, |_| Ok(Endless));
    assert!(result.is_ok());
    assert_eq!(sent(&output)[1], Message::Error { code: ErrorCode::SubtitleTooLarge });

    let input = frames(&[hello(), open_subtitles(Codec::Srt, 0)]);
    let mut output = Vec::new();
    let result = serve_subtitles(&mut input.as_slice(), &mut output, |_| -> io::Result<Cursor<Vec<u8>>> {
        Err(io::ErrorKind::PermissionDenied.into())
    });
    assert!(result.is_ok());
    assert_eq!(sent(&output)[1], Message::Error { code: ErrorCode::OpenFailed });
}

// ---- 9.3 : fenêtres d'images ---------------------------------------------------------------------------------------

/// 9.3 GIVEN une piste PGS WHEN `SubtitleWindow { 0, 30 000 }` THEN les images de l'intervalle, en morceaux de 15 Kio
/// au plus, puis `SubtitleWindowDone` ; le principal (automate de session) accepte tout.
#[test]
fn given_a_pgs_file_when_a_window_arrives_then_images_in_chunks_then_window_done() {
    let open = open_subtitles(Codec::Pgs, 0);
    let windows = [window(1, 0, 6_000), window(1, 6_000, 30_000)];
    let mut messages = vec![hello(), open.clone()];
    messages.extend(windows.iter().cloned());
    let (result, replies) = serve(&messages, sup_stream(4));
    assert!(result.is_ok(), "{result:?}");

    // Hello, puis fenêtre [0, 6 000[ : les cues de 1 000, 3 000 et 5 000 (jusqu'à 6 500), puis Done(0) ; fenêtre
    // [6 000, 30 000[ : la cue de 5 000 encore affichée jusqu'à 6 500, puis celle de 7 000, puis Done(6 000).
    let kinds: Vec<Kind> = replies.iter().map(Message::kind).collect();
    let images = kinds.iter().filter(|k| **k == Kind::SubtitleImage).count();
    assert_eq!(images, 5, "{kinds:?}");
    let dones: Vec<&Message> = replies.iter().filter(|m| m.kind() == Kind::SubtitleWindowDone).collect();
    assert_eq!(
        dones,
        [
            &Message::SubtitleWindowDone { epoch: 1, from_ms: 0 },
            &Message::SubtitleWindowDone { epoch: 1, from_ms: 6_000 }
        ]
    );
    for message in &replies {
        if let Message::SubtitleImageData { bytes, .. } = message {
            assert!(bytes.len() <= MAX_IMAGE_CHUNK);
        }
    }
    // Palette RGBA (2 x 4 octets) puis 8 x 4 indices : 40 octets d'une image.
    let Some(Message::SubtitleImage(header)) = replies.iter().find(|m| m.kind() == Kind::SubtitleImage) else {
        panic!("une image attendue")
    };
    assert_eq!((header.start_ms, header.end_ms), (1_000, 2_500));
    assert_eq!((header.x, header.y, header.width, header.height), (100, 100, 8, 4));
    assert_eq!((header.canvas_width, header.canvas_height), (1920, 1080));
    assert_eq!(header.data_len, 2 * 4 + 8 * 4);
    principal_accepts(&open, &windows, &replies);
}

/// 9.3 GIVEN une fenêtre sans image WHEN servie THEN seulement `SubtitleWindowDone` (écho de `from_ms`).
#[test]
fn given_an_empty_window_when_served_then_only_window_done() {
    let (result, replies) = serve(&[hello(), open_subtitles(Codec::Pgs, 0), window(1, 50_000, 80_000)], sup_stream(2));
    assert!(result.is_ok());
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[1], Message::SubtitleWindowDone { epoch: 1, from_ms: 50_000 });
}

/// Hostile : trop d'images simultanées, trop d'images ou d'octets dans une fenêtre : la sélection du fils s'arrête aux
/// limites que le principal refuserait (16 vivantes, 2 048 images, 32 Mio), au lieu de faire fermer la session.
#[test]
fn given_more_images_than_the_limits_when_selected_then_the_window_stays_acceptable_to_the_principal() {
    let image = |palette: usize, side: u32| PalettedImage {
        canvas_width: 1920,
        canvas_height: 1080,
        rect: SubtitleRect { x: 0, y: 0, width: side, height: side },
        palette: vec![Rgba { r: 1, g: 2, b: 3, a: 255 }; palette],
        pixels: vec![0; (side * side) as usize],
    };
    // 40 cues d'une image, toutes vivantes sur [0, 3 600 000) : seules 16 passent.
    let cues: Vec<ImageCue> =
        (0..40u64).map(|n| ImageCue { start_ms: n, end_ms: 3_000_000, images: vec![image(2, 4)] }).collect();
    let selected = select_window_images(&cues, 0, 30_000);
    assert_eq!(selected.len(), MAX_LIVE_IMAGES);
    assert!(selected.windows(2).all(|w| w[0].start_ms <= w[1].start_ms), "ordre des débuts conservé");

    // 3 000 cues courtes et disjointes : au plus 2 048 images.
    let many: Vec<ImageCue> =
        (0..3_000u64).map(|n| ImageCue { start_ms: n * 10, end_ms: n * 10 + 5, images: vec![image(2, 4)] }).collect();
    assert_eq!(select_window_images(&many, 0, 100_000).len(), MAX_WINDOW_IMAGES);

    // Des images de 2 Mpx (palette comprise) : le total d'octets de la fenêtre reste sous 32 Mio.
    let big: Vec<ImageCue> = (0..100u64)
        .map(|n| ImageCue { start_ms: n * 1_000, end_ms: n * 1_000 + 500, images: vec![image(256, 1_414)] })
        .collect();
    let selected = select_window_images(&big, 0, 100_000);
    let total: usize = selected.iter().map(|i| i.data_len()).sum();
    assert!(total <= MAX_WINDOW_IMAGE_BYTES && selected.len() < 100, "{} images, {total} octets", selected.len());

    // Seules les images qui rencontrent la fenêtre sont choisies.
    let line = vec![ImageCue { start_ms: 1_000, end_ms: 2_000, images: vec![image(2, 4)] }];
    assert_eq!(select_window_images(&line, 2_000, 5_000).len(), 0, "fin exclue");
    assert_eq!(select_window_images(&line, 0, 1_000).len(), 0, "fenêtre [0, 1000[ : début exclu");
    assert_eq!(select_window_images(&line, 1_999, 5_000).len(), 1);
}

/// Un tube d'octets alimenté depuis le test : la lecture bloque tant qu'il reste un émetteur.
struct ChannelRead {
    pending: Cursor<Vec<u8>>,
    rx: Receiver<Vec<u8>>,
    consumed: Sender<()>,
}

impl Read for ChannelRead {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let n = self.pending.read(buf)?;
            if n > 0 {
                return Ok(n);
            }
            match self.rx.recv() {
                Ok(bytes) => {
                    self.pending = Cursor::new(bytes);
                    let _ = self.consumed.send(());
                }
                Err(_) => return Ok(0),
            }
        }
    }
}

/// Sortie qui, dès qu'un message de la sorte `on` est écrit, fait « arriver » la fenêtre d'époque 2 : l'annulation est
/// déterministe (elle attend que le fil de lecture du fils ait pris la fenêtre).
struct Trigger {
    out: Vec<u8>,
    on: Kind,
    tx: Option<Sender<Vec<u8>>>,
    consumed: Receiver<()>,
    frame: Vec<u8>,
}

impl io::Write for Trigger {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.out.extend_from_slice(buf);
        let arrived = self.tx.is_some() && sent(&self.out).iter().any(|m| m.kind() == self.on);
        if arrived && let Some(tx) = self.tx.take() {
            tx.send(std::mem::take(&mut self.frame)).unwrap();
            self.consumed.recv_timeout(std::time::Duration::from_secs(5)).expect("fenêtre lue");
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Sert la fenêtre `[0, 100 000[` d'époque 1 ; quand un message de la sorte `on` sort, la fenêtre `[20 000, 50 000[` de
/// l'époque 2 arrive. Rend tout ce que le fils a écrit.
fn cancelled_after(on: Kind, file: Vec<u8>) -> Vec<Message> {
    let (tx, rx) = channel();
    let (consumed_tx, consumed_rx) = channel();
    let first = frames(&[hello(), open_subtitles(Codec::Pgs, 0), window(1, 0, 100_000)]);
    let input = ChannelRead { pending: Cursor::new(first), rx, consumed: consumed_tx };
    let mut output = Trigger {
        out: Vec::new(),
        on,
        tx: Some(tx),
        consumed: consumed_rx,
        frame: frames(&[window(2, 20_000, 50_000)]),
    };
    let result = serve_subtitles_session(
        input,
        &mut output,
        |_| Ok(Cursor::new(file)),
        |_, _| Err::<TrackData, _>(ErrorCode::UnsupportedSubtitle),
    );
    assert!(result.is_ok() || matches!(result, Err(ServeError::Disconnected)), "{result:?}");
    sent(&output.out)
}

fn done_epochs(replies: &[Message]) -> Vec<(u32, i64)> {
    replies
        .iter()
        .filter_map(|m| match m {
            Message::SubtitleWindowDone { epoch, from_ms } => Some((*epoch, *from_ms)),
            _ => None,
        })
        .collect()
}

/// 9.3 GIVEN une fenêtre en cours WHEN une fenêtre d'époque supérieure arrive THEN le travail en cours est abandonné
/// (aucun `SubtitleWindowDone` de l'ancienne époque) et la nouvelle fenêtre est servie.
#[test]
fn given_a_window_in_progress_when_a_higher_epoch_window_arrives_then_the_old_work_is_cancelled() {
    let replies = cancelled_after(Kind::SubtitleImage, sup_stream(20));
    assert_eq!(done_epochs(&replies), [(2, 20_000)], "{replies:?}");
    // Les images de l'ancienne époque déjà écrites restent possibles (le principal les jette) ; celles de l'époque 2 suivent.
    assert!(replies.iter().any(|m| matches!(m, Message::SubtitleImage(h) if h.epoch == 2)));
}

/// Revue de #259 : l'annulation joue aussi **entre les morceaux** d'une image (un 1080p a jusqu'à 274 morceaux, plus que
/// les 64 messages périmés que le principal tolère) et juste avant `SubtitleWindowDone`.
#[test]
fn given_a_multi_chunk_image_when_a_higher_epoch_window_arrives_then_no_more_chunks_of_the_old_epoch_are_sent() {
    // 200 x 200 pixels : 40 000 + 8 octets, soit 3 morceaux de 15 Kio au plus.
    let replies = cancelled_after(Kind::SubtitleImageData, sup_stream_sized(20, 200, 200));
    let old_chunks = replies.iter().filter(|m| matches!(m, Message::SubtitleImageData { epoch: 1, .. })).count();
    assert_eq!(old_chunks, 1, "le premier morceau est parti, pas le deuxième : {old_chunks}");
    assert_eq!(done_epochs(&replies), [(2, 20_000)]);
}

#[test]
fn given_the_last_chunk_sent_when_a_higher_epoch_window_arrives_then_the_old_window_done_is_not_sent() {
    // Une seule image d'un seul morceau dans l'ancienne fenêtre : l'arrivée est vue avant `SubtitleWindowDone`.
    let replies = cancelled_after(Kind::SubtitleImageData, sup_stream(1));
    assert!(!done_epochs(&replies).contains(&(1, 0)), "{replies:?}");
}

/// Hostile : une fenêtre d'époque inférieure, un message hors séquence ou une fenêtre dans une session texte sont des
/// fautes du principal : le fils s'arrête.
#[test]
fn given_a_protocol_fault_from_the_principal_when_served_then_the_child_stops_with_an_error() {
    let input = frames(&[hello(), open_subtitles(Codec::Pgs, 0), window(5, 0, 1_000), window(3, 0, 1_000)]);
    let mut output = Vec::new();
    let result = serve_subtitles(&mut input.as_slice(), &mut output, |_| Ok(Cursor::new(sup_stream(1))));
    assert!(matches!(result, Err(ServeError::Unexpected(Kind::SubtitleWindow))), "{result:?}");

    let input = frames(&[hello(), open_subtitles(Codec::Srt, 0), window(1, 0, 1_000)]);
    let mut output = Vec::new();
    let result = serve_subtitles(&mut input.as_slice(), &mut output, |_| Ok(Cursor::new(SRT.as_bytes().to_vec())));
    // Le texte est servi et terminé : le fils a fini sans lire la fenêtre qui suit, qui n'aurait pas de sens.
    assert!(result.is_ok(), "{result:?}");

    let input = frames(&[Message::Hello { role: Role::Decode }]);
    let mut output = Vec::new();
    let result = serve_subtitles(&mut input.as_slice(), &mut output, |_| Ok(Cursor::new(Vec::new())));
    assert!(matches!(result, Err(ServeError::Unexpected(Kind::Hello))));
}

/// 9.4 (bornes du fils) GIVEN un flux PGS hostile (tronqué, segment géant, octets au hasard) WHEN une fenêtre arrive
/// THEN `Error` typé ou fenêtre vide, jamais de panique ni de lecture sans fin.
#[test]
fn given_hostile_pgs_files_when_a_window_arrives_then_typed_error_or_empty_window() {
    let mut truncated = sup_stream(2);
    truncated.truncate(truncated.len() - 7);
    let mut giant = b"PG".to_vec();
    giant.extend_from_slice(&[0, 0, 0, 90, 0, 0, 0, 0, 0x15, 0xFF, 0xFF]);
    giant.extend(std::iter::repeat_n(0xAA, 70_000));
    let noise: Vec<u8> = (0..4_096u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    let mut with_pg_magic = b"PG".to_vec();
    with_pg_magic.extend_from_slice(&noise);
    for file in [truncated, giant, with_pg_magic] {
        let (result, replies) = serve(&[hello(), open_subtitles(Codec::Pgs, 0), window(1, 0, 30_000)], file);
        assert!(result.is_ok(), "{result:?}");
        let last = replies.last().expect("une réponse");
        assert!(matches!(last, Message::SubtitleWindowDone { .. } | Message::Error { .. }), "{:?}", last.kind());
    }
}

// ---- 9.1 : pistes d'un conteneur ---------------------------------------------------------------------------------

fn serve_track(hint: Codec, track_id: u32, data: Result<TrackData, ErrorCode>, extra: &[Message]) -> Vec<Message> {
    let mut messages = vec![hello(), open_subtitles(hint, track_id)];
    messages.extend_from_slice(extra);
    let input = frames(&messages);
    let mut output = Vec::new();
    let result = serve_subtitles_tracks(
        &mut input.as_slice(),
        &mut output,
        |_| Ok(Cursor::new(Vec::new())),
        |_, id| {
            assert_eq!(id, track_id, "le numéro de piste du principal est transmis tel quel");
            data
        },
    );
    assert!(result.is_ok(), "{result:?}");
    sent(&output)
}

fn block(start_ms: u64, duration_ms: u64, data: &[u8]) -> TrackBlock {
    TrackBlock { start_ms, duration_ms, data: data.to_vec() }
}

/// Blocs MKV d'un flux `.sup` : segments (type, longueur, charge) sans l'en-tête `.sup`, un bloc par ensemble
/// d'affichage (jusqu'au segment de fin).
fn sup_to_blocks(sup: &[u8]) -> Vec<TrackBlock> {
    let mut blocks = Vec::new();
    let mut pos = 0;
    let mut current: Vec<u8> = Vec::new();
    let mut pts = 0u64;
    while pos < sup.len() {
        let t = u32::from_be_bytes([sup[pos + 2], sup[pos + 3], sup[pos + 4], sup[pos + 5]]);
        let ty = sup[pos + 10];
        let len = usize::from(u16::from_be_bytes([sup[pos + 11], sup[pos + 12]]));
        if current.is_empty() {
            pts = u64::from(t) / 90;
        }
        current.push(ty);
        current.extend_from_slice(&(len as u16).to_be_bytes());
        current.extend_from_slice(&sup[pos + 13..pos + 13 + len]);
        pos += 13 + len;
        if ty == 0x80 {
            blocks.push(block(pts, 0, &current));
            current.clear();
        }
    }
    blocks
}

/// 9.1 GIVEN OpenSubtitles avec le track_id d'une piste SRT WHEN le fils sert la session THEN des cues par lots jusqu'à
/// `last`, minutées, assainies (BiDi retiré) et bornées.
#[test]
fn given_a_srt_track_when_served_then_blocks_become_sanitised_timed_cues() {
    let track = TrackData {
        codec: Codec::Srt,
        codec_private: Vec::new(),
        blocks: vec![
            block(1_000, 1_500, "ZZ-TEST <i>une</i>\nligne\u{202E} deux".as_bytes()),
            block(4_000, 500, b"ZZ-TEST seconde"),
            block(9_000, 0, b"ZZ-TEST sans duree"),
            block(10_000, 1_000, b"\xFF\xFE"),
        ],
    };
    let replies = serve_track(Codec::Srt, 3, Ok(track), &[]);
    let cues = cues_of(&replies);
    assert!(cues.len() >= 2, "{cues:?}");
    assert_eq!((cues[0].start_ms, cues[0].end_ms), (1_000, 2_500));
    assert_eq!(cues[0].lines.len(), 2);
    assert!(cues[0].lines[0].spans.iter().any(|s| s.italic && s.text == "une"));
    let all_text: String = cues.iter().flat_map(|c| &c.lines).flat_map(|l| &l.spans).map(|s| s.text.as_str()).collect();
    assert!(!all_text.contains('\u{202E}'));
    assert!(matches!(replies.last(), Some(Message::SubtitleTracksDone)));
    principal_accepts(&open_subtitles(Codec::Srt, 3), &[], &replies);
}

/// 9.1 GIVEN des pistes ASS (CodecPrivate + blocs) et tx3g WHEN servies THEN style et minutage viennent de la piste.
#[test]
fn given_ass_and_tx3g_tracks_when_served_then_style_and_block_timing_are_used() {
    let ass = TrackData {
        codec: Codec::Ass,
        codec_private: b"[Script Info]\n\n[V4+ Styles]\nFormat: Name, PrimaryColour, Bold, Italic, Underline, Alignment\nStyle: Default, &H00FFFFFF, 0, 0, 0, 2\nStyle: Haut, &H000000FF, -1, 0, 0, 8\n".to_vec(),
        blocks: vec![block(12_340, 3_330, b"42,0,Haut,,0,0,0,,ZZ-TEST, avec virgule")],
    };
    let cues = cues_of(&serve_track(Codec::Ass, 2, Ok(ass), &[]));
    assert_eq!((cues[0].start_ms, cues[0].end_ms, cues[0].alignment), (12_340, 15_670, 8));
    assert!(cues[0].lines[0].spans[0].bold);

    let mut sample = 7u16.to_be_bytes().to_vec();
    sample.extend_from_slice(b"ZZ-TEST");
    let tx3g = TrackData { codec: Codec::Tx3g, codec_private: Vec::new(), blocks: vec![block(2_000, 1_000, &sample)] };
    let cues = cues_of(&serve_track(Codec::Tx3g, 1, Ok(tx3g), &[]));
    assert_eq!((cues[0].start_ms, cues[0].end_ms), (2_000, 3_000));
}

/// 9.1 GIVEN une piste PGS (blocs de segments) WHEN une fenêtre arrive THEN les images de l'intervalle.
#[test]
fn given_a_pgs_track_when_a_window_arrives_then_its_images_are_served() {
    let track = TrackData { codec: Codec::Pgs, codec_private: Vec::new(), blocks: sup_to_blocks(&sup_stream(2)) };
    let replies = serve_track(Codec::Pgs, 5, Ok(track), &[window(1, 0, 30_000)]);
    assert_eq!(replies.iter().filter(|m| m.kind() == Kind::SubtitleImage).count(), 2, "{replies:?}");
    assert_eq!(replies.last(), Some(&Message::SubtitleWindowDone { epoch: 1, from_ms: 0 }));
}

/// 9.1 GIVEN une piste que le conteneur ne sait pas lire, ou un codec d'une autre nature que la session WHEN servie
/// THEN une erreur typée, le principal vit.
#[test]
fn given_an_unreadable_or_mismatched_track_when_served_then_typed_error() {
    let replies = serve_track(Codec::Srt, 9, Err(ErrorCode::UnsupportedSubtitle), &[]);
    assert_eq!(replies[1], Message::Error { code: ErrorCode::UnsupportedSubtitle });
    let replies = serve_track(Codec::Srt, 9, Err(ErrorCode::LimitExceeded), &[]);
    assert_eq!(replies[1], Message::Error { code: ErrorCode::SubtitleTooLarge });
    // Une piste PGS demandée dans une session texte.
    let pgs = TrackData { codec: Codec::Pgs, codec_private: Vec::new(), blocks: Vec::new() };
    let replies = serve_track(Codec::Srt, 9, Ok(pgs), &[]);
    assert_eq!(replies[1], Message::Error { code: ErrorCode::UnsupportedSubtitle });
    // Sans lecteur de conteneur branché (serve_subtitles seul) : refus typé, jamais de lecture au hasard.
    let (_, replies) = serve(&[hello(), open_subtitles(Codec::Srt, 3)], SRT.as_bytes().to_vec());
    assert_eq!(replies[1], Message::Error { code: ErrorCode::UnsupportedSubtitle });
}

// ---- 9.5 : poignée seule -----------------------------------------------------------------------------------------

/// 9.5 GIVEN OpenSubtitles WHEN le fils ouvre le fichier THEN il n'utilise que la valeur de poignée reçue ; une poignée
/// refusée donne `OpenFailed` ; aucune écriture de fichier n'est demandée à `open` (lecture seule).
#[test]
fn given_open_subtitles_when_the_file_is_opened_then_only_the_received_handle_value_is_used() {
    let input = frames(&[hello(), open_subtitles(Codec::Srt, 0)]);
    let mut output = Vec::new();
    let mut opened = Vec::new();
    let result = serve_subtitles(&mut input.as_slice(), &mut output, |handle| {
        opened.push(handle);
        Ok(Cursor::new(SRT.as_bytes().to_vec()))
    });
    assert!(result.is_ok());
    assert_eq!(opened, [7]);
    let mut buffer = Vec::new();
    write_message(&mut buffer, &Message::Hello { role: Role::Analyze }).unwrap();
    assert_eq!(&output[..buffer.len()], &buffer[..]);
}

// ---- Revue de #259 : plafonds cumulés des pistes de conteneur --------------------------------------------------------

/// Budget des octets vivants : 40 ensembles d'affichage de 1 000 x 500 pixels (500 Kio chacun) ne font pas retenir plus
/// de 32 Mio (plus un `drain_cues` qui remettrait le compteur à zéro n'est appelé en cours de route).
#[test]
fn given_a_hostile_pgs_track_when_decoded_then_the_live_byte_budget_holds() {
    use utsushi_analyze::subtitles::dispatch::{TrackCues, track_cues};
    use utsushi_analyze::subtitles::pgs::MAX_LIVE_INDEXED_BYTES;
    let track = TrackData {
        codec: Codec::Pgs,
        codec_private: Vec::new(),
        blocks: sup_to_blocks(&sup_stream_sized(150, 1_000, 500)),
    };
    let TrackCues::Images(cues) = track_cues(&track).expect("piste lue") else { panic!("des images") };
    let kept: usize = cues.iter().flat_map(|c| &c.images).map(|i| i.pixels.len() + i.palette.len() * 4).sum();
    assert!(kept <= MAX_LIVE_INDEXED_BYTES, "{kept} octets gardés");
    assert!(!cues.is_empty());
    assert!(cues.len() < 150, "le surplus est écarté ({} cues gardées)", cues.len());
}

/// Les compteurs de balises et de blocs valent pour toute la piste, pas pour un bloc : 3 000 blocs de 50 balises passent
/// chacun sous le plafond d'un bloc, mais pas celui de la piste ; 50 001 événements ASS dépassent le plafond des cues.
#[test]
fn given_a_text_track_over_the_global_caps_when_served_then_a_typed_too_large_error() {
    let mut body = String::new();
    for _ in 0..50 {
        body.push_str("<b>x</b>");
    }
    let blocks: Vec<TrackBlock> = (0..3_000u64).map(|n| block(n * 1_000, 500, body.as_bytes())).collect();
    let track = TrackData { codec: Codec::Srt, codec_private: Vec::new(), blocks };
    let replies = serve_track(Codec::Srt, 3, Ok(track), &[]);
    assert_eq!(replies[1], Message::Error { code: ErrorCode::SubtitleTooLarge });

    let header = b"[Script Info]\n\n[V4+ Styles]\nFormat: Name, PrimaryColour, Bold, Italic, Underline, Alignment\nStyle: Default, &H00FFFFFF, 0, 0, 0, 2\n".to_vec();
    let blocks: Vec<TrackBlock> = (0..50_001u64).map(|n| block(n * 100, 50, b"1,0,Default,,0,0,0,,x")).collect();
    let track = TrackData { codec: Codec::Ass, codec_private: header.clone(), blocks };
    let replies = serve_track(Codec::Ass, 2, Ok(track), &[]);
    assert_eq!(replies[1], Message::Error { code: ErrorCode::SubtitleEventLimit });
    // À la limite exacte : servi.
    let blocks: Vec<TrackBlock> = (0..50_000u64).map(|n| block(n * 100, 50, b"1,0,Default,,0,0,0,,x")).collect();
    let track = TrackData { codec: Codec::Ass, codec_private: header, blocks };
    let replies = serve_track(Codec::Ass, 2, Ok(track), &[]);
    assert_eq!(cues_of(&replies).len(), 50_000);
}

/// Les plafonds du fil (lots, fragments, octets, cues) sont vérifiés avant l'envoi : un dépassement est une erreur typée.
#[test]
fn given_messages_over_the_wire_caps_when_checked_then_limit_exceeded() {
    use utsushi_analyze::subtitles::transport::check_wire_limits;
    use utsushi_ipc::limits::{MAX_SUBTITLE_BATCHES, MAX_SUBTITLE_SPANS};
    use utsushi_ipc::{SubtitleCue, SubtitleLine, SubtitleSpan};
    let cue = |spans: usize| {
        SubtitleCue::new(0, 1_000, vec![SubtitleLine { spans: (0..spans).map(|_| SubtitleSpan::plain("x")).collect() }])
    };
    let ok = vec![Message::SubtitleCues { last: true, cues: vec![cue(3)] }];
    assert_eq!(check_wire_limits(&ok), Ok(()));
    let batches: Vec<Message> = (0..=MAX_SUBTITLE_BATCHES)
        .map(|n| Message::SubtitleCues { last: n == MAX_SUBTITLE_BATCHES, cues: Vec::new() })
        .collect();
    assert_eq!(check_wire_limits(&batches), Err(ErrorCode::LimitExceeded));
    let per_cue = 64;
    let cues_needed = MAX_SUBTITLE_SPANS / per_cue + 1;
    let many_spans: Vec<Message> = (0..cues_needed / 400 + 1)
        .map(|n| Message::SubtitleCues {
            last: false,
            cues: (0..400.min(cues_needed - n * 400)).map(|_| cue(per_cue)).collect(),
        })
        .collect();
    assert_eq!(check_wire_limits(&many_spans), Err(ErrorCode::LimitExceeded));
}

/// Un bloc dont une ligne contient `-->` reste du texte (elle n'est plus supprimée).
#[test]
fn given_a_block_line_with_an_arrow_when_served_then_the_text_is_kept() {
    let track = TrackData {
        codec: Codec::Srt,
        codec_private: Vec::new(),
        blocks: vec![block(1_000, 1_000, b"ZZ-TEST a --> b"), block(3_000, 1_000, b"ZZ-TEST WEBVTT --> fin")],
    };
    let cues = cues_of(&serve_track(Codec::Srt, 3, Ok(track), &[]));
    assert_eq!(cues.len(), 2, "{cues:?}");
    assert_eq!(cues[0].lines[0].spans[0].text, "ZZ-TEST a --> b");
}

/// Revue de #259 : `detect_format` n'accepte que ce que l'analyseur accepte ensuite, et ne prend pas du HTML pour du SRT.
#[test]
fn given_near_miss_contents_when_detected_then_they_are_not_misclassified() {
    // Espaces avant WEBVTT, UTF-16 : `parse_webvtt` les refuserait.
    assert_eq!(detect_format(b"  \nWEBVTT\n\n00:01.000 --> 00:02.000\nx\n"), None);
    let utf16: Vec<u8> =
        [0xFF, 0xFE].into_iter().chain("WEBVTT\n\n".encode_utf16().flat_map(u16::to_le_bytes)).collect();
    assert_eq!(detect_format(&utf16), None);
    // HTML ou prose qui contient « --> » et une virgule.
    assert_eq!(detect_format(b"<html><!-- a, b --> <body>ZZ-TEST</body></html>"), None);
    assert_eq!(detect_format(b"ZZ-TEST, voir 1 --> 2\n"), None);
    // Un vrai minutage SRT, avec ou sans numéro, et en UTF-16 avec BOM.
    assert_eq!(detect_format(b"00:00:01,000 --> 00:00:02,000\nx\n"), Some(SubtitleFormat::Srt));
    let srt16: Vec<u8> = [0xFF, 0xFE].into_iter().chain(SRT.encode_utf16().flat_map(u16::to_le_bytes)).collect();
    assert_eq!(detect_format(&srt16), Some(SubtitleFormat::Srt));
    // WEBVTT collé à autre chose n'est pas du WebVTT.
    assert_eq!(detect_format(b"WEBVTTX\n\n"), None);
}

// ---- Lot ST.14 : branchement Codec::VobSub pour pistes MKV S_VOBSUB -------------------------------------------------

fn vobsub_idx_header() -> Vec<u8> {
    concat!(
        "# ZZ-TEST-vobsub VobSub index file, v7\n",
        "size: 720x576\n",
        "palette: 000000, ffffff, ff0000, 00ff00, 0000ff, ffff00, ff00ff, 00ffff, ",
        "808080, 404040, c0c0c0, 800000, 008000, 000080, 808000, 008080\n",
    )
    .as_bytes()
    .to_vec()
}

/// Paquet SPU 4x2 valide en RLE 2 bits entrelace (sans PES, pour bloc MKV `S_VOBSUB`).
fn vobsub_spu_4x2(stop_delay_ticks: Option<u16>) -> Vec<u8> {
    let top_rle: &[u8] = &[0x9A]; // ligne 0 : 2 px couleur 1, 2 px couleur 2
    let bottom_rle: &[u8] = &[0x00, 0x03]; // ligne 1 : fin de ligne couleur 3
    let top_offset = 4usize;
    let bottom_offset = top_offset + top_rle.len();
    let ctrl_offset = bottom_offset + bottom_rle.len();

    let mut spu = vec![0u8; 4];
    spu.extend_from_slice(top_rle);
    spu.extend_from_slice(bottom_rle);

    let mut seq1_cmds = vec![
        0x01, // STA_DSP
        0x03, 0x32, 0x10, // SET_COLOR : [0, 1, 2, 3]
        0x04, 0x8F, 0xF0, // SET_CONTR : [0, 15, 15, 8]
        0x05, 0x00, 0xA0, 0x0D, 0x01, 0x40, 0x15, // SET_DAREA : x=10..13 (w=4), y=20..21 (h=2)
        0x06,
    ];
    seq1_cmds.extend_from_slice(&(top_offset as u16).to_be_bytes());
    seq1_cmds.extend_from_slice(&(bottom_offset as u16).to_be_bytes());
    seq1_cmds.push(0xFF); // CMD_END

    let seq2_offset = ctrl_offset + 4 + seq1_cmds.len();
    let seq1_next = if stop_delay_ticks.is_some() { seq2_offset } else { ctrl_offset };

    spu.extend_from_slice(&0u16.to_be_bytes());
    spu.extend_from_slice(&(seq1_next as u16).to_be_bytes());
    spu.extend_from_slice(&seq1_cmds);

    if let Some(stop_ticks) = stop_delay_ticks {
        spu.extend_from_slice(&stop_ticks.to_be_bytes());
        spu.extend_from_slice(&(seq2_offset as u16).to_be_bytes());
        spu.push(0x02); // STP_DSP
        spu.push(0xFF); // CMD_END
    }

    let total_size = u16::try_from(spu.len()).unwrap();
    spu[0..2].copy_from_slice(&total_size.to_be_bytes());
    spu[2..4].copy_from_slice(&(ctrl_offset as u16).to_be_bytes());
    spu
}

/// ST.14 GIVEN une piste MKV `Codec::VobSub` valide WHEN lue via `track_cues` et `serve_subtitles_tracks`
/// THEN les cues image sont decodees et servies par fenetre, acceptees par l'automate du principal.
#[test]
fn given_a_valid_vobsub_mkv_track_when_dispatched_and_served_then_images_are_served_by_window() {
    use utsushi_analyze::subtitles::dispatch::{TrackCues, track_cues};

    let spu1 = vobsub_spu_4x2(Some(90)); // duree = 90 * 1024 / 90 = 1024 ms
    let spu2 = vobsub_spu_4x2(Some(180)); // duree = 180 * 1024 / 90 = 2048 ms
    let track = TrackData {
        codec: Codec::VobSub,
        codec_private: vobsub_idx_header(),
        blocks: vec![block(1_000, 0, &spu1), block(8_000, 0, &spu2)],
    };

    // 1. Verification directe via dispatch::track_cues.
    let TrackCues::Images(cues) = track_cues(&track).expect("piste VobSub valide") else {
        panic!("TrackCues::Images attendu");
    };
    assert_eq!(cues.len(), 2);
    assert_eq!((cues[0].start_ms, cues[0].end_ms), (1_000, 2_024));
    assert_eq!((cues[1].start_ms, cues[1].end_ms), (8_000, 10_048));
    assert_eq!(cues[0].images[0].rect, SubtitleRect { x: 10, y: 20, width: 4, height: 2 });
    assert_eq!(cues[0].images[0].palette.len(), 4);

    // 2. Verification bout-en-bout via serve_subtitles_tracks par fenetres.
    let windows = [window(1, 0, 5_000), window(1, 5_000, 15_000)];
    let replies = serve_track(Codec::VobSub, 4, Ok(track), &windows);
    let image_headers: Vec<_> = replies
        .iter()
        .filter_map(|m| match m {
            Message::SubtitleImage(h) => Some(h),
            _ => None,
        })
        .collect();
    assert_eq!(image_headers.len(), 2, "{replies:?}");
    assert_eq!((image_headers[0].start_ms, image_headers[0].end_ms), (1_000, 2_024));
    assert_eq!((image_headers[0].canvas_width, image_headers[0].canvas_height), (720, 576));
    assert_eq!((image_headers[1].start_ms, image_headers[1].end_ms), (8_000, 10_048));
    assert_eq!(done_epochs(&replies), [(1, 0), (1, 5_000)]);
    principal_accepts(&open_subtitles(Codec::VobSub, 4), &windows, &replies);
}

/// ST.14 GIVEN une piste MKV `Codec::VobSub` forgee (CodecPrivate invalide, depassement taille, SPU corrompu)
/// et un fichier externe `track_id == 0` WHEN traites THEN erreurs typees sans panique ni donnee brute.
#[test]
fn given_forged_vobsub_mkv_track_when_dispatched_and_served_then_typed_errors_and_no_panic() {
    use utsushi_analyze::subtitles::dispatch::track_cues;
    use utsushi_analyze::subtitles::vobsub::{MAX_IDX_BYTES, MAX_SPU_BYTES};

    // 1. CodecPrivate invalide (`size: 0x0`) -> CorruptMedia.
    let invalid_idx = TrackData {
        codec: Codec::VobSub,
        codec_private: b"size: 0x0\n".to_vec(),
        blocks: vec![block(1_000, 0, &vobsub_spu_4x2(Some(90)))],
    };
    assert_eq!(track_cues(&invalid_idx), Err(ErrorCode::CorruptMedia));
    let replies = serve_track(Codec::VobSub, 4, Ok(invalid_idx), &[window(1, 0, 10_000)]);
    assert_eq!(replies.last(), Some(&Message::Error { code: ErrorCode::CorruptMedia }));

    // 2. CodecPrivate depassant MAX_IDX_BYTES -> LimitExceeded / SubtitleTooLarge.
    let huge_idx = TrackData { codec: Codec::VobSub, codec_private: vec![b'#'; MAX_IDX_BYTES + 1], blocks: Vec::new() };
    assert_eq!(track_cues(&huge_idx), Err(ErrorCode::LimitExceeded));
    let replies = serve_track(Codec::VobSub, 4, Ok(huge_idx), &[window(1, 0, 10_000)]);
    assert_eq!(replies.last(), Some(&Message::Error { code: ErrorCode::SubtitleTooLarge }));

    // 3. Bloc SPU depassant MAX_SPU_BYTES -> LimitExceeded / SubtitleTooLarge.
    let huge_spu = TrackData {
        codec: Codec::VobSub,
        codec_private: vobsub_idx_header(),
        blocks: vec![block(1_000, 0, &vec![0u8; MAX_SPU_BYTES + 1])],
    };
    assert_eq!(track_cues(&huge_spu), Err(ErrorCode::LimitExceeded));
    let replies = serve_track(Codec::VobSub, 4, Ok(huge_spu), &[window(1, 0, 10_000)]);
    assert_eq!(replies.last(), Some(&Message::Error { code: ErrorCode::SubtitleTooLarge }));

    // 3b. Somme des blocs depassant MAX_SUB_BYTES (64 Mio) -> LimitExceeded avant decodage.
    let one_mib = vec![0u8; MAX_SPU_BYTES];
    let over_stream = TrackData {
        codec: Codec::VobSub,
        codec_private: vobsub_idx_header(),
        blocks: (0..65u64).map(|i| block(i * 1_000, 0, &one_mib)).collect(),
    };
    assert_eq!(track_cues(&over_stream), Err(ErrorCode::LimitExceeded));

    // 4. SPU corrompu ecarte sans panique, SPU valide suivant servi.
    let mixed = TrackData {
        codec: Codec::VobSub,
        codec_private: vobsub_idx_header(),
        blocks: vec![block(1_000, 0, &[0xFF, 0xFF, 0x00, 0x00]), block(3_000, 0, &vobsub_spu_4x2(Some(90)))],
    };
    let replies = serve_track(Codec::VobSub, 4, Ok(mixed), &[window(1, 0, 10_000)]);
    assert_eq!(replies.iter().filter(|m| m.kind() == Kind::SubtitleImage).count(), 1, "{replies:?}");
    assert_eq!(replies.last(), Some(&Message::SubtitleWindowDone { epoch: 1, from_ms: 0 }));

    // 5. Ouverture fichier externe `track_id == 0` avec Codec::VobSub -> UnsupportedSubtitle des l'ouverture.
    let (result, replies) = serve(&[hello(), open_subtitles(Codec::VobSub, 0)], vobsub_idx_header());
    assert!(result.is_ok());
    assert_eq!(replies.last(), Some(&Message::Error { code: ErrorCode::UnsupportedSubtitle }));
}
