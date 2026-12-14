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

fn spawn(supervisor: &Supervisor) -> Child {
    let spec = ChildSpec {
        exe: PathBuf::from(env!("CARGO_BIN_EXE_utsushi-analyze-child")),
        args: Vec::new(),
        work_dir: None,
        policies: Policies::STRICT,
    };
    let mut child = supervisor.spawn(&spec, Peer::Analyze, Timeouts::default()).expect("lancement du fils");
    assert_eq!(next(&mut child), Event::Message(Message::Hello { role: Role::Analyze }));
    child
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

fn run_child_cancel_and_survival_cycle(supervisor: &Supervisor, long_mov: &File, healthy_mp4: &File) {
    let mut cancelled = spawn(supervisor);
    cancelled.open(long_mov, 1, 0).expect("Open MOV long");
    // Preuve que le fils a ouvert MovDemuxer et démuxé au moins le premier paquet avant d'émettre Probe.
    let probe_info = expect_probe(next(&mut cancelled));
    assert_eq!(probe_info.container, Container::Mov);
    // Preuve que le démux MOV est toujours activement en cours au moment exact de l'annulation :
    // si le fils avait déjà terminé, next_event renverrait Event::Failed(Failure::Exited(0)).
    assert_eq!(
        cancelled.next_event(Duration::from_millis(5)),
        None,
        "le démux MOV dans le fils doit encore être en cours au moment de l'annulation"
    );
    assert!(cancelled.is_running(), "le fils doit encore tourner au moment de l'annulation");
    cancelled.stop();
    drop(cancelled);

    // Contrôle de survie du principal : le superviseur reste opérationnel et un fils sain répond.
    let mut healthy = spawn(supervisor);
    healthy.open(healthy_mp4, 1, 0).expect("Open sain");
    assert_eq!(expect_probe(next(&mut healthy)), reference_info());
    assert_eq!(next(&mut healthy), Event::Failed(Failure::Exited(0)));
}

#[test]
fn cf2b_3_given_annulations_mov_et_fils_when_repetees_then_zero_fuite_poignee_et_principal_vivant() {
    let temp = Temp::new("cf2b-3");
    let mov_path = temp.write("ZZ-TEST-1080p.mov", &reference_mov_h264());
    let long_mov_bytes = build_synth_mov(&SynthMovSpec { frame_count: 60_000, ..SynthMovSpec::default() });
    let long_mov_path = temp.write("ZZ-TEST-long.mov", &long_mov_bytes);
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

    // Phase 2 : annulations de fils utsushi-analyze-child en plein démux MOV + survie du principal (delta == 0).
    let supervisor = Supervisor::new().expect("job object");
    let long_mov_file = open_file(&long_mov_path);
    let healthy_file = open_file(&mp4_path);

    for _ in 0..4 {
        run_child_cancel_and_survival_cycle(&supervisor, &long_mov_file, &healthy_file);
    }
    let baseline_child = stable_handle_count();

    for _ in 0..12 {
        run_child_cancel_and_survival_cycle(&supervisor, &long_mov_file, &healthy_file);
    }
    let after_12_child = stable_handle_count();

    assert_eq!(
        after_12_child, baseline_child,
        "delta de poignées fils MOV non nul à 12 cycles : baseline={baseline_child}, after_12={after_12_child}"
    );
}
