//! Le moteur de lecture avec les vrais fils (analyse et décodage), le vrai superviseur, le vrai rendu GPU (hors
//! écran) et des vidéos de synthèse. Tests `#[ignore]` : ils exigent un GPU et les fils construits ; ils tournent par
//! `scripts/verify.ps1` (le runner de la CI n'a pas de GPU).
#![cfg(windows)]

mod commun;

use std::time::Duration;

use commun::*;
use utsushi_app::engine::{Command, Event};
use utsushi_ui::ErrorKind;

const GPU: &str = "exige un GPU et les fils construits (scripts/verify.ps1)";

fn seconds(n: i64) -> i64 {
    n * 1_000_000
}

/// Ouvre `spec` et attend la première image.
fn play(harness: &mut Harness, spec: utsushi_media::synth::Spec) -> utsushi_app::engine::Started {
    harness.open(&video(spec));
    let events = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    match events.last() {
        Some(Event::Started(started)) => *started,
        other => panic!("lecture non démarrée : {other:?}"),
    }
}

// --- C1, C2 : lecture, pause, reprise ---------------------------------------------------------------------------

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_synthetic_h264_when_opened_then_it_starts_with_its_duration_and_the_positions_advance_in_real_time() {
    let mut harness = Harness::new();
    let started = play(&mut harness, SHORT);
    assert_eq!((started.width, started.height), (640, 360));
    assert!((started.duration_us - seconds(10)).abs() < 200_000, "durée {}", started.duration_us);
    // La lecture est en cadence réelle : environ 3 s de vidéo en 3 s.
    let events = harness.collect(Duration::from_secs(3));
    let positions = positions(&events);
    assert!(!positions.is_empty(), "aucune position annoncée");
    let last = *positions.last().expect("position");
    assert!((2_000_000..=3_800_000).contains(&last), "dernière position {last} après 3 s de lecture");
    assert!(positions.windows(2).all(|w| w[0] <= w[1]), "positions non croissantes : {positions:?}");
    let _ = GPU;
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_playing_video_when_paused_and_resumed_then_nothing_moves_during_the_pause_and_it_resumes_at_the_same_position()
 {
    let mut harness = Harness::new();
    play(&mut harness, LONG);
    let playing = positions(&harness.collect(Duration::from_millis(1500)));
    harness.engine.send(Command::Pause);
    // Les annonces déjà en route se vident, puis plus rien ne bouge.
    let settled = positions(&harness.collect(Duration::from_millis(400))).last().copied().or(playing.last().copied());
    let during = harness.collect(Duration::from_millis(2000));
    assert!(positions(&during).is_empty(), "la position a changé pendant la pause : {during:?}");
    harness.engine.send(Command::Resume);
    let after = positions(&harness.collect(Duration::from_millis(1500)));
    let first = after.first().copied().expect("la lecture reprend");
    let reference = settled.unwrap_or(0);
    assert!(first >= reference - 300_000 && first <= reference + 1_500_000, "reprise à {first}, pause à {reference}");
}

// --- C3 : seek ----------------------------------------------------------------------------------------------------

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_seek_when_playback_resumes_then_no_image_before_the_target_is_shown() {
    let mut harness = Harness::new();
    play(&mut harness, LONG);
    harness.collect(Duration::from_millis(600));
    let target = seconds(12) + 340_000;
    harness.seek(target);
    let events = harness.collect(Duration::from_millis(2500));
    let positions = positions(&events);
    let first = positions.first().copied().expect("une image après le seek");
    assert!(first >= target, "première image {first} avant la cible {target}");
    assert!(first <= target + 200_000, "première image {first} trop loin de la cible {target}");
    assert!(positions.iter().all(|p| *p >= target), "image antérieure à la cible : {positions:?}");
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_seek_while_paused_when_the_image_arrives_then_it_is_shown_and_playback_stays_paused() {
    let mut harness = Harness::new();
    play(&mut harness, LONG);
    harness.engine.send(Command::Pause);
    harness.collect(Duration::from_millis(500));
    let target = seconds(8);
    harness.seek(target);
    let events = harness.collect(Duration::from_millis(1500));
    let positions = positions(&events);
    assert_eq!(positions.len(), 1, "une seule image montrée en pause : {positions:?}");
    assert!(positions[0] >= target && positions[0] <= target + 100_000, "{positions:?}");
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_20_seeks_in_a_burst_when_they_settle_then_the_last_target_is_the_one_shown() {
    let mut harness = Harness::new();
    play(&mut harness, LONG);
    harness.collect(Duration::from_millis(300));
    for notch in 1..=20 {
        harness.seek(seconds(notch / 2));
    }
    let last_target = seconds(10);
    let events = harness.collect(Duration::from_millis(3000));
    let positions = positions(&events);
    assert!(!positions.is_empty(), "aucune image après la rafale");
    let first_settled = positions
        .iter()
        .copied()
        .find(|p| (last_target..=last_target + 300_000).contains(p))
        .expect("la dernière cible est atteinte");
    assert!(first_settled >= last_target);
    // Aucune image de la fin de rafale n'est affichée avant la dernière cible, sauf les quelques seeks fusionnés.
    assert!(positions.iter().filter(|p| **p < last_target).count() <= 2, "{positions:?}");
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_seek_past_the_end_when_it_completes_then_the_end_of_the_video_is_announced() {
    let mut harness = Harness::new();
    play(&mut harness, SHORT);
    harness.seek(seconds(10) + 500_000);
    let events = harness.wait_for(Duration::from_secs(10), |e| matches!(e, Event::Ended | Event::Failed(_)));
    assert!(matches!(events.last(), Some(Event::Ended)), "{events:?}");
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_the_end_of_the_stream_when_the_last_image_is_shown_then_ended_comes_and_a_seek_replays() {
    let mut harness = Harness::new();
    play(&mut harness, SHORT);
    harness.seek(seconds(9) + 500_000);
    harness.wait_for(Duration::from_secs(15), |e| matches!(e, Event::Ended));
    harness.seek(seconds(2));
    let events = harness.collect(Duration::from_millis(1500));
    let positions = positions(&events);
    assert!(positions.first().is_some_and(|p| *p >= seconds(2)), "{positions:?}");
}

// --- C8 : fils tué ----------------------------------------------------------------------------------------------------

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_decoder_killed_during_playback_when_detected_then_a_readable_error_comes_and_a_new_file_plays() {
    let scratch = Scratch::new("c8");
    let (decoder, image) = unique_decoder(&scratch, "c8");
    let mut harness = Harness::with_decoder(decoder);
    play(&mut harness, LONG);
    harness.collect(Duration::from_millis(500));
    assert!(taskkill(&image), "le décodeur n'a pas pu être tué");
    let events = harness.wait_for(WAIT, is_failed);
    assert_eq!(failure_kind(&events), Some(ErrorKind::DecoderStopped), "{events:?}");
    // Le moteur accepte une nouvelle commande : un autre fichier est lu.
    let started = play(&mut harness, SHORT);
    assert_eq!(started.width, 640);
}

// --- C9, C10 : fichiers abîmés ----------------------------------------------------------------------------------------------

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_truncated_mp4_when_opened_then_an_error_is_shown_and_the_player_stays_alive() {
    let scratch = Scratch::new("c9");
    let bytes = std::fs::read(video(SHORT)).expect("vidéo de synthèse");
    let truncated = scratch.write("DEMO-tronque.mp4", &bytes[..bytes.len() / 3]);
    let mut harness = Harness::new();
    harness.open(&truncated);
    let events = harness.wait_for(WAIT, |e| is_failed(e) || is_started(e));
    let kind = failure_kind(&events).expect("une erreur est attendue");
    assert!(matches!(kind, ErrorKind::Corrupt | ErrorKind::Unsupported), "{kind:?}");
    play(&mut harness, SHORT);
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_damaged_files_when_opened_then_each_gives_a_readable_error_or_plays_and_never_hangs() {
    let scratch = Scratch::new("c10");
    let good = std::fs::read(video(SHORT)).expect("vidéo de synthèse");
    let mut header_damaged = good.clone();
    header_damaged[4..8].copy_from_slice(b"free");
    let mut lying_sizes = good.clone();
    lying_sizes[0..4].copy_from_slice(&u32::MAX.to_be_bytes());
    let random: Vec<u8> = (0..4096u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    let cases = [
        ("DEMO-entete.mp4", header_damaged),
        ("DEMO-tailles.mp4", lying_sizes),
        ("DEMO-aleatoire.mp4", random),
        ("DEMO-vide.mp4", Vec::new()),
        ("DEMO-un-octet.mp4", vec![0]),
    ];
    let mut harness = Harness::new();
    for (name, bytes) in cases {
        let path = scratch.write(name, &bytes);
        harness.open(&path);
        let events = harness.wait_for(WAIT, |e| is_failed(e) || is_started(e));
        if let Some(Event::Failed(error)) = events.last() {
            let text = error.to_string();
            assert!(
                !text.contains(name) && !text.contains("DEMO") && !text.contains('\\'),
                "chemin dans le message : {text}"
            );
        }
        harness.engine.send(Command::Close);
    }
    play(&mut harness, SHORT);
}

// --- C11 : fichier absent, interdit, autre format ---------------------------------------------------------------------------------

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_missing_file_when_opened_then_the_error_says_it_is_missing_and_the_player_stays_usable() {
    let scratch = Scratch::new("c11-absent");
    let mut harness = Harness::new();
    harness.open(&scratch.path("ZZ-TEST-absent.mp4"));
    let events = harness.wait_for(WAIT, is_failed);
    assert_eq!(failure_kind(&events), Some(ErrorKind::Missing));
    play(&mut harness, SHORT);
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_file_without_read_permission_when_opened_then_the_error_says_access_denied() {
    let scratch = Scratch::new("c11-refuse");
    let path = scratch.write("ZZ-TEST-interdit.mp4", b"x");
    let user = std::env::var("USERNAME").expect("USERNAME");
    let deny = |args: &[&str]| {
        std::process::Command::new("icacls").arg(&path).args(args).output().expect("icacls").status.success()
    };
    // Refus explicite de la lecture pour l'utilisateur courant (le refus l'emporte sur tout droit hérité).
    assert!(deny(&["/deny", &format!("{user}:(R)")]), "icacls /deny");
    let mut harness = Harness::new();
    harness.open(&path);
    let events = harness.wait_for(WAIT, is_failed);
    let kind = failure_kind(&events);
    // Nettoyage du refus avant toute assertion, pour que le dossier de test puisse être supprimé.
    assert!(deny(&["/remove:d", &user]), "icacls /remove:d");
    assert_eq!(kind, Some(ErrorKind::Denied));
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_folder_when_opened_then_it_is_not_reported_as_a_missing_permission() {
    let scratch = Scratch::new("c11-dossier");
    let mut harness = Harness::new();
    harness.open(scratch.dir());
    let events = harness.wait_for(WAIT, is_failed);
    assert_eq!(failure_kind(&events), Some(ErrorKind::OpenFailed));
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_an_mkv_when_opened_then_the_error_says_the_format_is_not_supported() {
    let scratch = Scratch::new("c11-mkv");
    // En-tête EBML Matroska valide (EBMLVersion = 1, DocType = "matroska") suivi d'un Segment vide :
    // la sonde l'identifie comme Matroska (CF1) et le principal le refuse avec Unsupported (C11).
    let mut bytes = vec![0x1A, 0x45, 0xDF, 0xA3, 0x8F, 0x42, 0x86, 0x81, 0x01, 0x42, 0x82, 0x88];
    bytes.extend_from_slice(b"matroska");
    bytes.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x80]);
    let path = scratch.write("DEMO-film.mkv", &bytes);
    let mut harness = Harness::new();
    harness.open(&path);
    let events = harness.wait_for(WAIT, is_failed);
    assert_eq!(failure_kind(&events), Some(ErrorKind::Unsupported));
    play(&mut harness, SHORT);
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_an_hevc_mp4_when_opened_then_the_error_says_the_format_is_not_supported() {
    let mut harness = Harness::new();
    harness.open(&video(HEVC));
    let events = harness.wait_for(WAIT, |e| is_failed(e) || is_started(e));
    assert_eq!(failure_kind(&events), Some(ErrorKind::Unsupported), "{events:?}");
}

// --- Fermeture ----------------------------------------------------------------------------------------------------------------------

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_closed_file_when_the_engine_shuts_down_then_it_stops_promptly_without_events() {
    let mut harness = Harness::new();
    play(&mut harness, SHORT);
    harness.engine.send(Command::Close);
    let started = std::time::Instant::now();
    let Harness { engine, events, .. } = harness;
    engine.shutdown();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(events.try_iter().all(|e| !matches!(e, Event::Failed(_))));
}

// --- 2.4, C84 : fermer sans quitter ---------------------------------------------------------------------------------

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_playing_file_when_closed_then_the_decoder_stops_and_the_player_plays_a_new_file() {
    let mut harness = Harness::new();
    play(&mut harness, SHORT);
    harness.engine.send(Command::Close);
    // Les positions déjà en route arrivent d'abord ; ensuite plus rien : ni position, ni échec, ni fin.
    harness.collect(Duration::from_millis(500));
    let after = harness.collect(Duration::from_secs(2));
    assert!(after.is_empty(), "le décodeur continue après la fermeture : {after:?}");
    // Le lecteur reste utilisable : un autre fichier démarre.
    play(&mut harness, SHORT);
}

// --- C31 : la matrice de couleur choisie dans les préférences ------------------------------------------------------

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_color_matrix_chosen_in_the_preferences_when_files_are_played_then_it_applies_before_and_after_the_renderer_exists()
 {
    use utsushi_render::{ColorSetting, Matrix};
    let mut harness = Harness::new();
    // Avant le premier fichier : le rendu n'existe pas encore, le réglage de départ le porte.
    harness.engine.send(Command::SetColor(ColorSetting::Bt601));
    let first = play(&mut harness, SHORT);
    assert_eq!(first.matrix, Matrix::Bt601, "la matrice choisie l'emporte sur celle du flux (709)");
    assert!(!first.matrix_guessed, "un choix de l'utilisateur n'est pas une supposition");
    // Pendant la lecture, le rendu existe : le changement s'applique au fichier suivant.
    harness.engine.send(Command::SetColor(ColorSetting::Bt709));
    let second = play(&mut harness, SHORT);
    assert_eq!(second.matrix, Matrix::Bt709);
    // Retour à « automatique » : la matrice du flux revient (709 pour ce fichier de synthèse).
    harness.engine.send(Command::SetColor(ColorSetting::Bt601));
    harness.engine.send(Command::SetColor(ColorSetting::Auto));
    let third = play(&mut harness, SHORT);
    assert_eq!(third.matrix, Matrix::Bt709);
    assert!(!third.matrix_guessed, "la matrice est déclarée par le flux");
}

// --- 2.16 : indicateur de débit (C74, C75) ---------------------------------------------------------------------

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_running_decode_when_stats_is_sent_then_a_bitrate_event_comes_and_playback_continues() {
    let mut harness = Harness::new();
    play(&mut harness, SHORT);
    harness.engine.send(Command::Stats);
    let events = harness.wait_for(WAIT, |e| matches!(e, Event::Bitrate(_)));
    match events.last() {
        Some(Event::Bitrate(value)) => assert!(value.is_some(), "débit déclaré par l'encodeur de synthèse"),
        other => panic!("Bitrate attendu, reçu {other:?}"),
    }
    // La lecture continue : une position arrive encore après.
    let after = harness.wait_for(WAIT, |e| matches!(e, Event::Position { .. } | Event::Ended));
    assert!(!after.is_empty());
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_no_file_open_when_stats_is_sent_then_nothing_happens() {
    let harness = Harness::new();
    harness.engine.send(Command::Stats);
    let events = harness.collect(Duration::from_millis(500));
    assert!(events.is_empty(), "sans lecture en cours, Stats est sans effet : {events:?}");
}
