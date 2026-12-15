//! Mesure dédiée de non-fuite de poignées et de survie du principal (CF2b-3) sur des annulations
//! répétées du démultiplexeur MOV et du processus fils `utsushi-analyze-child`.
//!
//! Ce test vit dans un binaire d'intégration séparé avec un seul `#[test]` pour qu'aucun autre
//! test ne s'exécute en parallèle dans le même processus OS et ne fausse
//! `GetProcessHandleCount(GetCurrentProcess())`.
#![cfg(windows)]

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use utsushi_analyze::MovDemuxer;
use utsushi_analyze::corpus::{reference_file, reference_info};
use utsushi_analyze::corpus_mov::{SynthMovSpec, build_synth_mov, reference_mov_h264};
use utsushi_ipc::{Container, Message, Peer, ProbeInfo, Role};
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
        let dir = std::env::temp_dir().join(format!("utsushi-mov-fuite-{}-{name}", std::process::id()));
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

fn spawn_child(supervisor: &Supervisor, exe: PathBuf, args: Vec<String>) -> Child {
    let spec = ChildSpec { exe, args, work_dir: None, policies: Policies::STRICT, confinement: Default::default() };
    let mut child = supervisor.spawn(&spec, Peer::Analyze, Timeouts::default()).expect("lancement du fils");
    assert_eq!(next(&mut child), Event::Message(Message::Hello { role: Role::Analyze }));
    child
}

fn spawn_analyze(supervisor: &Supervisor) -> Child {
    spawn_child(supervisor, PathBuf::from(env!("CARGO_BIN_EXE_utsushi-analyze-child")), Vec::new())
}

fn spawn_blocking_demux(supervisor: &Supervisor) -> Child {
    spawn_child(
        supervisor,
        PathBuf::from(env!("CARGO_BIN_EXE_mov-demux-test-child")),
        vec!["--signal-and-block".into()],
    )
}

fn wait_job_empty(supervisor: &Supervisor, wait: Duration) {
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
        if supervisor.active_processes().expect("active_processes") == 0 {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        supervisor.active_processes().expect("active_processes"),
        0,
        "le job object contient encore des processus actifs"
    );
}

fn run_demux_file_cancel_cycle(mov_path: &Path) {
    let file = open_file(mov_path);
    let mut demux = MovDemuxer::open(file).expect("ouverture MOV sur poignée OS");
    let first = demux.next_packet().expect("paquet 0").expect("présent");
    assert!(first.keyframe);
    let _ = demux.next_packet().expect("paquet 1");
    // Annulation en cours de lecture : libère le démultiplexeur et sa poignée de fichier OS.
    drop(demux);
}

fn run_child_cancel_and_survival_cycle(supervisor: &Supervisor, mov_file: &File, healthy_mp4: &File) {
    let mut cancelled = spawn_blocking_demux(supervisor);
    cancelled.open(mov_file, 1, 0).expect("Open MOV");
    // Signal déterministe : le fils a ouvert MovDemuxer sur la poignée OS, démuxé 2 paquets réels
    // et émet Probe depuis l'intérieur du read() bloquant du 3e paquet, juste avant thread::park().
    let probe_info = expect_probe(next(&mut cancelled));
    assert_eq!(probe_info.container, Container::Mov);
    assert!(
        !cancelled.wait_exited(Duration::ZERO),
        "le processus OS fils doit encore être vivant au milieu du démux avant stop()"
    );
    cancelled.stop();
    assert!(cancelled.wait_exited(WAIT), "la poignée OS du processus fils doit être signalée après stop()");
    drop(cancelled);
    wait_job_empty(supervisor, WAIT);

    // Contrôle de survie du principal : le superviseur reste opérationnel et un vrai fils sain répond.
    let mut healthy = spawn_analyze(supervisor);
    healthy.open(healthy_mp4, 1, 0).expect("Open sain");
    assert_eq!(expect_probe(next(&mut healthy)), reference_info());
    assert_eq!(next(&mut healthy), Event::Failed(Failure::Exited(0)));
    assert!(healthy.wait_exited(WAIT), "le fils sain doit avoir réellement quitté");
    drop(healthy);
    wait_job_empty(supervisor, WAIT);
}

#[test]
fn cf2b_3_given_annulations_mov_et_fils_when_repetees_then_zero_fuite_poignee_et_principal_vivant() {
    let temp = Temp::new("cf2b-3");
    let mov_path = temp.write("ZZ-TEST-1080p.mov", &reference_mov_h264());
    let multi_mov_bytes = build_synth_mov(&SynthMovSpec { frame_count: 10, ..SynthMovSpec::default() });
    let multi_mov_path = temp.write("ZZ-TEST-multi.mov", &multi_mov_bytes);
    let mp4_path = temp.write("ZZ-TEST-valide.mp4", &reference_file());

    // Phase 1 : annulations répétées de MovDemuxer sur vraies poignées OS (4 échauffement + 24 cycles).
    for _ in 0..4 {
        run_demux_file_cancel_cycle(&mov_path);
    }
    let baseline_demux = stable_handle_count();

    for _ in 0..12 {
        run_demux_file_cancel_cycle(&mov_path);
    }
    let after_12_demux = stable_handle_count();

    for _ in 0..12 {
        run_demux_file_cancel_cycle(&mov_path);
    }
    let after_24_demux = stable_handle_count();

    assert_eq!(
        after_12_demux, baseline_demux,
        "delta de poignées MovDemuxer non nul à 12 cycles : baseline={baseline_demux}, after_12={after_12_demux}"
    );
    assert_eq!(
        after_24_demux, baseline_demux,
        "delta de poignées MovDemuxer non nul à 24 cycles : baseline={baseline_demux}, after_24={after_24_demux}"
    );

    // Phase 2 : annulations déterministes de fils en plein démux MOV + fin réelle + survie (delta == 0).
    let supervisor = Supervisor::new().expect("job object");
    let multi_mov_file = open_file(&multi_mov_path);
    let healthy_file = open_file(&mp4_path);

    for _ in 0..4 {
        run_child_cancel_and_survival_cycle(&supervisor, &multi_mov_file, &healthy_file);
    }
    let baseline_child = stable_handle_count();

    for _ in 0..12 {
        run_child_cancel_and_survival_cycle(&supervisor, &multi_mov_file, &healthy_file);
    }
    wait_job_empty(&supervisor, WAIT);
    let after_12_child = stable_handle_count();

    assert_eq!(
        after_12_child, baseline_child,
        "delta de poignées fils MOV non nul à 12 cycles : baseline={baseline_child}, after_12={after_12_child}"
    );
}
