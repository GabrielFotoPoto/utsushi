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
    assert!(wait_for_zero_children(Duration::from_secs(40)), "processus restants : {:?}", direct_children());
    assert!(audio_children().is_empty());
}

/// Critère 2 (lot AC-3) : GIVEN une vidéo H.264 avec piste AC-3 (`ZZ-TEST-s3-h264-ac3.mkv`) WHEN on l'ouvre THEN la
/// vidéo se lit et le son est décodé : aucun avis audio n'est émis.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn critere_2_h264_ac3_plays_video_with_sound_and_emits_no_notice() {
    let mut harness = Harness::new();
    harness.open(&fixture("ZZ-TEST-s3-h264-ac3.mkv"));
    let events = harness.wait_for(WAIT, |e| matches!(e, Event::AudioNotice { .. }) || is_failed(e) || is_started(e));
    assert!(failure_kind(&events).is_none(), "la vidéo ne doit pas échouer : {events:?}");

    let mut all = events;
    all.extend(harness.collect(Duration::from_millis(1200)));
    assert!(audio_notices(&all).is_empty(), "l'AC-3 doit être décodé, sans avis : {all:?}");
    assert!(all.iter().any(is_started), "première image attendue : {all:?}");
    assert!(!positions(&all).is_empty(), "la vidéo doit avancer avec le son : {all:?}");
    assert!(failure_kind(&all).is_none(), "{all:?}");

    harness.engine.send(Command::Pause);
    harness.engine.send(Command::Resume);
    harness.seek(1_000_000);
    let after = harness.collect(Duration::from_millis(1000));
    assert!(failure_kind(&after).is_none(), "{after:?}");
    assert!(audio_notices(&after).is_empty(), "un seul avis par fichier : {after:?}");

    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(40)), "processus restants : {:?}", direct_children());
}

/// Attend un événement de piste audio (changée ou unique) après une commande ; rend aussi le délai écoulé.
fn wait_audio_track_event(harness: &mut Harness) -> (Event, Duration) {
    let start = Instant::now();
    let deadline = start + Duration::from_secs(5);
    while Instant::now() < deadline {
        for event in harness.collect(Duration::from_millis(20)) {
            if matches!(event, Event::AudioTrack { .. } | Event::AudioTrackSingle { .. }) {
                return (event, start.elapsed());
            }
        }
    }
    panic!("aucun événement de piste audio en 5 s");
}

/// M.1 4.1/4.2 : GIVEN trois pistes dont la 2 est illisible (Opus) WHEN piste suivante THEN la 3 joue (mono 44,1 kHz,
/// « eng - Commentary »), un second appui revient à la 1 (« eng - Original ») ; le tout sans arrêter la vidéo.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn m1_next_audio_track_cycles_and_skips_the_unreadable_one() {
    let mut harness = Harness::new();
    open_and_start(&mut harness, "ZZ-TEST-m1-trois-pistes.mkv");
    harness.engine.send(Command::NextAudioTrack);
    let (event, elapsed) = wait_audio_track_event(&mut harness);
    assert!(
        matches!(&event, Event::AudioTrack { index: 3, total: 3, label, .. } if label.0 == "eng - Commentary"),
        "{event:?}"
    );
    eprintln!("bascule piste suivante : {elapsed:?}");
    assert!(elapsed < Duration::from_millis(500), "bascule trop lente : {elapsed:?}");
    harness.engine.send(Command::NextAudioTrack);
    let (event, _) = wait_audio_track_event(&mut harness);
    assert!(
        matches!(&event, Event::AudioTrack { index: 1, total: 3, label, .. } if label.0 == "eng - Original"),
        "{event:?}"
    );
    let after = harness.collect(Duration::from_millis(800));
    assert!(!positions(&after).is_empty(), "la vidéo continue après les bascules : {after:?}");
    assert!(failure_kind(&after).is_none(), "{after:?}");
    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(40)), "processus restants : {:?}", direct_children());
}

/// M.2 : GIVEN trois pistes dont une Opus WHEN le fichier s'ouvre THEN le moteur publie les pistes du menu (la 1 active,
/// la 2 illisible avec sa raison) et, sur demande par identifiant, bascule sur la 3 puis republie.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn m2_the_engine_publishes_the_menu_tracks_and_switches_by_track_id() {
    use utsushi_ui::menu::AudioReason;
    let mut harness = Harness::new();
    harness.open(&fixture("ZZ-TEST-m1-trois-pistes.mkv"));
    let mut events = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    events.extend(harness.collect(Duration::from_millis(300)));
    let entries = events
        .iter()
        .rev()
        .find_map(|e| if let Event::AudioTracks { entries, .. } = e { Some(entries.clone()) } else { None })
        .expect("pistes publiées à l'ouverture");
    assert_eq!(entries.len(), 3, "{entries:?}");
    assert!(entries[0].active && !entries[1].active && !entries[2].active);
    assert_eq!((entries[1].reason, entries[1].codec.as_str()), (Some(AudioReason::Codec), "Opus"));
    assert_eq!(entries[0].label, "eng - Original");
    // La piste illisible est ignorée ; la 3 (identifiant de conteneur 4) est choisie.
    let readable_id = entries[2].track_id.expect("identifiant");
    harness.engine.send(Command::SelectAudioTrack { track_id: entries[1].track_id.expect("identifiant") });
    harness.engine.send(Command::SelectAudioTrack { track_id: readable_id });
    let mut after = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline
        && !(after.iter().any(|e| matches!(e, Event::AudioTrack { index: 3, total: 3, .. }))
            && after.iter().any(|e| matches!(e, Event::AudioTracks { .. })))
    {
        after.extend(harness.collect(Duration::from_millis(50)));
    }
    assert!(after.iter().any(|e| matches!(e, Event::AudioTrack { index: 3, total: 3, .. })), "{after:?}");
    after.extend(harness.collect(Duration::from_millis(300)));
    let republished = after
        .iter()
        .rev()
        .find_map(|e| if let Event::AudioTracks { entries, .. } = e { Some(entries.clone()) } else { None })
        .expect("pistes republiées");
    assert!(republished[2].active && !republished[0].active);
    assert!(failure_kind(&after).is_none(), "{after:?}");
    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(40)), "processus restants : {:?}", direct_children());
}

/// M.1 4.3 : GIVEN une seule piste audio lisible WHEN piste suivante THEN « une seule piste », la lecture continue.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn m1_next_audio_track_with_a_single_readable_track_says_so() {
    let mut harness = Harness::new();
    open_and_start(&mut harness, "ZZ-TEST-r4-opus-puis-flac.mkv");
    harness.engine.send(Command::NextAudioTrack);
    let (event, _) = wait_audio_track_event(&mut harness);
    assert!(matches!(event, Event::AudioTrackSingle { .. }), "{event:?}");
    let after = harness.collect(Duration::from_millis(500));
    assert!(failure_kind(&after).is_none(), "{after:?}");
    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(40)), "processus restants : {:?}", direct_children());
}

/// R4 3.1 : GIVEN une vidéo dont la piste audio par défaut est illisible (Opus) puis une piste FLAC WHEN on l'ouvre THEN la
/// FLAC joue (un fils audio tourne), un seul avis « autre piste » est émis et la vidéo avance.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn r4_opus_default_then_flac_plays_the_second_track_with_one_notice() {
    let mut harness = Harness::new();
    harness.open(&fixture("ZZ-TEST-r4-opus-puis-flac.mkv"));
    let mut all = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(all.iter().any(is_started), "lecture non démarrée : {all:?}");
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !audio_notices(&all).contains(&ErrorKind::AudioTrackSkipped) {
        all.extend(harness.collect(Duration::from_millis(100)));
    }
    all.extend(harness.collect(Duration::from_millis(600)));
    assert_eq!(audio_notices(&all), [ErrorKind::AudioTrackSkipped], "un seul avis attendu : {all:?}");
    assert!(!positions(&all).is_empty(), "la vidéo doit avancer : {all:?}");
    assert_eq!(audio_children().len(), 1, "le son joue sur la piste FLAC");
    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(40)), "processus restants : {:?}", direct_children());
}

/// R4 3.3 : GIVEN une vidéo dont l'unique piste audio est illisible (Opus) WHEN on l'ouvre THEN vidéo sans son, un avis
/// « format audio non pris en charge », aucun fils audio.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn r4_opus_only_plays_video_without_sound_and_one_notice() {
    let mut harness = Harness::new();
    harness.open(&fixture("ZZ-TEST-r4-opus-seul.mkv"));
    let mut all = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(all.iter().any(is_started), "lecture non démarrée : {all:?}");
    all.extend(harness.collect(Duration::from_millis(1200)));
    assert_eq!(audio_notices(&all), [ErrorKind::UnsupportedAudio], "{all:?}");
    assert!(!positions(&all).is_empty(), "la vidéo doit avancer : {all:?}");
    assert!(audio_children().is_empty(), "aucun fils audio");
    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(40)), "processus restants : {:?}", direct_children());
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
    assert!(wait_for_zero_children(Duration::from_secs(40)), "processus restants : {:?}", direct_children());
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
    assert!(wait_for_zero_children(Duration::from_secs(40)), "processus restants : {:?}", direct_children());
}

/// Critere 2 (PR A) : GIVEN un MP4 H.264+AAC fictif de plus de 256 Kio, decode et audio actifs
/// WHEN saut avant +30 s puis arriere -20 s
/// THEN 0 AudioNotice, utsushi-audio vivant, video intacte et 0 orphelin a la fermeture.
#[test]
#[ignore = "exige un GPU, ffmpeg et les fils construits (scripts/verify.ps1)"]
fn critere_2_mp4_over_256k_seek_forward_and_backward_keeps_audio_alive() {
    struct RemoveOnDrop(PathBuf);
    impl Drop for RemoveOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    let path = std::env::temp_dir().join(format!("ZZ-TEST-son-saut-256k-{}.mp4", std::process::id()));
    let _cleanup = RemoveOnDrop(path.clone());
    let status = std::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x180:rate=10:duration=45",
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.01*sin(2*PI*440*t)|0.01*sin(2*PI*440*t):s=48000:d=45:c=stereo",
            "-c:v",
            "libx264",
            "-profile:v",
            "baseline",
            "-pix_fmt",
            "yuv420p",
            "-g",
            "10",
            "-b:v",
            "80k",
            "-c:a",
            "aac",
            "-b:a",
            "64k",
            "-movflags",
            "+faststart",
            "-map_metadata",
            "-1",
        ])
        .arg(&path)
        .status()
        .expect("execution de ffmpeg pour generer le MP4 fictif > 256 Kio");
    assert!(status.success(), "ffmpeg a echoue : {status:?}");
    let size = std::fs::metadata(&path).expect("metadonnees MP4 fictif").len();
    assert!(size > 256 * 1024, "le MP4 fictif doit depasser 256 Kio, taille={size}");

    utsushi_app::audio::reset_audio_block_telemetry();
    let mut harness = Harness::new();
    harness.open(&path);
    let started = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(is_started(started.last().expect("evenement")), "lecture non demarree : {started:?}");

    let initial = harness.collect(Duration::from_millis(800));
    assert!(audio_notices(&initial).is_empty(), "aucun AudioNotice initial attendu : {initial:?}");
    assert_eq!(audio_children().len(), 1, "utsushi-audio doit etre actif avant les sauts");
    let (blocks0, epoch0, _) = utsushi_app::audio::last_audio_block_telemetry();
    assert!(blocks0 > 0 && epoch0 >= 1, "blocs PCM initiaux attendus : blocks={blocks0}, epoch={epoch0}");

    // Saut avant +30 s : exige des images video a la cible ET des blocs PCM de la nouvelle epoque proches de 30 s.
    harness.seek(30_000_000);
    let mut after_fwd = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        after_fwd.extend(harness.collect(Duration::from_millis(250)));
        let (b, ep, pts) = utsushi_app::audio::last_audio_block_telemetry();
        let video_at_target = positions(&after_fwd).iter().any(|&p| (28_000_000..=33_000_000).contains(&p));
        let audio_at_target = b > blocks0 && ep > epoch0 && (28_000_000..=33_000_000).contains(&pts);
        if video_at_target && audio_at_target {
            break;
        }
    }
    assert!(audio_notices(&after_fwd).is_empty(), "AudioNotice apres saut +30 s : {after_fwd:?}");
    assert!(failure_kind(&after_fwd).is_none(), "echec video apres saut +30 s : {after_fwd:?}");
    assert_eq!(audio_children().len(), 1, "utsushi-audio doit rester vivant apres saut +30 s");
    let pos_fwd = positions(&after_fwd);
    assert!(
        pos_fwd.iter().any(|&p| (28_000_000..=33_000_000).contains(&p)),
        "images video attendues proches de 30 s apres saut avant : {pos_fwd:?}"
    );
    let (blocks1, epoch1, pts1) = utsushi_app::audio::last_audio_block_telemetry();
    assert!(
        blocks1 > blocks0 && epoch1 > epoch0 && (28_000_000..=33_000_000).contains(&pts1),
        "blocs PCM nouvelle epoque attendus proches de 30 s : blocks={blocks1} (avant {blocks0}), epoch={epoch1} (avant {epoch0}), pts={pts1}"
    );

    // Saut arriere -20 s (vers 10 s) : exige des images video a la cible ET des blocs PCM de la nouvelle epoque proches de 10 s.
    harness.seek(10_000_000);
    let mut after_back = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        after_back.extend(harness.collect(Duration::from_millis(250)));
        let (b, ep, pts) = utsushi_app::audio::last_audio_block_telemetry();
        let video_at_target = positions(&after_back).iter().any(|&p| (8_000_000..=13_000_000).contains(&p));
        let audio_at_target = b > blocks1 && ep > epoch1 && (8_000_000..=13_000_000).contains(&pts);
        if video_at_target && audio_at_target {
            break;
        }
    }
    assert!(audio_notices(&after_back).is_empty(), "AudioNotice apres saut -20 s : {after_back:?}");
    assert!(failure_kind(&after_back).is_none(), "echec video apres saut -20 s : {after_back:?}");
    assert_eq!(audio_children().len(), 1, "utsushi-audio doit rester vivant apres saut -20 s");
    let pos_back = positions(&after_back);
    assert!(
        pos_back.iter().any(|&p| (8_000_000..=13_000_000).contains(&p)),
        "images video attendues proches de 10 s apres saut arriere : {pos_back:?}"
    );
    let (blocks2, epoch2, pts2) = utsushi_app::audio::last_audio_block_telemetry();
    assert!(
        blocks2 > blocks1 && epoch2 > epoch1 && (8_000_000..=13_000_000).contains(&pts2),
        "blocs PCM nouvelle epoque attendus proches de 10 s : blocks={blocks2} (avant {blocks1}), epoch={epoch2} (avant {epoch1}), pts={pts2}"
    );

    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(40)), "processus restants : {:?}", direct_children());
    assert!(audio_children().is_empty());
}

/// Critere 4 (PR A) : GIVEN un echec de reouverture isole au seul handoff audio
/// WHEN on ouvre une video H.264+AAC THEN un avis AudioStopped est emis, aucune panique,
/// et des images video continuent d'arriver apres l'avis audio.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn critere_4_audio_reopen_failure_emits_notice_and_video_frames_continue() {
    let mut harness = Harness::new();
    utsushi_app::audio::fail_next_audio_reopen();
    harness.open(&fixture("ZZ-TEST-s3-h264-aac.mp4"));

    let mut all = harness.wait_for(WAIT, |e| matches!(e, Event::AudioNotice { .. }) || is_failed(e));
    assert_eq!(audio_notices(&all), [ErrorKind::AudioStopped], "avis AudioStopped attendu : {all:?}");
    assert!(failure_kind(&all).is_none(), "la video ne doit pas echouer : {all:?}");

    // Apres l'avis audio, la video demarre et des images continuent d'arriver.
    let after = harness.collect(Duration::from_millis(1200));
    all.extend(after.iter().cloned());
    assert!(all.iter().any(is_started), "premiere image video attendue : {all:?}");
    assert!(failure_kind(&all).is_none(), "aucun echec video attendu : {all:?}");
    assert!(!positions(&after).is_empty(), "des images video doivent arriver apres l'avis audio : {after:?}");

    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(40)), "processus restants : {:?}", direct_children());
    assert!(audio_children().is_empty());
}

/// B2 (bout en bout GPU) : GIVEN un MKV video 8 bits + AAC 5.1 (`ZZ-TEST-s3-h264-aac51.mkv`)
/// WHEN il est lu dans le moteur reel THEN image et son jouent ensemble, sans avis d'erreur,
/// et la fermeture ne laisse aucun orphelin.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn b2_mkv_h264_aac51_plays_video_and_audio_together_without_notice() {
    let mut harness = Harness::new();
    open_and_start(&mut harness, "ZZ-TEST-s3-h264-aac51.mkv");
    let events = harness.collect(Duration::from_millis(1200));
    assert!(audio_notices(&events).is_empty(), "B2 : aucun avis audio attendu : {events:?}");
    assert!(failure_kind(&events).is_none(), "B2 : aucun echec attendu : {events:?}");
    assert!(!positions(&events).is_empty(), "B2 : la video doit avancer : {events:?}");
    assert_eq!(audio_children().len(), 1, "B2 : un fils utsushi-audio doit tourner pendant la lecture");

    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(40)), "processus restants : {:?}", direct_children());
    assert!(audio_children().is_empty());
}

/// Intervalles, en millisecondes et en position, entre les annonces de position reçues pendant `duration`.
fn position_gaps(harness: &mut Harness, duration: Duration) -> Vec<(u128, i64)> {
    let end = Instant::now() + duration;
    let mut seen: Vec<(Instant, i64)> = Vec::new();
    while let Some(event) = harness.next(end.saturating_duration_since(Instant::now())) {
        match event {
            Event::Position { us, .. } => seen.push((Instant::now(), us)),
            Event::AudioNotice { error, .. } => panic!("avis audio inattendu : {:?}", error.kind),
            Event::Failed { error, .. } => panic!("lecture en échec : {error:?}"),
            _ => {}
        }
    }
    seen.windows(2).map(|pair| ((pair[1].0 - pair[0].0).as_millis(), pair[1].1 - pair[0].1)).collect()
}

fn muted_percents(events: &[Event]) -> Vec<i32> {
    events
        .iter()
        .filter_map(|e| if let Event::SoundMuted { percent, .. } = e { Some(*percent) } else { None })
        .collect()
}

/// GIVEN une vidéo avec son WHEN la vitesse passe à 3x (ou 0,25x) THEN le son est coupé et dit une fois ; au retour à 1x
/// il reprend sans avis, et l'image ne gèle ni ne saute.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn speed_mutes_the_sound_once_and_coming_back_neither_freezes_nor_jumps_the_picture() {
    for rate in [300, 25] {
        let mut harness = Harness::new();
        open_and_start(&mut harness, "ZZ-TEST-s3-h264-aac.mp4");
        harness.collect(Duration::from_millis(400));
        harness.engine.send(Command::Rate(rate));
        let off = harness.collect(Duration::from_millis(400));
        assert_eq!(muted_percents(&off), [rate], "{off:?}");
        harness.engine.send(Command::Rate(100));
        let gaps = position_gaps(&mut harness, Duration::from_millis(900));
        eprintln!("retour depuis {rate} % : (ms, µs de vidéo) {gaps:?}");
        assert!(gaps.len() >= 2, "{gaps:?}");
        // Une position toutes les 250 ms de vidéo : un gel l'espacerait, un saut l'élargirait.
        assert!(gaps.iter().all(|&(ms, us)| ms < 390 && us <= 300_000), "{rate} % : {gaps:?}");
        harness.engine.send(Command::Close);
        assert!(wait_for_zero_children(Duration::from_secs(40)), "processus restants : {:?}", direct_children());
    }
}

/// GIVEN la vitesse modifiée WHEN on met en pause, déplace, reprend et change de piste THEN le son reste coupé sans nouvelle
/// annonce ; de retour à 1x la piste choisie joue, sans avis.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn speed_muted_pause_seek_and_track_switch_then_back_to_normal() {
    let mut harness = Harness::new();
    open_and_start(&mut harness, "ZZ-TEST-m1-trois-pistes.mkv");
    harness.collect(Duration::from_millis(300));
    harness.engine.send(Command::Rate(300));
    let mut events = harness.collect(Duration::from_millis(200));
    harness.engine.send(Command::Pause);
    harness.seek(1_000_000);
    harness.engine.send(Command::Resume);
    events.extend(harness.collect(Duration::from_millis(300)));
    harness.engine.send(Command::NextAudioTrack);
    let (switched, _) = wait_audio_track_event(&mut harness);
    assert!(matches!(switched, Event::AudioTrack { index: 3, total: 3, .. }), "{switched:?}");
    assert_eq!(muted_percents(&events), [300], "{events:?}");
    assert!(audio_notices(&events).is_empty(), "{events:?}");
    harness.engine.send(Command::Rate(100));
    let gaps = position_gaps(&mut harness, Duration::from_millis(900));
    assert!(gaps.iter().all(|&(ms, us)| ms < 390 && us <= 300_000), "{gaps:?}");
    assert_eq!(audio_children().len(), 1);
    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(40)), "processus restants : {:?}", direct_children());
}

/// CS24, vrais fils : de 0,5x à 2x le son reste actif, sans coupure annoncée, et la vidéo (calée sur lui) avance à la
/// vitesse demandée à 7 % près (mesure sur une à deux secondes, à
/// l'arrivée des positions ; CS24 demande 5 % sur la durée, que
/// vérifie `audio.rs`).
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn speed_from_0_5_to_2_keeps_the_sound_and_the_video_runs_at_that_speed() {
    for rate in [50, 125, 150, 200] {
        let mut harness = Harness::new();
        open_and_start(&mut harness, "ZZ-TEST-s3-h264-aac.mp4");
        harness.collect(Duration::from_millis(200));
        harness.engine.send(Command::Rate(rate));
        // Le temps que le son reparte à la nouvelle vitesse.
        let before = harness.collect(Duration::from_millis(700));
        assert!(muted_percents(&before).is_empty() && audio_notices(&before).is_empty(), "{before:?}");
        // À 0,5x une position n'arrive que toutes les 600 ms : il en faut au moins deux dans la fenêtre.
        let window_ms = if rate == 50 { 2_200 } else { 1_100 };
        let gaps = position_gaps(&mut harness, Duration::from_millis(window_ms));
        // La première annonce ouvre la mesure : durée et film parcouru entre la première et la dernière.
        let (ms, us) = gaps.iter().fold((0, 0), |(ms, us), &(a, b)| (ms + a, us + b));
        let measured = us as f64 / (ms as f64 * 10.0);
        eprintln!("{rate} % demandés, {measured:.1} % mesurés : {gaps:?}");
        assert!((measured - f64::from(rate)).abs() <= f64::from(rate) * 0.07, "{rate} : {measured}");
        assert_eq!(audio_children().len(), 1);
        harness.engine.send(Command::Close);
        assert!(wait_for_zero_children(Duration::from_secs(40)), "processus restants : {:?}", direct_children());
    }
}

/// Fin du film en accéléré, son actif : la lecture se termine, sans avis, et les processus s'arrêtent.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn speed_double_until_the_end_of_the_file_ends_cleanly() {
    let mut harness = Harness::new();
    open_and_start(&mut harness, "ZZ-TEST-s3-h264-aac.mp4");
    harness.engine.send(Command::Rate(200));
    let start = Instant::now();
    let events = harness.wait_for(WAIT, |e| matches!(e, Event::Ended) || is_failed(e));
    let elapsed = start.elapsed();
    assert!(matches!(events.last(), Some(Event::Ended)), "{events:?}");
    assert!(audio_notices(&events).is_empty(), "{events:?}");
    // 3 s de film à 2x.
    assert!(elapsed > Duration::from_millis(1200) && elapsed < Duration::from_millis(1900), "{elapsed:?}");
    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(40)), "processus restants : {:?}", direct_children());
}

// --- Lot D-a : ouverture à la position de reprise, pistes de longueurs différentes --------------------------------

/// GIVEN image 40 s et son 10 s WHEN on ouvre à 30 s puis revient à 2 s THEN aucun avis, et la lecture avance.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn resuming_past_the_end_of_the_sound_keeps_the_sound_alive() {
    for name in ["ZZ-TEST-son-court.mp4", "ZZ-TEST-son-court.mkv"] {
        let mut harness = Harness::new();
        harness.open_resuming(&fixture(name), Some(30));
        let mut events = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
        assert!(matches!(events.last(), Some(Event::Started(s)) if s.start_us == 30_000_000), "{name} : {events:?}");
        events.extend(harness.collect(Duration::from_millis(1500)));
        harness.seek(2_000_000);
        events.extend(harness.collect(Duration::from_secs(2)));
        assert!(audio_notices(&events).is_empty(), "{name} : {events:?}");
        let last = *positions(&events).last().expect("position");
        assert!((3_000_000..5_000_000).contains(&last), "{name} : {last}");
        assert_eq!(audio_children().len(), 1, "{name}");
        harness.engine.send(Command::Close);
        assert!(wait_for_zero_children(Duration::from_secs(40)));
    }
}

/// GIVEN image 10 s et son 40 s WHEN la position gardée est 30 s THEN départ à 0:00, image et son ensemble.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn resuming_past_the_end_of_the_picture_starts_over_with_the_sound() {
    for name in ["ZZ-TEST-image-courte.mp4", "ZZ-TEST-image-courte.mov"] {
        let mut harness = Harness::new();
        harness.open_resuming(&fixture(name), Some(30));
        let mut events = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
        assert!(matches!(events.last(), Some(Event::Started(s)) if s.start_us == 0), "{name} : {events:?}");
        events.extend(harness.collect(Duration::from_secs(3)));
        assert!(audio_notices(&events).is_empty(), "{name} : {events:?}");
        let shown = positions(&events);
        // À 2 images par seconde, la première peut être jetée comme en retard sur le son : la suivante est à 0,5 s.
        assert!(shown.first().is_some_and(|&us| us <= 500_000), "{name} : {shown:?}");
        // Le son mène l'image : resté à 30 s, elle filerait à la fin.
        let last = *shown.last().expect("position");
        assert!((1_500_000..4_000_000).contains(&last), "{name} : {shown:?}");
        harness.engine.send(Command::Close);
        assert!(wait_for_zero_children(Duration::from_secs(40)));
    }
}

/// GIVEN une pause demandée avant la première image THEN l'image est quand même montrée, et la pause tient.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn pausing_before_the_first_image_still_shows_it() {
    for resume in [None, Some(30)] {
        let mut harness = Harness::new();
        harness.open_resuming(&fixture("ZZ-TEST-son-court.mp4"), resume);
        let mut events = harness.wait_for(WAIT, |e| matches!(e, Event::Probed { .. }) || is_failed(e));
        harness.engine.send(Command::Pause);
        events.extend(harness.collect(Duration::from_secs(3)));
        // Une image montrée (la première, ou la suivante si la lecture avait commencé), puis plus rien : la pause tient.
        assert!(failure_kind(&events).is_none(), "{resume:?} : {events:?}");
        let start = i64::from(resume.unwrap_or(0)) * 1_000_000;
        let shown = positions(&events);
        assert!(!shown.is_empty() && shown.iter().all(|&us| (start..=start + 500_000).contains(&us)), "{shown:?}");
        assert!(positions(&harness.collect(Duration::from_secs(1))).is_empty(), "{resume:?}");
        harness.engine.send(Command::Close);
        assert!(wait_for_zero_children(Duration::from_secs(40)));
    }
}

// --- Changement de piste quand une piste finit avant le film -------------------------------------------------------

/// Passe à la piste suivante, attend son annonce puis rend les événements des deux secondes suivantes.
fn switch_and_play(harness: &mut Harness, index: u8) -> Vec<Event> {
    harness.engine.send(Command::NextAudioTrack);
    let (event, _) = wait_audio_track_event(harness);
    assert!(matches!(event, Event::AudioTrack { index: got, .. } if got == index), "{event:?}");
    harness.collect(Duration::from_secs(2))
}

/// Le son reçu est celui de l'image montrée, et l'image avance.
fn assert_sound_follows_the_picture(events: &[Event]) {
    assert!(audio_notices(events).is_empty(), "{events:?}");
    let shown = positions(events);
    let (first, last) = (*shown.first().expect("position"), *shown.last().expect("position"));
    assert!(last - first > 1_000_000, "image figée : {first} -> {last}");
    let sound = utsushi_app::audio::last_audio_block_telemetry().2;
    assert!((sound - last).abs() < 1_500_000, "son à {sound}, image à {last}");
}

/// GIVEN trois pistes dont la 2 dure 10 s, lecture à 23 s WHEN on passe sur la 2 puis sur la 3 THEN la 3 joue à la
/// position entendue.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn switching_from_a_track_over_before_the_position_to_a_longer_one_plays_it() {
    let mut harness = Harness::new();
    open_and_start(&mut harness, "ZZ-TEST-piste-finie-au-milieu.mkv");
    harness.seek(23_000_000);
    harness.collect(Duration::from_millis(1500));
    let on_the_short_one = switch_and_play(&mut harness, 2);
    assert!(audio_notices(&on_the_short_one).is_empty(), "{on_the_short_one:?}");
    utsushi_app::audio::reset_audio_block_telemetry();
    let events = switch_and_play(&mut harness, 3);
    assert_sound_follows_the_picture(&events);
    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(40)));
}

/// GIVEN une piste par défaut de 10 s et une reprise à 30 s WHEN on change de piste THEN la nouvelle joue.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn switching_after_resuming_past_the_end_of_the_default_track_plays_the_new_one() {
    let mut harness = Harness::new();
    harness.open_resuming(&fixture("ZZ-TEST-piste-defaut-courte.mkv"), Some(30));
    let events = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(is_started(events.last().expect("événement")), "{events:?}");
    harness.collect(Duration::from_millis(1000));
    utsushi_app::audio::reset_audio_block_telemetry();
    let events = switch_and_play(&mut harness, 2);
    assert_sound_follows_the_picture(&events);
    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(40)));
}
