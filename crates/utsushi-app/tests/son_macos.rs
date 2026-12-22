//! Le fil du son avec le vrai fils confiné et la vraie sortie CoreAudio, à volume nul (CM19 de `docs/LOT-MACOS.md`).
#![cfg(target_os = "macos")]

mod macos_commun;

use std::fs::File;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use utsushi_app::audio::{AudioControl, AudioOutputState, AudioThread};
use utsushi_process::{Launcher, Timeouts};

use macos_commun::{executable, fixture};

const LIMIT: Duration = Duration::from_secs(10);

fn until(what: &str, mut is_true: impl FnMut() -> bool) {
    let end = Instant::now() + LIMIT;
    while !is_true() {
        assert!(Instant::now() < end, "{what} : jamais");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn l_heure_du_son_avance_comme_le_temps_s_arrete_en_pause_et_suit_un_saut() {
    let launcher = Arc::new(Launcher::start(&executable("utsushi-reaper")).unwrap());
    let file = File::open(fixture("ZZ-TEST-s3-h264-aac.mp4")).unwrap();
    let exe = executable("utsushi-audio");
    let mut sound =
        AudioThread::spawn_with_track(launcher, exe, Timeouts::default(), &file, 0, false, 0, None).unwrap();
    until("premier bloc", || sound.blocks_received().load(Ordering::Acquire) > 0);
    if sound.output_state().load(Ordering::Acquire) != AudioOutputState::Active as u8 {
        return println!("son_macos : NON VÉRIFIÉ, aucune sortie audio");
    }
    let clock = |sound: &AudioThread| sound.clock_position_us().unwrap_or(-1);
    // Une sortie qui hoquette (machine virtuelle de la CI) retarde l'horloge à raison : une seconde juste sur trois
    // suffit. Une horloge fausse l'est à chaque fois.
    let one_second = |sound: &AudioThread| {
        until("horloge", || clock(sound) > 100_000);
        let (begin, from) = (Instant::now(), clock(sound));
        std::thread::sleep(Duration::from_secs(1));
        (clock(sound) - from, begin.elapsed().as_micros() as i64)
    };
    let mut measures = Vec::new();
    for _ in 0..3 {
        let (heard, elapsed) = one_second(&sound);
        measures.push((heard, elapsed));
        if (heard - elapsed).abs() < 60_000 {
            break;
        }
        sound.seek(0).unwrap();
    }
    let is_right = measures.iter().any(|(heard, elapsed)| (heard - elapsed).abs() < 60_000);
    assert!(is_right, "(entendu, écoulé) en us : {measures:?}");

    sound.set_paused(true);
    std::thread::sleep(Duration::from_millis(150));
    let stopped_at = clock(&sound);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(clock(&sound), stopped_at);

    sound.seek(2_000_000).unwrap();
    assert_eq!(sound.clock_position_us(), None, "l'ancienne heure ne sert plus");
    sound.set_paused(false);
    until("saut", || sound.clock_position_us().is_some());
    assert!((1_900_000..2_200_000).contains(&clock(&sound)), "{}", clock(&sound));
    until("fin", || sound.clock_finished());
    assert!((2_900_000..3_200_000).contains(&clock(&sound)), "{}", clock(&sound));

    let is_over = sound.finished_flag();
    drop(sound);
    until("arrêt du fils", || is_over.load(Ordering::Acquire));
}
