//! Lot son S.3a, de bout en bout : le moteur avec les vrais fils (analyse, décodage, **son**), le vrai rendu GPU (hors
//! écran) et des vidéos de synthèse avec piste audio (`tests/fixtures/`, signal à -40 dB). Tests `#[ignore]` comme
//! ceux de `moteur.rs` : ils exigent un GPU et les fils construits (`scripts/verify.ps1`). Le son passe par le
//! périphérique de sortie par défaut ; sans périphérique, l'avis `NoDevice` est attendu à la place du son.
#![cfg(windows)]

mod commun;
mod f2d4_commun;

use std::path::PathBuf;
use std::time::Duration;

use commun::*;
use f2d4_commun::{direct_children, wait_for_zero_children};
use utsushi_app::engine::{Command, Event};
use utsushi_app::sound::SoundNotice;

fn fixture(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join(name);
    assert!(path.is_file(), "fixture manquante : {}", path.display());
    path
}

fn notices(events: &[Event]) -> Vec<SoundNotice> {
    events
        .iter()
        .filter_map(|e| if let Event::AudioUnavailable { notice, .. } = e { Some(*notice) } else { None })
        .collect()
}

fn audio_children() -> usize {
    direct_children().iter().filter(|(_, name)| name.starts_with("utsushi-audio")).count()
}

/// Ouvre `name` et attend la première image.
fn open_and_start(harness: &mut Harness, name: &str) {
    harness.open(&fixture(name));
    let events = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(is_started(events.last().expect("événement")), "lecture non démarrée : {events:?}");
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_video_with_an_aac_track_when_played_then_the_audio_child_runs_and_stops_with_the_file() {
    let mut harness = Harness::with_sound();
    open_and_start(&mut harness, "ZZ-TEST-s3-h264-aac.mp4");
    let events = harness.collect(Duration::from_millis(1500));
    // Jamais un refus ni une panne du son ; sans périphérique (machine de test muette), seulement `NoDevice`.
    assert!(notices(&events).iter().all(|n| *n == SoundNotice::NoDevice), "{events:?}");
    assert!(!positions(&events).is_empty(), "la vidéo doit avancer : {events:?}");
    if notices(&events).is_empty() {
        assert_eq!(audio_children(), 1, "le fil audio doit tourner pendant la lecture");
    }
    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(10)), "processus restants : {:?}", direct_children());
    assert_eq!(audio_children(), 0);
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_video_with_an_ac3_track_when_opened_then_it_plays_without_sound_and_says_so() {
    let mut harness = Harness::with_sound();
    harness.open(&fixture("ZZ-TEST-s3-h264-ac3.mkv"));
    let events = harness.wait_for(WAIT, |e| matches!(e, Event::AudioUnavailable { .. }) || is_failed(e));
    assert_eq!(notices(&events), [SoundNotice::UnsupportedAc3], "{events:?}");
    assert!(failure_kind(&events).is_none(), "la vidéo ne doit pas échouer : {events:?}");
    // La vidéo se lit pendant et après l'avis : première image, puis des positions qui avancent.
    let mut all = events;
    all.extend(harness.collect(Duration::from_millis(1500)));
    assert!(all.iter().any(is_started), "{all:?}");
    assert!(!positions(&all).is_empty(), "la vidéo doit avancer malgré l'absence de son : {all:?}");
    assert!(failure_kind(&all).is_none(), "{all:?}");
    // Pause, reprise et saut répondent comme sans son.
    harness.engine.send(Command::Pause);
    harness.engine.send(Command::Resume);
    harness.seek(1_000_000);
    let after = harness.collect(Duration::from_millis(1500));
    assert!(failure_kind(&after).is_none(), "{after:?}");
    assert!(notices(&after).is_empty(), "un seul avis par fichier : {after:?}");
    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(10)), "processus restants : {:?}", direct_children());
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_playing_video_when_paused_seeked_resumed_and_closed_then_the_audio_child_follows_without_leftovers() {
    let mut harness = Harness::with_sound();
    open_and_start(&mut harness, "ZZ-TEST-s3-h264-aac.mp4");
    harness.engine.send(Command::Pause);
    let _ = harness.collect(Duration::from_millis(400));
    // En pause le fils audio est vivant (le son est retenu, pas fermé) et la lecture ne bouge plus.
    let during = harness.collect(Duration::from_millis(1500));
    assert!(positions(&during).is_empty(), "la position change pendant la pause : {during:?}");
    harness.seek(1_500_000);
    harness.engine.send(Command::Resume);
    let after = harness.collect(Duration::from_millis(1500));
    assert!(failure_kind(&after).is_none(), "{after:?}");
    assert!(positions(&after).iter().any(|us| *us >= 1_400_000), "reprise après le saut : {after:?}");
    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(10)), "processus restants : {:?}", direct_children());
}
