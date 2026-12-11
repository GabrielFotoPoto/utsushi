//! Le vrai processus d'analyse, lancé par le vrai superviseur (`utsushi-process`) : poignée de main,
//! poignée de fichier, sonde ou erreur typée, arrêt (sous-lot 1.5, branchement au tube IPC ; C10, C14).
//!
//! Chaque test lance un processus réel avec les politiques strictes de C36 et lui confie le fichier par
//! une poignée dupliquée, comme le fera le principal.
#![cfg(windows)]

use std::fs::File;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use utsushi_analyze::corpus::{Expected, Sample, reference_file, reference_info, samples};
use utsushi_analyze::probe;
use utsushi_ipc::{ErrorCode, Message, Peer, ProbeInfo, Role, State};
use utsushi_process::{Child, ChildSpec, Event, Failure, Policies, Supervisor, Timeouts};

const WAIT: Duration = Duration::from_secs(15);

/// Dossier temporaire propre à un test, supprimé à la fin (les noms contiennent le numéro du processus
/// de test et le nom du test : deux tests ne partagent jamais un dossier).
struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!("utsushi-analyze-proc-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dossier temporaire");
        Temp(dir)
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).expect("fichier temporaire");
        path
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Un seul principal (un seul job object) pour tous les tests : comme dans le lecteur.
fn supervisor() -> &'static Supervisor {
    static SUPERVISOR: OnceLock<Supervisor> = OnceLock::new();
    SUPERVISOR.get_or_init(|| Supervisor::new().expect("job object"))
}

fn spawn_with_args(args: &[&str]) -> Child {
    let spec = ChildSpec {
        exe: PathBuf::from(env!("CARGO_BIN_EXE_utsushi-analyze-child")),
        args: args.iter().map(|a| a.to_string()).collect(),
        work_dir: None,
        policies: Policies::STRICT,
    };
    supervisor().spawn(&spec, Peer::Analyze, Timeouts::default()).expect("lancement du processus d'analyse")
}

/// Lance le processus d'analyse et attend sa poignée de main : après elle, le principal peut envoyer l'`Open`.
fn spawn() -> Child {
    let mut child = spawn_with_args(&[]);
    assert_eq!(next(&mut child), Event::Message(Message::Hello { role: Role::Analyze }));
    child
}

/// Prochain événement, ou échec du test si rien n'arrive.
fn next(child: &mut Child) -> Event {
    child.next_event(WAIT).unwrap_or_else(|| panic!("aucun événement en {WAIT:?}"))
}

/// Ouvre `path` comme le fera le principal, avec quelques essais : un antivirus peut verrouiller un instant
/// un fichier tout juste écrit, ou le retirer (`None` : le fichier a disparu).
fn try_open_file(path: &Path) -> Option<File> {
    for _ in 0..20 {
        match File::open(path) {
            Ok(file) => return Some(file),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    File::open(path).ok()
}

fn open_file(path: &Path) -> File {
    try_open_file(path).unwrap_or_else(|| panic!("ouverture de {path:?} impossible"))
}

/// Lance un processus, lui confie `path` par poignée et renvoie le premier événement après la poignée de main ;
/// après une sonde, renvoie aussi l'événement suivant (le fils doit s'arrêter seul), sinon `None`.
fn analyse_file(path: &Path) -> (Event, Option<Event>) {
    analyse_opened(open_file(path))
}

fn analyse_opened(file: File) -> (Event, Option<Event>) {
    let mut child = spawn();
    child.open(&file, 1, 0).expect("Open avec la poignée");
    let event = next(&mut child);
    let after = matches!(event, Event::Message(Message::Probe(_))).then(|| next(&mut child));
    assert!(!child.is_running(), "le fils doit être arrêté (tué ou sorti) après la réponse");
    (event, after)
}

fn expect_probe(event: Event) -> ProbeInfo {
    match event {
        Event::Message(Message::Probe(info)) => info,
        other => panic!("Probe attendu, reçu {other:?}"),
    }
}

// GIVEN un MP4 valide WHEN le principal lance l'analyse et confie la poignée THEN il reçoit la sonde du
// contrat, la session est terminée et le processus s'arrête de lui-même avec le code 0.
#[test]
fn given_un_mp4_valide_when_le_principal_confie_la_poignee_then_il_recoit_la_sonde_et_le_fils_s_arrete_proprement() {
    let temp = Temp::new("valide");
    let path = temp.write("valide.mp4", &reference_file());
    let file = open_file(&path);
    let mut child = spawn();

    child.open(&file, 1, 0).expect("Open avec la poignée");
    let event = next(&mut child);
    assert_eq!(expect_probe(event), reference_info());
    assert_eq!(child.session().state(), State::Done);

    // Le fils s'arrête seul : le tube se ferme avec le code de sortie 0, ni plantage ni délai.
    assert_eq!(next(&mut child), Event::Failed(Failure::Exited(0)));
    assert!(!child.is_running());
}

// GIVEN un fichier dont le chemin n'existe plus WHEN le fils analyse la poignée reçue THEN la sonde réussit :
// il ne lit jamais par un chemin (le fils est lancé sans aucun argument, donc sans chemin).
#[test]
fn given_un_fichier_supprime_apres_l_ouverture_when_le_fils_analyse_then_la_sonde_reussit_sans_aucun_chemin() {
    let temp = Temp::new("sans-chemin");
    let path = temp.write("film-ZZ-TEST.mp4", &reference_file());
    let file = open_file(&path);
    std::fs::remove_file(&path).expect("suppression du fichier ouvert");
    assert!(!path.exists());

    let mut child = spawn();
    child.open(&file, 1, 0).expect("Open avec la poignée");
    assert_eq!(expect_probe(next(&mut child)), reference_info());
    child.stop();
}

// GIVEN un processus d'analyse WHEN on lui passe un argument (un chemin) THEN il refuse de démarrer.
#[test]
fn given_un_argument_de_ligne_de_commande_when_le_fils_demarre_then_il_s_arrete_avec_le_code_2() {
    let temp = Temp::new("argument");
    let path = temp.write("film.mp4", &reference_file());
    let mut child = spawn_with_args(&[path.to_str().unwrap()]);
    match next(&mut child) {
        Event::Failed(Failure::Exited(2)) => {}
        other => panic!("sortie 2 attendue, reçu {other:?}"),
    }
}

// GIVEN une valeur de poignée qui n'est pas un fichier WHEN le fils la reçoit THEN Error(OpenFailed), sans plantage.
#[test]
fn given_une_poignee_invalide_when_le_fils_la_recoit_then_erreur_open_failed() {
    let mut child = spawn();
    // Le principal ne duplique rien ici : la valeur envoyée n'existe pas dans le fils.
    child.send(Message::Open { epoch: 1, file_handle: 0x7777_7770, start_us: 0 }).expect("Open");
    assert_eq!(next(&mut child), Event::Failed(Failure::Reported(ErrorCode::OpenFailed)));
    assert!(!child.is_running());
}

/// Résultat attendu pour un échantillon, calculé par la sonde dans ce processus (déjà éprouvée par le corpus).
fn expected_event(sample: &Sample) -> Result<ProbeInfo, ErrorCode> {
    probe(Cursor::new(sample.bytes.clone())).map_err(|error| error.code())
}

// GIVEN le corpus corrompu WHEN chaque échantillon est analysé par un vrai processus THEN le résultat est celui
// de la sonde en processus : Probe ou Error typée, jamais un plantage du fils, un blocage ou un principal arrêté.
#[test]
fn given_le_corpus_when_chaque_echantillon_est_analyse_par_un_processus_then_sonde_ou_erreur_typee() {
    let temp = Temp::new("corpus");
    let corpus = samples();
    let (mut analyses, mut retires) = (0, 0);
    for (index, sample) in corpus.iter().enumerate() {
        // Tous les cas d'erreur, plus un fichier valide ou libre sur dix (un processus par fichier).
        let erreur = matches!(sample.expected, Expected::Error(_) | Expected::AnyError);
        if !erreur && index % 10 != 0 {
            continue;
        }
        let path = temp.write(&format!("{index}.mp4"), &sample.bytes);
        let Some(file) = try_open_file(&path) else {
            // Le fichier a disparu juste après son écriture : un antivirus l'a retiré (un échantillon abîmé peut
            // ressembler à une attaque). Le plafond ci-dessous empêche que cela masque un vrai défaut.
            eprintln!("échantillon retiré par l'environnement : {}", sample.name);
            retires += 1;
            continue;
        };
        let (event, after) = analyse_opened(file);
        match (expected_event(sample), event) {
            (Ok(info), Event::Message(Message::Probe(received))) => {
                assert_eq!(received, info, "{}", sample.name);
                assert_eq!(after, Some(Event::Failed(Failure::Exited(0))), "{} : arrêt propre", sample.name);
            }
            (Err(code), Event::Failed(Failure::Reported(received))) => {
                assert_eq!(received, code, "{}", sample.name);
                assert_eq!(after, None, "{}", sample.name);
            }
            (attendu, obtenu) => panic!("{} : attendu {attendu:?}, obtenu {obtenu:?}", sample.name),
        }
        analyses += 1;
    }
    assert!(retires <= 3, "{retires} échantillons retirés avant l'analyse");
    assert!(analyses >= 50, "{analyses} analyses seulement");
}

// GIVEN le principal WHEN il confie un fichier vide THEN une erreur typée lisible : le message d'échec ne contient
// ni chemin ni code brut.
#[test]
fn given_un_fichier_vide_when_le_fils_l_analyse_then_le_message_utilisateur_est_lisible_sans_chemin() {
    let temp = Temp::new("vide");
    let path = temp.write("vide-ZZ-TEST.mp4", &[]);
    let (event, _) = analyse_file(&path);
    let Event::Failed(failure) = event else { panic!("échec attendu, reçu {event:?}") };
    assert!(matches!(failure, Failure::Reported(_)), "{failure:?}");
    let text = failure.to_string();
    assert!(!text.contains(['\\', '/']) && !text.contains("ZZ-TEST") && !text.is_empty(), "{text}");
}
