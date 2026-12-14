//! Mesure dédiée de non-fuite de poignées (CF3) sur des annulations et redémarrages répétés du
//! processus fils `utsushi-analyze-child`.
//!
//! Ce test vit dans un binaire d'intégration séparé pour qu'aucun autre test ne s'exécute en
//! parallèle dans le même processus OS et ne fausse `GetProcessHandleCount(GetCurrentProcess())`.
#![cfg(windows)]

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use utsushi_analyze::corpus::{reference_file, reference_info};
use utsushi_ipc::{Message, Peer, ProbeInfo, Role};
use utsushi_process::{Child, ChildSpec, Event, Failure, Policies, Supervisor, Timeouts};

const WAIT: Duration = Duration::from_secs(15);

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> *mut std::ffi::c_void;
    fn GetProcessHandleCount(process: *mut std::ffi::c_void, handle_count: *mut u32) -> i32;
}

fn current_process_handle_count() -> u32 {
    let mut count = 0u32;
    // SAFETY : pseudo-poignée du processus courant.
    let ok = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) };
    assert_ne!(ok, 0, "GetProcessHandleCount a échoué");
    count
}

/// Attend que les fils détachés de lecture/écriture des tubes de `Child` aient terminé leur
/// fermeture en relevant deux mesures identiques espacées de 50 ms.
fn stable_handle_count() -> u32 {
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut previous = current_process_handle_count();
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        let current = current_process_handle_count();
        if current == previous {
            return current;
        }
        previous = current;
    }
    previous
}

struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!("utsushi-analyze-fuite-{}-{name}", std::process::id()));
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

fn open_file(path: &Path) -> File {
    File::open(path).expect("ouverture du fichier")
}

fn next(child: &mut Child) -> Event {
    child.next_event(WAIT).expect("événement attendu avant le délai")
}

fn expect_probe(event: Event) -> ProbeInfo {
    match event {
        Event::Message(Message::Probe(info)) => info,
        other => panic!("Probe attendu, reçu {other:?}"),
    }
}

fn spawn(supervisor: &Supervisor) -> Child {
    let spec = ChildSpec {
        exe: PathBuf::from(env!("CARGO_BIN_EXE_utsushi-analyze-child")),
        args: Vec::new(),
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Default::default(),
    };
    let mut child = supervisor.spawn(&spec, Peer::Analyze, Timeouts::default()).expect("lancement du fils");
    assert_eq!(next(&mut child), Event::Message(Message::Hello { role: Role::Analyze }));
    child
}

fn run_cancel_and_restart_cycle(supervisor: &Supervisor, file: &File, cancel_after_open: bool) {
    let mut cancelled = spawn(supervisor);
    if cancel_after_open {
        cancelled.open(file, 1, 0).expect("Open annulé");
    }
    cancelled.stop();
    drop(cancelled);

    let mut healthy = spawn(supervisor);
    healthy.open(file, 1, 0).expect("Open sain");
    assert_eq!(expect_probe(next(&mut healthy)), reference_info());
    assert_eq!(next(&mut healthy), Event::Failed(Failure::Exited(0)));
}

// CF3 : 24 annulations (12 avant Open, 12 après Open) et 24 redémarrages sains du processus fils
// après échauffement (4 cycles), avec contrôle intermédiaire à 12 cycles et croissance nulle.
#[test]
fn given_24_cancelled_and_restarted_analyze_children_when_repeated_then_zero_handle_leak() {
    let supervisor = Supervisor::new().expect("job object");
    let temp = Temp::new("cf3-cancel-restart");
    let path = temp.write("ZZ-TEST-valide.mp4", &reference_file());
    let file = open_file(&path);

    // Échauffement (4 cycles) : stabilise les poignées uniques initialisées par le runtime / OS.
    for i in 0..4 {
        run_cancel_and_restart_cycle(&supervisor, &file, i % 2 == 1);
    }
    let baseline = stable_handle_count();

    // 12 premiers cycles (12 annulations + 12 redémarrages sains = 24 fils).
    for i in 0..12 {
        run_cancel_and_restart_cycle(&supervisor, &file, i % 2 == 1);
    }
    let after_12 = stable_handle_count();

    // 12 cycles supplémentaires (total depuis baseline : 24 annulations + 24 redémarrages = 48 fils).
    for i in 0..12 {
        run_cancel_and_restart_cycle(&supervisor, &file, i % 2 == 1);
    }
    let after_24 = stable_handle_count();

    // Aucune croissance de poignées autorisée (0 tolérance), ni à mi-parcours (12 cycles) ni à 24 cycles.
    assert!(
        after_12 <= baseline,
        "fuite de poignées à 12 cycles : baseline={baseline}, after_12={after_12} (delta={})",
        after_12 as i64 - baseline as i64
    );
    assert!(
        after_24 <= baseline,
        "fuite de poignées à 24 cycles : baseline={baseline}, after_12={after_12}, after_24={after_24} (delta={})",
        after_24 as i64 - baseline as i64
    );
}
