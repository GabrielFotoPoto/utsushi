//! Lot son S.3, de bout en bout : le moteur avec les vrais fils (analyse, décodage, **son**), le vrai rendu GPU (hors
//! écran) et des vidéos H.264 de synthèse avec piste audio (`tests/fixtures/`, signal fictif à -40 dB).
//! Tests `#[ignore]` comme `moteur.rs` : ils exigent un GPU et les fils construits (`scripts/verify.ps1`).
#![cfg(windows)]
#![allow(unsafe_code)]

mod commun;
mod f2d4_commun;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use commun::*;
use f2d4_commun::{direct_children, wait_for_zero_children};
use utsushi_app::engine::{Command, Event};
use utsushi_ui::ErrorKind;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};

fn fixture(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join(name);
    assert!(path.is_file(), "fixture manquante : {}", path.display());
    path
}

fn audio_notices(events: &[Event]) -> Vec<ErrorKind> {
    events
        .iter()
        .filter_map(|e| if let Event::AudioNotice { error, .. } = e { Some(error.kind) } else { None })
        .collect()
}

fn audio_children() -> Vec<u32> {
    direct_children().into_iter().filter_map(|(pid, name)| name.starts_with("utsushi-audio").then_some(pid)).collect()
}

fn open_and_start(harness: &mut Harness, name: &str) {
    harness.open(&fixture(name));
    let events = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(is_started(events.last().expect("événement")), "lecture non démarrée : {events:?}");
}

/// Critère 1 : GIVEN une vidéo H.264 avec piste AAC (`ZZ-TEST-s3-h264-aac.mp4`) WHEN on la lit THEN le fil audio
/// confiné tourne pendant la lecture, la vidéo avance sans avis d'erreur et le fil s'arrête à la fermeture.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn critere_1_h264_aac_plays_with_audio_child_and_stops_cleanly() {
    let mut harness = Harness::new();
    open_and_start(&mut harness, "ZZ-TEST-s3-h264-aac.mp4");
    let events = harness.collect(Duration::from_millis(1200));
    assert!(audio_notices(&events).is_empty(), "aucun avis d'erreur audio attendu : {events:?}");
    assert!(!positions(&events).is_empty(), "la vidéo doit avancer : {events:?}");
    assert_eq!(audio_children().len(), 1, "un fils utsushi-audio doit tourner pendant la lecture");

    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(10)), "processus restants : {:?}", direct_children());
    assert!(audio_children().is_empty());
}

/// Critère 2 : GIVEN une vidéo H.264 avec piste AC-3 (`ZZ-TEST-s3-h264-ac3.mkv`) WHEN on l'ouvre THEN la vidéo
/// continue de se lire sans plantage et un avis `UnsupportedAudioAc3` s'affiche une fois.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn critere_2_h264_ac3_plays_video_without_sound_and_emits_notice() {
    let mut harness = Harness::new();
    harness.open(&fixture("ZZ-TEST-s3-h264-ac3.mkv"));
    let events = harness.wait_for(WAIT, |e| matches!(e, Event::AudioNotice { .. }) || is_failed(e));
    assert_eq!(audio_notices(&events), [ErrorKind::UnsupportedAudioAc3], "{events:?}");
    assert!(failure_kind(&events).is_none(), "la vidéo ne doit pas échouer : {events:?}");

    let mut all = events;
    all.extend(harness.collect(Duration::from_millis(1200)));
    assert!(all.iter().any(is_started), "première image attendue : {all:?}");
    assert!(!positions(&all).is_empty(), "la vidéo doit avancer malgré l'absence de son : {all:?}");
    assert!(failure_kind(&all).is_none(), "{all:?}");

    harness.engine.send(Command::Pause);
    harness.engine.send(Command::Resume);
    harness.seek(1_000_000);
    let after = harness.collect(Duration::from_millis(1000));
    assert!(failure_kind(&after).is_none(), "{after:?}");
    assert!(audio_notices(&after).is_empty(), "un seul avis par fichier : {after:?}");

    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(10)), "processus restants : {:?}", direct_children());
}

/// Critère 3 : GIVEN une vidéo H.264+AAC en cours de lecture WHEN pause, saut, reprise et fermeture THEN
/// le fil audio suit et à la fermeture il ne reste aucun processus orphelin.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn critere_3_pause_seek_resume_and_close_leave_no_orphans() {
    let mut harness = Harness::new();
    open_and_start(&mut harness, "ZZ-TEST-s3-h264-aac.mp4");
    harness.engine.send(Command::Pause);
    let _ = harness.collect(Duration::from_millis(400));
    assert_eq!(audio_children().len(), 1, "le fils audio reste vivant pendant la pause");

    harness.seek(1_000_000);
    harness.engine.send(Command::Resume);
    let resumed = harness.collect(Duration::from_millis(1000));
    assert!(audio_notices(&resumed).is_empty(), "{resumed:?}");
    assert!(failure_kind(&resumed).is_none(), "{resumed:?}");
    assert!(!positions(&resumed).is_empty(), "la vidéo doit reprendre après pause+seek : {resumed:?}");

    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(10)), "processus restants : {:?}", direct_children());
    assert!(audio_children().is_empty());
}

/// Critère 4 : GIVEN une vidéo H.264+AAC en lecture dans le moteur réel WHEN le fils `utsushi-audio` est tué
/// de l'extérieur THEN la vidéo continue d'avancer sans `Event::Failed` et la panne est attribuée au son
/// (`ErrorKind::AudioStopped`).
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn critere_4_killed_audio_child_does_not_stop_video_in_real_engine() {
    let mut harness = Harness::new();
    open_and_start(&mut harness, "ZZ-TEST-s3-h264-aac.mp4");
    let _ = harness.collect(Duration::from_millis(300));

    let pids = audio_children();
    assert_eq!(pids.len(), 1, "le fils audio doit être actif avant le crash simulé");
    for pid in pids {
        // SAFETY : terminaison volontaire du processus fils audio de ce test.
        if let Ok(handle) = unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) } {
            unsafe {
                let _ = TerminateProcess(handle, 99);
                let _ = CloseHandle(handle);
            }
        }
    }

    let deadline = Instant::now() + WAIT;
    let mut all = Vec::new();
    while Instant::now() < deadline {
        let batch = harness.collect(Duration::from_millis(200));
        let got_notice = audio_notices(&batch).contains(&ErrorKind::AudioStopped);
        all.extend(batch);
        if got_notice {
            break;
        }
    }
    assert!(
        audio_notices(&all).contains(&ErrorKind::AudioStopped),
        "avis AudioStopped attendu après crash du fils audio : {all:?}"
    );
    assert!(failure_kind(&all).is_none(), "la vidéo ne doit pas échouer : {all:?}");

    // La vidéo continue d'avancer après le crash du fils audio.
    let after = harness.collect(Duration::from_millis(1000));
    assert!(failure_kind(&after).is_none(), "aucun échec vidéo après crash audio : {after:?}");
    assert!(!positions(&after).is_empty(), "la vidéo doit continuer d'avancer sans son : {after:?}");

    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(10)), "processus restants : {:?}", direct_children());
}
