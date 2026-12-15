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
use std::time::{Duration, Instant};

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
        confinement: Default::default(),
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

// --- Mesures OS réelles (CF2 / CF3 : 100 ms, 16 Mio ; les poignées sont mesurées dans `fuites_poignees.rs`) ---

#[repr(C)]
#[derive(Default)]
struct ProcessMemoryCounters {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> *mut std::ffi::c_void;
    fn CloseHandle(object: *mut std::ffi::c_void) -> i32;
    fn K32GetProcessMemoryInfo(process: *mut std::ffi::c_void, counters: *mut ProcessMemoryCounters, cb: u32) -> i32;
}

struct ProcessHandle(*mut std::ffi::c_void);

impl ProcessHandle {
    fn open_query(pid: u32) -> Self {
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        // SAFETY : handle de lecture seule sur le processus fils du test, fermé dans Drop.
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        assert!(!raw.is_null(), "OpenProcess({pid}) a échoué");
        Self(raw)
    }

    fn peak_working_set_bytes(&self) -> usize {
        let mut counters =
            ProcessMemoryCounters { cb: std::mem::size_of::<ProcessMemoryCounters>() as u32, ..Default::default() };
        // SAFETY : poignée valide et structure dimensionnée par `cb`.
        let ok = unsafe { K32GetProcessMemoryInfo(self.0, &mut counters, counters.cb) };
        assert_ne!(ok, 0, "K32GetProcessMemoryInfo a échoué");
        counters.peak_working_set_size
    }
}

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        // SAFETY : poignée ouverte par `OpenProcess`.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn ebml_header(doctype: &[u8]) -> Vec<u8> {
    let mut body = vec![0x42, 0x82, 0x80 | (doctype.len() as u8)];
    body.extend_from_slice(doctype);
    let mut out = vec![0x1A, 0x45, 0xDF, 0xA3, 0x80 | (body.len() as u8)];
    out.extend_from_slice(&body);
    out
}

// CF2 / CF3 : en vrai processus `utsushi-analyze-child`, chaque fichier EBML hostile ou tronqué est
// rejeté avec une erreur typée en <= 100 ms et sous le budget mémoire de sonde (<= 16 Mio).
#[test]
fn given_cf2_cf3_hostile_ebml_when_probed_in_real_child_then_under_100ms_and_16_mib() {
    const MAX_SONDE_RAM: usize = 16 * 1024 * 1024;
    let temp = Temp::new("cf3-process");

    // 1. Élément 10 Gio
    let mut ten_gib = ebml_header(b"matroska");
    ten_gib.extend_from_slice(&[0x18, 0x53, 0x80, 0x67]);
    ten_gib.extend_from_slice(&(0x0100_0000_0000_0000u64 | (10 * 1024 * 1024 * 1024)).to_be_bytes());
    ten_gib.extend_from_slice(&[0u8; 32]);

    // 2. Profondeur 128 (> 32)
    let mut deep = ebml_header(b"matroska");
    for level in 0..128usize {
        let remaining = (127 - level) * 3;
        deep.push(0xAE);
        deep.extend_from_slice(&(0x4000u16 | (remaining as u16)).to_be_bytes());
    }

    // 3. Cues après Cluster avec 100 001 entrées
    let mut cues = ebml_header(b"matroska");
    cues.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    cues.extend_from_slice(&[0x1F, 0x43, 0xB6, 0x75, 0x90]);
    cues.extend_from_slice(&[0u8; 16]);
    let entries: u32 = 100_001;
    let cues_size = entries * 2;
    cues.extend_from_slice(&[0x1C, 0x53, 0xBB, 0x6B]);
    cues.extend_from_slice(&(0x1000_0000u32 | cues_size).to_be_bytes());
    for _ in 0..entries {
        cues.extend_from_slice(&[0xBB, 0x80]);
    }

    // 4. MKV tronqué à 12 octets (CF2)
    let trunc = ebml_header(b"matroska")[..12].to_vec();

    let cases: [(&str, Vec<u8>, bool); 4] = [
        ("ZZ-TEST-10gio.mkv", ten_gib, true),
        ("ZZ-TEST-prof128.mkv", deep, true),
        ("ZZ-TEST-cues100k.mkv", cues, true),
        ("ZZ-TEST-tronque.mkv", trunc, false),
    ];

    for (name, bytes, expect_limit) in cases {
        let path = temp.write(name, &bytes);
        let file = open_file(&path);
        let mut child = spawn();
        let proc_handle = ProcessHandle::open_query(child.pid());

        let start = Instant::now();
        child.open(&file, 1, 0).expect("Open");
        let event = next(&mut child);
        let elapsed = start.elapsed();
        let peak_ram = proc_handle.peak_working_set_bytes();

        let Event::Failed(Failure::Reported(code)) = event else {
            panic!("{name} : erreur typée attendue, reçu {event:?}");
        };
        if expect_limit {
            assert_eq!(code, ErrorCode::LimitExceeded, "{name}");
        } else {
            assert!(matches!(code, ErrorCode::CorruptMedia | ErrorCode::UnsupportedFormat), "{name} : {code:?}");
        }
        assert!(elapsed <= Duration::from_millis(100), "{name} : trop lent ({elapsed:?})");
        assert!(peak_ram <= MAX_SONDE_RAM, "{name} : pic mémoire {peak_ram} > {MAX_SONDE_RAM}");
    }
}

// GIVEN un flux MOV qui ne se termine jamais pendant le démux dans `serve`
// WHEN le principal lance l'analyse avec une échéance courte
// THEN le principal reçoit `ProbeTimeout` sans bloquer au-delà de l'échéance, le fils est tué
// et un fils sain répond ensuite normalement.
#[test]
fn given_un_flux_mov_bloquant_when_serve_demuxe_then_principal_non_bloque_au_dela_de_l_echeance() {
    use utsushi_analyze::corpus_mov::reference_mov_h264;
    use utsushi_ipc::Container;

    let temp = Temp::new("mov-flux-bloquant");
    let mov_path = temp.write("ZZ-TEST-bloquant.mov", &reference_mov_h264());
    let mov_file = open_file(&mov_path);

    let spec = ChildSpec {
        exe: PathBuf::from(env!("CARGO_BIN_EXE_mov-demux-test-child")),
        args: vec!["--block-in-serve".into()],
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Default::default(),
    };
    let probe_timeout = Duration::from_millis(300);
    let timeouts = Timeouts { probe: probe_timeout, ..Timeouts::default() };
    let mut child = supervisor().spawn(&spec, Peer::Analyze, timeouts).expect("lancement du fils bloquant");
    assert_eq!(next(&mut child), Event::Message(Message::Hello { role: Role::Analyze }));

    let start = Instant::now();
    child.open(&mov_file, 1, 0).expect("Open MOV bloquant");
    let event = child.next_event(Duration::from_secs(5));
    let elapsed = start.elapsed();

    assert_eq!(event, Some(Event::Failed(Failure::ProbeTimeout)));
    assert!(elapsed < Duration::from_secs(3), "le principal a bloqué au-delà de l'échéance : {elapsed:?}");
    assert!(child.wait_exited(WAIT), "le fils bloquant doit être réellement terminé après ProbeTimeout");
    drop(child);

    // Un vrai fils d'analyse sur un MOV sain doit répondre `Probe` puis `Exited(0)` sans boucle après Probe.
    let (probe_event, after) = analyse_file(&mov_path);
    assert_eq!(expect_probe(probe_event).container, Container::Mov);
    assert_eq!(after, Some(Event::Failed(Failure::Exited(0))));
}
