//! Tests du confinement AppContainer sur le vrai binaire `utsushi-analyze-child.exe` (lot D10.1 : CD1, CD8, CD11, CD15).
#![cfg(windows)]

use std::fs::{self, File};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use utsushi_analyze::corpus::{reference_file, reference_info};
use utsushi_ipc::{Message, Peer, Role};
use utsushi_process::{
    AppContainerProfile, ChildSpec, Confinement, Event, Failure, Policies, SpawnError, Supervisor, Timeouts,
    ensure_appcontainer_profile, profile_ac_dir,
};

const WAIT: Duration = Duration::from_secs(15);

fn supervisor() -> &'static Supervisor {
    static SUPERVISOR: OnceLock<Supervisor> = OnceLock::new();
    SUPERVISOR.get_or_init(|| Supervisor::new().expect("job object"))
}

struct StagedAnalyze(PathBuf);

impl StagedAnalyze {
    fn stage(tag: &str) -> Self {
        let profile = AppContainerProfile::ANALYZE;
        ensure_appcontainer_profile(&profile).expect("profil analyze");
        let dir = profile_ac_dir(&profile).expect("AC").join(format!("ZZ-TEST-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dossier stage");
        let dst = dir.join("utsushi-analyze-child.exe");
        fs::copy(env!("CARGO_BIN_EXE_utsushi-analyze-child"), &dst).expect("copie binaire");
        Self(dir)
    }

    fn exe(&self) -> PathBuf {
        self.0.join("utsushi-analyze-child.exe")
    }
}

impl Drop for StagedAnalyze {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn analyze_child_runs_in_appcontainer_and_probes_reference_mp4() {
    let staged = StagedAnalyze::stage("analyze-cd1-cd15");
    let temp = std::env::temp_dir().join(format!("ZZ-TEST-analyze-ac-{}.mp4", std::process::id()));
    fs::write(&temp, reference_file()).expect("mp4 reference");
    let file = File::open(&temp).expect("open mp4");

    let spec = ChildSpec {
        exe: staged.exe(),
        args: Vec::new(),
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::ANALYZE),
    };
    let mut child =
        supervisor().spawn(&spec, Peer::Analyze, Timeouts::default()).expect("spawn analyze en AppContainer");

    // CD1 : jeton AppContainer sans capacite et integrite basse.
    let tok = child.inspect_token().expect("inspect_token");
    assert!(tok.is_app_container, "CD1 : utsushi-analyze-child doit tourner en AppContainer");
    assert_eq!(tok.capability_count, 0, "CD1 : zero capacite");
    assert_eq!(tok.integrity_rid, 0x1000, "CD1 : Low IL");

    assert_eq!(child.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Analyze })));
    child.open(&file, 1, 0).expect("open");
    assert_eq!(child.next_event(WAIT), Some(Event::Message(Message::Probe(reference_info()))));
    assert_eq!(child.next_event(WAIT), Some(Event::Failed(Failure::Exited(0))));

    drop(file);
    let _ = fs::remove_file(&temp);
}

#[test]
fn analyze_child_in_unreadable_portable_folder_is_refused_fail_closed() {
    let blocked_dir = std::env::temp_dir().join(format!("ZZ-TEST-analyze-portable-bloque-{}", std::process::id()));
    let _ = fs::remove_dir_all(&blocked_dir);
    fs::create_dir_all(&blocked_dir).expect("blocked dir");
    let blocked_exe = blocked_dir.join("utsushi-analyze-child.exe");
    fs::copy(env!("CARGO_BIN_EXE_utsushi-analyze-child"), &blocked_exe).expect("copy");

    let spec = ChildSpec {
        exe: blocked_exe,
        args: Vec::new(),
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::ANALYZE),
    };
    let err = supervisor().spawn(&spec, Peer::Analyze, Timeouts::default()).expect_err("CD8/CD11 : refus attendu");
    assert_eq!(err, SpawnError::ExecutableUnreadableByAppContainer);
    assert!(!err.to_string().contains("ZZ-TEST-analyze-portable-bloque"));

    let _ = fs::remove_dir_all(&blocked_dir);
}
