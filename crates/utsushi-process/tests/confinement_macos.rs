//! Confinement des fils sur macOS avec de vrais processus (critères CM3 à CM6, CM8, CM9 et CM26 de
//! `docs/LOT-MACOS.md`). Aucun décodeur matériel ni son : ces tests tournent aussi en intégration continue.

#![cfg(target_os = "macos")]

mod commun_macos;

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, UdpSocket};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixListener;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use commun_macos::{Scratch, fake_child, is_running, launcher, role_name};
use utsushi_process::{
    AUDIO_MEMORY_LIMIT_BYTES, ChildEnd, ChildRole, ChildSpec, ConfinedChild, LaunchFault, LaunchStage, Proof,
    SUBTITLE_MEMORY_LIMIT_BYTES, SpawnError,
};

const ROLES: [ChildRole; 4] = [ChildRole::Analyze, ChildRole::Decode, ChildRole::Audio, ChildRole::Subtitles];
const LIMIT: Duration = Duration::from_secs(20);

fn spec(role: ChildRole, fault: &str, action: &str, extra: &[String]) -> ChildSpec {
    let mut args: Vec<String> = [role_name(role), fault, action].map(String::from).into();
    args.extend_from_slice(extra);
    ChildSpec { exe: fake_child(), args, role }
}

/// Transmet le fichier et rend tout ce que le fils a écrit, puis sa fin.
fn finish(mut child: ConfinedChild, media: &Path) -> (String, ChildEnd) {
    let (_, mut output) = child.take_io().expect("tubes");
    child.send_file(&File::open(media).expect("média")).expect("transmission");
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        let _ = output.read_to_string(&mut text);
        let _ = sender.send(text);
    });
    let text = receiver.recv_timeout(LIMIT).expect("fils muet");
    (text, child.wait(LIMIT).expect("faucheur").expect("fils encore en vie"))
}

fn line<'a>(text: &'a str, name: &str) -> &'a str {
    text.lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(' '))
        .unwrap_or_else(|| panic!("{name} absent :\n{text}"))
}

#[test]
fn cm3_le_fils_n_a_que_ses_descripteurs_un_environnement_vide_et_un_seul_fichier() {
    let scratch = Scratch::new("cm3");
    let media = scratch.write("media");
    // Descripteur héritable, ouvert avant le faucheur : ni lui ni les fils ne doivent le recevoir. Numéro élevé, pour
    // ne pas être simplement remplacé par l'un de ceux du fils.
    // SAFETY : duplication d'un descripteur ouvert ; `F_DUPFD` ne pose pas FD_CLOEXEC.
    let leaked = unsafe { libc::fcntl(File::open(&media).unwrap().as_raw_fd(), libc::F_DUPFD, 100) };
    assert!(leaked >= 100);
    let launcher = launcher();
    for role in ROLES {
        let child = launcher.spawn(&spec(role, "aucune", "fds", &[])).expect("lancement");
        let (text, end) = finish(child, &media);
        assert!(end.status.success(), "{role:?} : {end:?}");
        assert_eq!(line(&text, "AVANT"), "[0, 1, 2, 3]", "{role:?}");
        // Le canal (3) est fermé une fois le fichier reçu ; il ne reste que le fichier.
        assert_eq!(line(&text, "APRES"), format!("[0, 1, 2, {}]", line(&text, "FICHIER")), "{role:?}");
        // Le principal ne transmet rien ; CoreFoundation pose cette variable elle-même en se chargeant dans le fils.
        assert_eq!(line(&text, "ENVIRONNEMENT"), r#"["__CF_USER_TEXT_ENCODING"]"#);
        assert_eq!((line(&text, "FD0"), line(&text, "FD2")), ("tube", "peripherique"));
        assert_eq!(line(&text, "ecriture-erreurs"), "PERMIS", "{role:?}");
    }
}

#[test]
fn cm4_cm5_cm9_les_droits_sont_refuses_et_le_temoin_montre_que_les_sondes_voient() {
    let scratch = Scratch::new("cm4");
    let media = scratch.write("media");
    let storage = scratch.write("stockage-d-un-autre-fils");
    let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let unix = scratch.0.join("s");
    let _unix = UnixListener::bind(&unix).unwrap();
    let launcher = launcher();
    let sibling = launcher.spawn(&spec(ChildRole::Decode, "aucune", "obstine", &[])).expect("autre fils");
    let extra = [
        media.display().to_string(),
        std::env::var("HOME").expect("HOME"),
        storage.display().to_string(),
        tcp.local_addr().unwrap().port().to_string(),
        udp.local_addr().unwrap().port().to_string(),
        unix.display().to_string(),
        sibling.pid().to_string(),
    ];
    let refused_by_confinement = [
        "chemin-du-media",
        "dossier-personnel",
        "stockage-d-un-autre",
        "tcp",
        "udp",
        "socket-locale",
        "lancement",
        "fork",
        "signal-a-un-autre",
    ];
    for role in ROLES {
        let child = launcher.spawn(&spec(role, "aucune", "sondes", &extra)).expect("lancement");
        let (text, _) = finish(child, &media);
        assert_eq!(line(&text, "lecture-descripteur"), "PERMIS", "{role:?}");
        assert_eq!(line(&text, "ecriture-descripteur"), format!("REFUSE {}", libc::EBADF), "{role:?}");
        for probe in refused_by_confinement {
            assert_eq!(line(&text, probe), format!("REFUSE {}", libc::EPERM), "{role:?} : {probe}");
        }
        assert!(line(&text, "service-mach").starts_with("REFUSE"), "{role:?}");
    }

    let witness = spec(ChildRole::Analyze, "sans-confinement", "sondes", &extra);
    let child = launcher.spawn_with_fault(&witness, LaunchFault::TrustWithoutProof).expect("témoin");
    let (text, _) = finish(child, &media);
    for probe in refused_by_confinement.into_iter().chain(["service-mach"]) {
        assert_eq!(line(&text, probe), "PERMIS", "témoin : {probe}");
    }
}

#[test]
fn cm6_un_profil_refuse_arrete_le_fils_avec_une_erreur_typee() {
    let error = launcher().spawn(&spec(ChildRole::Decode, "profil-invalide", "fds", &[])).unwrap_err();
    assert_eq!(error, SpawnError::ConfinementFailed);
}

/// Garde RAII : ferme les tubes du fils, l'arrete et attend sa fin meme en cas d'echec d'assertion.
struct ChildGuard(Option<ConfinedChild>);

impl ChildGuard {
    fn new(child: ConfinedChild) -> Self {
        Self(Some(child))
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            drop(child.take_io());
            let _ = child.stop();
            let _ = child.wait(LIMIT);
        }
    }
}

#[test]
fn cm26_sans_preuve_du_systeme_le_fils_est_refuse() {
    let launcher = launcher();
    for (fault, proof) in [
        ("sans-confinement", Proof::NotConfined),
        ("profil-analyse", Proof::WrongProfile),
        ("profil-et-reseau", Proof::WrongProfile),
        ("profil-et-lecture", Proof::WrongProfile),
        ("profil-et-ecriture", Proof::WrongProfile),
        ("profil-et-dossiers", Proof::WrongProfile),
    ] {
        let error = match launcher.spawn(&spec(ChildRole::Decode, fault, "attend", &[])) {
            Ok(child) => {
                let _guard = ChildGuard::new(child);
                panic!("{fault} : le fils aurait du etre refuse");
            }
            Err(error) => error,
        };
        assert_eq!(error, SpawnError::ConfinementNotProven(proof), "{fault}");
    }
    // Le fils de décodage, lui, attend la preuve avant de continuer.
    let dying = spec(ChildRole::Analyze, "aucune", "meurt", &[]);
    let pause = LaunchFault::PauseBeforeProof(Duration::from_millis(300));
    let error = launcher.spawn_with_fault(&dying, pause).unwrap_err();
    assert_eq!(error, SpawnError::ConfinementNotProven(Proof::NotAlive), "mort entre l'annonce et la preuve");
    // Le principal reste utilisable après chaque refus.
    let _following =
        ChildGuard::new(launcher.spawn(&spec(ChildRole::Decode, "aucune", "attend", &[])).expect("lancement suivant"));
}

#[test]
fn cm26_un_echec_d_assertion_nettoie_le_fils_en_attente() {
    let launcher = launcher();
    let child = launcher.spawn(&spec(ChildRole::Decode, "aucune", "attend", &[])).expect("lancement");
    let pid = child.pid();
    assert!(is_running(pid), "le fils en attente doit etre vivant avant l'echec");

    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _guard = ChildGuard::new(child);
        panic!("echec d'assertion simule");
    }));
    assert!(outcome.is_err(), "le panic simule doit etre intercepte");
    assert!(!is_running(pid), "aucun fils ne doit rester vivant apres l'echec d'assertion");
}

#[test]
fn le_faucheur_repond_encore_quand_il_interroge_un_fils_suspendu() {
    let launcher = launcher();
    let mut child = launcher.spawn(&spec(ChildRole::Decode, "aucune", "obstine", &[])).expect("lancement");
    // SAFETY : fils de ce test, encore tenu par `child`.
    unsafe { libc::kill(child.pid(), libc::SIGSTOP) };
    assert_eq!(child.wait(Duration::from_millis(300)), Ok(None), "suspendu n'est pas terminé");
    launcher.spawn(&spec(ChildRole::Decode, "aucune", "fds", &[])).expect("le faucheur lance toujours");
    child.stop().expect("un fils suspendu s'arrête");
}

#[test]
fn cm8_le_plafond_memoire_du_role_est_applique_par_le_noyau() {
    let scratch = Scratch::new("cm8");
    let media = scratch.write("media");
    let launcher = launcher();
    let allocate = |role, mib: u32, threads: u32| {
        let args = [mib.to_string(), threads.to_string()];
        let child = launcher.spawn(&spec(role, "aucune", "alloue", &args)).expect("lancement");
        finish(child, &media).1
    };
    // Sous le plafond, et sans plafond pour l'analyse (témoin) : fin normale.
    assert!(allocate(ChildRole::Audio, 16, 1).status.success());
    assert!(allocate(ChildRole::Subtitles, 200, 1).status.success());
    let witness = allocate(ChildRole::Analyze, 300, 1);
    assert!(witness.status.success() && witness.peak_footprint.unwrap() > SUBTITLE_MEMORY_LIMIT_BYTES, "{witness:?}");

    for (role, mib, threads, limit) in [
        (ChildRole::Audio, 96, 1, AUDIO_MEMORY_LIMIT_BYTES),
        (ChildRole::Audio, 16, 8, AUDIO_MEMORY_LIMIT_BYTES),
        (ChildRole::Subtitles, 300, 1, SUBTITLE_MEMORY_LIMIT_BYTES),
    ] {
        let end = allocate(role, mib, threads);
        assert_eq!(end.status.signal(), Some(libc::SIGKILL), "{role:?} {mib} Mio x {threads} : {end:?}");
        assert!(end.peak_footprint.unwrap() >= limit, "{role:?} : tué avant son plafond, {end:?}");
    }
}

#[test]
fn cm8_un_fils_ne_peut_pas_se_relancer_pour_perdre_son_plafond() {
    let scratch = Scratch::new("exec");
    let media = scratch.write("media");
    let launcher = launcher();
    for role in ROLES {
        let child = launcher.spawn(&spec(role, "aucune", "relance", &[])).expect("lancement");
        assert_eq!(line(&finish(child, &media).0, "relance"), format!("REFUSE {}", libc::EPERM), "{role:?}");
    }
}

#[test]
fn seul_un_fichier_en_lecture_seule_est_transmis_et_une_seule_fois() {
    let scratch = Scratch::new("fichier");
    let media = scratch.write("media");
    let mut child = launcher().spawn(&spec(ChildRole::Analyze, "aucune", "obstine", &[])).expect("lancement");
    let writable = File::options().read(true).write(true).open(&media).unwrap();
    assert_eq!(child.send_file(&writable), Err(SpawnError::FileRefused), "inscriptible");
    assert_eq!(child.send_file(&File::open(&scratch.0).unwrap()), Err(SpawnError::FileRefused), "dossier");
    let readable = File::open(&media).unwrap();
    assert_eq!(child.send_file(&readable), Ok(()));
    assert_eq!(child.send_file(&readable), Err(SpawnError::FileRefused), "seconde transmission");
}

#[test]
fn un_fils_obstine_est_tue_a_la_demande_a_l_abandon_et_a_la_fin_du_principal() {
    let scratch = Scratch::new("arret");
    let media = scratch.write("media");
    let launcher = launcher();
    let stubborn = || {
        let mut child = launcher.spawn(&spec(ChildRole::Audio, "aucune", "obstine", &[])).expect("lancement");
        let (input, mut output) = child.take_io().unwrap();
        child.send_file(&File::open(&media).unwrap()).unwrap();
        let mut ready = [0; 8];
        output.read_exact(&mut ready).unwrap();
        assert_eq!(&ready, b"OBSTINE\n");
        drop((input, output));
        child
    };

    let mut stopped = stubborn();
    assert_eq!(stopped.wait(Duration::from_millis(100)), Ok(None), "la fermeture des tubes ne suffit pas");
    assert_eq!(stopped.stop().unwrap().status.signal(), Some(libc::SIGKILL));
    assert_eq!(stopped.stop().unwrap().status.signal(), Some(libc::SIGKILL), "second arrêt sans effet");

    let dropped = stubborn();
    let pid = dropped.pid();
    drop(dropped);
    assert!(!is_running(pid), "abandonné");

    // `ManuallyDrop` : le fils n'est pas arrêté par sa valeur, seule la fermeture du canal du faucheur peut le tuer.
    let orphan = std::mem::ManuallyDrop::new(stubborn());
    let pid = orphan.pid();
    assert!(is_running(pid));
    let start = Instant::now();
    launcher.close_for_test();
    while is_running(pid) {
        assert!(start.elapsed() < Duration::from_secs(2), "orphelin");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(launcher.spawn(&spec(ChildRole::Audio, "aucune", "fds", &[])).unwrap_err(), SpawnError::ReaperLost);
}

#[test]
fn cm7_la_mort_de_tout_le_groupe_du_principal_tue_les_fils_meme_si_le_canal_a_fui() {
    let scratch = Scratch::new("cm7");
    let media = scratch.write("media");
    let mut principal = Command::new(fake_child())
        .args(["principal", env!("CARGO_BIN_EXE_utsushi-reaper")])
        .arg(&media)
        .process_group(0)
        .stdout(Stdio::piped())
        .spawn()
        .expect("principal");
    let mut pids = String::new();
    BufReader::new(principal.stdout.take().unwrap()).read_line(&mut pids).unwrap();
    let pids: Vec<i32> = pids.split_whitespace().map(|pid| pid.parse().unwrap()).collect();
    let [child, unrelated] = pids[..] else { panic!("principal muet") };

    // Tout le groupe, comme Ctrl-C dans un terminal : le principal en meurt, le fils obstiné l'ignore.
    let start = Instant::now();
    // SAFETY : groupe créé par ce test, dont le chef n'est pas encore récolté.
    unsafe { libc::kill(-principal.id().cast_signed(), libc::SIGINT) };
    principal.wait().unwrap();
    while is_running(child) && start.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(5));
    }
    let (orphan, leak_alive) = (is_running(child), is_running(unrelated));
    // SAFETY : processus créés pour ce test, arrêtés dans tous les cas.
    unsafe {
        libc::kill(unrelated, libc::SIGKILL);
        if orphan {
            libc::kill(child, libc::SIGKILL);
        }
    }
    assert!(leak_alive, "le programme qui garde le canal ouvert devait encore tourner");
    assert!(!orphan, "fils orphelin");
}

#[test]
fn un_programme_qui_ne_se_confine_pas_n_est_jamais_accepte() {
    let launcher = launcher();
    let program = |exe: &str, args: &[&str]| ChildSpec {
        exe: exe.into(),
        args: args.iter().map(|arg| arg.to_string()).collect(),
        role: ChildRole::Analyze,
    };
    assert_eq!(launcher.spawn(&program("/usr/bin/true", &[])).unwrap_err(), SpawnError::NotReady);
    assert_eq!(launcher.spawn(&program("/bin/sleep", &["60"])).unwrap_err(), SpawnError::NotReady, "muet");
    assert_eq!(launcher.spawn(&program("true", &[])).unwrap_err(), SpawnError::InvalidExecutable, "relatif");
    assert_eq!(launcher.spawn(&program("/absent", &[])).unwrap_err(), SpawnError::InvalidExecutable);
    let too_long = "a".repeat(20_000);
    assert_eq!(launcher.spawn(&program("/usr/bin/true", &[&too_long])).unwrap_err(), SpawnError::InvalidExecutable);
    let not_a_program = SpawnError::LaunchFailed { stage: LaunchStage::Spawn, code: Some(libc::EACCES) };
    assert_eq!(launcher.spawn(&program("/etc/hosts", &[])).unwrap_err(), not_a_program);
}

#[test]
fn les_erreurs_affichees_ne_portent_pas_de_chemin() {
    let mut text = Vec::new();
    let spec = ChildSpec { exe: "/absent/secret".into(), args: Vec::new(), role: ChildRole::Analyze };
    let error = launcher().spawn(&spec).unwrap_err();
    write!(text, "{error} {error:?}").unwrap();
    assert!(!String::from_utf8(text).unwrap().contains("secret"));
}
