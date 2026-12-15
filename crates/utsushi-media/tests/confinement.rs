//! Tests du confinement AppContainer sur le vrai binaire `utsushi-decode.exe` (lot D10.2 : CD1, CD7, CD8, CD11, CD12, CD15).
#![cfg(windows)]
#![allow(unsafe_code)]

mod commun;

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use utsushi_ipc::{Message, Peer, Role, SeekMode};
use utsushi_media::synth::{Spec, VideoCodec};
use utsushi_process::{
    AppContainerProfile, ChildSpec, Confinement, Event, Policies, SpawnError, Supervisor, Timeouts,
    ensure_appcontainer_profile, profile_ac_dir,
};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertStringSidToSidW, GetEffectiveRightsFromAclW,
    GetNamedSecurityInfoW, SE_FILE_OBJECT, TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
};
use windows::Win32::Security::Isolation::DeriveAppContainerSidFromAppContainerName;
use windows::Win32::Security::{ACL, DACL_SECURITY_INFORMATION, FreeSid, PSECURITY_DESCRIPTOR, PSID};
use windows::Win32::Storage::FileSystem::{FILE_GENERIC_EXECUTE, FILE_GENERIC_READ};
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

const WAIT: Duration = Duration::from_secs(15);

fn supervisor() -> &'static Supervisor {
    static SUPERVISOR: OnceLock<Supervisor> = OnceLock::new();
    SUPERVISOR.get_or_init(|| Supervisor::new().expect("job object"))
}

struct StagedDecode(PathBuf);

impl StagedDecode {
    fn stage(tag: &str) -> Self {
        Self::stage_for(tag, &AppContainerProfile::DECODE)
    }

    fn stage_for(tag: &str, profile: &AppContainerProfile) -> Self {
        ensure_appcontainer_profile(profile).expect("profil");
        let dir = profile_ac_dir(profile).expect("AC").join(format!("ZZ-TEST-{tag}-{}", std::process::id()));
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

fn read_dacl_sddl(path: &Path) -> String {
    let wide = HSTRING::from(path.as_os_str());
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    // SAFETY : lecture seule de la DACL d'un chemin existant ; `sd` est libere par `LocalFree`.
    unsafe {
        let err = GetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut dacl),
            None,
            &mut sd,
        );
        assert_eq!(err.0, 0, "GetNamedSecurityInfoW a echoue");
        let mut sddl = PWSTR::null();
        let mut sddl_len = 0u32;
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd,
            1, // SDDL_REVISION_1
            DACL_SECURITY_INFORMATION,
            &mut sddl,
            Some(&mut sddl_len),
        )
        .expect("ConvertSecurityDescriptorToStringSecurityDescriptorW");
        let out = sddl.to_string().expect("SDDL UTF-8");
        let _ = LocalFree(Some(HLOCAL(sddl.0.cast())));
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        out
    }
}

fn effective_rights_for_sid(path: &Path, sid: PSID) -> u32 {
    let wide_path = HSTRING::from(path.as_os_str());
    // SAFETY : lecture seule de la DACL d'un chemin existant pour un SID valide ; `sd` est libere par `LocalFree`.
    unsafe {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let err = GetNamedSecurityInfoW(
            PCWSTR(wide_path.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut dacl),
            None,
            &mut sd,
        );
        assert_eq!(err.0, 0, "GetNamedSecurityInfoW a echoue");
        let trustee = TRUSTEE_W {
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: PWSTR(sid.0.cast()),
            ..Default::default()
        };
        let mut access = 0u32;
        let eff = GetEffectiveRightsFromAclW(dacl, &trustee, &mut access);
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        assert_eq!(eff.0, 0, "GetEffectiveRightsFromAclW a echoue");
        access
    }
}

fn effective_rights_for_profile(path: &Path, profile: &AppContainerProfile) -> u32 {
    ensure_appcontainer_profile(profile).expect("profil");
    let wide_profile = HSTRING::from(profile.name());
    // SAFETY : derivation en lecture seule du SID du profil ; libere par `FreeSid` avant retour.
    unsafe {
        let sid: PSID = DeriveAppContainerSidFromAppContainerName(&wide_profile).expect("DeriveAppContainerSid");
        let access = effective_rights_for_sid(path, sid);
        FreeSid(sid);
        access
    }
}

fn effective_rights_for_all_app_packages(path: &Path) -> u32 {
    let mut sid = PSID::default();
    // SAFETY : conversion du SID bien connu `S-1-15-2-1` (ALL APPLICATION PACKAGES) ; libere par `LocalFree`.
    unsafe {
        ConvertStringSidToSidW(w!("S-1-15-2-1"), &mut sid).expect("ConvertStringSidToSidW");
        let access = effective_rights_for_sid(path, sid);
        let _ = LocalFree(Some(HLOCAL(sid.0)));
        access
    }
}

#[test]
fn decode_child_in_unreadable_portable_folder_is_refused_fail_closed() {
    const READ_OR_EXECUTE: u32 = FILE_GENERIC_READ.0 | FILE_GENERIC_EXECUTE.0;

    let profile = AppContainerProfile::DECODE;
    let blocked_dir = std::env::temp_dir().join(format!("ZZ-TEST-decode-portable-bloque-{}", std::process::id()));
    let _ = fs::remove_dir_all(&blocked_dir);
    fs::create_dir_all(&blocked_dir).expect("blocked dir");
    let blocked_exe = blocked_dir.join("utsushi-decode.exe");
    fs::copy(env!("CARGO_BIN_EXE_utsushi-decode"), &blocked_exe).expect("copy");

    let eff_profile = effective_rights_for_profile(&blocked_exe, &profile);
    assert_eq!(
        eff_profile & READ_OR_EXECUTE,
        0,
        "precondition CD11 : le profil decode ne doit pas avoir lecture/execution"
    );
    let eff_all_app = effective_rights_for_all_app_packages(&blocked_exe);
    assert_eq!(
        eff_all_app & READ_OR_EXECUTE,
        0,
        "precondition CD11 : ALL APPLICATION PACKAGES ne doit pas avoir lecture/execution"
    );
    let dir_dacl_before = read_dacl_sddl(&blocked_dir);
    let exe_dacl_before = read_dacl_sddl(&blocked_exe);

    let spec = ChildSpec {
        exe: blocked_exe.clone(),
        args: vec!["--luid".into(), "1".into()],
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(profile),
    };
    let err = supervisor().spawn(&spec, Peer::Decode, Timeouts::default()).expect_err("CD8/CD11 : refus attendu");
    assert_eq!(err, SpawnError::ExecutableUnreadableByAppContainer, "CD11 : erreur typee attendue, recu {err:?}");
    let dir_dacl_after = read_dacl_sddl(&blocked_dir);
    let exe_dacl_after = read_dacl_sddl(&blocked_exe);
    assert_eq!(dir_dacl_before, dir_dacl_after, "CD11 : la DACL du dossier ne doit jamais etre modifiee");
    assert_eq!(exe_dacl_before, exe_dacl_after, "CD11 : la DACL de l'executable ne doit jamais etre modifiee");
    assert!(!err.to_string().contains("ZZ-TEST-decode-portable-bloque"), "CD11 : aucun chemin dans l'erreur");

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
fn packet_channel_refuses_unconfined_launch() {
    let out = Command::new(env!("CARGO_BIN_EXE_utsushi-decode"))
        .args(["--luid", "1", "--packet-channel"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output()
        .expect("lancement utsushi-decode --packet-channel hors AppContainer");

    assert_eq!(
        out.status.code(),
        Some(3),
        "bloquant 1 : --packet-channel doit refuser un lancement hors AppContainer avec le code 3"
    );
    assert!(out.stdout.is_empty(), "bloquant 1 : aucune sortie attendue avant refus de confinement");
}

#[test]
fn packet_channel_refuses_wrong_appcontainer_profile() {
    // Lance le vrai binaire utsushi-decode --packet-channel dans le MAUVAIS profil AppContainer (`utsushi.analyze`) :
    // le role du processus est verifie par le SID AppContainer noyau (`TokenAppContainerSid`), jamais autodeclare.
    let staged = StagedDecode::stage_for("packet-wrong-profile", &AppContainerProfile::ANALYZE);
    let spec = ChildSpec {
        exe: staged.exe(),
        args: vec!["--luid".into(), "1".into(), "--packet-channel".into()],
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::ANALYZE),
    };
    let mut child =
        supervisor().spawn(&spec, Peer::Decode, Timeouts::default()).expect("spawn sous mauvais profil AppContainer");
    let tok = child.inspect_token().expect("inspect_token");
    assert!(tok.is_app_container, "le processus de test tourne bien en AppContainer");
    assert!(child.matches_profile(&AppContainerProfile::ANALYZE).expect("matches analyze"));
    assert!(!child.matches_profile(&AppContainerProfile::DECODE).expect("does not match decode"));

    match child.next_event(WAIT) {
        Some(Event::Failed(utsushi_process::Failure::IncompatibleHandshake(Some(3))))
        | Some(Event::Failed(utsushi_process::Failure::Exited(3))) => {}
        other => panic!("bloquant 1 : refus code 3 attendu sous profil utsushi.analyze, recu {other:?}"),
    }
    child.stop();
}

#[test]
fn packet_channel_in_unreadable_portable_folder_is_refused_fail_closed() {
    let blocked_dir = std::env::temp_dir().join(format!("ZZ-TEST-packet-portable-bloque-{}", std::process::id()));
    let _ = fs::remove_dir_all(&blocked_dir);
    fs::create_dir_all(&blocked_dir).expect("blocked dir");
    let blocked_exe = blocked_dir.join("utsushi-decode.exe");
    fs::copy(env!("CARGO_BIN_EXE_utsushi-decode"), &blocked_exe).expect("copy");

    let dir_dacl_before = read_dacl_sddl(&blocked_dir);
    let exe_dacl_before = read_dacl_sddl(&blocked_exe);

    let err = supervisor()
        .spawn_packet_decode(blocked_exe.clone(), 1, None)
        .expect_err("bloquant 1 / CD11 : refus attendu pour dossier portable illisible");
    assert_eq!(err, SpawnError::ExecutableUnreadableByAppContainer);
    assert_eq!(dir_dacl_before, read_dacl_sddl(&blocked_dir), "DACL dossier inchangee");
    assert_eq!(exe_dacl_before, read_dacl_sddl(&blocked_exe), "DACL executable inchangee");

    let _ = fs::remove_dir_all(&blocked_dir);
}

#[test]
fn packet_channel_runs_confined_in_decode_appcontainer_profile() {
    let staged = StagedDecode::stage("packet-decode-profile");
    let mut child = supervisor()
        .spawn_packet_decode(staged.exe(), 1, None)
        .expect("spawn_packet_decode en AppContainer utsushi.decode");

    let tok = child.inspect_token().expect("inspect_token");
    assert!(tok.is_app_container, "CD1 : --packet-channel doit tourner en AppContainer");
    assert_eq!(tok.capability_count, 0, "CD1 : zero capacite");
    assert_eq!(tok.integrity_rid, 0x1000, "CD1 : Low IL");
    assert!(
        child.matches_profile(&AppContainerProfile::DECODE).expect("matches decode"),
        "bloquant 1 : le jeton noyau doit correspondre a utsushi.decode"
    );
    assert!(
        !child.matches_profile(&AppContainerProfile::ANALYZE).expect("not analyze"),
        "bloquant 1 : le jeton noyau ne doit pas correspondre a utsushi.analyze"
    );

    // Ferme stdin et attend la fin : avec --luid 1 (adaptateur inexistant), le fils passe le controle
    // AppContainer (ne renvoie PAS le code 3) et echoue ensuite sur Gpu::new(1) avec le code 1.
    drop(child.take_io());
    let exit_code = child.wait_exit(15_000).expect("fin du fils --packet-channel");
    assert_ne!(exit_code, 3, "bloquant 1 : le fils confine sous utsushi.decode doit passer le controle AppContainer");
    assert_eq!(exit_code, 1, "avec --luid 1, echec attendu dans run_packet_channel (code 1)");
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
