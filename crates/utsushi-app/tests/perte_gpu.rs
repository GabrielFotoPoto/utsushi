//! Perte du GPU en lecture (#26) : le moteur avec les vrais fils et le vrai rendu hors écran. La perte est simulée par
//! `ID3D12Device5::RemoveDevice`, qui ne touche que ce processus : D3D12 y partage un seul périphérique par carte, donc un
//! seul test à la fois (`--test-threads=1`, `scripts/verify.ps1`).
#![cfg(windows)]

mod commun;
mod f2d4_commun;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use commun::*;
use f2d4_commun::direct_children;
use utsushi_app::audio::last_audio_block_telemetry;
use utsushi_app::engine::{Command, Event};
use utsushi_render::RenderError;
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

fn decoders() -> Vec<u32> {
    direct_children().into_iter().filter(|(_, name)| name.starts_with("utsushi-decode")).map(|(pid, _)| pid).collect()
}

/// Perd le GPU et attend le nouveau fils de décodage : le rendu est alors recréé et la perte suivante sera distincte.
fn lose_gpu_and_wait_for_the_new_decoder(harness: &Harness) {
    let before = decoders();
    harness.engine.send(Command::LoseGpu);
    let end = Instant::now() + WAIT;
    while !decoders().iter().any(|pid| !before.contains(pid)) {
        assert!(Instant::now() < end, "le décodage n'est pas relancé : {:?}", direct_children());
        std::thread::sleep(Duration::from_millis(5));
    }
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
    let (blocks, epoch, _) = last_audio_block_telemetry();
    assert!(blocks > 0, "le son doit jouer avant la perte");
    harness.engine.send(Command::LoseGpu);
    let events = harness.collect(Duration::from_millis(2500));
    assert_resumed(&events, before);
    // Seul le saut de la reprise change l'époque : un bloc envoyé avant, même reçu après la perte, garde l'ancienne.
    let (blocks_after, epoch_after, pts_us) = last_audio_block_telemetry();
    assert!(blocks_after > blocks && epoch_after > epoch, "aucun nouveau bloc de son : {epoch} puis {epoch_after}");
    assert!(pts_us >= before + 500_000, "le son n'avance plus : {pts_us}, perte vers {before}");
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

/// Capture d'image (#75) autour d'une perte : elle ne retient pas l'ancien périphérique, celle demandée juste après la
/// perte échoue sans arrêter la reprise, et la suivante rend la même image.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_captures_around_a_loss_when_the_gpu_is_lost_then_playback_recovers_and_captures_the_same_image() {
    let mut harness = Harness::new();
    play(&mut harness, &video(LONG));
    harness.engine.send(Command::Pause);
    harness.seek(8_000_000);
    harness.collect(Duration::from_millis(1500));
    let capture = |harness: &Harness| {
        let (reply, result) = std::sync::mpsc::channel();
        harness.engine.send(Command::Capture(reply));
        result.recv_timeout(WAIT).expect("réponse à la capture")
    };
    let before = capture(&harness).expect("capture avant la perte");
    assert!(before.bgra.chunks(4).any(|pixel| pixel != &before.bgra[..4]), "image unie");

    harness.engine.send(Command::LoseGpu);
    let during = capture(&harness);
    assert!(matches!(during, Err(RenderError::DeviceLost(_) | RenderError::NothingToShow)), "capture pendant la perte");
    let events = harness.collect(Duration::from_secs(3));
    assert!(!events.iter().any(is_failed), "{events:?}");
    assert_eq!(positions(&events), vec![8_000_000]);

    let after = capture(&harness).expect("capture après la reprise");
    assert!((after.width, after.height) == (before.width, before.height) && after.bgra == before.bgra, "autre image");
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
    lose_gpu_and_wait_for_the_new_decoder(&harness);
    harness.engine.send(Command::LoseGpu);
    assert_resumed(&harness.collect(Duration::from_secs(4)), before);

    harness.engine.send(Command::LoseGpu);
    let events = harness.wait_for(WAIT, is_failed);
    assert_eq!(failure_kind(&events), Some(ErrorKind::DisplayFault), "{events:?}");
    assert!(harness.collect(Duration::from_secs(1)).is_empty(), "une seule erreur, puis plus rien");
    assert!(decoders().is_empty(), "{:?}", direct_children());

    play(&mut harness, &video(LONG));
    position_after(&harness, Duration::from_secs(1));
}

/// Une flèche n'envoie qu'un saut ; Espace, après la fin, envoie un saut à 0 puis la reprise.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_an_ended_video_when_the_gpu_is_lost_then_it_stays_ended_and_a_seek_or_space_plays_again() {
    let mut harness = Harness::new();
    play(&mut harness, &video(SHORT));
    for (target_us, resumes) in [(5_000_000, false), (0, true)] {
        harness.seek(9_500_000);
        harness.wait_for(WAIT, |e| matches!(e, Event::Ended));
        lose_gpu_and_wait_for_the_new_decoder(&harness);
        let events = harness.collect(Duration::from_secs(2));
        assert!(!events.iter().any(|e| matches!(e, Event::Ended) || is_failed(e) || is_started(e)), "{events:?}");
        harness.seek(target_us);
        if resumes {
            harness.engine.send(Command::Resume);
        }
        assert_resumed(&harness.collect(Duration::from_millis(1500)), target_us);
    }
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
