//! Supervision des fils sur macOS avec de vrais processus confinés : session IPC, délais (C13), fils muet, sourd ou qui
//! inonde, et perte du faucheur (réserves de l'issue #198). Mêmes attentes que `tests/processus.rs` sous Windows.

#![cfg(target_os = "macos")]

mod commun_macos;

use std::fs::File;
use std::time::{Duration, Instant};

use commun_macos::{Scratch, fake_child, is_running, is_suspended, launcher, reaper_exe, role_name};
use utsushi_ipc::{Codec, ErrorCode, IpcError, Kind, Message, SeekMode, State};
use utsushi_process::{
    Child, ChildRole, ChildSpec, Event, Failure, Launcher, SendError, SpawnError, Timeouts, packet_link,
};

const LIMIT: Duration = Duration::from_secs(15);

fn supervise_on(launcher: &Launcher, role: ChildRole, mode: &str, timeouts: Timeouts) -> Child {
    let args = [role_name(role), "aucune", &format!("session-{mode}")].map(String::from).into();
    launcher.supervise(&ChildSpec { exe: fake_child(), args, role }, timeouts).expect("lancement")
}

fn expect_message(child: &mut Child, kind: Kind) -> Message {
    match child.next_event(LIMIT) {
        Some(Event::Message(message)) if message.kind() == kind => message,
        other => panic!("{kind:?} attendu, reçu {other:?}"),
    }
}

fn expect_failure(child: &mut Child) -> Failure {
    let end = Instant::now() + LIMIT;
    while Instant::now() < end {
        if let Some(Event::Failed(failure)) = child.next_event(Duration::from_millis(200)) {
            assert!(!is_running(child.pid()), "{failure:?} : le fils tourne encore");
            assert!(!child.is_running());
            assert!(matches!(child.send(Message::Step { epoch: 1 }), Err(SendError::Dead(cause)) if cause == failure));
            return failure;
        }
    }
    panic!("aucune défaillance remontée");
}

/// Le fils doit finir sans qu'on demande rien au principal.
fn expect_gone(child: &Child) {
    let start = Instant::now();
    while is_running(child.pid()) {
        assert!(start.elapsed() < Duration::from_secs(2), "fils orphelin");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Un fils de décodage qui a répondu au `Hello` et reçu une liaison sans personne à l'autre bout.
struct Opened {
    child: Child,
    launcher: Launcher,
}

fn opened(mode: &str, timeouts: Timeouts) -> Opened {
    let launcher = launcher();
    let mut child = supervise_on(&launcher, ChildRole::Decode, mode, timeouts);
    expect_message(&mut child, Kind::Hello);
    child.open_packets(&mut Some(packet_link().unwrap().0), 1, 0).expect("open");
    Opened { child, launcher }
}

fn failure_after_open(mode: &str, timeouts: Timeouts) -> Failure {
    expect_failure(&mut opened(mode, timeouts).child)
}

fn short() -> Timeouts {
    let quick = Duration::from_millis(400);
    Timeouts {
        handshake: quick,
        probe: quick,
        frame: quick,
        fence: quick,
        subtitle_window: quick,
        audio_measure: quick,
    }
}

#[test]
fn chaque_role_repond_et_recoit_son_fichier_ou_sa_liaison() {
    let scratch = Scratch::new("roles");
    let media = File::open(scratch.write("media")).unwrap();
    let launcher = launcher();
    for role in [ChildRole::Analyze, ChildRole::Decode, ChildRole::Audio, ChildRole::Subtitles] {
        // Le même descripteur sert à chaque fils : chacun lit pourtant le fichier depuis le début, ou sortirait avec 8.
        let mut child = supervise_on(&launcher, role, "s-arrete", Timeouts::default());
        expect_message(&mut child, Kind::Hello);
        match role {
            ChildRole::Audio => child.open_audio(&media, 1, 0, 1),
            ChildRole::Subtitles => child.open_subtitles(&media, 1, 0, Codec::Srt),
            ChildRole::Analyze => child.open(&media, 1, 0),
            ChildRole::Decode => child.open_packets(&mut Some(packet_link().unwrap().0), 1, 0),
        }
        .expect("open");
        assert_eq!(expect_failure(&mut child), Failure::Exited(7), "{role:?}");
    }
}

#[test]
fn une_trame_invalide_ou_hors_sequence_tue_le_fils() {
    let out_of_sequence = IpcError::OutOfSequence { message: Kind::FrameReady, state: State::AwaitPoolInit };
    for (mode, expected) in [
        ("trop-long", IpcError::FrameTooLarge(1_000_000)),
        ("vide", IpcError::EmptyFrame),
        ("type-inconnu", IpcError::UnknownTag(99)),
        ("tronque", IpcError::Truncated),
        ("image-avant-pool", out_of_sequence),
        ("mauvais-sens", IpcError::WrongDirection(Kind::FrameRelease)),
    ] {
        assert_eq!(failure_after_open(mode, Timeouts::default()), Failure::Ipc(expected), "{mode}");
    }
}

#[test]
fn une_poignee_de_main_fautive_tue_le_fils() {
    let launcher = launcher();
    for (mode, expected, incompatible) in [
        ("autre-version", Failure::Ipc(IpcError::UnsupportedVersion(7)), true),
        ("autre-role", Failure::Ipc(IpcError::RoleMismatch), false),
        ("part-au-hello", Failure::IncompatibleHandshake(Some(3)), true),
        ("se-tue-au-hello", Failure::Exited(128 + libc::SIGABRT.cast_unsigned()), false),
        ("sans-hello", Failure::HandshakeTimeout, false),
    ] {
        let timeouts = if mode == "sans-hello" { short() } else { Timeouts::default() };
        let failure = expect_failure(&mut supervise_on(&launcher, ChildRole::Decode, mode, timeouts));
        assert_eq!((failure.is_incompatible(), &failure), (incompatible, &expected), "{mode}");
    }
    // Le principal reste utilisable après chaque échec (C8).
    expect_message(&mut supervise_on(&launcher, ChildRole::Decode, "attend", Timeouts::default()), Kind::Hello);
}

#[test]
fn un_fils_qui_s_arrete_ou_se_tait_est_remonte_avec_sa_cause() {
    for (mode, timeouts, expected) in [
        ("s-arrete", Timeouts::default(), Failure::Exited(7)),
        ("se-tue", Timeouts::default(), Failure::Exited(128 + libc::SIGABRT.cast_unsigned())),
        ("annonce-une-erreur", Timeouts::default(), Failure::Reported(ErrorCode::CorruptMedia)),
        ("sans-pool", short(), Failure::NoFrame),
        ("sans-image", short(), Failure::NoFrame),
        ("sans-fence", short(), Failure::FenceTimeout),
    ] {
        assert_eq!(failure_after_open(mode, timeouts), expected, "{mode}");
    }
    let launcher = launcher();
    let mut child = supervise_on(&launcher, ChildRole::Decode, "ferme-sa-sortie", Timeouts::default());
    expect_message(&mut child, Kind::Hello);
    assert_eq!(expect_failure(&mut child), Failure::Lost, "tube fermé, fils vivant");
}

#[test]
fn un_fils_qui_se_suspend_ne_fige_pas_le_faucheur() {
    let mut suspended = opened("se-suspend", short());
    let mut neighbour = supervise_on(&suspended.launcher, ChildRole::Audio, "attend", Timeouts::default());
    expect_message(&mut neighbour, Kind::Hello);
    let start = Instant::now();
    while !is_suspended(suspended.child.pid()) {
        assert!(start.elapsed() < LIMIT, "le fils ne s'est pas suspendu");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!suspended.child.has_exited(), "suspendu n'est pas terminé");
    assert_eq!(expect_failure(&mut suspended.child), Failure::NoFrame);
    assert!(is_running(neighbour.pid()) && !neighbour.has_exited(), "le faucheur protège toujours les autres fils");
}

#[test]
fn la_cause_annoncee_avant_l_arret_est_remontee_par_un_envoi() {
    let mut opened = opened("erreur-puis-fin", Timeouts::default());
    expect_message(&mut opened.child, Kind::PoolInit);
    let start = Instant::now();
    while !opened.child.has_exited() {
        assert!(start.elapsed() < LIMIT, "le fils ne s'arrête pas");
        std::thread::sleep(Duration::from_millis(5));
    }
    // Le premier envoi se perd dans le tube fermé, un suivant s'en aperçoit : sans avoir relu les événements.
    let refusal = (2..100).find_map(|epoch| {
        std::thread::sleep(Duration::from_millis(5));
        opened.child.seek(epoch, SeekMode::Keyframe, 0).err()
    });
    let reported = Failure::Reported(ErrorCode::CorruptMedia);
    assert!(matches!(&refusal, Some(SendError::Dead(cause)) if *cause == reported), "{refusal:?}");
}

#[test]
fn un_fils_qui_inonde_est_tue_sans_remplir_la_memoire() {
    let mut stale = opened("inonde-de-perimes", Timeouts::default());
    expect_message(&mut stale.child, Kind::PoolInit);
    stale.child.seek(2, SeekMode::Precise, 0).expect("seek");
    assert_eq!(expect_failure(&mut stale.child), Failure::Ipc(IpcError::StaleFlood));

    let mut flood = opened("inonde", Timeouts::default());
    expect_message(&mut flood.child, Kind::PoolInit);
    flood.child.seek(2, SeekMode::Precise, 0).expect("seek");
    // Sans rien lire : la file pleine, le lecteur du principal ferme le tube et le fils ne peut plus écrire.
    let deadline = Instant::now() + LIMIT;
    while !flood.child.has_exited() {
        assert!(Instant::now() < deadline, "le fils inonde toujours");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(flood.child.is_running(), "rien n'a encore été lu");
    assert_eq!(expect_failure(&mut flood.child), Failure::Ipc(IpcError::ReceiveQueueFull));
}

#[test]
fn un_fils_sourd_et_bavard_ne_bloque_pas_un_envoi() {
    let mut opened = opened("sourd-et-bavard", Timeouts::default());
    expect_message(&mut opened.child, Kind::PoolInit);
    expect_message(&mut opened.child, Kind::FrameReady);
    opened.child.send(Message::Stats { epoch: 1 }).expect("signal de départ");
    let start = Instant::now();
    while opened.child.send(Message::Stats { epoch: 1 }).is_ok() {
        // Vide la file : ce n'est pas son débordement qui doit arrêter le fils.
        let _ = opened.child.next_event(Duration::ZERO);
        assert!(start.elapsed() < LIMIT, "le fils parle toujours");
    }
    assert!(start.elapsed() < LIMIT && !is_running(opened.child.pid()));
}

#[test]
fn un_fils_sourd_est_tue_sans_bloquer_le_principal() {
    let mut deaf = opened("sans-image", Timeouts::default());
    expect_message(&mut deaf.child, Kind::PoolInit);
    let start = Instant::now();
    let refusal = (2..200_000).find_map(|epoch| deaf.child.seek(epoch, SeekMode::Keyframe, 0).err());
    assert!(matches!(refusal, Some(SendError::Dead(Failure::Overloaded))), "{refusal:?}");
    assert!(start.elapsed() < LIMIT && !is_running(deaf.child.pid()));
}

#[test]
fn un_envoi_refuse_ne_touche_pas_le_fils() {
    let scratch = Scratch::new("refus");
    let path = scratch.write("media");
    let media = File::open(&path).unwrap();
    let launcher = launcher();
    let mut child = supervise_on(&launcher, ChildRole::Analyze, "s-arrete", Timeouts::default());
    expect_message(&mut child, Kind::Hello);
    let refused = |result: Result<(), SendError>| assert!(matches!(result, Err(SendError::Refused(_))), "{result:?}");
    refused(child.seek(2, SeekMode::Precise, 0));
    refused(child.open_audio(&media, 1, 0, 1));
    refused(child.open_subtitles(&media, 1, 0, Codec::Srt));
    refused(child.open_packets(&mut Some(packet_link().unwrap().0), 1, 0));
    refused(child.open(&media, 1, -1));
    assert!(matches!(child.open(&File::open("/dev/null").unwrap(), 1, 0), Err(SendError::Handoff(_))));
    // Aucun de ces refus n'a consommé l'unique transmission, même depuis un descripteur inscriptible, rouvert ici.
    child.open(&File::options().read(true).write(true).open(&path).unwrap(), 1, 0).expect("open");
    refused(child.open(&media, 2, 0));
    assert_eq!(expect_failure(&mut child), Failure::Exited(7));

    // Le décodage n'a jamais le fichier.
    let mut decoder = supervise_on(&launcher, ChildRole::Decode, "sans-image", Timeouts::default());
    expect_message(&mut decoder, Kind::Hello);
    refused(decoder.open(&media, 1, 0));
    decoder.open_packets(&mut Some(packet_link().unwrap().0), 1, 0).expect("open");
    expect_message(&mut decoder, Kind::PoolInit);
    refused(decoder.open_packets(&mut Some(packet_link().unwrap().0), 2, 0));
    assert!(decoder.is_running());
    decoder.stop();
    assert!(!is_running(decoder.pid()));
    assert_eq!(decoder.next_event(Duration::ZERO), None);
}

#[test]
fn la_mort_du_faucheur_seul_tue_les_fils_sans_leur_cooperation() {
    let launcher = launcher();
    let mut child = supervise_on(&launcher, ChildRole::Decode, "ferme-sa-sortie", Timeouts::default());
    expect_message(&mut child, Kind::Hello);
    // SAFETY : faucheur de ce test, pas encore récolté.
    unsafe { libc::kill(launcher.reaper_pid(), libc::SIGKILL) };
    // Rien n'est demandé au principal : la surveillance agit seule.
    expect_gone(&child);
    assert_eq!(expect_failure(&mut child), Failure::Lost);
    let spec = ChildSpec { exe: fake_child(), args: Vec::new(), role: ChildRole::Decode };
    assert_eq!(launcher.supervise(&spec, Timeouts::default()).unwrap_err(), SpawnError::ReaperLost);
}

#[test]
fn la_mort_du_faucheur_avant_le_hello_n_accuse_pas_la_version_du_fils() {
    let launcher = launcher();
    let mut child = supervise_on(&launcher, ChildRole::Decode, "sans-hello", Timeouts::default());
    // SAFETY : faucheur de ce test, pas encore récolté.
    unsafe { libc::kill(launcher.reaper_pid(), libc::SIGKILL) };
    assert_eq!(expect_failure(&mut child), Failure::Lost);
}

#[test]
fn un_fils_dont_le_lancement_n_a_pas_ete_annonce_est_tue_avec_le_faucheur() {
    let launcher = launcher();
    let child = supervise_on(&launcher, ChildRole::Decode, "ferme-sa-sortie", Timeouts::default());
    launcher.forget_children_for_test();
    // SAFETY : faucheur de ce test, pas encore récolté.
    unsafe { libc::kill(launcher.reaper_pid(), libc::SIGKILL) };
    let spec = ChildSpec { exe: fake_child(), args: Vec::new(), role: ChildRole::Decode };
    assert_eq!(launcher.supervise(&spec, Timeouts::default()).unwrap_err(), SpawnError::ReaperLost);
    expect_gone(&child);
}

#[test]
fn la_mort_du_faucheur_se_voit_tout_de_suite_meme_si_son_canal_a_fui() {
    let (launcher, _leaked) = Launcher::start_with_leaked_control(reaper_exe()).expect("faucheur");
    // SAFETY : faucheur de ce test, pas encore récolté.
    unsafe { libc::kill(launcher.reaper_pid(), libc::SIGKILL) };
    let start = Instant::now();
    let spec = ChildSpec { exe: fake_child(), args: Vec::new(), role: ChildRole::Decode };
    assert_eq!(launcher.supervise(&spec, Timeouts::default()).unwrap_err(), SpawnError::ReaperLost);
    assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
}

#[test]
fn un_faucheur_occupe_ne_retarde_pas_l_arret_d_un_fils() {
    let launcher = launcher();
    let mut child = supervise_on(&launcher, ChildRole::Decode, "ferme-sa-sortie", Timeouts::default());
    expect_message(&mut child, Kind::Hello);
    let start = Instant::now();
    let pid = child.pid();
    launcher.while_busy_for_test(|| drop(child));
    assert!(!is_running(pid));
    assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());

    // SAFETY : sonde sans effet ; elle réussit encore sur un zombie.
    let is_reaped = || unsafe { libc::kill(pid, 0) } == -1;
    assert!(!is_reaped(), "le faucheur occupé n'a pas pu le récolter");
    let _next = supervise_on(&launcher, ChildRole::Decode, "attend", Timeouts::default());
    assert!(is_reaped(), "récolté au lancement suivant");
}

#[test]
fn un_appelant_en_retard_ne_fait_pas_tuer_un_fils_a_l_heure() {
    let launcher = launcher();
    let mut on_time = supervise_on(&launcher, ChildRole::Decode, "attend", short());
    std::thread::sleep(short().handshake * 2);
    expect_message(&mut on_time, Kind::Hello);

    let no_delay = Timeouts { handshake: Duration::ZERO, ..Timeouts::default() };
    let mut late = supervise_on(&launcher, ChildRole::Decode, "attend", no_delay);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(expect_failure(&mut late), Failure::HandshakeTimeout, "réponse arrivée après l'échéance");
}

#[test]
fn la_fin_d_un_fils_est_connue_meme_si_le_principal_herite_d_un_sigchld_ignore() {
    let output = std::process::Command::new(fake_child())
        .args(["principal-sans-sigchld", env!("CARGO_BIN_EXE_utsushi-reaper")])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "Some(0) true");
}

#[test]
fn la_mort_d_un_fils_se_voit_meme_si_son_tube_reste_ouvert_ailleurs() {
    let launcher = launcher();
    let args = [role_name(ChildRole::Decode), "aucune", "session-attend"].map(String::from).into();
    let spec = ChildSpec { exe: fake_child(), args, role: ChildRole::Decode };
    let (mut child, _leaked) = launcher.supervise_with_leaked_output(&spec, Timeouts::default()).expect("lancement");
    expect_message(&mut child, Kind::Hello);
    // SAFETY : fils de ce test, encore en vie.
    unsafe { libc::kill(child.pid(), libc::SIGKILL) };
    assert_eq!(expect_failure(&mut child), Failure::Exited(128 + libc::SIGKILL.cast_unsigned()));
}

#[test]
fn un_faucheur_fige_n_empeche_pas_d_arreter_un_fils() {
    let launcher = launcher();
    let mut child = supervise_on(&launcher, ChildRole::Decode, "ferme-sa-sortie", Timeouts::default());
    let mut other = supervise_on(&launcher, ChildRole::Audio, "attend", Timeouts::default());
    expect_message(&mut child, Kind::Hello);
    expect_message(&mut other, Kind::Hello);
    // SAFETY : faucheur de ce test, pas encore récolté.
    unsafe { libc::kill(launcher.reaper_pid(), libc::SIGSTOP) };
    child.stop();
    assert!(!is_running(child.pid()));
    // Tué dans la foulée, sans que l'arrêt du premier attende sa fin.
    expect_gone(&other);
}
