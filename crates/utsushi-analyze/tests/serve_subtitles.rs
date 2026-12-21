//! Boucle du processus d'analyse de sous-titres (lot T.2b, mode `--subtitles` du fils), sans processus ni tube : des
//! tampons en mémoire tiennent lieu d'entrée et de sortie. Critères CT11 (fichier invalide), CT13 (taille excessive) et
//! CT17 (le fichier n'est atteint que par la valeur de poignée reçue). Données fictives `ZZ-TEST`.

use std::io::{self, Cursor, Read};

use utsushi_analyze::subtitles::srt::MAX_SRT_BYTES;
use utsushi_analyze::{ServeError, serve_subtitles};
use utsushi_ipc::{ErrorCode, IpcError, Message, Role, encode_frame, read_message};

fn frames(messages: &[Message]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for message in messages {
        encode_frame(message, &mut bytes).expect("trame valide");
    }
    bytes
}

fn open(file_handle: u64) -> Message {
    Message::Open { epoch: 1, file_handle, start_us: 0 }
}

fn hello_main() -> Message {
    Message::Hello { role: Role::Main }
}

fn sent(output: &[u8]) -> Vec<Message> {
    let mut reader = output;
    let mut messages = Vec::new();
    while let Some(message) = read_message(&mut reader).expect("sortie lisible") {
        messages.push(message);
    }
    messages
}

const SRT: &str =
    "1\n00:00:01,000 --> 00:00:02,500\nZZ-TEST premiere\n\n2\n00:00:03,000 --> 00:00:04,000\nZZ-TEST seconde\n";

fn serve_bytes(file: Vec<u8>) -> (Result<(), ServeError>, Vec<Message>, Vec<u64>) {
    let input = frames(&[hello_main(), open(7)]);
    let mut output = Vec::new();
    let mut opened = Vec::new();
    let result = serve_subtitles(&mut input.as_slice(), &mut output, |handle| {
        opened.push(handle);
        Ok(Cursor::new(file))
    });
    (result, sent(&output), opened)
}

/// CT2, CT17 : GIVEN un SRT de 2 cues WHEN le principal envoie `Open` THEN hello, puis les 2 cues en un lot `last`, et la
/// valeur de poignée reçue est la seule chose utilisée pour ouvrir le fichier.
#[test]
fn given_un_srt_valide_when_le_principal_ouvre_then_hello_puis_les_cues_en_un_lot_final() {
    let (result, messages, opened) = serve_bytes(SRT.as_bytes().to_vec());
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(opened, [7]);
    assert_eq!(messages[0], Message::Hello { role: Role::Analyze });
    let [_, Message::SubtitleCues { last: true, cues }] = &messages[..] else { panic!("un lot final : {messages:?}") };
    assert_eq!(cues.len(), 2);
    assert_eq!((cues[0].start_ms, cues[0].end_ms), (1_000, 2_500));
}

/// CT11 : un fichier qui n'est pas du SRT donne une erreur typée, sans texte ni chemin.
#[test]
fn given_un_fichier_invalide_when_analyse_then_erreur_typee_corrupt_media() {
    for contenu in [b"ceci n'est pas un srt".to_vec(), b"".to_vec(), vec![0xFF, 0xFE, 0x00, 0x80, 0x01]] {
        let (result, messages, _) = serve_bytes(contenu);
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(
            messages,
            [Message::Hello { role: Role::Analyze }, Message::Error { code: ErrorCode::CorruptMedia }]
        );
    }
}

/// CT13 : GIVEN un fichier de plus de 8 Mio WHEN il est analysé THEN `LimitExceeded`, et la lecture est bornée (jamais
/// plus de la limite plus un octet n'est lue, même si la source est sans fin).
#[test]
fn given_un_fichier_sans_fin_when_analyse_then_limit_exceeded_et_lecture_bornee() {
    struct Infini {
        lu: usize,
    }
    impl Read for Infini {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            buf.fill(b'a');
            self.lu += buf.len();
            Ok(buf.len())
        }
    }
    let input = frames(&[hello_main(), open(7)]);
    let mut output = Vec::new();
    let mut source = Infini { lu: 0 };
    let result = serve_subtitles(&mut input.as_slice(), &mut output, |_| Ok(&mut source));
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        sent(&output),
        [Message::Hello { role: Role::Analyze }, Message::Error { code: ErrorCode::LimitExceeded }]
    );
    assert!(source.lu <= MAX_SRT_BYTES + 1 + 64 * 1024, "lecture bornée : {} octets", source.lu);
}

#[test]
fn given_trop_de_cues_when_analyse_then_limit_exceeded() {
    let mut srt = String::new();
    for i in 0..60_000 {
        srt.push_str(&format!("{}\n00:00:00,000 --> 00:00:01,000\nZ\n\n", i + 1));
    }
    let (result, messages, _) = serve_bytes(srt.into_bytes());
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(messages[1], Message::Error { code: ErrorCode::LimitExceeded });
}

/// CT17 : une poignée que le système refuse donne `OpenFailed`, jamais un chemin.
#[test]
fn given_une_poignee_inutilisable_when_le_principal_ouvre_then_open_failed() {
    let input = frames(&[hello_main(), open(7)]);
    let mut output = Vec::new();
    let result = serve_subtitles(&mut input.as_slice(), &mut output, |_| -> io::Result<Cursor<Vec<u8>>> {
        Err(io::Error::from(io::ErrorKind::InvalidInput))
    });
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(sent(&output), [Message::Hello { role: Role::Analyze }, Message::Error { code: ErrorCode::OpenFailed }]);
}

#[test]
fn given_un_autre_message_que_hello_when_le_fils_demarre_then_refus_sans_rien_ecrire() {
    let input = frames(&[open(7)]);
    let mut output = Vec::new();
    let result = serve_subtitles(&mut input.as_slice(), &mut output, |_| Ok(Cursor::new(SRT.as_bytes().to_vec())));
    assert!(matches!(result, Err(ServeError::Unexpected(_))), "{result:?}");
    assert!(output.is_empty());
}

#[test]
fn given_un_hello_d_une_autre_version_when_le_fils_demarre_then_unsupported_version() {
    let mut input = Vec::new();
    input.extend_from_slice(&8u32.to_le_bytes());
    input.push(1);
    input.extend_from_slice(b"UTSU");
    input.extend_from_slice(&99u16.to_le_bytes());
    input.push(1);
    let mut output = Vec::new();
    let result = serve_subtitles(&mut input.as_slice(), &mut output, |_| Ok(Cursor::new(Vec::new())));
    assert!(matches!(result, Err(ServeError::Ipc(IpcError::UnsupportedVersion(99)))), "{result:?}");
}
