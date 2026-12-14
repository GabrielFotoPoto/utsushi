//! Tests du confinement AppContainer sur le vrai binaire `utsushi-decode.exe` (lot D10.2 : CD1, CD7, CD8, CD11, CD12, CD15).
#![cfg(windows)]

mod commun;

use std::fs::{self, File};
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use utsushi_ipc::{Message, Peer, Role, SeekMode};
use utsushi_media::synth::{Spec, VideoCodec};
use utsushi_process::{
    AppContainerProfile, ChildSpec, Confinement, Event, Policies, SpawnError, Supervisor, Timeouts,
    ensure_appcontainer_profile, profile_ac_dir,
};

const WAIT: Duration = Duration::from_secs(15);

fn supervisor() -> &'static Supervisor {
    static SUPERVISOR: OnceLock<Supervisor> = OnceLock::new();
    SUPERVISOR.get_or_init(|| Supervisor::new().expect("job object"))
}

struct StagedDecode(PathBuf);

impl StagedDecode {
    fn stage(tag: &str) -> Self {
        let profile = AppContainerProfile::DECODE;
        ensure_appcontainer_profile(&profile).expect("profil decode");
        let dir = profile_ac_dir(&profile).expect("AC").join(format!("ZZ-TEST-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dossier stage");
        let dst = dir.join("utsushi-decode.exe");
        fs::copy(env!("CARGO_BIN_EXE_utsushi-decode"), &dst).expect("copie binaire");
        Self(dir)
    }

    fn exe(&self) -> PathBuf {
        self.0.join("utsushi-decode.exe")
    }
}

impl Drop for StagedDecode {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn decode_child_runs_in_appcontainer_and_completes_handshake() {
    let staged = StagedDecode::stage("decode-cd1-cd15");
    let spec = ChildSpec {
        exe: staged.exe(),
        args: vec!["--luid".into(), "1".into()],
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::DECODE),
    };
    let mut child = supervisor().spawn(&spec, Peer::Decode, Timeouts::default()).expect("spawn decode en AppContainer");

    // CD1 : jeton AppContainer sans capacite et integrite basse.
    let tok = child.inspect_token().expect("inspect_token");
    assert!(tok.is_app_container, "CD1 : utsushi-decode doit tourner en AppContainer");
    assert_eq!(tok.capability_count, 0, "CD1 : zero capacite");
    assert_eq!(tok.integrity_rid, 0x1000, "CD1 : Low IL");

    assert_eq!(child.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Decode })));
    child.stop();
}

#[test]
fn decode_child_in_unreadable_portable_folder_is_refused_fail_closed() {
    let blocked_dir = std::env::temp_dir().join(format!("ZZ-TEST-decode-portable-bloque-{}", std::process::id()));
    let _ = fs::remove_dir_all(&blocked_dir);
    fs::create_dir_all(&blocked_dir).expect("blocked dir");
    let blocked_exe = blocked_dir.join("utsushi-decode.exe");
    fs::copy(env!("CARGO_BIN_EXE_utsushi-decode"), &blocked_exe).expect("copy");

    let spec = ChildSpec {
        exe: blocked_exe,
        args: vec!["--luid".into(), "1".into()],
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::DECODE),
    };
    let err = supervisor().spawn(&spec, Peer::Decode, Timeouts::default()).expect_err("CD8/CD11 : refus attendu");
    assert_eq!(err, SpawnError::ExecutableUnreadableByAppContainer);
    assert!(!err.to_string().contains("ZZ-TEST-decode-portable-bloque"));

    let _ = fs::remove_dir_all(&blocked_dir);
}

#[cfg(not(feature = "dev-diag"))]
#[test]
fn decode_binary_rejects_diag_argument_in_shipped_build() {
    let diag = std::env::temp_dir().join(format!("ZZ-TEST-diag-{}.log", std::process::id()));
    let _ = fs::remove_file(&diag);

    let status = Command::new(env!("CARGO_BIN_EXE_utsushi-decode"))
        .args(["--luid", "1", "--diag"])
        .arg(&diag)
        .status()
        .expect("lancement utsushi-decode");

    assert!(!status.success(), "CD12 : --diag doit etre rejete hors feature dev-diag");
    assert!(!diag.exists(), "CD12 : aucun fichier --diag ne doit etre cree sur le disque");
}

#[test]
#[ignore = "exige un GPU (poste local, CD7)"]
fn decode_child_in_appcontainer_decodes_h264_and_30_seeks_matching_unconfined() {
    let luid = commun::default_luid();
    let spec = Spec::new(VideoCodec::H264, 640, 360, 30, 150);
    let path = commun::video(spec);
    let file_ref = File::open(&path).expect("open mp4 ref");

    // 1. Premiere image de reference hors AppContainer.
    let mut ref_child = commun::spawn_decoder(luid, Timeouts::default(), None);
    assert_eq!(ref_child.next_event(commun::WAIT), Some(Event::Message(Message::Hello { role: Role::Decode })));
    ref_child.open(&file_ref, 1, 0).expect("open ref");
    let ref_pool = match ref_child.next_event(commun::WAIT) {
        Some(Event::Message(Message::PoolInit(pool))) => pool,
        other => panic!("PoolInit ref attendu, recu {other:?}"),
    };
    let mut ref_viewer = commun::Viewer::try_open(&ref_pool, &ref_child, commun::FENCE_ACCESS).expect("viewer ref");
    let ref_y = match ref_child.next_event(commun::WAIT) {
        Some(Event::Message(Message::FrameReady { slot, fence_val, .. })) => {
            ref_viewer.wait_fence(fence_val);
            ref_child.fence_signaled(fence_val);
            ref_viewer.read(slot as usize).luma
        }
        other => panic!("FrameReady ref attendu, recu {other:?}"),
    };
    ref_child.stop();

    // 2. Meme video decodee sous AppContainer (profil DECODE) + 30 seeks.
    let staged = StagedDecode::stage("decode-cd7");
    let file_ac = File::open(&path).expect("open mp4 ac");
    let child_spec = ChildSpec {
        exe: staged.exe(),
        args: vec!["--luid".into(), format!("{luid:x}")],
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::DECODE),
    };
    let mut ac_child =
        supervisor().spawn(&child_spec, Peer::Decode, Timeouts::default()).expect("spawn decode AppContainer");
    let tok = ac_child.inspect_token().expect("inspect_token");
    assert!(tok.is_app_container && tok.capability_count == 0 && tok.integrity_rid == 0x1000);
    assert_eq!(ac_child.next_event(commun::WAIT), Some(Event::Message(Message::Hello { role: Role::Decode })));
    ac_child.open(&file_ac, 1, 0).expect("open ac");
    let ac_pool = match ac_child.next_event(commun::WAIT) {
        Some(Event::Message(Message::PoolInit(pool))) => pool,
        other => panic!("PoolInit ac attendu, recu {other:?}"),
    };
    let mut ac_viewer = commun::Viewer::try_open(&ac_pool, &ac_child, commun::FENCE_ACCESS).expect("viewer ac");
    let (first_slot, first_fence, ac_y) = match ac_child.next_event(commun::WAIT) {
        Some(Event::Message(Message::FrameReady { slot, fence_val, .. })) => {
            ac_viewer.wait_fence(fence_val);
            ac_child.fence_signaled(fence_val);
            let y = ac_viewer.read(slot as usize).luma;
            (slot, fence_val, y)
        }
        other => panic!("FrameReady ac attendu, recu {other:?}"),
    };
    assert_eq!(ac_y, ref_y, "CD7 : la premiere image sous AppContainer doit etre identique a la reference");
    ac_child.send(Message::FrameRelease { epoch: 1, slot: first_slot, fence_val: first_fence }).expect("release");

    for seek_idx in 1..=30u32 {
        let epoch = seek_idx + 1;
        let target_us = i64::from((seek_idx % 4) + 1) * 1_000_000;
        ac_child.seek(epoch, SeekMode::Precise, target_us).expect("seek");
        loop {
            match ac_child.next_event(commun::WAIT) {
                Some(Event::Message(Message::FrameReady { epoch: ev_epoch, slot, fence_val, pts_us }))
                    if ev_epoch == epoch =>
                {
                    assert!(pts_us >= target_us, "seek {seek_idx} : pts {pts_us} < {target_us}");
                    ac_viewer.wait_fence(fence_val);
                    ac_child.fence_signaled(fence_val);
                    ac_child.send(Message::FrameRelease { epoch, slot, fence_val }).expect("release");
                    break;
                }
                Some(Event::Message(Message::FrameReady { .. })) => {}
                other => panic!("seek {seek_idx} : FrameReady attendu, recu {other:?}"),
            }
        }
    }
    ac_child.stop();
}
