//! Tests d'intégration du sous-lot 1.3 : de vrais processus (le faux fils `fils_factice`) et le vrai
//! protocole de `utsushi-ipc`. Chaque test est un scénario GIVEN / WHEN / THEN ; le critère visé est en tête.
//! Données fictives uniquement (fichiers temporaires, octets constants).
#![cfg(windows)]
#![allow(unsafe_code)]

mod commun;

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::os::windows::io::AsRawHandle;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use commun::{Scratch, collect_until_failed, expect_message, process_gone, spawn, spawn_with, supervisor};
use utsushi_ipc::{Codec, ErrorCode, IpcError, Kind, Message, Peer, Role, SeekMode};
use utsushi_process::{Event, Failure, Policies, SendError, Timeouts};
use windows::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::System::Threading::CreateEventW;

const OPEN: Message = Message::Open { epoch: 1, file_handle: 77, start_us: 0 };

fn short(frame: u64, fence: u64, handshake: u64) -> Timeouts {
    Timeouts {
        handshake: Duration::from_millis(handshake),
        probe: Duration::from_secs(10),
        frame: Duration::from_millis(frame),
        fence: Duration::from_millis(fence),
        ..Timeouts::default()
    }
}

fn long_wait() -> Duration {
    Duration::from_secs(15)
}

/// Lit le rapport `clé=valeur` écrit par le faux fils.
fn report_value(report: &str, key: &str) -> String {
    report
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{key}=")))
        .unwrap_or_else(|| panic!("clé {key} absente du rapport :\n{report}"))
        .to_string()
}

fn list_value(text: &str) -> Vec<usize> {
    text.trim_matches(['[', ']']).split(',').filter_map(|v| v.trim().parse().ok()).collect()
}

// ---------------------------------------------------------------------------------------------
// C35 : poignées héritées
// ---------------------------------------------------------------------------------------------

/// Poignées héritables que le principal détient pendant le lancement : un fichier et un événement.
/// Aucune ne doit exister dans le fils.
struct Decoys {
    _file: File,
    _event: windows::Win32::Foundation::HANDLE,
    values: [usize; 2],
}

fn inheritable_decoys(scratch: &Scratch) -> Decoys {
    let file = File::open(scratch.file("leurre.bin")).expect("leurre");
    let handle = HANDLE(file.as_raw_handle());
    // SAFETY : poignée valide que nous possédons ; on la rend héritable pour piéger le lancement.
    unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT) }.expect("héritable");
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        bInheritHandle: true.into(),
        ..Default::default()
    };
    // SAFETY : événement anonyme, héritable, créé pour ce test (jamais fermé : le processus de test est court).
    let event =
        unsafe { CreateEventW(Some(&attributes), false, false, windows::core::PCWSTR::null()) }.expect("événement");
    let values = [file.as_raw_handle() as usize, event.0 as usize];
    Decoys { _file: file, _event: event, values }
}

// GIVEN un principal qui détient des poignées héritables (un fichier, un événement)
// WHEN il lance un fils THEN le fils ne détient comme poignées héritables que ses deux extrémités de tube
//      (son entrée et sa sortie standard) et ne connaît aucune des poignées du principal.
#[test]
fn child_inherits_only_its_two_pipe_ends() {
    let scratch = Scratch::new("heritage");
    scratch.write("leurre.bin", b"leurre");
    let decoys = inheritable_decoys(&scratch);
    let report = scratch.file("rapport.txt");
    let probes = format!("{},{}", decoys.values[0], decoys.values[1]);
    let mut child = spawn(
        "inspect",
        &["--report", report.to_str().unwrap(), "--probe", &probes],
        Peer::Decode,
        Timeouts::default(),
    );
    expect_message(&mut child, Kind::Hello);
    let text = std::fs::read_to_string(&report).expect("rapport du fils");

    let stdin: usize = report_value(&text, "stdin").parse().unwrap();
    let stdout: usize = report_value(&text, "stdout").parse().unwrap();
    let mut inherited = list_value(&report_value(&text, "inherited"));
    inherited.sort_unstable();
    let mut expected = vec![stdin, stdout];
    expected.sort_unstable();
    assert_eq!(inherited, expected, "poignées héritables du fils : seulement son entrée et sa sortie");
    for value in decoys.values {
        assert_eq!(report_value(&text, &format!("probe_{value}")), "false", "la poignée {value} du principal fuit");
    }
}

// ---------------------------------------------------------------------------------------------
// C36 : politiques d'atténuation
// ---------------------------------------------------------------------------------------------

fn policies_report(policies: Policies) -> String {
    let scratch = Scratch::new(&format!(
        "politiques-{}",
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    let report = scratch.file("rapport.txt");
    let mut child = spawn_with(
        "inspect",
        &["--report", report.to_str().unwrap()],
        Peer::Decode,
        Timeouts::default(),
        policies,
        None,
    );
    expect_message(&mut child, Kind::Hello);
    std::fs::read_to_string(&report).expect("rapport du fils")
}

// GIVEN un fils lancé avec les politiques strictes WHEN il lit ses politiques THEN la création de
// processus fils est interdite (et échoue vraiment), le chargement de DLL distantes est refusé et CFG est actif.
#[test]
fn strict_policies_are_in_force_in_the_child() {
    let text = policies_report(Policies::STRICT);
    assert_eq!(report_value(&text, "no_child_process"), "true");
    assert_eq!(report_value(&text, "no_remote_images"), "true");
    assert_eq!(report_value(&text, "control_flow_guard"), "true");
    assert_eq!(report_value(&text, "child_process_created"), "false", "le fils a pu lancer un processus");
}

// GIVEN le même fils lancé sans politique (témoin) WHEN il lit ses politiques THEN rien n'est actif et il
// lance un processus : le test précédent mesure donc bien l'effet de la création, pas un réglage ambiant.
#[test]
fn without_policies_the_child_is_unrestricted() {
    let none = Policies { no_child_process: false, no_remote_images: false, control_flow_guard: false };
    let text = policies_report(none);
    assert_eq!(report_value(&text, "no_child_process"), "false");
    assert_eq!(report_value(&text, "no_remote_images"), "false");
    // CFG n'est pas testé ici : l'exécutable est instrumenté (`.cargo/config.toml`), donc CFG est actif
    // même sans la politique de création.
    assert_eq!(report_value(&text, "child_process_created"), "true");
}

// ---------------------------------------------------------------------------------------------
// C14 : poignée de fichier en lecture seule, jamais un chemin
// ---------------------------------------------------------------------------------------------

// GIVEN un fichier ouvert par le principal WHEN il est transmis au fils THEN le fils le lit, ne peut pas y
// écrire (accès refusé), la poignée n'est pas héritable, et ni la ligne de commande ni les octets reçus
// ne contiennent le chemin ; un seek réutilise la même poignée, un second fichier est refusé.
// Portée : c'est le contrat de C14, pas un confinement. Un fils compromis de même intégrité peut retrouver
// le chemin par `GetFinalPathNameByHandle` et rouvrir le fichier ; seul l'AppContainer du lot 2 l'en empêche
// (`docs/MODELE-MENACE.md:33`, `docs/PROCESSUS.md`).
#[test]
fn file_arrives_as_a_read_only_handle_and_never_as_a_path() {
    let scratch = Scratch::new("poignee");
    let path = scratch.write("film-fictif-xyz.mp4", b"OCTETS-FICTIFS");
    let report = scratch.file("rapport.txt");
    let mut child = spawn("read-file", &["--report", report.to_str().unwrap()], Peer::Decode, Timeouts::default());
    expect_message(&mut child, Kind::Hello);

    let file = File::open(&path).expect("fichier");
    child.open(&file, 1, 0).expect("open");
    expect_message(&mut child, Kind::PoolInit);
    expect_message(&mut child, Kind::Eos);
    let text = std::fs::read_to_string(&report).expect("rapport du fils");

    assert_eq!(report_value(&text, "read_head"), "Some([79, 67, 84, 69, 84, 83, 45, 70])", "le fils lit \"OCTETS-F\"");
    assert_eq!(report_value(&text, "write_denied"), "true", "le fils a pu écrire dans le fichier");
    assert_eq!(report_value(&text, "write_code"), "5", "ERROR_ACCESS_DENIED attendu");
    assert_eq!(report_value(&text, "handle_inheritable"), "false");
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    for key in ["command_line", "stdin_bytes"] {
        let value = report_value(&text, key);
        assert!(!value.contains(&name), "{key} contient le nom du fichier");
        assert!(!value.contains(&*path.to_string_lossy()), "{key} contient le chemin du fichier");
    }
    let raw: Vec<u8> = report_value(&text, "stdin_bytes")
        .trim_matches(['[', ']'])
        .split(", ")
        .filter_map(|b| b.parse().ok())
        .collect();
    assert!(!raw.windows(name.len()).any(|w| w == name.as_bytes()), "le nom du fichier est dans les octets IPC");

    // Seek : même poignée, époque supérieure. Un deuxième `open` (autre fichier) est refusé, le fils continue.
    child.seek(2, SeekMode::Precise, 1_000).expect("seek");
    assert!(matches!(child.open(&file, 3, 0), Err(SendError::Refused(IpcError::DifferentFile))));
    assert!(child.is_running());
}

// ---------------------------------------------------------------------------------------------
// C34 : si le principal meurt, les fils meurent
// ---------------------------------------------------------------------------------------------

// GIVEN un principal qui a lancé deux fils WHEN il est tué brutalement THEN les deux fils disparaissent.
#[test]
fn children_die_with_the_main_process() {
    let exe = commun::example("principal_factice");
    let mut main = Command::new(exe).stdout(Stdio::piped()).spawn().expect("faux principal");
    let mut line = String::new();
    BufReader::new(main.stdout.take().unwrap()).read_line(&mut line).expect("identifiants des fils");
    let pids: Vec<u32> = line.split_whitespace().map(|p| p.parse().unwrap()).collect();
    assert_eq!(pids.len(), 2, "ligne reçue : {line:?}");
    assert!(pids.iter().all(|pid| !process_gone(*pid)), "les fils devraient tourner avant la mort du principal");

    main.kill().expect("tuer le principal");
    main.wait().expect("fin du principal");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !pids.iter().all(|pid| process_gone(*pid)) {
        assert!(Instant::now() < deadline, "un fils survit à la mort du principal : {pids:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

// ---------------------------------------------------------------------------------------------
// C15 : trames hostiles
// ---------------------------------------------------------------------------------------------

fn hostile_case(kind: &str, expected: IpcError) {
    eprintln!("sorte hostile : {kind}");
    let mut child = spawn("hostile", &["--kind", kind], Peer::Decode, Timeouts::default());
    let pid = child.pid();
    if !matches!(kind, "version" | "version-future" | "badrole") {
        expect_message(&mut child, Kind::Hello);
        child.open(&File::open(std::env::current_exe().unwrap()).unwrap(), 1, 0).expect("open");
    }
    let (_, failure) = collect_until_failed(&mut child, long_wait());
    assert_eq!(failure, Failure::Ipc(expected), "sorte hostile : {kind}");
    assert!(!child.is_running());
    assert!(process_gone(pid), "le fils hostile ({kind}) est encore vivant");
    assert!(matches!(child.send(OPEN), Err(SendError::Dead(_))), "la session doit être fermée");
}

// GIVEN un fils compromis WHEN il envoie une trame trop longue, vide, de type inconnu, avec des octets en trop,
// tronquée, ou une poignée de main de version ou de rôle inattendus THEN le principal arrête le fils (il est
// vraiment mort), remonte l'erreur typée et reste vivant.
#[test]
fn hostile_frames_kill_the_child() {
    hostile_case("oversize", IpcError::FrameTooLarge(1_000_000));
    hostile_case("empty", IpcError::EmptyFrame);
    hostile_case("tag", IpcError::UnknownTag(99));
    hostile_case("trailing", IpcError::TrailingBytes(Kind::Eos));
    hostile_case("truncated", IpcError::Truncated);
    hostile_case("oversize-control", IpcError::FrameTooLarge(300));
    hostile_case("version", IpcError::UnsupportedVersion(utsushi_ipc::PROTOCOL_VERSION - 1));
    hostile_case("version-future", IpcError::UnsupportedVersion(utsushi_ipc::PROTOCOL_VERSION + 1));
    hostile_case("badrole", IpcError::RoleMismatch);
}

// C44. GIVEN un décodeur d'une autre livraison (version 7, ou 9) WHEN la poignée de main a lieu THEN la version est
// refusée (`UnsupportedVersion`), le fils est arrêté, l'erreur est reconnue comme « composant incompatible » et le
// principal reste utilisable (il lance un autre fils sans problème).
#[test]
fn a_child_of_another_protocol_version_is_stopped_and_reported_as_incompatible() {
    for (kind, version) in
        [("version", utsushi_ipc::PROTOCOL_VERSION - 1), ("version-future", utsushi_ipc::PROTOCOL_VERSION + 1)]
    {
        let mut child = spawn("hostile", &["--kind", kind], Peer::Decode, Timeouts::default());
        let pid = child.pid();
        let (_, failure) = collect_until_failed(&mut child, long_wait());
        assert_eq!(failure, Failure::Ipc(IpcError::UnsupportedVersion(version)));
        assert!(failure.is_incompatible());
        assert!(failure.user_message().contains("incompatible"), "{}", failure.user_message());
        assert!(process_gone(pid), "le fils de version {version} est encore vivant");
    }
    assert!(!Failure::Ipc(IpcError::Truncated).is_incompatible());
    assert!(!Failure::Reported(ErrorCode::Internal).is_incompatible());
    let mut healthy = spawn("idle", &[], Peer::Decode, Timeouts::default());
    expect_message(&mut healthy, Kind::Hello);
}

// C44 (ancien fils) : un fils qui quitte après lecture du Hello sans rien écrire :
// - code 1 (indice historique d'un ancien fils décodeur) -> incompatible ;
// - code 3 (refus de confinement ou tube hérité invalide) -> Exited(3), arrêt inattendu.
#[test]
fn a_child_that_exits_without_replying_to_hello_is_reported_as_incompatible() {
    // Code 1 (decode) : reste classé incompatible (C44).
    let mut decode_child = spawn("exit-on-hello", &["--role", "decode"], Peer::Decode, Timeouts::default());
    let decode_pid = decode_child.pid();
    let (_, decode_failure) = collect_until_failed(&mut decode_child, long_wait());
    assert!(decode_failure.is_incompatible(), "Peer::Decode : {decode_failure:?} devrait être incompatible");
    assert!(decode_failure.user_message().contains("incompatible"), "{}", decode_failure.user_message());
    assert!(process_gone(decode_pid), "le fils Peer::Decode est encore vivant");

    // Code 3 (analyze) : ne doit plus être classé incompatible -> Exited(3) et message d'arrêt inattendu.
    let mut analyze_child = spawn("exit-on-hello", &["--role", "analyze"], Peer::Analyze, Timeouts::default());
    let analyze_pid = analyze_child.pid();
    let (_, analyze_failure) = collect_until_failed(&mut analyze_child, long_wait());
    assert_eq!(analyze_failure, Failure::Exited(3), "Peer::Analyze code 3 doit rendre Exited(3)");
    assert!(!analyze_failure.is_incompatible(), "Peer::Analyze code 3 ne doit pas être classé incompatible");
    assert!(analyze_failure.user_message().contains("inattendue"), "{}", analyze_failure.user_message());
    assert!(process_gone(analyze_pid), "le fils Peer::Analyze est encore vivant");

    let mut healthy = spawn("idle", &[], Peer::Decode, Timeouts::default());
    expect_message(&mut healthy, Kind::Hello);
}

// GIVEN un fils qui quitte avant Hello avec le code 4 (echec de confinement/durcissement) ou 0 (cause indeterminee)
// WHEN le principal lit ses evenements par l'API publique (Child::next_event)
// THEN il recoit Failure::Exited(code) (jamais IncompatibleHandshake) et le processus est effectivement arrete.
#[test]
fn a_child_exiting_with_ambiguous_code_before_hello_is_reported_as_exited() {
    for (code, peer) in [(4u32, Peer::Audio), (4, Peer::Analyze), (0, Peer::Decode)] {
        let code_arg = code.to_string();
        let mut child = spawn("exit-before-hello", &["--exit-code", &code_arg], peer, Timeouts::default());
        let pid = child.pid();
        let (_, failure) = collect_until_failed(&mut child, long_wait());
        assert_eq!(failure, Failure::Exited(code), "{peer:?} code {code} ne doit pas etre classe incompatible");
        assert!(!failure.is_incompatible());
        assert!(failure.user_message().contains("inattendue"), "{}", failure.user_message());
        assert!(!child.is_running());
        assert!(child.wait_exited(Duration::from_secs(2)), "le fils {peer:?} code {code} doit etre arrete");
        assert!(process_gone(pid), "le fils {peer:?} code {code} est encore vivant");
    }
}

// GIVEN un fils encore vivant qui ferme sa sortie standard avant Hello sans quitter
// WHEN le principal lit ses evenements par l'API publique (Child::next_event)
// THEN il recoit Failure::Lost (jamais IncompatibleHandshake) et le processus fils est effectivement tue.
#[test]
fn a_live_child_closing_stdout_before_hello_is_reported_as_lost_and_killed() {
    let mut child = spawn("close-stdout-before-hello", &[], Peer::Decode, Timeouts::default());
    let pid = child.pid();
    let (_, failure) = collect_until_failed(&mut child, long_wait());
    assert_eq!(failure, Failure::Lost, "un fils vivant qui ferme son tube avant Hello doit rendre Lost");
    assert!(!failure.is_incompatible());
    assert!(failure.user_message().contains("inattendue"), "{}", failure.user_message());
    assert!(!child.is_running());
    assert!(child.wait_exited(Duration::from_secs(2)), "le processus fils vivant doit etre tue");
    assert!(process_gone(pid), "le processus fils vivant n'a pas ete effectivement arrete");
}

// C46. GIVEN un `Seek` avant l'`Open`, avant l'annonce du pool ou sous une époque non croissante WHEN le principal
// l'envoie THEN il est refusé avant d'être émis et le fils n'est pas touché.
#[test]
fn a_seek_out_of_sequence_is_refused_before_it_is_sent() {
    let mut child = spawn("silent-decoder", &[], Peer::Decode, Timeouts::default());
    expect_message(&mut child, Kind::Hello);
    let refused = |result: Result<(), SendError>| matches!(result, Err(SendError::Refused(_)));
    assert!(refused(child.seek(2, SeekMode::Precise, 0)), "seek avant Open");
    child.open(&File::open(std::env::current_exe().unwrap()).unwrap(), 1, 0).expect("open");
    assert!(refused(child.seek(2, SeekMode::Precise, 0)), "seek avant le pool");
    expect_message(&mut child, Kind::PoolInit);
    assert!(refused(child.seek(1, SeekMode::Keyframe, 0)), "époque non croissante");
    assert!(refused(child.seek(0, SeekMode::Precise, 0)), "époque nulle");
    assert!(refused(child.seek(2, SeekMode::Precise, -1)), "cible négative");
    assert!(matches!(child.send(Message::Step { epoch: 2 }), Err(SendError::Refused(_))), "Step d'une autre époque");
    assert!(child.is_running());
    child.seek(2, SeekMode::Keyframe, 5_000_000).expect("un seek en séquence passe");
}

// GIVEN un fils compromis WHEN il envoie un message valide mais hors séquence (image avant le pool, deux pools,
// image après la fin, message du mauvais sens) THEN il est arrêté de la même façon.
#[test]
fn out_of_sequence_messages_kill_the_child() {
    let streaming = utsushi_ipc::State::AwaitPoolInit;
    hostile_case("frame-before-pool", IpcError::OutOfSequence { message: Kind::FrameReady, state: streaming });
    hostile_case(
        "two-pools",
        IpcError::OutOfSequence { message: Kind::PoolInit, state: utsushi_ipc::State::Streaming },
    );
    hostile_case(
        "frame-after-eos",
        IpcError::OutOfSequence { message: Kind::FrameReady, state: utsushi_ipc::State::EndOfStream },
    );
    hostile_case("wrong-direction", IpcError::WrongDirection(Kind::FrameRelease));
}

// ---------------------------------------------------------------------------------------------
// C13 : délais
// ---------------------------------------------------------------------------------------------

// GIVEN un fils qui annonce une image mais ne signale jamais sa fence WHEN le délai de fence est dépassé
// THEN le fils est tué et FenceTimeout est remonté, pas avant le délai.
#[test]
fn mute_fence_kills_the_child() {
    let mut child = spawn("mute-fence", &[], Peer::Decode, short(60_000, 400, 10_000));
    let pid = child.pid();
    expect_message(&mut child, Kind::Hello);
    child.open(&File::open(std::env::current_exe().unwrap()).unwrap(), 1, 0).expect("open");
    expect_message(&mut child, Kind::PoolInit);
    expect_message(&mut child, Kind::FrameReady);
    let announced = Instant::now();

    let (_, failure) = collect_until_failed(&mut child, long_wait());
    assert_eq!(failure, Failure::FenceTimeout);
    assert!(announced.elapsed() >= Duration::from_millis(350), "tué trop tôt : {:?}", announced.elapsed());
    assert!(process_gone(pid));
}

// GIVEN la même image dont la fence est signalée à temps WHEN le délai passe THEN le fils reste en vie.
#[test]
fn signaled_fence_keeps_the_child_alive() {
    let mut child = spawn("mute-fence", &[], Peer::Decode, short(60_000, 400, 10_000));
    expect_message(&mut child, Kind::Hello);
    child.open(&File::open(std::env::current_exe().unwrap()).unwrap(), 1, 0).expect("open");
    expect_message(&mut child, Kind::PoolInit);
    expect_message(&mut child, Kind::FrameReady);
    child.fence_signaled(1);
    assert_eq!(child.next_event(Duration::from_millis(900)), None, "aucun événement attendu");
    assert!(child.is_running());
}

// GIVEN un décodage qui annonce son pool puis ne produit aucune image WHEN le délai d'image est dépassé
// THEN NoFrame ; même chose s'il n'annonce même pas son pool.
#[test]
fn silent_decoder_is_killed_after_the_frame_delay() {
    for mode in ["silent-decoder", "no-pool"] {
        let mut child = spawn(mode, &[], Peer::Decode, short(400, 2_000, 10_000));
        let pid = child.pid();
        expect_message(&mut child, Kind::Hello);
        child.open(&File::open(std::env::current_exe().unwrap()).unwrap(), 1, 0).expect("open");
        let (_, failure) = collect_until_failed(&mut child, long_wait());
        assert_eq!(failure, Failure::NoFrame, "mode {mode}");
        assert!(process_gone(pid));
    }
}

// GIVEN un fils qui ne répond pas à la poignée de main WHEN le délai est dépassé THEN HandshakeTimeout.
#[test]
fn silent_handshake_is_killed() {
    let mut child = spawn("silent-handshake", &[], Peer::Decode, short(60_000, 2_000, 400));
    let pid = child.pid();
    let (_, failure) = collect_until_failed(&mut child, long_wait());
    assert_eq!(failure, Failure::HandshakeTimeout);
    assert!(process_gone(pid));
}

// ---------------------------------------------------------------------------------------------
// C8 : fils tué ou en échec, le principal reste vivant et accepte une nouvelle commande
// ---------------------------------------------------------------------------------------------

// GIVEN un fils qui s'arrête en cours de route WHEN le principal le détecte THEN Exited(code) avec un texte
// lisible, et le même principal lance aussitôt un autre fils qui répond.
#[test]
fn crashed_child_is_reported_and_main_can_start_another() {
    let supervisor = supervisor();
    let mut child = commun::spawn_on(supervisor, "crash", &[], Peer::Decode, Timeouts::default());
    expect_message(&mut child, Kind::Hello);
    child.open(&File::open(std::env::current_exe().unwrap()).unwrap(), 1, 0).expect("open");
    let (_, failure) = collect_until_failed(&mut child, long_wait());
    assert_eq!(failure, Failure::Exited(7));
    assert!(!failure.user_message().is_empty());

    let mut next = commun::spawn_on(supervisor, "idle", &[], Peer::Decode, Timeouts::default());
    expect_message(&mut next, Kind::Hello);
    assert!(next.is_running());
}

// GIVEN un fils qui annonce une erreur WHEN le principal la lit THEN le fils est arrêté et la cause est typée.
#[test]
fn child_reported_error_stops_it() {
    let mut child = spawn("report-error", &[], Peer::Decode, Timeouts::default());
    let pid = child.pid();
    expect_message(&mut child, Kind::Hello);
    child.open(&File::open(std::env::current_exe().unwrap()).unwrap(), 1, 0).expect("open");
    let (_, failure) = collect_until_failed(&mut child, long_wait());
    assert_eq!(failure, Failure::Reported(ErrorCode::CorruptMedia));
    assert_eq!(failure.user_message(), "Le fichier est endommagé et ne peut pas être lu.");
    assert!(process_gone(pid));
}

// GIVEN un fils qui a échoué WHEN le principal lui envoie une commande THEN refus avec la cause, sans panique.
#[test]
fn dead_child_refuses_commands_with_its_cause() {
    let mut child = spawn("crash", &[], Peer::Decode, Timeouts::default());
    expect_message(&mut child, Kind::Hello);
    child.open(&File::open(std::env::current_exe().unwrap()).unwrap(), 1, 0).expect("open");
    let (_, failure) = collect_until_failed(&mut child, long_wait());
    match child.seek(2, SeekMode::Precise, 0) {
        Err(SendError::Dead(cause)) => assert_eq!(cause, failure),
        other => panic!("refus attendu, obtenu {other:?}"),
    }
    assert_eq!(child.next_event(Duration::from_millis(10)), None);
}

// ---------------------------------------------------------------------------------------------
// Supervision de l'envoi
// ---------------------------------------------------------------------------------------------

// GIVEN un message hors contrat du principal (faute du principal) WHEN il l'envoie THEN rien ne part,
// le fils n'est pas tué et la session continue.
#[test]
fn a_refused_send_does_not_harm_the_child() {
    let mut child = spawn("idle", &[], Peer::Decode, Timeouts::default());
    expect_message(&mut child, Kind::Hello);
    let release = Message::FrameRelease { epoch: 1, slot: 0, fence_val: 1 };
    assert!(matches!(child.send(release), Err(SendError::Refused(_))));
    assert!(child.is_running());
    assert_eq!(child.next_event(Duration::from_millis(100)), None);
}

// GIVEN un fils qui ne lit plus ses commandes WHEN le principal en envoie des milliers THEN il n'est jamais
// bloqué : la file se remplit, le fils est tué et Overloaded est remonté.
#[test]
fn a_deaf_child_is_killed_instead_of_blocking_the_main_process() {
    let mut child = spawn("deaf", &[], Peer::Decode, Timeouts::default());
    let pid = child.pid();
    expect_message(&mut child, Kind::Hello);
    child.open(&File::open(std::env::current_exe().unwrap()).unwrap(), 1, 0).expect("open");
    expect_message(&mut child, Kind::PoolInit);

    let started = Instant::now();
    let mut outcome = None;
    for epoch in 2..200_000u32 {
        if let Err(error) = child.seek(epoch, SeekMode::Keyframe, 0) {
            outcome = Some(error);
            break;
        }
    }
    assert!(started.elapsed() < Duration::from_secs(30), "l'envoi a bloqué");
    assert!(matches!(outcome, Some(SendError::Dead(Failure::Overloaded))), "obtenu {outcome:?}");
    assert!(process_gone(pid));
}

// GIVEN un fils qui ne lit plus ses commandes et une file sortante saturée
// WHEN le principal appelle `send_nowait` / `seek_nowait`
// THEN l'appel rend la main en moins de 200 ms (aucune attente de 5 s) et le fils est tué.
#[test]
fn given_saturated_outbox_when_send_nowait_then_returns_under_200ms_and_kills_child() {
    let mut child = spawn("deaf", &[], Peer::Decode, Timeouts::default());
    let pid = child.pid();
    expect_message(&mut child, Kind::Hello);
    child.open_nowait(&File::open(std::env::current_exe().unwrap()).unwrap(), 1, 0).expect("open_nowait");
    expect_message(&mut child, Kind::PoolInit);

    let mut outcome = None;
    let mut fail_elapsed = Duration::ZERO;
    for epoch in 2..200_000u32 {
        let call_start = Instant::now();
        if let Err(error) = child.seek_nowait(epoch, SeekMode::Keyframe, 0) {
            fail_elapsed = call_start.elapsed();
            outcome = Some(error);
            break;
        }
    }
    assert!(
        fail_elapsed < Duration::from_millis(200),
        "send_nowait doit rendre la main en < 200 ms sur file saturée, mesuré {fail_elapsed:?}"
    );
    assert!(matches!(outcome, Some(SendError::Dead(Failure::Overloaded))), "obtenu {outcome:?}");
    assert!(child.wait_exited(Duration::from_secs(5)), "le fils doit être tué après send_nowait");
    drop(child);
    assert!(process_gone(pid));
}

// GIVEN un fils actif WHEN le principal l'arrête THEN il disparaît et ses commandes sont refusées.
#[test]
fn stop_kills_the_child() {
    let mut child = spawn("idle", &[], Peer::Decode, Timeouts::default());
    let pid = child.pid();
    expect_message(&mut child, Kind::Hello);
    child.stop();
    assert!(process_gone(pid));
    assert!(!child.is_running());
    assert!(matches!(child.send(Message::Hello { role: Role::Main }), Err(SendError::Dead(_))));
}

// ---------------------------------------------------------------------------------------------
// C17 : DLL canari
// ---------------------------------------------------------------------------------------------

fn canary_run(harden: bool) -> (String, bool) {
    let scratch = Scratch::new(if harden { "canari-ferme" } else { "canari-ouvert" });
    // La DLL canari à côté du fichier ouvert, qui est aussi le dossier de travail du fils.
    std::fs::copy(commun::example("utsushi_canary.dll"), scratch.file("utsushi-canary.dll")).expect("DLL canari");
    scratch.write("film-fictif.mp4", b"x");
    let report = scratch.file("rapport.txt");
    let harden = if harden { "1" } else { "0" };
    let mut child = spawn_with(
        "load-canary",
        &["--report", report.to_str().unwrap(), "--harden", harden],
        Peer::Decode,
        Timeouts::default(),
        Policies::STRICT,
        Some(scratch.dir().to_path_buf()),
    );
    expect_message(&mut child, Kind::Hello);
    let text = std::fs::read_to_string(&report).expect("rapport du fils");
    let witness = scratch.file("utsushi-canary-temoin.txt").exists();
    child.stop();
    (report_value(&text, "canary_loaded"), witness)
}

// GIVEN une DLL canari dans le dossier de travail et à côté du fichier ouvert
// WHEN le fils, qui a restreint sa recherche de DLL, la charge par son nom seul THEN le chargement échoue et le
//      fichier témoin n'existe pas ; GIVEN le même fils sans la restriction (témoin) THEN la DLL se charge et le
//      fichier témoin existe : le test éprouve bien la restriction.
#[test]
fn canary_dll_is_not_loaded_once_the_search_is_restricted() {
    let (loaded, witness) = canary_run(true);
    assert_eq!((loaded.as_str(), witness), ("false", false), "la DLL canari a été chargée malgré la restriction");
    let (loaded, witness) = canary_run(false);
    assert_eq!((loaded.as_str(), witness), ("true", true), "sans restriction la DLL canari devrait se charger");
}

// L'événement attendu par `expect_message` est vérifié ici une fois pour toutes : un message d'un autre type
// est une erreur de test, pas un succès.
#[test]
#[should_panic(expected = "attendu")]
fn expect_message_fails_on_a_different_kind() {
    let mut child = spawn("idle", &[], Peer::Decode, Timeouts::default());
    expect_message(&mut child, Kind::Eos);
}

// ---------------------------------------------------------------------------------------------
// Revue Fable de #56 : fuite de poignée, trames périmées, tube fermé, échec de duplication, job, CFG
// ---------------------------------------------------------------------------------------------

/// Dernière liste de poignées valides écrite par le faux fils (`watch-handles`).
fn handles_snapshot(path: &std::path::Path) -> Option<Vec<usize>> {
    std::fs::read_to_string(path).ok().map(|text| list_value(&text))
}

/// Liste de poignées stable : deux relevés identiques à 150 ms d'intervalle (le fils finit de démarrer).
fn stable_snapshot(path: &std::path::Path) -> Vec<usize> {
    let mut previous = wait_for_snapshot(path, |_| true);
    for _ in 0..100 {
        std::thread::sleep(Duration::from_millis(150));
        let current = wait_for_snapshot(path, |_| true);
        if current == previous {
            return current;
        }
        previous = current;
    }
    panic!("la liste de poignées du fils ne se stabilise pas");
}

fn wait_for_snapshot(path: &std::path::Path, accept: impl Fn(&[usize]) -> bool) -> Vec<usize> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(list) = handles_snapshot(path).filter(|list| accept(list)) {
            return list;
        }
        assert!(Instant::now() < deadline, "la liste de poignées du fils n'a pas atteint l'état attendu");
        std::thread::sleep(Duration::from_millis(20));
    }
}

// GIVEN un `Open` que l'automate refuse (la poignée de main du fils n'est pas encore lue)
// WHEN le principal réessaie plusieurs fois THEN aucune poignée n'est dupliquée dans le fils ;
// WHEN l'`Open` est enfin accepté THEN exactement une poignée apparaît (le témoin éprouve la mesure).
#[test]
fn a_refused_open_does_not_leak_a_handle_into_the_child() {
    let scratch = Scratch::new("fuite");
    let path = scratch.write("film-fictif.mp4", b"x");
    let report = scratch.file("rapport.txt");
    let handles = scratch.file("rapport.txt.handles");
    let mut child = spawn("watch-handles", &["--report", report.to_str().unwrap()], Peer::Decode, Timeouts::default());
    let baseline = stable_snapshot(&handles);

    let file = File::open(&path).expect("fichier");
    for _ in 0..5 {
        assert!(matches!(child.open(&file, 1, 0), Err(SendError::Refused(IpcError::OutOfSequence { .. }))));
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(handles_snapshot(&handles), Some(baseline.clone()), "un Open refusé a laissé une poignée dans le fils");

    expect_message(&mut child, Kind::Hello);
    // Un `Open` invalide (position négative) est aussi refusé avant toute duplication.
    assert!(matches!(child.open(&file, 1, -1), Err(SendError::Refused(IpcError::InvalidField("start_us")))));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        handles_snapshot(&handles),
        Some(baseline.clone()),
        "un Open invalide a laissé une poignée dans le fils"
    );
    child.open(&file, 1, 0).expect("open accepté");
    let after = wait_for_snapshot(&handles, |list| list.len() > baseline.len());
    assert_eq!(after.len(), baseline.len() + 1, "une seule poignée attendue après l'Open accepté");
}

// GIVEN un fils qui, après un seek, envoie en masse des images de l'époque précédente
// WHEN le principal en reçoit plus que la borne THEN le fils est tué (StaleFlood) ; il ne peut pas inonder
// le principal de messages périmés sans jamais être sanctionné.
#[test]
fn a_stale_flood_kills_the_child() {
    let mut child = spawn("stale-flood", &[], Peer::Decode, Timeouts::default());
    let pid = child.pid();
    expect_message(&mut child, Kind::Hello);
    child.open(&File::open(std::env::current_exe().unwrap()).unwrap(), 1, 0).expect("open");
    expect_message(&mut child, Kind::PoolInit);
    child.seek(2, SeekMode::Precise, 0).expect("seek");
    let (_, failure) = collect_until_failed(&mut child, long_wait());
    assert_eq!(failure, Failure::Ipc(IpcError::StaleFlood));
    assert!(process_gone(pid));
}

// GIVEN un fils qui, après un seek, envoie sans fin des messages valides pendant que le principal ne lit rien
// WHEN la file de réception (INBOX_LEN) est saturée et que le principal reprend la lecture THEN l'échec est exactement
// `ReceiveQueueFull` (jamais `StaleFlood`, qui exige de consommer 65 messages périmés) et le fils est tué.
//
// Synchronisation sans attente à durée fixe : quand la file est pleine, le lecteur du principal s'arrête et ferme son
// extrémité du tube ; l'écriture suivante du fils échoue, et seul ce fait fait écrire au fils le fichier
// `<rapport>.saturation`. Le test ne consomme rien avant de l'avoir lu : la saturation est alors acquise.
#[test]
fn a_full_receive_queue_kills_the_child_with_receive_queue_full() {
    let scratch = Scratch::new("file-pleine");
    let report = scratch.file("rapport.txt");
    let saturation = scratch.file("rapport.txt.saturation");
    let mut child = spawn("inbox-flood", &["--report", report.to_str().unwrap()], Peer::Decode, Timeouts::default());
    let pid = child.pid();
    expect_message(&mut child, Kind::Hello);
    child.open(&File::open(std::env::current_exe().unwrap()).unwrap(), 1, 0).expect("open");
    expect_message(&mut child, Kind::PoolInit);
    child.seek(2, SeekMode::Precise, 0).expect("seek");

    let deadline = Instant::now() + long_wait();
    while std::fs::read_to_string(&saturation).ok().as_deref() != Some("saturee") {
        assert!(Instant::now() < deadline, "le fils n'a pas observé la saturation de la file");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(child.is_running(), "rien n'a encore été consommé : le principal ne doit pas avoir échoué avant");

    let event = child.next_event(long_wait());
    assert!(
        matches!(event, Some(Event::Failed(Failure::Ipc(IpcError::ReceiveQueueFull)))),
        "ReceiveQueueFull attendu, recu : {event:?}"
    );
    assert_eq!(child.failure(), Some(&Failure::Ipc(IpcError::ReceiveQueueFull)));
    assert!(process_gone(pid));
}

// GIVEN un fils qui ferme son tube de sortie mais reste vivant WHEN le principal le détecte
// THEN `Lost` : le fils est tué (il ne s'est pas arrêté seul).
#[test]
fn a_closed_pipe_on_a_live_child_is_lost_and_the_child_is_killed() {
    let mut child = spawn("close-pipe", &[], Peer::Decode, Timeouts::default());
    let pid = child.pid();
    expect_message(&mut child, Kind::Hello);
    let (_, failure) = collect_until_failed(&mut child, long_wait());
    assert_eq!(failure, Failure::Lost);
    assert!(process_gone(pid));
}

// GIVEN un fichier ouvert sans droit de lecture (la duplication en lecture seule est refusée par Windows)
// WHEN le principal le transmet THEN `Handoff`, le fils n'est pas touché et un fichier lisible passe ensuite.
#[test]
fn a_failed_handoff_is_reported_and_the_child_survives() {
    let scratch = Scratch::new("echec-poignee");
    let path = scratch.write("film-fictif.mp4", b"x");
    let write_only = std::fs::OpenOptions::new().write(true).open(&path).expect("fichier en écriture");
    let mut child = spawn(
        "read-file",
        &["--report", scratch.file("rapport.txt").to_str().unwrap()],
        Peer::Decode,
        Timeouts::default(),
    );
    expect_message(&mut child, Kind::Hello);

    assert!(matches!(child.open(&write_only, 1, 0), Err(SendError::Handoff(_))));
    assert!(child.is_running());
    assert_eq!(child.session().state(), utsushi_ipc::State::Idle);
    child.open(&File::open(&path).unwrap(), 1, 0).expect("un fichier lisible passe ensuite");
    expect_message(&mut child, Kind::PoolInit);
}

// GIVEN le job du principal WHEN le fils interroge le sien THEN l'accès aux objets d'interface des autres
// processus (fenêtres du principal) est limité (`JOB_OBJECT_UILIMIT_HANDLES`).
#[test]
fn the_job_limits_access_to_user_handles_of_other_processes() {
    let text = policies_report(Policies::STRICT);
    assert_eq!(report_value(&text, "job_ui_handles"), "true");
}

// GIVEN les exécutables de fils du dépôt WHEN on lit leur en-tête PE THEN le drapeau « Guard CF » est posé
// (`.cargo/config.toml`) : sans lui, la politique CFG posée à la création ne protégerait que le système.
#[test]
fn child_executables_are_built_with_control_flow_guard() {
    const GUARD_CF: u16 = 0x4000;
    let bytes = std::fs::read(commun::example("fils_factice")).expect("exécutable");
    let pe = u32::from_le_bytes(bytes[0x3C..0x40].try_into().unwrap()) as usize;
    assert_eq!(&bytes[pe..pe + 4], b"PE\0\0");
    let characteristics = u16::from_le_bytes(bytes[pe + 24 + 70..pe + 24 + 72].try_into().unwrap());
    assert_ne!(characteristics & GUARD_CF, 0, "DllCharacteristics = {characteristics:#06x} : Guard CF absent");
}

// GIVEN un fils qui détient la poignée d'un fichier reçue du principal (sa valeur est lue dans la liste du fils)
// WHEN le principal l'importe avec un accès explicite THEN il obtient exactement cet accès (lecture des données,
// mais pas des attributs : jamais « le même accès que la source »), jamais plus que le fils n'en a (écriture
// refusée), et une valeur qui n'est la poignée d'aucun objet du fils est refusée. Le principal ne passe jamais
// par un PID : il utilise la poignée du processus qu'il a lancé (un PID peut être réutilisé).
#[test]
fn an_imported_handle_has_exactly_the_requested_access_and_never_more_than_the_child_has() {
    use std::io::Read;
    use std::os::windows::io::{FromRawHandle, IntoRawHandle};

    const FILE_READ_DATA: u32 = 0x0001;
    const FILE_WRITE_DATA: u32 = 0x0002;
    const SYNCHRONIZE: u32 = 0x0010_0000;

    let scratch = Scratch::new("import");
    let path = scratch.write("film-fictif.mp4", b"x");
    let report = scratch.file("rapport.txt");
    let handles = scratch.file("rapport.txt.handles");
    let mut child = spawn("watch-handles", &["--report", report.to_str().unwrap()], Peer::Decode, Timeouts::default());
    let baseline = stable_snapshot(&handles);
    expect_message(&mut child, Kind::Hello);
    child.open(&File::open(&path).expect("fichier"), 1, 0).expect("open accepté");
    let after = wait_for_snapshot(&handles, |list| list.len() > baseline.len());
    let value = *after.iter().find(|h| !baseline.contains(h)).expect("la poignée du fichier") as u64;

    let imported = child.import_handle(value, FILE_READ_DATA | SYNCHRONIZE).expect("import en lecture");
    // SAFETY : la poignée vient d'être importée, elle nous appartient et n'est confiée qu'à ce `File`.
    let mut file = unsafe { File::from_raw_handle(imported.into_raw_handle()) };
    let mut text = String::new();
    file.read_to_string(&mut text).expect("lecture par la poignée importée");
    assert_eq!(text, "x");
    assert!(file.metadata().is_err(), "l'accès aux attributs n'a pas été demandé : il ne doit pas être donné");

    assert!(
        child.import_handle(value, FILE_WRITE_DATA).is_err(),
        "le fils n'a pas le droit d'écrire : le principal non plus"
    );
    for bogus in [0, u64::from(u32::MAX), u64::MAX, 0x7777_7770] {
        assert!(child.import_handle(bogus, FILE_READ_DATA).is_err(), "{bogus:#x}");
    }
}

#[test]
fn handle_count_reads_running_child_and_rejects_stopped_child() {
    let mut child = spawn("idle", &[], Peer::Decode, Timeouts::default());
    expect_message(&mut child, Kind::Hello);
    let count = child.handle_count().expect("poignées du fils vivant");
    assert!(count > 0, "un fils vivant tient au moins ses poignées standards ({count})");
    child.stop();
    assert!(child.handle_count().is_err(), "un fils arrêté ne renvoie plus de compte");
}

// GIVEN un fils qui n'est pas le fils audio WHEN `open_audio` est appelé THEN refus avant toute duplication : aucune
// poignée de plus dans le fils.
#[test]
fn open_audio_on_a_non_audio_child_is_refused_without_duplicating_the_handle() {
    let mut child = spawn("idle", &[], Peer::Decode, Timeouts::default());
    expect_message(&mut child, Kind::Hello);
    let before = child.handle_count().expect("poignées avant");
    let file = File::open(std::env::current_exe().expect("exe")).expect("ouverture");
    let result = child.open_audio(&file, 1, 0, 2);
    assert!(
        matches!(result, Err(SendError::Refused(IpcError::OutOfSequence { message: Kind::OpenAudio, .. }))),
        "{result:?}"
    );
    assert_eq!(child.handle_count().expect("poignées après"), before, "poignée dupliquée à tort");
    child.stop();
}

// GIVEN un fichier ouvert sans partage (ReOpenFile echoue avec ERROR_SHARING_VIOLATION)
// WHEN Child::open tente de le dupliquer vers le fils
// THEN SendError::Handoff est renvoye sans panique.
#[test]
fn reopen_failure_before_handoff_returns_handoff_error() {
    use std::os::windows::fs::OpenOptionsExt;

    let scratch = Scratch::new("reopen-handoff");
    let path = scratch.write("ZZ-TEST-reopen-handoff.bin", b"donnees fictives");
    let file = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).expect("ouverture exclusive");

    let mut child = spawn("idle", &[], Peer::Decode, Timeouts::default());
    expect_message(&mut child, Kind::Hello);
    let err = child.open(&file, 1, 0).expect_err("ReOpenFile doit echouer sur un fichier sans partage");
    assert!(matches!(err, SendError::Handoff(_)), "SendError::Handoff attendu, recu {err:?}");
    child.stop();
}

// ST.0 (critère 0.6). GIVEN deux fenêtres d'images demandées à un vrai fils WHEN il répond à la première et se tait sur
// la seconde THEN les messages de la première sont livrés, puis `SubtitleWindowTimeout` à l'échéance de la seconde
// (2 s par défaut, 400 ms ici), le fils est arrêté ; et une session sans fenêtre ne s'arrête jamais.
#[test]
fn a_silent_image_window_is_killed_after_the_window_delay() {
    let timeouts = Timeouts { subtitle_window: Duration::from_millis(400), ..Timeouts::default() };
    let mut child = spawn("subtitle-images", &[], Peer::Subtitles, timeouts);
    let pid = child.pid();
    expect_message(&mut child, Kind::Hello);
    child
        .send(Message::OpenSubtitles { epoch: 1, file_handle: 77, aux_handle: 0, track_id: 3, format_hint: Codec::Pgs })
        .expect("OpenSubtitles");
    // Sans fenêtre demandée : aucune échéance.
    assert!(child.next_event(Duration::from_millis(800)).is_none());
    child.send(Message::SubtitleWindow { epoch: 1, from_ms: 0, to_ms: 30_000 }).expect("fenêtre 1");
    child.send(Message::SubtitleWindow { epoch: 1, from_ms: 30_000, to_ms: 60_000 }).expect("fenêtre 2");
    expect_message(&mut child, Kind::SubtitleImage);
    expect_message(&mut child, Kind::SubtitleImageData);
    expect_message(&mut child, Kind::SubtitleWindowDone);
    let (_, failure) = collect_until_failed(&mut child, long_wait());
    assert_eq!(failure, Failure::SubtitleWindowTimeout);
    assert!(process_gone(pid));
}

// ---------------------------------------------------------------------------------------------
// T2 - Supervision des fils : cause annoncee conservee et horodatage de reception
// ---------------------------------------------------------------------------------------------

// GIVEN un fils qui annonce `Error { CorruptMedia }` puis s'arrete avant que l'appelant lise `next_event`
// WHEN l'appelant envoie des commandes jusqu'a la deconnexion du tube d'ecriture
// THEN `send` retourne `SendError::Dead(Failure::Reported(ErrorCode::CorruptMedia))` (cause conservee).
#[test]
fn given_child_reported_error_before_next_event_when_send_hits_disconnected_outbox_then_reported_cause_is_preserved() {
    let mut child = spawn("report-error-after-pool", &[], Peer::Decode, Timeouts::default());
    let pid = child.pid();
    expect_message(&mut child, Kind::Hello);
    child.open(&File::open(std::env::current_exe().unwrap()).unwrap(), 1, 0).expect("open");
    expect_message(&mut child, Kind::PoolInit);
    assert!(child.wait_exited(Duration::from_secs(5)), "le fils doit s'arreter apres son message d'erreur");

    // Sans appeler `next_event`, on envoie sur le tube jusqu'a ce que `write_loop` coupe `outbox`.
    let mut dead_failure = None;
    for _ in 0..64 {
        match child.send(Message::Stats { epoch: 1 }) {
            Ok(()) => std::thread::sleep(Duration::from_millis(10)),
            Err(SendError::Dead(failure)) => {
                dead_failure = Some(failure);
                break;
            }
            Err(other) => panic!("SendError::Dead attendu, recu {other:?}"),
        }
    }
    assert_eq!(
        dead_failure,
        Some(Failure::Reported(ErrorCode::CorruptMedia)),
        "la cause annoncee par le fils doit primer sur Exited/Lost"
    );
    assert!(process_gone(pid));
}

// GIVEN un fils lance avec un delai de poignee de main court (200 ms) qui repond `Hello` a l'heure
// WHEN l'appelant dort 350 ms (au-dela de l'echeance) avant d'appeler `next_event`
// THEN le fils reste vivant et le `Hello` deja recu est delivre.
#[test]
fn given_child_replies_hello_on_time_when_caller_is_late_then_child_stays_alive_and_delivers_hello() {
    let mut child = spawn("idle", &[], Peer::Decode, short(60_000, 2_000, 200));
    std::thread::sleep(Duration::from_millis(350));
    match child.next_event(Duration::from_secs(1)) {
        Some(Event::Message(Message::Hello { role: Role::Decode })) => {}
        other => panic!("Hello attendu malgre le retard de l'appelant, recu {other:?}"),
    }
    assert!(child.is_running(), "le fils a repondu a l'heure et doit rester vivant");
    child.stop();
}
