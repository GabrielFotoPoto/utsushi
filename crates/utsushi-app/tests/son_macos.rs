//! Le fil du son avec le vrai fils confiné et la vraie sortie CoreAudio, à volume nul (CM19 de `docs/LOT-MACOS.md`).
#![cfg(target_os = "macos")]

mod macos_commun;

use std::fs::File;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use utsushi_app::audio::{AudioControl, AudioOutputState, AudioThread};
use utsushi_process::{Launcher, Timeouts};

use macos_commun::{executable, fixture};

const LIMIT: Duration = Duration::from_secs(10);
/// Un bloc du fils audio : 20 ms.
const BLOCK_US: i64 = 20_000;
/// Aucune sortie ordinaire ne descend sous 44 100 trames par seconde ; marge de 5 %.
const SLOWEST_RATE: i64 = 41_900;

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
    until("horloge", || clock(&sound) > 100_000);
    let frames = sound.output_frames_played();
    let (begin, from, frames_from) = (Instant::now(), clock(&sound), frames.load(Ordering::Acquire));
    std::thread::sleep(Duration::from_secs(1));
    let (heard, elapsed) = (clock(&sound) - from, begin.elapsed().as_micros() as i64);
    let consumed = (frames.load(Ordering::Acquire) - frames_from) as i64 * 1_000_000 / elapsed;
    let ahead_us = sound.blocks_received().load(Ordering::Acquire) as i64 * BLOCK_US - clock(&sound);
    let measure =
        format!("{heard} us entendues en {elapsed} us, {consumed} trames/s consommées, {ahead_us} us d'avance");
    // La sortie virtuelle de la CI consomme moins que son débit annoncé : l'horloge la suit, à raison. Un fils du son trop
    // lent (plus d'avance) ou une horloge mal calculée (débit normal) restent des échecs.
    let is_output_slow = consumed < SLOWEST_RATE && ahead_us > 300_000;
    if is_output_slow {
        // Écrit sans `println!`, que `cargo test` cache quand l'essai réussit.
        let _ = writeln!(std::io::stderr(), "son_macos : NON VÉRIFIÉ, l'heure du son face au temps réel ({measure})");
    } else {
        assert!((heard - elapsed).abs() < 60_000, "{measure}");
    }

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
