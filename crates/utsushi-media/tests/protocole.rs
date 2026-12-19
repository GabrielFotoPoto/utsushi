//! Le décodeur face à un principal maladroit ou hostile, sans GPU ni vidéo : arguments, poignée de main, trames
//! illisibles, poignée de fichier invalide. Ces tests tournent aussi en CI (le runner n'a pas de GPU) : le décodeur
//! échoue ou s'arrête avant d'ouvrir quoi que ce soit.
//!
//! Le principal est ici un simple `std::process::Command` (tubes standard) : les politiques d'atténuation du
//! superviseur sont éprouvées par les tests de `decodage.rs`.
#![cfg(windows)]

use std::io::Write;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use utsushi_ipc::{ErrorCode, Message, PROTOCOL_VERSION, Role, SeekMode, read_message, write_message};

fn decoder() -> Command {
    Command::new(env!("CARGO_BIN_EXE_utsushi-decode"))
}

fn start(luid: &str) -> Child {
    decoder().args(["--luid", luid]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap()
}

/// Attend la fin du processus (10 s au plus) ; le tue et fait échouer le test s'il traîne.
fn exit_code(mut child: Child) -> i32 {
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code().expect("code de sortie");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    panic!("le décodeur ne s'est pas arrêté en 10 s");
}

/// GIVEN des arguments inconnus, incomplets ou un LUID mal écrit WHEN le décodeur démarre THEN il s'arrête (code 2)
/// sans rien écrire : aucun chemin ni option de fichier n'est accepté.
#[test]
fn given_bad_arguments_when_started_then_exit_code_2_and_no_output() {
    for args in [&[][..], &["--bogus"], &["--luid"], &["--luid", "zz"], &["--luid", "1", "--file", "ZZ-TEST.mp4"]] {
        let output = decoder().args(args).stdin(Stdio::null()).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "arguments {args:?}");
        assert!(output.stdout.is_empty(), "rien ne doit sortir sur la sortie standard");
    }
}

/// GIVEN le principal WHEN il envoie sa poignée de main THEN le décodeur répond `Hello` en rôle décodage, puis
/// s'arrête proprement (code 0) quand le principal ferme le tube.
#[test]
fn given_a_handshake_when_the_pipe_closes_then_the_decoder_answers_and_exits_cleanly() {
    let mut child = start("1");
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap();
    write_message(&mut input, &Message::Hello { role: Role::Main }).unwrap();
    assert_eq!(read_message(&mut output).unwrap(), Some(Message::Hello { role: Role::Decode }));
    drop(input);
    assert_eq!(read_message(&mut output).unwrap(), None, "plus rien après la poignée de main");
    assert_eq!(exit_code(child), 0);
}

/// GIVEN des octets sans rapport avec le contrat (longueur énorme, étiquette inconnue) WHEN le décodeur les lit THEN
/// il s'arrête sans planter ni répondre ; le principal n'a rien à subir.
#[test]
fn given_garbage_on_the_pipe_when_read_then_the_decoder_stops_quietly() {
    for garbage in [vec![0xFFu8; 64], vec![0x01, 0x00, 0x00, 0x00, 0x7F], vec![0, 0, 0, 0]] {
        let mut child = start("1");
        let mut input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        input.write_all(&garbage).unwrap();
        drop(input);
        assert_eq!(read_message(&mut output).unwrap(), None, "pas de réponse à du bruit");
        assert_eq!(exit_code(child), 0);
    }
}

/// GIVEN un premier message qui n'est pas la poignée de main du principal WHEN le décodeur le lit THEN il annonce
/// `Internal` et s'arrête (code 1).
#[test]
fn given_a_first_message_other_than_the_main_hello_when_read_then_internal_error() {
    for first in [Message::Hello { role: Role::Decode }, Message::Open { epoch: 1, file_handle: 4, start_us: 0 }] {
        let mut child = start("1");
        let mut input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        write_message(&mut input, &first).unwrap();
        assert_eq!(read_message(&mut output).unwrap(), Some(Message::Error { code: ErrorCode::Internal }));
        assert_eq!(exit_code(child), 1);
    }
}

/// GIVEN un `Open` dont la valeur n'est la poignée d'aucun fichier de ce processus WHEN le décodeur l'adopte THEN il
/// annonce `OpenFailed` (sans fermer ni lire quoi que ce soit) et s'arrête (code 1).
#[test]
fn given_an_open_with_a_handle_that_is_not_a_file_when_adopted_then_open_failed() {
    let mut child = start("1");
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap();
    write_message(&mut input, &Message::Hello { role: Role::Main }).unwrap();
    assert_eq!(read_message(&mut output).unwrap(), Some(Message::Hello { role: Role::Decode }));
    write_message(&mut input, &Message::Open { epoch: 1, file_handle: 0x7FF0, start_us: 0 }).unwrap();
    assert_eq!(read_message(&mut output).unwrap(), Some(Message::Error { code: ErrorCode::OpenFailed }));
    assert_eq!(exit_code(child), 1);
}

/// GIVEN une libération d'emplacement ou une poignée de main reçues à la place d'un `Open` WHEN le décodeur les lit
/// THEN il annonce `Internal` (un principal qui ne suit pas le contrat est une erreur de programmation).
#[test]
fn given_an_unexpected_message_after_the_handshake_when_read_then_internal_error() {
    let mut child = start("1");
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap();
    write_message(&mut input, &Message::Hello { role: Role::Main }).unwrap();
    assert_eq!(read_message(&mut output).unwrap(), Some(Message::Hello { role: Role::Decode }));
    write_message(&mut input, &Message::Hello { role: Role::Main }).unwrap();
    assert_eq!(read_message(&mut output).unwrap(), Some(Message::Error { code: ErrorCode::Internal }));
    assert_eq!(exit_code(child), 1);
}

/// Poignée de main faite : un décodeur prêt à recevoir la suite du principal.
fn after_handshake() -> (Child, std::process::ChildStdin, std::process::ChildStdout) {
    let mut child = start("1");
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap();
    write_message(&mut input, &Message::Hello { role: Role::Main }).unwrap();
    assert_eq!(read_message(&mut output).unwrap(), Some(Message::Hello { role: Role::Decode }));
    (child, input, output)
}

/// 2.1. GIVEN un `Rate` (réservé) WHEN le décodeur le lit THEN il répond `Error(NotSupported)` et s'arrête
/// (code 1) : « non pris en charge » jusqu'à 2.14.
#[test]
fn given_a_reserved_message_when_read_then_error_not_supported_and_exit() {
    let reserved = Message::Rate { epoch: 1, rate_permille: 1000 };
    let (child, mut input, mut output) = after_handshake();
    write_message(&mut input, &reserved).unwrap();
    assert_eq!(
        read_message(&mut output).unwrap(),
        Some(Message::Error { code: ErrorCode::NotSupported }),
        "{reserved:?}"
    );
    assert_eq!(exit_code(child), 1);
}

/// C69 (côté décodeur). GIVEN un `Step` avant l'`Open` WHEN le décodeur le lit THEN il répond `Error(Internal)` et
/// s'arrête (code 1) ; le principal arrête le fils (C15).
#[test]
fn given_a_step_before_open_when_read_then_internal_error_and_exit() {
    let (child, mut input, mut output) = after_handshake();
    write_message(&mut input, &Message::Step { epoch: 1 }).unwrap();
    assert_eq!(read_message(&mut output).unwrap(), Some(Message::Error { code: ErrorCode::Internal }));
    assert_eq!(exit_code(child), 1);
}

/// C46 (côté décodeur). GIVEN un `Seek` avant l'`Open` WHEN le décodeur le lit THEN `Internal` et arrêt.
#[test]
fn given_a_seek_before_open_when_read_then_internal_error_and_exit() {
    let (child, mut input, mut output) = after_handshake();
    write_message(&mut input, &Message::Seek { epoch: 2, mode: SeekMode::Precise, target_us: 0 }).unwrap();
    assert_eq!(read_message(&mut output).unwrap(), Some(Message::Error { code: ErrorCode::Internal }));
    assert_eq!(exit_code(child), 1);
}

/// 2.16. GIVEN un `Stats` avant l'`Open` WHEN le décodeur le lit THEN `Internal` et arrêt : il n'y a encore rien à
/// mesurer (le principal ne l'envoie pas avant 2.16 de toute façon).
#[test]
fn given_a_stats_before_open_when_read_then_internal_error_and_exit() {
    let (child, mut input, mut output) = after_handshake();
    write_message(&mut input, &Message::Stats { epoch: 1 }).unwrap();
    assert_eq!(read_message(&mut output).unwrap(), Some(Message::Error { code: ErrorCode::Internal }));
    assert_eq!(exit_code(child), 1);
}

/// C46 (côté décodeur). GIVEN un `Seek` d'un mode inconnu, ou une trame de contrôle surdimensionnée, WHEN le décodeur
/// les lit THEN il s'arrête sans répondre (la trame est illisible, comme tout bruit).
#[test]
fn given_an_unreadable_v2_frame_when_read_then_the_decoder_stops_quietly() {
    let mut unknown_mode = 13u32.to_le_bytes().to_vec();
    unknown_mode.push(9);
    unknown_mode.extend_from_slice(&2u32.to_le_bytes());
    unknown_mode.push(7); // mode inconnu
    unknown_mode.extend_from_slice(&0i64.to_le_bytes());
    let mut oversize_control = 300u32.to_le_bytes().to_vec();
    oversize_control.push(7);
    oversize_control.extend_from_slice(&[0; 299]);
    for bytes in [unknown_mode, oversize_control] {
        let (child, mut input, mut output) = after_handshake();
        input.write_all(&bytes).unwrap();
        drop(input);
        assert_eq!(read_message(&mut output).unwrap(), None);
        assert_eq!(exit_code(child), 0);
    }
}

/// C44 (côté décodeur). GIVEN un principal d'une autre version du protocole WHEN il envoie sa poignée de main
/// THEN le décodeur s'arrête sans répondre : aucune négociation, la version est exacte.
#[test]
fn given_a_main_of_another_protocol_version_when_the_handshake_is_read_then_the_decoder_stops_without_answering() {
    for version in [1u16, PROTOCOL_VERSION - 1, PROTOCOL_VERSION + 1] {
        let mut child = start("1");
        let mut input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        let [lo, hi] = version.to_le_bytes();
        input.write_all(&[8, 0, 0, 0, 1, b'U', b'T', b'S', b'U', lo, hi, 1]).unwrap();
        drop(input);
        assert_eq!(read_message(&mut output).unwrap(), None, "version {version}");
        assert_eq!(exit_code(child), 0);
    }
}
