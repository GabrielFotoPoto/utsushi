//! Tests TDD du lot P.2b (`docs/LOT-PISTES-AUDIO.md`) : ouverture d'une piste désignée par son identifiant de
//! conteneur et bascule en cours de lecture, côté décodeur. Fixture synthétique `ZZ-TEST-lotpiste-bipiste.mkv` :
//! piste 1 vidéo, piste 2 FLAC stéréo 48 kHz 440 Hz (défaut), piste 3 FLAC mono 44,1 kHz 880 Hz, piste 4 Opus
//! (illisible).
use std::fs::File;
use std::path::PathBuf;
use std::time::Instant;

use utsushi_audio::AudioDecoderSession;
use utsushi_ipc::ErrorCode;

fn file() -> File {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ZZ-TEST-lotpiste-bipiste.mkv");
    File::open(path).expect("fixture")
}

/// Fréquence estimée (Hz) du premier canal d'une suite de blocs, par passages à zéro.
fn tone_hz(samples: &[f32], channels: usize, rate: u32) -> f64 {
    let first: Vec<f32> = samples.chunks_exact(channels).map(|f| f[0]).collect();
    let crossings = first.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
    crossings as f64 * f64::from(rate) / first.len() as f64
}

fn read_blocks(session: &mut AudioDecoderSession, count: usize) -> (Vec<f32>, i64) {
    let mut all = Vec::new();
    let mut block = Vec::new();
    let mut first_pts = i64::MIN;
    for _ in 0..count {
        let Some((_, pts)) = session.next_block(&mut block).expect("bloc") else { break };
        if first_pts == i64::MIN {
            first_pts = pts;
        }
        all.extend_from_slice(&block);
    }
    (all, first_pts)
}

/// GIVEN la piste 3 (mono 44,1 kHz, 880 Hz) demandée à l'ouverture THEN la session joue cette piste, pas celle par
/// défaut.
#[test]
fn given_a_track_id_when_opening_then_that_track_plays() {
    let mut s = AudioDecoderSession::open_track(file(), 0, Some(3)).expect("ouverture piste 3");
    assert_eq!((s.track_id(), s.channels(), s.sample_rate()), (3, 1, 44_100));
    let (samples, _) = read_blocks(&mut s, 10);
    let hz = tone_hz(&samples, 1, 44_100);
    assert!((hz - 880.0).abs() < 30.0, "{hz}");
}

/// GIVEN aucune piste demandée THEN la piste par défaut (2, 440 Hz) joue.
#[test]
fn given_no_track_id_when_opening_then_the_default_track_plays() {
    let mut s = AudioDecoderSession::open(file(), 0).expect("ouverture");
    assert_eq!((s.track_id(), s.channels(), s.sample_rate()), (2, 2, 48_000));
    let (samples, _) = read_blocks(&mut s, 10);
    assert!((tone_hz(&samples, 2, 48_000) - 440.0).abs() < 30.0);
}

/// GIVEN un identifiant de piste vidéo, inexistant ou illisible (Opus) THEN refus typé, jamais de silence.
#[test]
fn given_a_video_missing_or_unreadable_track_id_when_opening_then_typed_refusal() {
    for id in [1u32, 99, u32::MAX, 4] {
        assert_eq!(
            AudioDecoderSession::open_track(file(), 0, Some(id)).err(),
            Some(ErrorCode::UnsupportedAudio),
            "{id}"
        );
    }
}

/// Critère 2.1 : GIVEN la lecture de la piste 2 WHEN la piste 3 est choisie THEN les blocs suivants sont à 880 Hz au
/// nouveau format, la position ne saute pas de plus de 40 ms et la bascule prend moins de 150 ms.
#[test]
fn given_a_playing_track_when_selecting_another_then_new_tone_same_position_and_fast() {
    let mut s = AudioDecoderSession::open(file(), 0).expect("ouverture");
    let (_, _) = read_blocks(&mut s, 10);
    let before = s.position_us();
    let t = Instant::now();
    s.select_track(3).expect("bascule");
    let elapsed = t.elapsed();
    assert_eq!((s.track_id(), s.channels(), s.sample_rate()), (3, 1, 44_100));
    let (samples, first_pts) = read_blocks(&mut s, 10);
    assert!((tone_hz(&samples, 1, 44_100) - 880.0).abs() < 30.0);
    assert!((first_pts - before).abs() <= 40_000, "saut de position : {before} -> {first_pts}");
    assert!(elapsed.as_millis() < 150, "bascule en {elapsed:?}");
}

/// Critère 2.2 et 2.3 : GIVEN la lecture de la piste 2 WHEN une piste illisible, vidéo ou inexistante est demandée
/// THEN réponse typée, la piste 2 continue sans coupure.
#[test]
fn given_a_playing_track_when_selecting_a_bad_track_then_typed_refusal_and_playback_unchanged() {
    let mut s = AudioDecoderSession::open(file(), 0).expect("ouverture");
    let (_, _) = read_blocks(&mut s, 5);
    for id in [4u32, 1, 99, 0] {
        assert_eq!(s.select_track(id), Err(ErrorCode::UnsupportedAudio), "{id}");
        assert_eq!((s.track_id(), s.channels(), s.sample_rate()), (2, 2, 48_000));
    }
    let (samples, _) = read_blocks(&mut s, 10);
    assert!((tone_hz(&samples, 2, 48_000) - 440.0).abs() < 30.0);
}

/// GIVEN une position au-delà de la fin d'une piste plus courte que le fichier WHEN elle est choisie THEN la bascule
/// réussit et la piste se termine, sans erreur.
#[test]
fn given_a_shorter_track_when_selected_past_its_end_then_it_is_selected_and_ends_cleanly() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ZZ-TEST-piste-courte.mkv");
    let mut s = AudioDecoderSession::open(File::open(path).expect("fixture"), 0).expect("ouverture");
    s.seek(1_500_000).expect("saut");
    assert_eq!(s.select_track(3), Ok(()));
    assert_eq!(s.track_id(), 3);
    let mut block = Vec::new();
    assert_eq!(s.next_block(&mut block).expect("fin propre"), None);
    s.seek(0).expect("retour au début");
    let (samples, _) = read_blocks(&mut s, 10);
    assert!(!samples.is_empty(), "la piste rejoue avant sa fin");
}

#[cfg(windows)]
/// Le compteur de poignées est celui du processus : les autres essais de ce fichier, lancés en parallèle, le
/// déplacent. La mesure se fait donc dans un processus qui ne joue que cet essai : vrai s'il y a été lancé et a réussi.
fn measured_alone(test: &str) -> bool {
    const ALONE: &str = "UTSUSHI_ISOLATED_HANDLE_TEST";
    if std::env::var_os(ALONE).is_some() {
        return false;
    }
    let output = std::process::Command::new(std::env::current_exe().expect("binaire d'essai"))
        .args([test, "--exact", "--include-ignored", "--test-threads=1", "--nocapture"])
        .env(ALONE, "1")
        .output()
        .expect("essai relancé seul");
    let report = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && report.contains("1 passed"), "essai seul en échec :\n{report}\n{errors}");
    true
}

/// Critère 2.6 : GIVEN 10 changements de piste de suite THEN le décodeur suit chaque fois, sans fuite de poignée.
#[cfg(windows)]
#[test]
fn given_ten_track_switches_when_done_then_no_handle_leak() {
    if measured_alone("given_ten_track_switches_when_done_then_no_handle_leak") {
        return;
    }
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    fn handles() -> u32 {
        let mut n = 0u32;
        // SAFETY : lecture du compteur de poignées du processus courant.
        unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n).expect("compteur") };
        n
    }
    let mut s = AudioDecoderSession::open(file(), 0).expect("ouverture");
    let _ = read_blocks(&mut s, 3);
    s.select_track(3).expect("première bascule");
    let baseline = handles();
    for i in 0..10 {
        s.select_track(if i % 2 == 0 { 2 } else { 3 }).expect("bascule");
        let _ = read_blocks(&mut s, 2);
    }
    assert!(handles() <= baseline + 2, "poignées : {baseline} -> {}", handles());
}
