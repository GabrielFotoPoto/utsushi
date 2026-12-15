//! Lot son S.3a : le son branché dans l'app (`docs/LOT-SON.md`). Le vrai fils `utsushi-audio` confiné AppContainer, le
//! vrai superviseur et la vraie liaison du son du principal ; seule la sortie WASAPI est remplacée par un enregistreur
//! (aucun son sur la machine de test, aucun périphérique exigé). Fichiers de synthèse seulement (`ZZ-TEST-*`).
#![cfg(windows)]

mod commun;

use std::fs::File;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use commun::child_exe;
use utsushi_app::sound::{Sound, SoundNotice, SoundOutput};
use utsushi_process::{AppContainerProfile, Supervisor, Timeouts, ensure_appcontainer_profile, profile_ac_dir};
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessHandleCount, OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess,
    WaitForSingleObject,
};

const WAIT: Duration = Duration::from_secs(20);

/// Les tests partagent le compteur de poignées du processus : un à la fois.
fn serial() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn supervisor() -> &'static Supervisor {
    static SUPERVISOR: std::sync::OnceLock<Supervisor> = std::sync::OnceLock::new();
    SUPERVISOR.get_or_init(|| Supervisor::new().expect("superviseur"))
}

/// `utsushi-audio.exe` copié dans le dossier `AC` de son profil (lisible par l'AppContainer sans toucher aux ACL).
fn staged_audio_exe() -> PathBuf {
    static STAGED: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    STAGED
        .get_or_init(|| {
            let source = child_exe("utsushi-audio");
            ensure_appcontainer_profile(&AppContainerProfile::AUDIO).expect("profil AppContainer utsushi.audio");
            let dir = profile_ac_dir(&AppContainerProfile::AUDIO).expect("dossier AC").join("ZZ-TEST-son-s3-app");
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("dossier de dépôt");
            let target = dir.join(format!("utsushi-audio-{}.exe", std::process::id()));
            std::fs::copy(&source, &target).expect("copie de utsushi-audio");
            target
        })
        .clone()
}

fn fixture(name: &str) -> File {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../utsushi-audio/tests/fixtures").join(name);
    File::open(&path).unwrap_or_else(|e| panic!("fixture {name} : {e}"))
}

/// Ce que la sortie a reçu.
#[derive(Default)]
struct Tape {
    pushed: usize,
    queued: usize,
    plays: u32,
    pauses: u32,
    flushes: u32,
    peak: f32,
}

struct Recorder(Arc<Mutex<Tape>>);

impl SoundOutput for Recorder {
    fn sample_rate(&self) -> u32 {
        48_000
    }
    fn channels(&self) -> u8 {
        2
    }
    fn push(&mut self, samples: &[f32]) -> usize {
        let mut tape = self.0.lock().expect("enregistreur");
        tape.pushed += samples.len();
        tape.queued += samples.len();
        tape.peak = samples.iter().fold(tape.peak, |peak, s| peak.max(s.abs()));
        samples.len()
    }
    fn queued_samples(&self) -> usize {
        self.0.lock().expect("enregistreur").queued
    }
    fn play(&mut self) -> bool {
        self.0.lock().expect("enregistreur").plays += 1;
        true
    }
    fn pause(&mut self) {
        self.0.lock().expect("enregistreur").pauses += 1;
    }
    fn flush(&mut self) {
        let mut tape = self.0.lock().expect("enregistreur");
        tape.flushes += 1;
        tape.queued = 0;
    }
    fn is_lost(&self) -> bool {
        false
    }
    fn recover(&mut self) -> Option<bool> {
        None
    }
}

fn launch(name: &str) -> (Sound, Arc<Mutex<Tape>>) {
    let tape = Arc::new(Mutex::new(Tape::default()));
    let shared = Arc::clone(&tape);
    let file = fixture(name);
    let sound =
        Sound::launch(supervisor(), staged_audio_exe(), &file, 0, Timeouts::default(), move || Ok(Recorder(shared)))
            .unwrap_or_else(|notice| panic!("lancement du son impossible : {notice:?}"));
    (sound, tape)
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + WAIT;
    while Instant::now() < end {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("{what} : non atteint en {WAIT:?}");
}

fn pushed(tape: &Arc<Mutex<Tape>>) -> usize {
    tape.lock().expect("enregistreur").pushed
}

fn process_is_gone(pid: u32) -> bool {
    // SAFETY : ouverture d'un processus par son identifiant pour attendre sa fin ; la poignée est fermée ici.
    unsafe {
        match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            Err(_) => true,
            Ok(handle) => {
                let gone = WaitForSingleObject(handle, 5_000) == WAIT_OBJECT_0;
                let _ = CloseHandle(handle);
                gone
            }
        }
    }
}

fn handle_count() -> u32 {
    let mut count = 0;
    // SAFETY : lecture du compteur de poignées du processus courant.
    unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count).expect("compteur de poignées") };
    count
}

// --- Critère 1 : une piste AAC lance le fil audio, qui reçoit et joue les blocs ---------------------------------------

#[test]
fn given_an_aac_track_when_played_then_the_audio_child_is_launched_and_its_blocks_reach_the_output() {
    let _one_at_a_time = serial();
    let (sound, tape) = launch("ZZ-TEST-s2-sine-aac.mp4");
    sound.play();
    wait_until("blocs PCM reçus", || pushed(&tape) >= 20_000);
    wait_until("sortie lancée", || tape.lock().expect("enregistreur").plays >= 1);
    let tape = tape.lock().expect("enregistreur");
    // Le signal est un sinus de 440 Hz d'amplitude 0,5 : jamais du silence.
    assert!((0.3..=0.7).contains(&tape.peak), "crête {}", tape.peak);
    drop(tape);
    assert_eq!(sound.poll(), None);
}

// --- Critère 2 : AC-3, un avis clair, sans plantage et sans son -------------------------------------------------------

#[test]
fn given_an_ac3_track_when_played_then_a_notice_says_the_sound_is_unsupported_and_nothing_is_played() {
    let _one_at_a_time = serial();
    let (sound, tape) = launch("ZZ-TEST-s2-ac3.mp4");
    sound.play();
    let mut notice = None;
    wait_until("avis du son", || {
        notice = sound.poll();
        notice.is_some()
    });
    assert_eq!(notice, Some(SoundNotice::UnsupportedAc3));
    assert_eq!(pushed(&tape), 0, "aucun échantillon ne doit sortir");
    // Le son arrêté ne casse rien : ses commandes sont sans effet.
    sound.pause();
    sound.seek(1_000_000);
    sound.play();
}

#[test]
fn given_an_unsupported_multichannel_track_when_played_then_the_notice_is_unsupported_not_a_fault() {
    let _one_at_a_time = serial();
    let (sound, _tape) = launch("ZZ-TEST-s2-aac71.mp4");
    sound.play();
    let mut notice = None;
    wait_until("avis du son", || {
        notice = sound.poll();
        notice.is_some()
    });
    assert_eq!(notice, Some(SoundNotice::Unsupported));
}

// --- Critère 3 : pause, saut, fermeture ---------------------------------------------------------------------------------

#[test]
fn given_a_playing_sound_when_paused_seeked_and_resumed_then_the_output_follows() {
    let _one_at_a_time = serial();
    let (sound, tape) = launch("ZZ-TEST-s2-sine-aac.mp4");
    sound.play();
    wait_until("sortie lancée", || tape.lock().expect("enregistreur").plays >= 1);
    sound.pause();
    wait_until("sortie en pause", || tape.lock().expect("enregistreur").pauses >= 1);

    // Le fichier est fini de lire (0,5 s) : un saut relance le flux sous une nouvelle époque, l'ancien son est jeté.
    wait_until("fin du flux", || {
        let before = pushed(&tape);
        std::thread::sleep(Duration::from_millis(300));
        pushed(&tape) == before && before > 0
    });
    let before_seek = pushed(&tape);
    sound.seek(100_000);
    let mut why = None;
    wait_until("son rejoué après le saut", || {
        why = why.or(sound.poll());
        why.is_some() || pushed(&tape) >= before_seek + 10_000
    });
    assert_eq!(why, None, "le son ne doit pas tomber au saut");
    assert!(tape.lock().expect("enregistreur").flushes >= 1, "le saut doit jeter le son déjà en file");

    // En pause, le saut ne relance pas la sortie : l'image par image reste muette.
    let plays_while_paused = tape.lock().expect("enregistreur").plays;
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(tape.lock().expect("enregistreur").plays, plays_while_paused);
    sound.play();
    wait_until("reprise", || tape.lock().expect("enregistreur").plays > plays_while_paused);
    assert_eq!(sound.poll(), None);
}

#[test]
fn given_a_closed_sound_when_dropped_then_no_process_is_left_and_no_handle_leaks() {
    let _one_at_a_time = serial();
    // Un tour pour installer ce que le processus garde (fils de lecture, caches) avant de compter.
    let (warmup, tape) = launch("ZZ-TEST-s2-sine-aac.mp4");
    warmup.play();
    wait_until("blocs reçus", || pushed(&tape) > 0);
    let pid = warmup.pid();
    drop(warmup);
    assert!(process_is_gone(pid), "le fils audio doit être arrêté à la fermeture");

    let baseline = handle_count();
    for round in 0..6 {
        let (sound, tape) = launch("ZZ-TEST-s2-sine-aac.mp4");
        sound.play();
        wait_until("blocs reçus", || pushed(&tape) > 0);
        let pid = sound.pid();
        drop(sound);
        assert!(process_is_gone(pid), "tour {round} : processus audio resté vivant");
    }
    let after = handle_count();
    assert!(after <= baseline + 3, "fuite de poignées : {baseline} avant, {after} après 6 ouvertures et fermetures");
}

// --- Critère 4 : le fils audio tombe, la panne est attribuée au son ---------------------------------------------------

#[test]
fn given_the_audio_child_killed_during_playback_when_polled_then_the_fault_is_the_sounds_and_commands_stay_harmless() {
    let _one_at_a_time = serial();
    let (sound, tape) = launch("ZZ-TEST-s2-sine-aac.mp4");
    sound.play();
    wait_until("blocs reçus", || pushed(&tape) > 0);
    // SAFETY : arrêt brutal du fils audio de ce test, par son identifiant ; la poignée est fermée ici.
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, false, sound.pid()).expect("ouverture du fils audio");
        TerminateProcess(handle, 9).expect("arrêt du fils audio");
        let _ = CloseHandle(handle);
    }
    let mut notice = None;
    wait_until("avis du son", || {
        notice = sound.poll();
        notice.is_some()
    });
    assert_eq!(notice, Some(SoundNotice::Failed));
    sound.pause();
    sound.seek(0);
    sound.play();
}
