//! Sous-lot 2.2, instance unique : C50 à C56 et D13 sur le vrai tube nommé, sans fenêtre ni GPU.
//!
//! Chaque test a son propre nom de tube (`Utsushi.test.<pid>.<étiquette>`) : jamais le tube du lecteur de l'utilisateur.
//! Le « second processus » est un second client dans ce processus (même code que `utsushi.exe`) ; le test avec deux
//! vrais processus et deux vraies fenêtres est dans `instance_unique_e2e.rs` (`#[ignore]`, GPU).
//! Non testable ici : un client d'un autre **compte** (voir « Non vérifié » de `docs/LOT-2.md`) ; la liste de contrôle
//! d'accès est relue sur le tube réel (`access_list`) et le niveau d'intégrité est éprouvé avec un jeton bridé.
#![cfg(windows)]
#![allow(unsafe_code)]

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use utsushi_app::single::client::Deadlines;
use utsushi_app::single::wire::{ACCEPTED, FLAG_FULLSCREEN, HEADER_LEN, MAGIC, MAX_MESSAGE, REFUSED, VERSION};
use utsushi_app::single::{Acquired, Channel, CreateError, Listener, Notice, Outcome, PipeName, Server, Sid};
use utsushi_ui::cmdline::Command;

/// `SE_GROUP_INTEGRITY` : attribut du SID d'une étiquette d'intégrité (absent de la crate `windows`).
const SE_GROUP_INTEGRITY: u32 = 0x20;

type Received = Arc<Mutex<Vec<Command>>>;

fn pipe_path(tag: &str) -> String {
    format!(r"\\.\pipe\Utsushi.test.{}.{tag}", std::process::id())
}

fn channel(tag: &str) -> Channel {
    Channel::with_name(&pipe_path(tag), Sid::current().expect("compte courant")).expect("nom de tube valide")
}

fn open_command(path: &str, fullscreen: bool) -> Command {
    Command { open: Some(PathBuf::from(path)), fullscreen, new_window: false }
}

/// Sert le canal ; chaque commande reçue est gardée, et acceptée.
fn serve(listener: Listener) -> (Server, Received) {
    let received: Received = Arc::default();
    let sink = received.clone();
    let server = listener
        .serve(move |command| {
            sink.lock().unwrap().push(command);
            true
        })
        .expect("fil du serveur");
    (server, received)
}

/// Une instance qui tourne : le premier lancement crée le tube.
fn running_instance(tag: &str) -> (Channel, Server, Received) {
    let channel = channel(tag);
    let Acquired::Primary(listener) = channel.acquire(&Command::default()) else {
        panic!("le premier lancement devait devenir l'instance")
    };
    let (server, received) = serve(listener);
    (channel, server, received)
}

/// Se connecte comme le fait le vrai client : si le tube est occupé (une connexion précédente se termine), on patiente.
fn raw_client(tag: &str) -> std::fs::File {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match OpenOptions::new().read(true).write(true).open(pipe_path(tag)) {
            Ok(file) => return file,
            Err(error) if error.raw_os_error() == Some(231) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("connexion au tube : {error}"),
        }
    }
}

/// Envoie `bytes` tels quels et rend l'octet de réponse, s'il y en a un.
fn send_raw(tag: &str, bytes: &[u8]) -> Option<u8> {
    let mut client = raw_client(tag);
    let _ = client.write_all(bytes);
    let mut ack = [0u8; 1];
    match client.read(&mut ack) {
        Ok(1) => Some(ack[0]),
        _ => None,
    }
}

fn valid_message(path: &str) -> Vec<u8> {
    let units: Vec<u16> = path.encode_utf16().collect();
    let mut bytes = MAGIC.to_vec();
    bytes.extend([VERSION, 0]);
    bytes.extend(u32::try_from(units.len()).unwrap().to_le_bytes());
    bytes.extend(units.iter().flat_map(|u| u.to_le_bytes()));
    bytes
}

// --- C50 ------------------------------------------------------------------------------------------------------------

#[test]
fn given_a_running_instance_when_a_second_launch_has_a_file_then_the_instance_receives_it_and_the_launch_ends_in_2_s() {
    let (channel, _server, received) = running_instance("c50");
    let started = Instant::now();
    let outcome = channel.acquire(&open_command(r"C:\ZZ-TEST\ZZ-TEST-b.mp4", true));
    assert!(matches!(outcome, Acquired::Joined), "second lancement : l'instance doit prendre la commande");
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    assert_eq!(*received.lock().unwrap(), [open_command(r"C:\ZZ-TEST\ZZ-TEST-b.mp4", true)]);
}

#[test]
fn given_a_relative_path_when_forwarded_then_the_instance_receives_it_made_absolute() {
    let (channel, _server, received) = running_instance("c50-relatif");
    assert!(matches!(channel.acquire(&open_command("ZZ-TEST-b.mp4", false)), Acquired::Joined));
    let expected = std::path::absolute("ZZ-TEST-b.mp4").unwrap();
    assert_eq!(received.lock().unwrap()[0].open, Some(expected));
}

#[test]
fn given_a_second_launch_without_file_when_forwarded_then_the_instance_receives_an_empty_command() {
    let (channel, _server, received) = running_instance("c50-vide");
    assert!(matches!(channel.acquire(&Command::default()), Acquired::Joined));
    assert_eq!(*received.lock().unwrap(), [Command::default()]);
}

#[test]
fn given_several_launches_in_a_row_when_forwarded_then_each_one_is_received_in_order() {
    let (channel, _server, received) = running_instance("c50-suite");
    for name in ["a", "b", "c"] {
        let command = open_command(&format!(r"C:\ZZ-TEST\{name}.mp4"), false);
        assert!(matches!(channel.acquire(&command), Acquired::Joined), "{name}");
    }
    let paths: Vec<_> = received.lock().unwrap().iter().map(|c| c.open.clone().unwrap()).collect();
    assert_eq!(paths, [r"C:\ZZ-TEST\a.mp4", r"C:\ZZ-TEST\b.mp4", r"C:\ZZ-TEST\c.mp4"].map(PathBuf::from));
}

#[test]
fn given_no_instance_when_launched_then_it_becomes_the_instance_and_the_name_is_then_taken() {
    let channel = channel("c50-premier");
    let Acquired::Primary(listener) = channel.acquire(&open_command(r"C:\ZZ-TEST\a.mp4", false)) else {
        panic!("sans instance, le lancement devient l'instance")
    };
    assert!(matches!(channel.create_listener(), Err(CreateError::Taken)), "le nom est réservé");
    drop(listener);
    assert!(matches!(channel.forward(&Command::default()), Outcome::NoInstance), "tube libéré à la fin de l'instance");
}

// --- C51 ------------------------------------------------------------------------------------------------------------

#[test]
fn given_new_window_when_launched_then_an_independent_instance_starts_and_the_channel_is_not_used() {
    let (channel, _server, received) = running_instance("c51");
    let command = Command { open: Some(PathBuf::from(r"C:\ZZ-TEST\b.mp4")), fullscreen: false, new_window: true };
    assert!(matches!(channel.acquire(&command), Acquired::Alone(None)));
    assert!(received.lock().unwrap().is_empty(), "rien n'a été envoyé à l'instance");

    // Sans instance : `--new-window` ne crée pas non plus le tube (le prochain lancement ne le rejoindrait pas).
    let free = self::channel("c51-seul");
    assert!(matches!(free.acquire(&command), Acquired::Alone(None)));
    assert_eq!(free.forward(&Command::default()), Outcome::NoInstance);
}

// --- C52 (droits) ---------------------------------------------------------------------------------------------------

#[test]
fn given_the_pipe_when_its_access_list_is_read_back_then_only_the_current_account_is_allowed_and_the_label_forbids_lower_writers()
 {
    let channel = channel("c52-acl");
    let listener = channel.create_listener().expect("tube");
    let sddl = listener.access_list().expect("liste de contrôle d'accès");
    let own = Sid::current().unwrap();
    assert!(sddl.starts_with("D:P"), "DACL protégée (pas d'héritage) : {sddl}");
    assert_eq!(sddl.matches("(A;").count(), 1, "une seule entrée d'autorisation : {sddl}");
    assert!(!sddl.contains("(D;") && !sddl.contains("WD") && !sddl.contains("AU") && !sddl.contains("BU"), "{sddl}");
    // Windows écrit parfois un alias à la place du SID (`LA` pour l'administrateur local d'un poste d'intégration continue).
    let trustee = sddl[sddl.find("(A;").unwrap()..].split(')').next().unwrap().rsplit(';').next().unwrap();
    assert_eq!(Sid::parse(trustee).ok(), Some(own), "l'entrée vise le compte courant : {sddl}");
    // Windows relit les deux drapeaux dans son ordre (`NWNR`) : on vérifie l'étiquette et ses deux drapeaux.
    let label = sddl[sddl.find("(ML;").expect("étiquette d'intégrité")..].split(')').next().unwrap();
    assert!(
        label.ends_with(";;;ME") && label.contains("NW") && label.contains("NR"),
        "niveau d'intégrité moyen, ni lecture ni écriture depuis un niveau inférieur : {sddl}"
    );
}

#[test]
fn given_a_client_of_lower_integrity_when_it_connects_then_the_system_refuses_and_the_instance_stays_alive() {
    let (channel, _server, received) = running_instance("c52-bas");
    let refusal = std::thread::spawn({
        let path = pipe_path("c52-bas");
        move || open_at_low_integrity(&path, true)
    })
    .join()
    .unwrap();
    assert_eq!(refusal, Err(5), "ERROR_ACCESS_DENIED attendu pour un processus bridé : {refusal:?}");
    assert!(received.lock().unwrap().is_empty(), "rien n'a été lu");
    assert!(
        matches!(channel.acquire(&open_command(r"C:\ZZ-TEST\ok.mp4", false)), Acquired::Joined),
        "instance vivante"
    );
}

#[test]
fn given_a_client_of_lower_integrity_when_it_opens_the_pipe_read_only_then_it_is_refused_too_and_cannot_hold_the_instance()
 {
    // Un accès en lecture seule ne doit pas non plus passer : il occuperait l'unique instance du tube (déni de service).
    let (channel, _server, _received) = running_instance("c52-lecture");
    let path = pipe_path("c52-lecture");
    let refusal = std::thread::spawn(move || open_at_low_integrity(&path, false)).join().unwrap();
    assert_eq!(refusal, Err(5), "ERROR_ACCESS_DENIED attendu, même en lecture seule : {refusal:?}");
    assert!(matches!(channel.acquire(&open_command(r"C:\ZZ-TEST\ok.mp4", false)), Acquired::Joined));
}

// --- Nom du tube : un type qui garantit la terminaison ---------------------------------------------------------------

#[test]
fn given_a_pipe_name_with_an_interior_nul_when_built_then_it_is_refused_so_win32_never_reads_past_the_end() {
    assert!(
        PipeName::new(&format!("{}\0b", r"\\.\pipe\Utsushi.test.a")).is_err(),
        "un zéro au milieu tronquerait le nom"
    );
    assert!(PipeName::new("").is_err(), "un nom vide n'est pas un nom de tube");
    let name = PipeName::new(r"\\.\pipe\Utsushi.test.ok").expect("nom valide");
    assert_eq!(name.as_wide_with_nul().last(), Some(&0), "le zéro final est ajouté par le type, jamais par l'appelant");
    assert_eq!(name.as_wide_with_nul().iter().filter(|&&unit| unit == 0).count(), 1);
}

#[test]
fn given_a_normal_client_of_the_same_account_when_it_connects_then_the_system_allows_it() {
    // Garde-fou du test précédent : le refus ci-dessus vient bien du niveau d'intégrité, pas d'un tube injoignable.
    let (_channel, _server, _received) = running_instance("c52-normal");
    assert!(OpenOptions::new().read(true).write(true).open(pipe_path("c52-normal")).is_ok());
}

/// Ouvre le tube avec un jeton du même compte mais de niveau d'intégrité Bas (comme un processus bridé).
fn open_at_low_integrity(path: &str, write: bool) -> Result<(), i32> {
    use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::ConvertStringSidToSidW;
    use windows::Win32::Security::{
        DuplicateTokenEx, GetLengthSid, SID_AND_ATTRIBUTES, SecurityImpersonation, SetTokenInformation,
        TOKEN_ADJUST_DEFAULT, TOKEN_ALL_ACCESS, TOKEN_DUPLICATE, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
        TokenImpersonation, TokenIntegrityLevel,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken, SetThreadToken};
    use windows::core::w;

    // SAFETY : jetons et SID locaux à ce fil de test ; tout est libéré ou rendu avant la sortie.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ADJUST_DEFAULT, &mut token)
            .expect("jeton du processus");
        let mut low = HANDLE::default();
        DuplicateTokenEx(token, TOKEN_ALL_ACCESS, None, SecurityImpersonation, TokenImpersonation, &mut low)
            .expect("copie du jeton");
        let mut sid = windows::Win32::Security::PSID::default();
        ConvertStringSidToSidW(w!("S-1-16-4096"), &mut sid).expect("SID du niveau Bas");
        let label = TOKEN_MANDATORY_LABEL { Label: SID_AND_ATTRIBUTES { Sid: sid, Attributes: SE_GROUP_INTEGRITY } };
        let size = u32::try_from(size_of::<TOKEN_MANDATORY_LABEL>()).unwrap() + GetLengthSid(sid);
        SetTokenInformation(low, TokenIntegrityLevel, std::ptr::from_ref(&label).cast(), size).expect("niveau Bas");
        SetThreadToken(None, Some(low)).expect("jeton du fil");
        let opened = OpenOptions::new().read(true).write(write).open(path);
        let _ = windows::Win32::Security::RevertToSelf();
        let _ = LocalFree(Some(HLOCAL(sid.0)));
        let _ = windows::Win32::Foundation::CloseHandle(low);
        let _ = windows::Win32::Foundation::CloseHandle(token);
        opened.map(|_| ()).map_err(|e| e.raw_os_error().unwrap_or(-1))
    }
}

// --- C53 (erreurs) --------------------------------------------------------------------------------------------------

#[test]
fn given_malformed_or_oversized_messages_when_received_then_each_is_refused_and_the_instance_stays_alive() {
    let (channel, _server, received) = running_instance("c53");
    let mut wrong_magic = valid_message(r"C:\ZZ-TEST\b.mp4");
    wrong_magic[0] = b'X';
    let mut wrong_version = valid_message(r"C:\ZZ-TEST\b.mp4");
    wrong_version[4] = VERSION + 1;
    let mut new_window_bit = valid_message(r"C:\ZZ-TEST\b.mp4");
    new_window_bit[5] = 0b10;
    let mut trailing = valid_message(r"C:\ZZ-TEST\b.mp4");
    trailing.push(0);
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("vide", Vec::new()),
        ("en-tête tronqué", valid_message(r"C:\ZZ-TEST\b.mp4")[..HEADER_LEN - 1].to_vec()),
        ("mauvaise signature", wrong_magic),
        ("mauvaise version", wrong_version),
        ("bit de nouvelle fenêtre", new_window_bit),
        ("corps tronqué", valid_message(r"C:\ZZ-TEST\b.mp4")[..HEADER_LEN + 5].to_vec()),
        ("octet en trop", trailing),
        ("chemin relatif", valid_message("b.mp4")),
        ("unité nulle", valid_message("C:\\ZZ-TEST\\b\u{0}.mp4")),
        ("juste au-delà de la borne", vec![b'U'; MAX_MESSAGE + 2]),
        ("longueur annoncée énorme", {
            let mut bytes = MAGIC.to_vec();
            bytes.extend([VERSION, 0]);
            bytes.extend(u32::MAX.to_le_bytes());
            bytes.extend([0, 0]);
            bytes
        }),
        ("un mégaoctet", vec![0u8; 1 << 20]),
    ];
    for (name, bytes) in cases {
        let started = Instant::now();
        let reply = send_raw("c53", &bytes);
        assert!(matches!(reply, Some(REFUSED) | None), "{name} : réponse {reply:?}");
        assert!(started.elapsed() < Duration::from_secs(2), "{name} : {:?}", started.elapsed());
        assert!(received.lock().unwrap().is_empty(), "{name} : la commande ne devait pas arriver");
        assert!(
            matches!(channel.acquire(&open_command(r"C:\ZZ-TEST\apres.mp4", false)), Acquired::Joined),
            "{name} : l'instance doit rester vivante"
        );
        received.lock().unwrap().clear();
    }
}

#[test]
fn given_a_valid_raw_message_when_received_then_it_is_accepted_with_a_single_byte_reply() {
    let (_channel, _server, received) = running_instance("c53-valide");
    let mut message = valid_message(r"C:\ZZ-TEST\b.mp4");
    message[5] = FLAG_FULLSCREEN;
    assert_eq!(send_raw("c53-valide", &message), Some(ACCEPTED));
    assert_eq!(*received.lock().unwrap(), [open_command(r"C:\ZZ-TEST\b.mp4", true)]);
}

#[test]
fn given_a_client_that_connects_and_sends_nothing_when_a_real_launch_follows_then_the_slow_one_is_dropped_and_the_launch_joins()
 {
    let (channel, _server, received) = running_instance("c53-lent");
    let silent = raw_client("c53-lent");
    let started = Instant::now();
    assert!(matches!(channel.acquire(&open_command(r"C:\ZZ-TEST\b.mp4", false)), Acquired::Joined));
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    assert_eq!(received.lock().unwrap().len(), 1);
    drop(silent);
}

#[test]
fn given_a_client_that_hangs_up_at_once_when_it_connects_then_the_instance_stays_alive() {
    let (channel, _server, _received) = running_instance("c53-raccroche");
    for _ in 0..5 {
        drop(raw_client("c53-raccroche"));
    }
    assert!(matches!(channel.acquire(&Command::default()), Acquired::Joined));
}

// --- C54 (instance bloquée) -----------------------------------------------------------------------------------------

/// Garde de sécurité courte pour les tests : la vraie dure 30 s (`client::DECISION_DEADLINE`).
fn short_guard() -> Deadlines {
    Deadlines { send: Duration::from_secs(2), decision: Duration::from_millis(1500) }
}

#[test]
fn given_the_default_deadlines_then_the_send_is_bounded_by_2_s_and_the_safety_guard_is_long() {
    let defaults = Deadlines::default();
    assert_eq!(defaults.send, Duration::from_secs(2));
    assert_eq!(defaults.decision, Duration::from_secs(30));
}

#[test]
fn given_an_instance_that_never_answers_when_a_second_launch_happens_then_it_opens_nothing_when_the_safety_guard_runs_out()
 {
    // Le tube existe et accepte, mais personne ne le sert : processus serveur figé. Ni 2 s ni aucun délai ordinaire
    // n'autorise à ouvrir : seule la garde de sécurité (raccourcie ici) le fait. Limite connue, voir `client.rs`.
    let channel = channel("c54");
    let _frozen = channel.create_listener().expect("tube");
    let started = Instant::now();
    let outcome = channel.forward_within(&open_command(r"C:\ZZ-TEST.mp4", false), short_guard());
    let took = started.elapsed();
    assert_eq!(outcome, Outcome::NoAnswer, "aucune décision : il n'ouvre rien");
    assert!(took >= Duration::from_millis(1400) && took < Duration::from_secs(4), "{took:?}");
}

#[test]
fn given_an_instance_whose_handler_hangs_when_a_second_launch_happens_then_it_opens_nothing_when_the_safety_guard_runs_out()
 {
    let channel = channel("c54-gele");
    let Acquired::Primary(listener) = channel.acquire(&Command::default()) else { panic!("instance") };
    let _server = listener
        .serve(|_| {
            std::thread::sleep(Duration::from_secs(4));
            true
        })
        .unwrap();
    let started = Instant::now();
    let outcome = channel.forward_within(&open_command(r"C:\ZZ-TEST.mp4", false), short_guard());
    assert_eq!(outcome, Outcome::NoAnswer, "le serveur n'a rien décidé : garde de sécurité, rien ne s'ouvre");
    assert!(started.elapsed() < Duration::from_millis(3500), "{:?}", started.elapsed());
}

// --- Une seule ouverture, quels que soient les délais (revue T2 : interface lente) ----------------------------------

/// Une instance dont le fil d'interface (simulé) prend la commande à `take_after`, puis met `open_for` à l'exécuter.
/// Rend le compteur des ouvertures terminées. Même assemblage que `app.rs` : `hand_over` dans le gestionnaire du tube.
fn instance_with_slow_interface(
    tag: &str,
    take_after: Duration,
    open_for: Duration,
) -> (Channel, Server, Arc<std::sync::atomic::AtomicU32>) {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    let channel = channel(tag);
    let Acquired::Primary(listener) = channel.acquire(&Command::default()) else { panic!("instance") };
    let opened = Arc::new(AtomicU32::new(0));
    let counter = opened.clone();
    let closing = Arc::new(AtomicBool::new(false));
    let server = listener
        .serve(move |_command| {
            let counter = counter.clone();
            utsushi_app::single::handoff::hand_over(Duration::from_millis(1200), &closing, |taker| {
                std::thread::spawn(move || {
                    std::thread::sleep(take_after);
                    if taker.take() {
                        std::thread::sleep(open_for);
                        counter.fetch_add(1, Ordering::SeqCst);
                    }
                });
                true
            })
        })
        .unwrap();
    (channel, server, opened)
}

#[test]
fn given_an_interface_that_takes_the_command_then_opens_for_longer_than_every_delay_when_a_second_launch_happens_then_it_joins_and_the_file_opens_exactly_once()
 {
    use std::sync::atomic::Ordering;
    // Prise à 1,1 s (juste avant l'abandon du serveur), ouverture de 3 s (plus que les 0,6 s de grâce et que les 2 s du
    // client) : l'ancienne conception refusait la commande et le second lancement ouvrait le fichier une seconde fois.
    let (channel, _server, opened) =
        instance_with_slow_interface("une-fois-lent", Duration::from_millis(1100), Duration::from_secs(3));
    let started = Instant::now();
    let outcome = channel.acquire(&open_command(r"C:\ZZ-TEST.mp4", false));
    assert!(matches!(outcome, Acquired::Joined), "commande prise : le second lancement s'efface");
    assert!(started.elapsed() < Duration::from_millis(1700), "{:?}", started.elapsed());
    assert_eq!(opened.load(Ordering::SeqCst), 0, "l'ouverture est encore en cours");
    std::thread::sleep(Duration::from_millis(3200));
    assert_eq!(opened.load(Ordering::SeqCst), 1, "le fichier s'ouvre une fois, dans l'instance");
}

#[test]
fn given_an_interface_that_never_takes_the_command_when_a_second_launch_happens_then_it_starts_alone_and_the_instance_never_opens_it()
 {
    use std::sync::atomic::Ordering;
    let (channel, _server, opened) =
        instance_with_slow_interface("une-fois-tardif", Duration::from_millis(1800), Duration::ZERO);
    let outcome = channel.acquire(&open_command(r"C:\ZZ-TEST.mp4", false));
    assert!(matches!(outcome, Acquired::Alone(Some(Notice::NotJoined))), "abandonnée : le second lancement ouvre seul");
    std::thread::sleep(Duration::from_millis(1000));
    assert_eq!(opened.load(Ordering::SeqCst), 0, "et l'instance ne l'ouvre pas après coup");
}

#[test]
fn given_a_server_that_accepts_then_closes_before_opening_when_a_second_launch_happens_then_it_joins_and_nothing_opens_twice()
 {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    let channel = channel("accepte-puis-ferme");
    let Acquired::Primary(listener) = channel.acquire(&Command::default()) else { panic!("instance") };
    let opened = Arc::new(AtomicU32::new(0));
    let closing = Arc::new(AtomicBool::new(false));
    let flag = closing.clone();
    let _server = listener
        .serve(move |_command| {
            let flag = flag.clone();
            utsushi_app::single::handoff::hand_over(Duration::from_millis(1200), &closing, |taker| {
                // L'interface prend la commande, puis la fenêtre se ferme avant que l'ouverture n'ait lieu.
                assert!(taker.take());
                flag.store(true, Ordering::SeqCst);
                true
            })
        })
        .unwrap();
    let outcome = channel.acquire(&open_command(r"C:\ZZ-TEST.mp4", false));
    assert!(matches!(outcome, Acquired::Joined), "commande acceptée : le second lancement ne rouvre pas le fichier");
    assert_eq!(opened.load(Ordering::SeqCst), 0, "au pire aucune ouverture, jamais deux");
}

// --- Seul le serveur décide (revue T2 : réponse tardive) ------------------------------------------------------------

/// Une instance (simulée comme dans `app.rs`) dont l'interface prend la commande à `take_after` et dont le **fil du
/// serveur** n'écrit sa réponse qu'après `decision_delay`. Rend le compteur des ouvertures faites par l'instance.
#[cfg(debug_assertions)]
fn instance_with_late_decision(
    tag: &str,
    take_after: Duration,
    decision_delay: Duration,
) -> (Channel, Server, Arc<std::sync::atomic::AtomicU32>) {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    let channel = channel(tag);
    let Acquired::Primary(listener) = channel.acquire(&Command::default()) else { panic!("instance") };
    let opened = Arc::new(AtomicU32::new(0));
    let counter = opened.clone();
    let closing = Arc::new(AtomicBool::new(false));
    let server = listener
        .serve_with_decision_delay(
            move |_command| {
                let counter = counter.clone();
                utsushi_app::single::handoff::hand_over(Duration::from_millis(1200), &closing, |taker| {
                    std::thread::spawn(move || {
                        std::thread::sleep(take_after);
                        if taker.take() {
                            counter.fetch_add(1, Ordering::SeqCst);
                        }
                    });
                    true
                })
            },
            decision_delay,
        )
        .unwrap();
    (channel, server, opened)
}

#[test]
#[cfg(debug_assertions)]
fn given_a_taken_command_whose_answer_arrives_after_2_s_when_a_second_launch_happens_then_it_waits_and_the_file_opens_once()
 {
    use std::sync::atomic::Ordering;
    // Prise aussitôt (l'instance ouvre déjà le fichier), mais le fil du serveur n'écrit « pris » qu'à 2,5 s : plus que les
    // 2 s d'autrefois. Le second lancement ne décide pas sur un délai : il attend la décision et ne rouvre rien.
    let (channel, _server, opened) =
        instance_with_late_decision("decision-tardive-prise", Duration::ZERO, Duration::from_millis(2500));
    let started = Instant::now();
    let outcome = channel.acquire(&open_command(r"C:\ZZ-TEST.mp4", false));
    assert!(matches!(outcome, Acquired::Joined), "commande prise : le second lancement s'efface, même tard");
    assert!(started.elapsed() >= Duration::from_millis(2400), "il a attendu la décision : {:?}", started.elapsed());
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    assert_eq!(opened.load(Ordering::SeqCst), 1, "le fichier s'ouvre une seule fois, dans l'instance");
}

#[test]
#[cfg(debug_assertions)]
fn given_an_abandoned_command_whose_answer_arrives_after_2_s_when_a_second_launch_happens_then_it_opens_alone_only_on_the_decision()
 {
    use std::sync::atomic::Ordering;
    // Non prise dans les 1,2 s : abandonnée (une prise tardive, à 1,8 s, est refusée). Le serveur le dit à 2,5 s : c'est
    // cette décision, et non un délai, qui autorise le second lancement à ouvrir seul. L'instance, elle, n'ouvre jamais.
    let (channel, _server, opened) = instance_with_late_decision(
        "decision-tardive-abandon",
        Duration::from_millis(1800),
        Duration::from_millis(2500),
    );
    let started = Instant::now();
    let outcome = channel.acquire(&open_command(r"C:\ZZ-TEST.mp4", false));
    assert!(matches!(outcome, Acquired::Alone(Some(Notice::NotJoined))), "abandonnée : le second lancement ouvre seul");
    assert!(started.elapsed() >= Duration::from_millis(2400), "il a attendu la décision : {:?}", started.elapsed());
    assert_eq!(opened.load(Ordering::SeqCst), 0, "le serveur n'ouvre jamais une commande abandonnée");
}

#[test]
fn given_a_server_that_dies_before_deciding_when_a_second_launch_happens_then_it_opens_nothing_and_says_so_at_once() {
    // Le tube existe et la commande est écrite, mais personne ne répond : le serveur meurt (le tube est fermé). Le
    // second lancement ne doit pas attendre la garde de sécurité : un tube rompu est une réponse.
    let channel = channel("tube-rompu");
    let listener = channel.create_listener().expect("tube");
    let killer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        drop(listener);
    });
    let started = Instant::now();
    let outcome = channel.forward(&open_command(r"C:\ZZ-TEST.mp4", false));
    killer.join().unwrap();
    assert_eq!(outcome, Outcome::NoAnswer, "tube rompu avant toute décision : le serveur a pu ouvrir, on n'ouvre rien");
    assert!(started.elapsed() < Duration::from_millis(1800), "{:?}", started.elapsed());
}

#[test]
#[cfg(debug_assertions)]
fn given_a_client_that_hung_up_before_the_command_is_taken_when_the_server_resumes_then_nothing_is_taken() {
    use std::sync::atomic::{AtomicU32, Ordering};
    // Le second lancement a écrit sa commande puis raccroché (garde de sécurité écoulée : il ouvre le fichier seul). Un
    // serveur figé entre la lecture et la prise qui reprend ensuite (simulé par une pause de 1 s) ne doit rien prendre,
    // sinon le fichier s'ouvre deux fois.
    let channel = channel("client-raccroche");
    let listener = channel.create_listener().expect("tube");
    let handled = Arc::new(AtomicU32::new(0));
    let counter = handled.clone();
    let _server = listener
        .serve_with_pause_before_take(
            move |_command| {
                counter.fetch_add(1, Ordering::SeqCst);
                true
            },
            Duration::from_secs(1),
        )
        .unwrap();
    {
        let mut client = raw_client("client-raccroche");
        client.write_all(&valid_message(r"C:\ZZ-TEST\b.mp4")).expect("envoi");
        std::thread::sleep(Duration::from_millis(200));
    }
    std::thread::sleep(Duration::from_millis(1400));
    assert_eq!(handled.load(Ordering::SeqCst), 0, "client parti : la commande n'est pas prise");
}

#[test]
#[cfg(debug_assertions)]
fn given_a_client_that_waits_when_the_server_resumes_after_a_pause_then_the_command_is_taken() {
    use std::sync::atomic::{AtomicU32, Ordering};
    // Contrôle : la vérification ne refuse que le client parti, jamais un client qui attend sa décision.
    let channel = channel("client-attend");
    let listener = channel.create_listener().expect("tube");
    let handled = Arc::new(AtomicU32::new(0));
    let counter = handled.clone();
    let _server = listener
        .serve_with_pause_before_take(
            move |_command| {
                counter.fetch_add(1, Ordering::SeqCst);
                true
            },
            Duration::from_millis(600),
        )
        .unwrap();
    let outcome = channel.forward(&open_command(r"C:\ZZ-TEST\c.mp4", false));
    assert_eq!(outcome, Outcome::Forwarded);
    assert_eq!(handled.load(Ordering::SeqCst), 1);
}

// --- La suite (ouvrir) ne s'exécute qu'après l'écriture réussie de « prise » (revue T2 de Sol) ------------------------

/// Une instance dont l'interface (simulée) prend la commande aussitôt, dont le fil du serveur écrit sa réponse après
/// `decision_delay`, et dont la **suite** (ouvrir le fichier) incrémente un compteur.
#[cfg(debug_assertions)]
fn instance_that_opens_after_reply(
    tag: &str,
    decision_delay: Duration,
) -> (Channel, Server, Arc<std::sync::atomic::AtomicU32>) {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    let channel = channel(tag);
    let Acquired::Primary(listener) = channel.acquire(&Command::default()) else { panic!("instance") };
    let opened = Arc::new(AtomicU32::new(0));
    let counter = opened.clone();
    let closing = Arc::new(AtomicBool::new(false));
    let server = listener
        .serve_commit_with_decision_delay(
            move |_command| {
                let counter = counter.clone();
                utsushi_app::single::handoff::hand_over(Duration::from_millis(1200), &closing, |taker| {
                    std::thread::spawn(move || {
                        let _ = taker.take();
                    });
                    true
                })
                .then(|| {
                    Box::new(move || {
                        counter.fetch_add(1, Ordering::SeqCst);
                    }) as utsushi_app::single::Commit
                })
            },
            decision_delay,
        )
        .unwrap();
    (channel, server, opened)
}

#[test]
#[cfg(debug_assertions)]
fn given_a_server_that_freezes_before_writing_taken_when_the_guard_runs_out_then_nothing_opens_anywhere() {
    use std::sync::atomic::Ordering;
    // Revue T2 de Sol : l'interface avait ouvert le fichier à la prise, le serveur se figeait avant d'écrire « prise »,
    // et après la garde le second lancement ouvrait aussi. Désormais l'ouverture suit l'écriture réussie : le serveur
    // figé 2,5 s n'a rien ouvert, le second lancement (garde de 1 s) non plus, et à la reprise l'écriture échoue
    // (client parti) donc la commande est abandonnée.
    let (channel, _server, opened) = instance_that_opens_after_reply("serveur-fige", Duration::from_millis(2500));
    let guard = Deadlines { send: Duration::from_secs(2), decision: Duration::from_secs(1) };
    let outcome = channel.forward_within(&open_command(r"C:\ZZ-TEST.mp4", false), guard);
    assert_eq!(outcome, Outcome::NoAnswer, "garde écoulée : le second lancement n'ouvre rien");
    assert_eq!(opened.load(Ordering::SeqCst), 0, "le serveur figé n'a encore rien ouvert");
    std::thread::sleep(Duration::from_millis(2000));
    assert_eq!(opened.load(Ordering::SeqCst), 0, "à la reprise, la réponse n'arrive à personne : rien ne s'ouvre");
}

#[test]
#[cfg(debug_assertions)]
fn given_a_live_client_when_the_taken_reply_is_written_then_the_file_opens_exactly_once_afterwards() {
    use std::sync::atomic::Ordering;
    let (channel, _server, opened) = instance_that_opens_after_reply("ouvre-apres-reponse", Duration::from_millis(300));
    let outcome = channel.forward(&open_command(r"C:\ZZ-TEST.mp4", false));
    assert_eq!(outcome, Outcome::Forwarded);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(opened.load(Ordering::SeqCst), 1, "une seule ouverture, après la réponse");
}

// --- C55 (pré-création) ---------------------------------------------------------------------------------------------

#[test]
fn given_a_pipe_of_the_same_name_already_created_when_the_instance_starts_then_creation_fails_and_there_is_no_channel()
{
    let channel = channel("c55");
    let squatter = channel.create_listener().expect("pré-création par un autre processus");
    assert!(matches!(channel.create_listener(), Err(CreateError::Taken)), "FILE_FLAG_FIRST_PIPE_INSTANCE");
    drop(squatter);
    assert!(channel.create_listener().is_ok(), "le nom se libère quand le créateur disparaît");
}

#[test]
fn given_a_pipe_created_by_another_account_when_a_launch_happens_then_no_path_is_sent_and_it_starts_alone() {
    // Le tube est tenu par un processus de CE compte, mais le client croit être un autre compte : tout se passe comme si
    // le créateur du tube n'était pas lui (SID du processus serveur différent du sien).
    let squatter_channel = channel("c55-autre");
    let squatter = squatter_channel.create_listener().expect("tube");
    let (_server, received) = serve(squatter);
    let stranger = Channel::with_name(&pipe_path("c55-autre"), Sid::parse("S-1-5-18").unwrap()).unwrap();
    let outcome = stranger.acquire(&open_command(r"C:\ZZ-TEST\secret.mp4", true));
    assert!(matches!(outcome, Acquired::Alone(Some(Notice::PipeRefused))));
    assert!(received.lock().unwrap().is_empty(), "aucun chemin n'est envoyé à un tube dont on n'est pas le créateur");
    assert_eq!(stranger.forward(&Command::default()), Outcome::Untrusted);
}

// --- C55 : un vrai processus de niveau d'intégrité Bas précrée le tube ---------------------------------------------------

/// Variable qui transforme le test ci-dessous en « squatteur » : il crée le tube nommé et attend qu'on le tue.
const SQUAT_ENV: &str = "UTSUSHI_TEST_SQUAT_PIPE";

/// Corps du processus bridé : à l'exécution normale des tests, sans la variable, il ne fait rien.
#[test]
fn squatter_child_process() {
    use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
    use windows::Win32::System::Pipes::{CreateNamedPipeW, PIPE_TYPE_MESSAGE, PIPE_WAIT};
    use windows::core::PCWSTR;

    let Ok(name) = std::env::var(SQUAT_ENV) else { return };
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // SAFETY : nom terminé par un zéro ; le tube reste ouvert jusqu'à la mort du processus.
    let pipe = unsafe {
        CreateNamedPipeW(PCWSTR(wide.as_ptr()), PIPE_ACCESS_DUPLEX, PIPE_TYPE_MESSAGE | PIPE_WAIT, 1, 16, 16, 0, None)
    };
    assert_ne!(pipe, INVALID_HANDLE_VALUE, "le squatteur n'a pas pu créer le tube");
    std::thread::sleep(Duration::from_secs(60));
}

/// Lance ce même exécutable de test avec un jeton du même compte mais de niveau d'intégrité Bas.
fn spawn_at_low_integrity(pipe_name: &str) -> windows::Win32::System::Threading::PROCESS_INFORMATION {
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::ConvertStringSidToSidW;
    use windows::Win32::Security::{
        DuplicateTokenEx, GetLengthSid, SID_AND_ATTRIBUTES, SecurityImpersonation, SetTokenInformation,
        TOKEN_ALL_ACCESS, TOKEN_DUPLICATE, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel, TokenPrimary,
    };
    use windows::Win32::System::Threading::{
        CREATE_NO_WINDOW, CreateProcessAsUserW, GetCurrentProcess, OpenProcessToken, PROCESS_INFORMATION, STARTUPINFOW,
    };
    use windows::core::{PCWSTR, PWSTR, w};

    let exe = std::env::current_exe().expect("exécutable de test");
    let mut command: Vec<u16> =
        format!("\"{}\" --exact squatter_child_process --nocapture", exe.display()).encode_utf16().chain([0]).collect();
    let mut environment: Vec<u16> = Vec::new();
    for (key, value) in std::env::vars_os() {
        environment.extend(key.to_string_lossy().encode_utf16());
        environment.push(u16::from(b'='));
        environment.extend(value.to_string_lossy().encode_utf16());
        environment.push(0);
    }
    for unit in format!("{SQUAT_ENV}={pipe_name}").encode_utf16() {
        environment.push(unit);
    }
    environment.extend([0, 0]);
    // SAFETY : jetons, SID et blocs d'environnement locaux à ce test ; tout est libéré avant la sortie.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_DUPLICATE | TOKEN_QUERY, &mut token).expect("jeton du processus");
        let mut low = HANDLE::default();
        DuplicateTokenEx(token, TOKEN_ALL_ACCESS, None, SecurityImpersonation, TokenPrimary, &mut low)
            .expect("copie du jeton");
        let mut sid = windows::Win32::Security::PSID::default();
        ConvertStringSidToSidW(w!("S-1-16-4096"), &mut sid).expect("SID du niveau Bas");
        let label = TOKEN_MANDATORY_LABEL { Label: SID_AND_ATTRIBUTES { Sid: sid, Attributes: SE_GROUP_INTEGRITY } };
        let size = u32::try_from(size_of::<TOKEN_MANDATORY_LABEL>()).unwrap() + GetLengthSid(sid);
        SetTokenInformation(low, TokenIntegrityLevel, std::ptr::from_ref(&label).cast(), size).expect("niveau Bas");
        let startup = STARTUPINFOW { cb: u32::try_from(size_of::<STARTUPINFOW>()).unwrap(), ..Default::default() };
        let mut info = PROCESS_INFORMATION::default();
        let created = CreateProcessAsUserW(
            Some(low),
            PCWSTR::null(),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NO_WINDOW | windows::Win32::System::Threading::CREATE_UNICODE_ENVIRONMENT,
            Some(environment.as_ptr().cast()),
            PCWSTR::null(),
            &startup,
            &mut info,
        );
        let _ = LocalFree(Some(HLOCAL(sid.0)));
        let _ = CloseHandle(low);
        let _ = CloseHandle(token);
        created.expect("lancement du processus de niveau Bas");
        info
    }
}

#[test]
fn given_a_pipe_precreated_by_a_process_of_lower_integrity_when_a_launch_happens_then_no_path_is_sent() {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::TerminateProcess;

    let tag = "c55-bas";
    let child = spawn_at_low_integrity(&pipe_path(tag));
    let channel = channel(tag);
    // Le squatteur crée son tube au bout de quelques instants : on attend qu'un tube existe.
    let deadline = Instant::now() + Duration::from_secs(20);
    let outcome = loop {
        match channel.forward(&open_command(r"C:\ZZ-TEST\secret.mp4", true)) {
            Outcome::NoInstance if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            other => break other,
        }
    };
    // SAFETY : handles du processus fils lancé ci-dessus, fermés une seule fois.
    unsafe {
        let _ = TerminateProcess(child.hProcess, 1);
        let _ = CloseHandle(child.hProcess);
        let _ = CloseHandle(child.hThread);
    }
    assert_eq!(outcome, Outcome::Untrusted, "un tube tenu par un processus de niveau Bas ne reçoit aucun chemin");
}

// --- C56 et D13 -----------------------------------------------------------------------------------------------------

#[test]
fn given_a_path_that_does_not_exist_when_forwarded_then_the_instance_receives_it_like_a_typed_one_and_stays_usable() {
    // L'instance traite le chemin comme celui du clavier (`open_path`, même `checked_path`) : le canal ne l'interprète pas.
    let (channel, _server, received) = running_instance("c56");
    assert!(matches!(channel.acquire(&open_command(r"C:\ZZ-TEST\absent.mp4", false)), Acquired::Joined));
    assert!(matches!(channel.acquire(&open_command(r"C:\ZZ-TEST\present.mp4", false)), Acquired::Joined));
    assert_eq!(received.lock().unwrap().len(), 2);
}

#[test]
fn given_a_handler_that_panics_when_a_command_arrives_then_the_command_is_refused_and_the_server_lives() {
    let channel = channel("c56-panique");
    let Acquired::Primary(listener) = channel.acquire(&Command::default()) else { panic!("instance") };
    let calls = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let counter = calls.clone();
    let _server = listener
        .serve(move |_| {
            let before = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            assert!(before > 0, "premier appel : incident volontaire du test");
            true
        })
        .unwrap();
    assert!(matches!(channel.acquire(&Command::default()), Acquired::Alone(Some(Notice::NotJoined))));
    assert!(matches!(channel.acquire(&Command::default()), Acquired::Joined));
}

// --- C18 : un tube n'est pas un socket ------------------------------------------------------------------------------

#[test]
fn the_channel_is_a_named_pipe_and_not_a_network_socket() {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType};

    let (_channel, _server, _received) = running_instance("c18");
    let client = raw_client("c18");
    // SAFETY : handle d'un fichier ouvert par ce test.
    let kind = unsafe { GetFileType(HANDLE(client.as_raw_handle())) };
    assert_eq!(kind, FILE_TYPE_PIPE, "le canal est un tube nommé local (C18 : aucun socket TCP ou UDP)");
    assert!(pipe_path("c18").starts_with(r"\\.\pipe\"), "espace de noms local des tubes");
}
