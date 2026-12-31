//! Perte du GPU en lecture (#26) : le moteur avec les vrais fils et le vrai rendu hors écran. La perte est simulée par
//! `ID3D12Device5::RemoveDevice`, qui ne touche que ce processus : D3D12 y partage un seul périphérique par carte, donc un
//! seul test à la fois (`--test-threads=1`, `scripts/verify.ps1`).
#![cfg(windows)]

mod commun;
mod f2d4_commun;

use std::path::{Path, PathBuf};
use std::time::Duration;

use commun::*;
use f2d4_commun::direct_children;
use utsushi_app::engine::{Command, Event};
use utsushi_ui::ErrorKind;

fn play(harness: &mut Harness, path: &Path) {
    harness.open(path);
    let events = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(events.last().is_some_and(is_started), "lecture non démarrée : {events:?}");
}

/// Lit un peu puis renvoie la dernière position annoncée.
fn position_after(harness: &Harness, time: Duration) -> i64 {
    *positions(&harness.collect(time)).last().expect("la lecture avance")
}

/// La lecture a repris à `before`, sans erreur ni seconde annonce d'ouverture, et avance encore.
fn assert_resumed(events: &[Event], before: i64) {
    assert!(!events.iter().any(|e| is_failed(e) || is_started(e)), "{events:?}");
    let positions = positions(events);
    let first = *positions.first().expect("une image après la perte");
    // La position n'est annoncée que tous les 250 ms de vidéo.
    assert!((before..=before + 700_000).contains(&first), "reprise à {first}, perte vers {before}");
    assert!(*positions.last().expect("position") >= first + 500_000, "la lecture n'avance plus : {positions:?}");
}

fn mkv_fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ZZ-TEST-s3-h264-ac3.mkv")
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_playing_video_when_the_gpu_is_lost_then_it_resumes_at_the_same_place() {
    let mut harness = Harness::new();
    play(&mut harness, &video(LONG));
    let before = position_after(&harness, Duration::from_millis(1500));
    harness.engine.send(Command::LoseGpu);
    assert_resumed(&harness.collect(Duration::from_secs(4)), before);
}

/// MKV : deux fils vidéo reliés par un tube, plus le fils du son (muet ici) ; tous repartent, aucun ne reste en trop.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_an_mkv_with_sound_when_the_gpu_is_lost_then_it_resumes_with_its_sound_and_no_extra_process() {
    let mut harness = Harness::new();
    harness.engine.send(Command::Volume(0));
    play(&mut harness, &mkv_fixture());
    let before = position_after(&harness, Duration::from_millis(500));
    let children = direct_children().len();
    harness.engine.send(Command::LoseGpu);
    let events = harness.collect(Duration::from_millis(2500));
    assert_resumed(&events, before);
    assert!(!events.iter().any(|e| matches!(e, Event::AudioNotice { .. })), "{events:?}");
    assert_eq!(direct_children().len(), children, "{:?}", direct_children());
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_paused_video_when_the_gpu_is_lost_then_the_same_image_comes_back_and_it_stays_paused() {
    let mut harness = Harness::new();
    play(&mut harness, &video(LONG));
    harness.collect(Duration::from_millis(500));
    harness.engine.send(Command::Pause);
    harness.seek(8_000_000);
    let shown = positions(&harness.collect(Duration::from_millis(1500)));
    assert_eq!(shown.last(), Some(&8_000_000));
    harness.engine.send(Command::LoseGpu);
    let events = harness.collect(Duration::from_secs(3));
    assert!(!events.iter().any(is_failed), "{events:?}");
    assert_eq!(positions(&events), vec![8_000_000], "l'image de la pause, une seule fois");
    harness.engine.send(Command::Resume);
    assert!(position_after(&harness, Duration::from_secs(1)) > 8_000_000);
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_seek_sent_just_after_the_loss_when_it_recovers_then_the_seek_target_is_shown() {
    let mut harness = Harness::new();
    play(&mut harness, &video(LONG));
    harness.collect(Duration::from_millis(500));
    harness.engine.send(Command::LoseGpu);
    harness.seek(12_000_000);
    let serial = harness.serial();
    let events = harness.collect(Duration::from_secs(3));
    assert!(!events.iter().any(is_failed), "{events:?}");
    let first = events.iter().find_map(|e| match e {
        Event::Position { us, serial: s } if *s == serial => Some(*us),
        _ => None,
    });
    assert_eq!(first, Some(12_000_000), "{events:?}");
}

/// Seconde perte avant la première image de la reprise, puis une troisième : le nombre d'essais est borné, l'erreur est
/// lisible, et rouvrir le fichier relit.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_repeated_losses_when_the_limit_is_reached_then_a_readable_error_comes_and_reopening_plays() {
    let mut harness = Harness::new();
    play(&mut harness, &video(LONG));
    let before = position_after(&harness, Duration::from_millis(1500));
    harness.engine.send(Command::LoseGpu);
    std::thread::sleep(Duration::from_millis(100));
    harness.engine.send(Command::LoseGpu);
    assert_resumed(&harness.collect(Duration::from_secs(4)), before);

    harness.engine.send(Command::LoseGpu);
    let events = harness.wait_for(WAIT, is_failed);
    assert_eq!(failure_kind(&events), Some(ErrorKind::DisplayFault), "{events:?}");
    assert!(harness.collect(Duration::from_secs(1)).is_empty(), "une seule erreur, puis plus rien");
    assert!(direct_children().iter().all(|(_, name)| !name.starts_with("utsushi-decode")), "{:?}", direct_children());

    play(&mut harness, &video(LONG));
    position_after(&harness, Duration::from_secs(1));
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_the_gpu_lost_with_no_file_playing_when_a_file_is_opened_then_it_plays_without_error() {
    let mut harness = Harness::new();
    play(&mut harness, &video(SHORT));
    harness.engine.send(Command::Close);
    harness.engine.send(Command::LoseGpu);
    harness.engine.send(Command::Resize { width: 800, height: 450 });
    assert!(!harness.collect(Duration::from_millis(500)).iter().any(is_failed), "rien ne jouait : aucune erreur");
    play(&mut harness, &video(SHORT));
    position_after(&harness, Duration::from_secs(1));
}
