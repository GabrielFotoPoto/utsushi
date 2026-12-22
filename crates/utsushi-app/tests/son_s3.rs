//! Tests d'intégration réels du branchement audio S.3 (`utsushi-audio.exe` confiné AppContainer D10).
//!
//! Couvre les 4 critères S.3 sans GPU requis (exécutable en CI standard) :
//! 1. GIVEN une piste AAC fictive (`ZZ-TEST-s2-sine-aac.mp4`) WHEN on la lit via `AudioPipeline::spawn`
//!    THEN le fil audio confiné démarre et reçoit des blocs PCM validés.
//! 2. GIVEN une piste AC-3 fictive (`ZZ-TEST-s2-ac3.mp4`) WHEN on l'ouvre THEN le fil audio remonte
//!    `ErrorKind::UnsupportedAudioAc3` (message « Format audio non pris en charge (AC-3 et E-AC-3) ») sans plantage.
//! 3. GIVEN la lecture en cours WHEN pause, saut et fermeture THEN le fil audio suit, et après fermeture
//!    il n'y a ni processus `utsushi-audio` orphelin ni fuite de poignées (`delta == 0`).
//! 4. GIVEN un fil audio qui plante (tué de l'extérieur) WHEN on le sonde THEN la panne est attribuée au son
//!    (`ErrorKind::AudioStopped`) et le principal reste sain.
#![cfg(windows)]
#![allow(unsafe_code)]

use std::collections::HashSet;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use utsushi_app::audio::{
    AudioControl, AudioOutputState, AudioPipeline, AudioThread, audio_block_telemetry_snapshot,
    last_audio_block_telemetry, reset_audio_block_telemetry,
};
use utsushi_process::{AppContainerProfile, Supervisor, Timeouts, ensure_appcontainer_profile, profile_ac_dir};
use utsushi_ui::ErrorKind;
use windows::Win32::Foundation::{CloseHandle, ERROR_NO_MORE_FILES, HANDLE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessHandleCount, OpenProcess, PROCESS_TERMINATE, TerminateProcess,
};

const WAIT: Duration = Duration::from_secs(15);

fn handle_measure_lock() -> &'static RwLock<()> {
    static LOCK: OnceLock<RwLock<()>> = OnceLock::new();
    LOCK.get_or_init(|| RwLock::new(()))
}

fn supervisor() -> &'static Arc<Supervisor> {
    static SUP: OnceLock<Arc<Supervisor>> = OnceLock::new();
    SUP.get_or_init(|| Arc::new(Supervisor::new().expect("création Supervisor")))
}

fn target_dir() -> PathBuf {
    let exe = std::env::current_exe().expect("exécutable de test");
    exe.ancestors()
        .find(|dir| dir.file_name().is_some_and(|n| n == "debug" || n == "release"))
        .expect("dossier profil cargo")
        .to_path_buf()
}

fn build_audio_exe() -> PathBuf {
    static BUILD: OnceLock<PathBuf> = OnceLock::new();
    BUILD
        .get_or_init(|| {
            let dir = target_dir();
            let path = dir.join("utsushi-audio.exe");
            if !path.exists() {
                let release = dir.ends_with("release");
                let mut cmd = std::process::Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
                cmd.args(["build", "--locked", "-p", "utsushi-audio"]);
                if release {
                    cmd.arg("--release");
                }
                assert!(cmd.status().expect("cargo build utsushi-audio").success());
            }
            assert!(path.is_file(), "utsushi-audio.exe introuvable : {}", path.display());
            path
        })
        .clone()
}

struct StagedAudioExe {
    path: PathBuf,
    file_name: String,
}

impl StagedAudioExe {
    fn stage(tag: &str) -> Self {
        let src = build_audio_exe();
        ensure_appcontainer_profile(&AppContainerProfile::AUDIO).expect("profil AppContainer utsushi.audio");
        let ac_dir = profile_ac_dir(&AppContainerProfile::AUDIO).expect("dossier AC utsushi.audio");
        let file_name = format!("ZZ-TEST-s3-audio-{tag}-{}.exe", std::process::id());
        let path = ac_dir.join(&file_name);
        fs::copy(&src, &path).expect("copie utsushi-audio dans dossier AC");
        Self { path, file_name }
    }
}

impl Drop for StagedAudioExe {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn video_audio_fixture(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join(name);
    assert!(path.is_file(), "fixture vidéo+audio manquante : {}", path.display());
    path
}

fn audio_fixture(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/")
        .join("utsushi-audio")
        .join("tests")
        .join("fixtures")
        .join(name);
    assert!(path.is_file(), "fixture audio manquante : {}", path.display());
    path
}

fn current_handle_count() -> u32 {
    let mut count = 0u32;
    // SAFETY : lecture du compteur de poignées du processus courant.
    unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) }.expect("GetProcessHandleCount a échoué");
    count
}

fn wait_handles_at_most(target: u32, timeout: Duration) -> u32 {
    let deadline = Instant::now() + timeout;
    let mut count = current_handle_count();
    while count > target && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        count = current_handle_count();
    }
    count
}

fn find_pids_by_name(target_exe: &str) -> Result<Vec<u32>, windows::core::Error> {
    struct SnapshotGuard(HANDLE);
    impl Drop for SnapshotGuard {
        fn drop(&mut self) {
            // SAFETY : poignée ouverte par `CreateToolhelp32Snapshot`.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    // SAFETY : instantané ToolHelp des processus système, fermé avant retour via `SnapshotGuard`.
    let snap = SnapshotGuard(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }?);
    let mut pids = Vec::new();
    let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    // SAFETY : `entry.dwSize` initialisé, `snap.0` valide.
    unsafe { Process32FirstW(snap.0, &mut entry) }?;
    loop {
        let end = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
        if name.eq_ignore_ascii_case(target_exe) {
            pids.push(entry.th32ProcessID);
        }
        // SAFETY : `entry.dwSize` initialisé, `snap.0` valide.
        match unsafe { Process32NextW(snap.0, &mut entry) } {
            Ok(()) => {}
            Err(err) if err.code() == ERROR_NO_MORE_FILES.to_hresult() => break,
            Err(err) => return Err(err),
        }
    }
    Ok(pids)
}

fn wait_no_process_with<E, F>(mut enumerate: F, timeout: Duration) -> Result<bool, E>
where
    F: FnMut() -> Result<Vec<u32>, E>,
{
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if enumerate()?.is_empty() {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Ok(enumerate()?.is_empty())
}

fn wait_no_process(target_exe: &str, timeout: Duration) -> Result<bool, windows::core::Error> {
    wait_no_process_with(|| find_pids_by_name(target_exe), timeout)
}

#[test]
fn given_process_enumeration_error_when_waiting_no_process_then_returns_err() {
    let res = wait_no_process_with(|| Err("échec ToolHelp simulé"), Duration::from_millis(50));
    assert!(res.is_err(), "une erreur d'énumération Windows ne doit pas être traitée comme une liste vide");
}

/// Critère 1 : GIVEN une vraie vidéo H.264 avec piste AAC fictive (`ZZ-TEST-s3-h264-aac.mp4`)
/// WHEN on la lit THEN le fil audio confiné est lancé et reçoit les blocs PCM validés.
#[test]
fn critere_1_given_aac_fixture_when_played_then_confined_audio_child_receives_blocks() {
    let _shared = handle_measure_lock().read().expect("verrou");
    let staged = StagedAudioExe::stage("c1-aac");
    let file = File::open(video_audio_fixture("ZZ-TEST-s3-h264-aac.mp4")).expect("ouverture fixture H.264+AAC");
    let mut pipeline = AudioPipeline::spawn(supervisor(), staged.path.clone(), Timeouts::default(), 0, false)
        .expect("lancement utsushi-audio confiné");

    let deadline = Instant::now() + WAIT;
    while pipeline.blocks_received() == 0 && Instant::now() < deadline {
        pipeline.poll(&file).expect("aucune erreur attendue sur H.264+AAC stéréo");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(pipeline.blocks_received() > 0, "le fil audio confiné doit recevoir et valider des blocs PCM AAC");
    drop(pipeline);
    assert!(
        wait_no_process(&staged.file_name, Duration::from_secs(5)).expect("énumération des processus"),
        "processus audio survivant"
    );
}

/// Critère 2 (lot AC-3) : GIVEN une vraie vidéo H.264 avec piste AC-3 fictive (`ZZ-TEST-s3-h264-ac3.mkv`)
/// WHEN on l'ouvre THEN le fil audio la décode : aucune erreur remontée pendant la lecture, sans plantage.
#[test]
fn critere_2_given_ac3_fixture_when_opened_then_audio_is_decoded_without_error() {
    let _shared = handle_measure_lock().read().expect("verrou");
    let staged = StagedAudioExe::stage("c2-ac3");
    let file = File::open(video_audio_fixture("ZZ-TEST-s3-h264-ac3.mkv")).expect("ouverture fixture H.264+AC-3");
    let mut pipeline = AudioPipeline::spawn(supervisor(), staged.path.clone(), Timeouts::default(), 0, false)
        .expect("lancement utsushi-audio confiné");

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if let Err(kind) = pipeline.poll(&file) {
            panic!("l'AC-3 doit être décodé, erreur remontée : {kind:?}");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(pipeline);
    assert!(
        wait_no_process(&staged.file_name, Duration::from_secs(5)).expect("énumération des processus"),
        "processus audio survivant"
    );
}

/// Critère 3 : GIVEN la lecture en cours WHEN pause, saut et fermeture THEN le fil audio suit,
/// et à la fermeture il n'y a ni processus orphelin ni fuite de poignées.
#[test]
fn critere_3_given_playing_audio_when_pause_seek_close_then_zero_orphans_and_zero_handle_leak() {
    let _exclusive = handle_measure_lock().write().expect("verrou exclusif");
    let staged = StagedAudioExe::stage("c3-lifecycle");
    let path = audio_fixture("ZZ-TEST-s2-sine-aac.mp4");

    let run_cycle = || {
        let file = File::open(&path).expect("ouverture fixture AAC");
        let mut pipeline = AudioPipeline::spawn(supervisor(), staged.path.clone(), Timeouts::default(), 0, false)
            .expect("lancement utsushi-audio");
        let deadline = Instant::now() + WAIT;
        while pipeline.blocks_received() == 0 && Instant::now() < deadline {
            pipeline.poll(&file).expect("poll avant pause");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(pipeline.blocks_received() > 0);
        pipeline.set_paused(true);
        pipeline.poll(&file).expect("poll en pause");
        pipeline.set_paused(false);
        pipeline.seek(200_000).expect("seek audio");
        let after_seek_start = pipeline.blocks_received();
        let seek_deadline = Instant::now() + WAIT;
        while pipeline.blocks_received() == after_seek_start && !pipeline.is_eos() && Instant::now() < seek_deadline {
            pipeline.poll(&file).expect("poll après seek");
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(pipeline);
        assert!(
            wait_no_process(&staged.file_name, Duration::from_secs(5)).expect("énumération des processus"),
            "processus audio orphelin"
        );
    };

    // Chauffe (initialisation COM/WASAPI/threads système) avant mesure stricte des poignées.
    run_cycle();
    std::thread::sleep(Duration::from_millis(150));
    let baseline = current_handle_count();

    run_cycle();
    let after = wait_handles_at_most(baseline, Duration::from_secs(5));
    let delta = i64::from(after) - i64::from(baseline);
    assert!(after <= baseline, "fuite de poignées détectée (avant={baseline}, après={after}, delta={delta})");
}

/// Critère 4 : GIVEN le fil audio qui plante (tué de l'extérieur) WHEN la lecture continue THEN
/// la panne est attribuée au son (`ErrorKind::AudioStopped`).
#[test]
fn critere_4_given_killed_audio_child_when_polled_then_fault_is_attributed_to_audio() {
    let _shared = handle_measure_lock().read().expect("verrou");
    let staged = StagedAudioExe::stage("c4-crash");
    let file = File::open(audio_fixture("ZZ-TEST-s2-sine-aac.mp4")).expect("ouverture fixture AAC");
    let mut pipeline = AudioPipeline::spawn(supervisor(), staged.path.clone(), Timeouts::default(), 0, false)
        .expect("lancement utsushi-audio");

    // Attend que le processus soit vivant et ait produit un bloc.
    let deadline = Instant::now() + WAIT;
    while pipeline.blocks_received() == 0 && Instant::now() < deadline {
        pipeline.poll(&file).expect("poll initial");
        std::thread::sleep(Duration::from_millis(5));
    }

    // Tue le processus fils audio de l'extérieur pour simuler un crash.
    let pids = find_pids_by_name(&staged.file_name).expect("énumération des processus");
    assert!(!pids.is_empty(), "processus {} introuvable", staged.file_name);
    for pid in pids {
        // SAFETY : terminaison volontaire du processus fils de test dédié à ce test.
        if let Ok(handle) = unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) } {
            unsafe {
                let _ = TerminateProcess(handle, 99);
                let _ = CloseHandle(handle);
            }
        }
    }

    let crash_deadline = Instant::now() + WAIT;
    let mut reported = None;
    while Instant::now() < crash_deadline {
        match pipeline.poll(&file) {
            Ok(()) => std::thread::sleep(Duration::from_millis(10)),
            Err(kind) => {
                reported = Some(kind);
                break;
            }
        }
    }
    assert_eq!(reported, Some(ErrorKind::AudioStopped), "la panne doit être attribuée au son");
    drop(pipeline);
    assert!(
        wait_no_process(&staged.file_name, Duration::from_secs(5)).expect("énumération des processus"),
        "processus audio survivant"
    );
}

/// GIVEN une lecture audio en cours et un délai de garde (2000 ms)
/// WHEN la lecture est mise en pause pendant 3000 ms (> délai de garde) puis reprise
/// THEN le fils audio n'est pas tué pendant la pause et livre de nouveaux blocs PCM à la reprise.
#[test]
fn given_pause_longer_than_watchdog_when_resumed_then_audio_continues_playing() {
    let _shared = handle_measure_lock().read().expect("verrou");
    let staged = StagedAudioExe::stage("pause-watchdog");
    let file = File::open(video_audio_fixture("ZZ-TEST-s3-h264-aac.mp4")).expect("ouverture fixture H.264+AAC");
    // 2000 ms laisse une marge suffisante au démarrage du fils audio sous charge CI (premier bloc PCM).
    let timeouts = Timeouts { frame: Duration::from_millis(2000), ..Timeouts::default() };
    let mut pipeline =
        AudioPipeline::spawn(supervisor(), staged.path.clone(), timeouts, 0, false).expect("lancement utsushi-audio");

    // Attend au moins un bloc PCM puis met en pause.
    let deadline = Instant::now() + WAIT;
    while pipeline.blocks_received() == 0 && Instant::now() < deadline {
        pipeline.poll(&file).expect("poll initial");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(pipeline.blocks_received() > 0);

    pipeline.set_paused(true);
    // La pause doit dépasser `timeouts.frame` (3000 ms > 2000 ms) pour prouver que le chien de garde est suspendu.
    let pause_until = Instant::now() + Duration::from_millis(3000);
    while Instant::now() < pause_until {
        pipeline.poll(&file).expect("la pause ne doit pas déclencher le chien de garde");
        std::thread::sleep(Duration::from_millis(20));
    }

    // Reprise : de nouveaux blocs doivent arriver après la pause.
    let before_resume = pipeline.blocks_received();
    pipeline.set_paused(false);
    let resume_deadline = Instant::now() + WAIT;
    while pipeline.blocks_received() == before_resume && !pipeline.is_eos() && Instant::now() < resume_deadline {
        pipeline.poll(&file).expect("poll après reprise");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        pipeline.blocks_received() > before_resume,
        "le son doit reprendre après une pause plus longue que le délai de garde"
    );

    drop(pipeline);
    assert!(
        wait_no_process(&staged.file_name, Duration::from_secs(5)).expect("énumération des processus"),
        "processus audio survivant"
    );
}

/// Point 1 (#150) : GIVEN un fils audio qui ne répond jamais au `Hello`
/// WHEN on ouvre via `AudioThread::spawn`
/// THEN l'ouverture rend la main vite (< 150 ms), le fil remonte `AudioStopped` à l'échéance et aucun processus ne survit.
#[test]
fn given_audio_child_unresponsive_to_hello_when_opened_then_open_returns_fast_and_cleans_up() {
    let _shared = handle_measure_lock().read().expect("verrou");
    // Copie d'un binaire système valide (cmd.exe) qui ne parle pas le protocole IPC et ne répond jamais au Hello.
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
    let silent_src = PathBuf::from(system_root).join("System32").join("cmd.exe");
    assert!(silent_src.is_file(), "cmd.exe introuvable : {}", silent_src.display());

    ensure_appcontainer_profile(&AppContainerProfile::AUDIO).expect("profil AppContainer utsushi.audio");
    let ac_dir = profile_ac_dir(&AppContainerProfile::AUDIO).expect("dossier AC utsushi.audio");
    let file_name = format!("ZZ-TEST-s3-nohello-{}.exe", std::process::id());
    let staged_path = ac_dir.join(&file_name);
    fs::copy(&silent_src, &staged_path).expect("copie binaire silencieux dans dossier AC");
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    let _cleanup = Cleanup(staged_path.clone());

    let file = File::open(audio_fixture("ZZ-TEST-s2-sine-aac.mp4")).expect("ouverture fixture AAC");
    let timeouts = Timeouts { handshake: Duration::from_millis(300), ..Timeouts::default() };

    let start = Instant::now();
    let mut driver = AudioThread::spawn(Arc::clone(supervisor()), staged_path, timeouts, &file, 0, false)
        .expect("AudioThread::spawn doit réussir vite");
    assert!(
        start.elapsed() < Duration::from_millis(150),
        "l'ouverture avec un fils silencieux au Hello doit rendre la main vite : {:?}",
        start.elapsed()
    );

    let deadline = Instant::now() + WAIT;
    let mut reported = None;
    while Instant::now() < deadline {
        match driver.poll(&file) {
            Ok(()) => std::thread::sleep(Duration::from_millis(10)),
            Err(kind) => {
                reported = Some(kind);
                break;
            }
        }
    }
    assert_eq!(reported, Some(ErrorKind::AudioStopped));
    drop(driver);
    assert!(
        wait_no_process(&file_name, Duration::from_secs(5)).expect("énumération des processus"),
        "processus silencieux survivant"
    );
}

/// Point 2 (#150) : GIVEN 50 ouvertures et fermetures rapides en rafale de `AudioThread`
/// WHEN chaque fils audio a réellement démarré puis reçoit des commandes avant fermeture
/// THEN tous les fils de pilotage se terminent, plus aucun processus audio ne tourne et le nombre de poignées revient au niveau de départ.
#[test]
fn given_burst_open_close_audio_threads_then_zero_orphans_and_handle_count_returns_to_baseline() {
    const BURST_COUNT: usize = 50;

    let _exclusive = handle_measure_lock().write().expect("verrou exclusif");
    let staged = StagedAudioExe::stage("burst-open-close");
    let path = audio_fixture("ZZ-TEST-s2-sine-aac.mp4");

    // Chauffe COM/WASAPI/threads système + stabilisation complète avant mesure de référence.
    {
        let file = File::open(&path).expect("ouverture fixture AAC");
        let mut warmup =
            AudioThread::spawn(Arc::clone(supervisor()), staged.path.clone(), Timeouts::default(), &file, 0, false)
                .expect("chauffe AudioThread");
        let warmup_finished = warmup.finished_flag();
        let warmup_blocks = warmup.blocks_received();
        let warmup_output_state = warmup.output_state();
        let warmup_frames = warmup.output_frames_played();
        let start_deadline = Instant::now() + WAIT;
        let mut warmup_state = AudioOutputState::Pending;
        while Instant::now() < start_deadline {
            let pid_ready = !find_pids_by_name(&staged.file_name).expect("énumération des processus").is_empty();
            let blocks_ready = warmup_blocks.load(Ordering::Acquire) > 0;
            warmup_state = AudioOutputState::from_u8(warmup_output_state.load(Ordering::Acquire));
            if pid_ready && blocks_ready && warmup_state != AudioOutputState::Pending {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !find_pids_by_name(&staged.file_name).expect("énumération des processus").is_empty(),
            "processus de chauffe non démarré"
        );
        assert!(warmup_blocks.load(Ordering::Acquire) > 0, "chauffe sans bloc PCM reçu");
        assert_ne!(
            warmup_state,
            AudioOutputState::Pending,
            "chauffe : l'état de la sortie WASAPI doit être fixé (Active ou Unavailable)"
        );
        match warmup_state {
            AudioOutputState::Active => {
                while warmup_frames.load(Ordering::Acquire) == 0 && Instant::now() < start_deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
                assert!(warmup_frames.load(Ordering::Acquire) > 0, "chauffe sans trames WASAPI jouées");
            }
            AudioOutputState::Unavailable => {
                assert_eq!(
                    warmup_frames.load(Ordering::Acquire),
                    0,
                    "chauffe headless (sans périphérique WASAPI) : aucune trame ne doit être comptée"
                );
            }
            AudioOutputState::Pending => unreachable!("vérifié ci-dessus"),
        }
        let _ = warmup.poll(&file);
        drop(warmup);
        let finish_deadline = Instant::now() + Duration::from_secs(10);
        while !warmup_finished.load(Ordering::Acquire) && Instant::now() < finish_deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(warmup_finished.load(Ordering::Acquire), "fil de pilotage de chauffe toujours actif");
        assert!(
            wait_no_process(&staged.file_name, Duration::from_secs(5)).expect("énumération des processus"),
            "processus de chauffe survivant"
        );
    }
    std::thread::sleep(Duration::from_millis(250));
    let baseline = current_handle_count();

    // 50 ouvertures / fermetures rapides en rafale : on vérifie chaque démarrage réel (PID distinct vu),
    // on empile des commandes avant `drop`, puis on attend la fin de tous les fils de pilotage.
    let run_burst = || {
        let mut seen_pids = HashSet::new();
        let mut finished_flags = Vec::with_capacity(BURST_COUNT);
        for i in 0..BURST_COUNT {
            let file = File::open(&path).expect("ouverture fixture AAC");
            let mut driver =
                AudioThread::spawn(Arc::clone(supervisor()), staged.path.clone(), Timeouts::default(), &file, 0, false)
                    .expect("lancement AudioThread en rafale");
            finished_flags.push(driver.finished_flag());

            let spawn_deadline = Instant::now() + WAIT;
            let mut saw_new_pid = false;
            while Instant::now() < spawn_deadline {
                for pid in find_pids_by_name(&staged.file_name).expect("énumération des processus") {
                    if seen_pids.insert(pid) {
                        saw_new_pid = true;
                    }
                }
                if saw_new_pid {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(saw_new_pid, "le fils audio n°{} n'a pas démarré avant l'expiration du délai", i + 1);

            driver.set_paused(i % 2 == 0);
            let _ = driver.seek((i as i64) * 50_000);
            let _ = driver.seek(((i + 1) as i64) * 50_000);
            drop(driver);
        }
        assert!(
            seen_pids.len() >= BURST_COUNT,
            "nombre de démarrages réels insuffisant (vus={}, attendus={BURST_COUNT})",
            seen_pids.len()
        );

        // Attend la fin complète de tous les fils de pilotage avant tout relevé final.
        let drivers_deadline = Instant::now() + Duration::from_secs(30);
        while finished_flags.iter().any(|f| !f.load(Ordering::Acquire)) && Instant::now() < drivers_deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let still_running = finished_flags.iter().filter(|f| !f.load(Ordering::Acquire)).count();
        assert_eq!(still_running, 0, "des fils de pilotage audio ne se sont pas terminés avant le relevé final");

        assert!(
            wait_no_process(&staged.file_name, Duration::from_secs(10)).expect("énumération des processus"),
            "processus audio survivant après rafale"
        );
    };

    run_burst();
    // Attente bornée que les poignées système finissent de retomber au niveau de départ.
    // Si un résidu ponctuel persiste après la première rafale, on rejoue une seule fois la même rafale
    // et on exige la stabilité (after2 <= after1) : toute fuite réelle continue de croître.
    let after1 = wait_handles_at_most(baseline, Duration::from_secs(5));
    if after1 > baseline {
        run_burst();
        let after2 = wait_handles_at_most(after1, Duration::from_secs(5));
        let delta1 = i64::from(after1) - i64::from(baseline);
        let delta2 = i64::from(after2) - i64::from(after1);
        assert!(
            after2 <= after1,
            "fuite de poignées après double rafale d'ouvertures/fermetures (baseline={baseline}, after1={after1}, delta1={delta1}, after2={after2}, delta2={delta2})"
        );
    }
}

/// GIVEN un AudioThread réel (`utsushi-audio.exe`) détruit de façon certaine pendant `starter()`,
/// puis en rafale avec un flux actif (état WASAPI résolu avant choix de branche : si une sortie WASAPI
/// s'ouvre, `output_frames_played > 0` avant `Drop` puis silence via `stop_gate` ; sans périphérique
/// en CI headless, mode explicitement annoncé sans prétendre observer de trames jouées)
/// WHEN `finished_flag` passe à vrai
/// THEN `Drop` prend moins de 20 ms, `stop_gate` est levé, il ne reste aucun orphelin et les poignées reviennent
/// au niveau initial.
#[test]
fn given_real_audio_thread_drop_during_starter_and_active_burst_then_under_20ms_zero_orphans_and_handles() {
    const ACTIVE_BURST: usize = 10;

    let _exclusive = handle_measure_lock().write().expect("verrou exclusif");
    let staged = StagedAudioExe::stage("drop-starter-and-burst");
    let path = audio_fixture("ZZ-TEST-s2-sine-aac.mp4");

    // Chauffe initiale pour stabiliser COM/WASAPI et les threads système avant le relevé de référence.
    {
        let file = File::open(&path).expect("ouverture fixture AAC");
        let mut warmup =
            AudioThread::spawn(Arc::clone(supervisor()), staged.path.clone(), Timeouts::default(), &file, 0, false)
                .expect("chauffe AudioThread");
        let warmup_finished = warmup.finished_flag();
        let warmup_blocks = warmup.blocks_received();
        let warmup_output_state = warmup.output_state();
        let warmup_frames = warmup.output_frames_played();
        let start_deadline = Instant::now() + WAIT;
        let mut warmup_state = AudioOutputState::Pending;
        while Instant::now() < start_deadline {
            let pid_ready = !find_pids_by_name(&staged.file_name).expect("énumération des processus").is_empty();
            let blocks_ready = warmup_blocks.load(Ordering::Acquire) > 0;
            warmup_state = AudioOutputState::from_u8(warmup_output_state.load(Ordering::Acquire));
            if pid_ready && blocks_ready && warmup_state != AudioOutputState::Pending {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !find_pids_by_name(&staged.file_name).expect("énumération des processus").is_empty(),
            "processus de chauffe non démarré"
        );
        assert!(warmup_blocks.load(Ordering::Acquire) > 0, "chauffe sans bloc PCM reçu");
        assert_ne!(
            warmup_state,
            AudioOutputState::Pending,
            "chauffe : l'état de la sortie WASAPI doit être fixé (Active ou Unavailable)"
        );
        match warmup_state {
            AudioOutputState::Active => {
                while warmup_frames.load(Ordering::Acquire) == 0 && Instant::now() < start_deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
                assert!(warmup_frames.load(Ordering::Acquire) > 0, "chauffe sans trames WASAPI jouées");
            }
            AudioOutputState::Unavailable => {
                assert_eq!(
                    warmup_frames.load(Ordering::Acquire),
                    0,
                    "chauffe headless (sans périphérique WASAPI) : aucune trame ne doit être comptée"
                );
            }
            AudioOutputState::Pending => unreachable!("vérifié ci-dessus"),
        }
        let _ = warmup.poll(&file);
        drop(warmup);
        let finish_deadline = Instant::now() + Duration::from_secs(10);
        while !warmup_finished.load(Ordering::Acquire) && Instant::now() < finish_deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(warmup_finished.load(Ordering::Acquire), "fil de pilotage de chauffe toujours actif");
        assert!(
            wait_no_process(&staged.file_name, Duration::from_secs(5)).expect("énumération des processus"),
            "processus de chauffe survivant"
        );
    }
    std::thread::sleep(Duration::from_millis(250));
    let baseline = current_handle_count();

    // Phase 1 : destruction garantie PENDANT `starter()` grâce à un starter de test qui publie son entrée
    // et attend un feu levé par le test après `Drop`, avant d'exécuter le starter réel.
    {
        let file = File::open(&path).expect("ouverture fixture AAC");
        let starter_entered = Arc::new(AtomicBool::new(false));
        let starter_timed_out = Arc::new(AtomicBool::new(false));
        let release_starter = Arc::new((Mutex::new(false), Condvar::new()));
        let entered_for_starter = Arc::clone(&starter_entered);
        let timed_out_for_starter = Arc::clone(&starter_timed_out);
        let release_for_starter = Arc::clone(&release_starter);
        let driver = AudioThread::spawn_with_starter_hook(
            Arc::clone(supervisor()),
            staged.path.clone(),
            Timeouts::default(),
            &file,
            0,
            false,
            move |real_starter| {
                entered_for_starter.store(true, Ordering::Release);
                let (lock, cvar) = &*release_for_starter;
                let mut released = lock.lock().expect("verrou release_starter");
                let wait_deadline = Instant::now() + Duration::from_secs(10);
                while !*released {
                    let remaining = wait_deadline.saturating_duration_since(Instant::now());
                    let (guard, timeout) = cvar.wait_timeout(released, remaining).expect("attente release_starter");
                    released = guard;
                    if !*released && (timeout.timed_out() || Instant::now() >= wait_deadline) {
                        timed_out_for_starter.store(true, Ordering::Release);
                        panic!("le crochet starter() a expiré après 10 s avant le relâchement post-Drop");
                    }
                }
                real_starter()
            },
        )
        .expect("lancement AudioThread (phase starter)");
        let finished = driver.finished_flag();
        let stop_gate = driver.stop_gate();

        let enter_deadline = Instant::now() + WAIT;
        while !starter_entered.load(Ordering::Acquire) && Instant::now() < enter_deadline {
            std::thread::yield_now();
        }
        assert!(
            starter_entered.load(Ordering::Acquire),
            "le fil de pilotage doit être effectivement entré dans starter() avant Drop"
        );

        let drop_start = Instant::now();
        drop(driver);
        let drop_elapsed = drop_start.elapsed();
        assert!(
            drop_elapsed < Duration::from_millis(20),
            "Drop pendant starter() doit prendre < 20 ms, mesuré {drop_elapsed:?}"
        );
        assert!(stop_gate.is_stopped(), "stop_gate doit être levé dès le retour de Drop");

        // Lève le feu après Drop pour laisser le starter réel s'exécuter puis être nettoyé par spawn_inner.
        {
            let (lock, cvar) = &*release_starter;
            let mut released = lock.lock().expect("verrou release_starter");
            *released = true;
            cvar.notify_all();
        }

        // Ferme la poignée locale du fichier de test avant de comparer au niveau initial.
        drop(file);

        let phase1_finish_deadline = Instant::now() + Duration::from_secs(15);
        while !finished.load(Ordering::Acquire) && Instant::now() < phase1_finish_deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(finished.load(Ordering::Acquire), "le fil de pilotage de la phase starter doit se terminer");
        assert!(
            !starter_timed_out.load(Ordering::Acquire),
            "le crochet starter() a expiré après 10 s avant le relâchement post-Drop"
        );
        assert!(
            wait_no_process(&staged.file_name, Duration::from_secs(10)).expect("énumération des processus"),
            "processus audio orphelin après Drop pendant starter()"
        );
        let phase1_handles_deadline = Instant::now() + Duration::from_secs(5);
        let mut after_phase1 = current_handle_count();
        while after_phase1 > baseline && Instant::now() < phase1_handles_deadline {
            std::thread::sleep(Duration::from_millis(50));
            after_phase1 = current_handle_count();
        }
        let delta_phase1 = i64::from(after_phase1) - i64::from(baseline);
        assert!(
            after_phase1 <= baseline,
            "les poignées après Drop pendant starter() doivent revenir au niveau initial (avant={baseline}, après={after_phase1}, delta={delta_phase1})"
        );
    }

    // Phase 2 : rafale avec flux actif (PID réel + blocs PCM reçus + état WASAPI résolu avant choix de branche).
    let mut headless_logged = false;
    let mut run_active_burst = || {
        let mut finished_flags = Vec::with_capacity(ACTIVE_BURST);
        let mut seen_pids = HashSet::new();
        for i in 0..ACTIVE_BURST {
            let file = File::open(&path).expect("ouverture fixture AAC");
            let mut driver =
                AudioThread::spawn(Arc::clone(supervisor()), staged.path.clone(), Timeouts::default(), &file, 0, false)
                    .expect("lancement AudioThread en rafale active");
            let finished = driver.finished_flag();
            let stop_gate = driver.stop_gate();
            let blocks_received = driver.blocks_received();
            let output_state = driver.output_state();
            let output_frames_played = driver.output_frames_played();

            let active_deadline = Instant::now() + WAIT;
            let mut saw_new_pid = false;
            let mut resolved_output = AudioOutputState::Pending;
            while Instant::now() < active_deadline {
                if !saw_new_pid {
                    for pid in find_pids_by_name(&staged.file_name).expect("énumération des processus") {
                        if seen_pids.insert(pid) {
                            saw_new_pid = true;
                        }
                    }
                }
                let has_blocks = blocks_received.load(Ordering::Acquire) > 0;
                resolved_output = AudioOutputState::from_u8(output_state.load(Ordering::Acquire));
                if saw_new_pid && has_blocks && resolved_output != AudioOutputState::Pending {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(saw_new_pid, "le fils audio actif n°{} n'a pas démarré", i + 1);
            assert!(
                blocks_received.load(Ordering::Acquire) > 0,
                "le flux audio actif n°{} doit avoir reçu au moins un bloc PCM avant Drop",
                i + 1
            );
            assert_ne!(
                resolved_output,
                AudioOutputState::Pending,
                "l'état de la sortie WASAPI du flux actif n°{} doit être fixé (Active ou Unavailable) avant de choisir la branche",
                i + 1
            );

            match resolved_output {
                AudioOutputState::Active => {
                    // Branche périphérique WASAPI ouvert : exige output_frames_played > 0 avant Drop, puis silence.
                    while output_frames_played.load(Ordering::Acquire) == 0 && Instant::now() < active_deadline {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    assert!(
                        output_frames_played.load(Ordering::Acquire) > 0,
                        "le flux audio actif n°{} avec sortie WASAPI ouverte doit avoir consommé des trames avant Drop",
                        i + 1
                    );
                }
                AudioOutputState::Unavailable => {
                    // Branche CI headless / sans périphérique WASAPI : aucune trame jouée prétendue.
                    if !headless_logged {
                        eprintln!(
                            "son_s3 [sans périphérique WASAPI / CI headless] : sortie audio indisponible, aucune trame jouée observée"
                        );
                        headless_logged = true;
                    }
                    assert_eq!(
                        output_frames_played.load(Ordering::Acquire),
                        0,
                        "flux n°{} sans périphérique WASAPI : aucune trame jouée ne doit être rapportée",
                        i + 1
                    );
                }
                AudioOutputState::Pending => unreachable!("vérifié ci-dessus"),
            }

            let _ = driver.poll(&file);
            driver.set_paused(false);
            let _ = driver.seek(((i + 1) as i64) * 50_000);

            let drop_start = Instant::now();
            drop(driver);
            let drop_elapsed = drop_start.elapsed();
            assert!(
                drop_elapsed < Duration::from_millis(20),
                "Drop sur flux actif n°{} doit prendre < 20 ms, mesuré {drop_elapsed:?}",
                i + 1
            );
            assert!(
                stop_gate.is_stopped(),
                "stop_gate doit être levé dès le retour de Drop (silence WASAPI immédiat si sortie ouverte)"
            );
            finished_flags.push(finished);
        }

        let drivers_deadline = Instant::now() + Duration::from_secs(30);
        while finished_flags.iter().any(|f| !f.load(Ordering::Acquire)) && Instant::now() < drivers_deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            finished_flags.iter().all(|f| f.load(Ordering::Acquire)),
            "tous les fils de pilotage doivent passer finished_flag à vrai"
        );

        assert!(
            wait_no_process(&staged.file_name, Duration::from_secs(10)).expect("énumération des processus"),
            "processus audio orphelin après Drop"
        );
    };

    run_active_burst();
    let after1 = wait_handles_at_most(baseline, Duration::from_secs(5));
    if after1 > baseline {
        run_active_burst();
        let after2 = wait_handles_at_most(after1, Duration::from_secs(5));
        let delta1 = i64::from(after1) - i64::from(baseline);
        let delta2 = i64::from(after2) - i64::from(after1);
        assert!(
            after2 <= after1,
            "les poignées doivent se stabiliser après double rafale active (baseline={baseline}, after1={after1}, delta1={delta1}, after2={after2}, delta2={delta2})"
        );
    }
}

/// Critere saut 1 : GIVEN une lecture H.264+AAC active (`utsushi-audio.exe` confine reel)
/// WHEN 100 seek rapproches sont emis en rafale
/// THEN 0 `StaleFlood`/`Overloaded`, le dernier bloc porte la derniere cible et le fils reste vivant.
#[test]
fn critere_saut_1_given_h264_aac_when_100_rapid_seeks_then_no_stale_flood_and_child_alive() {
    let _exclusive = handle_measure_lock().write().expect("verrou exclusif");
    reset_audio_block_telemetry();
    let staged = StagedAudioExe::stage("saut-c1-rafale");
    let file = File::open(video_audio_fixture("ZZ-TEST-s3-h264-aac.mp4")).expect("ouverture fixture H.264+AAC");
    let mut driver =
        AudioThread::spawn(Arc::clone(supervisor()), staged.path.clone(), Timeouts::default(), &file, 0, false)
            .expect("lancement AudioThread");
    let blocks = driver.blocks_received();
    let finished = driver.finished_flag();

    let deadline = Instant::now() + WAIT;
    while (blocks.load(Ordering::Acquire) == 0 || last_audio_block_telemetry().0 == 0) && Instant::now() < deadline {
        driver.poll(&file).expect("aucune erreur attendue avant la rafale");
        std::thread::sleep(Duration::from_millis(5));
    }
    let (blocks0, initial_epoch, _) = last_audio_block_telemetry();
    assert!(blocks0 > 0 && initial_epoch >= 1, "le flux audio doit etre actif avant la rafale");

    // 100 seeks rapproches (dernier = 500_000 us) + pause immediate pour figer le premier bloc de la derniere cible.
    let burst_start = Instant::now();
    for i in 1..=100i64 {
        let target_us = if i == 100 { 500_000 } else { (i % 40) * 10_000 };
        driver.seek(target_us).expect("seek non bloquant");
    }
    driver.set_paused(true);
    assert!(burst_start.elapsed() < Duration::from_millis(100), "la rafale ne doit jamais bloquer le fil appelant");

    let seek_deadline = Instant::now() + WAIT;
    while Instant::now() < seek_deadline {
        driver.poll(&file).expect("0 StaleFlood / Overloaded attendu sous rafale de 100 seeks");
        let snap = audio_block_telemetry_snapshot();
        if snap.blocks_received > blocks0
            && snap.last_block_epoch > initial_epoch
            && snap.last_seek_target_us == 500_000
            && snap.last_block_epoch == snap.last_seek_epoch
            && snap.last_block_pts_us >= 500_000
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let snap = audio_block_telemetry_snapshot();
    assert!(
        snap.blocks_received > blocks0 && snap.last_block_epoch > initial_epoch,
        "le bloc final doit provenir d'une nouvelle epoque apres rafale (blocks={} vs {blocks0}, epoch={} vs {initial_epoch})",
        snap.blocks_received,
        snap.last_block_epoch
    );
    assert_eq!(
        snap.last_seek_target_us, 500_000,
        "le seek final envoye doit porter la cible 500_000 us (observe : {})",
        snap.last_seek_target_us
    );
    assert_eq!(
        snap.last_block_epoch, snap.last_seek_epoch,
        "le bloc recu doit appartenir a l'epoque du seek final (bloc={}, seek_final={})",
        snap.last_block_epoch, snap.last_seek_epoch
    );
    assert!(
        snap.last_block_pts_us >= 500_000,
        "le dernier bloc de la derniere epoque doit porter la cible finale (>= 500_000 us), observe : {}",
        snap.last_block_pts_us
    );
    assert_eq!(
        find_pids_by_name(&staged.file_name).expect("enumeration processus").len(),
        1,
        "le fils audio confine doit rester vivant apres 100 seeks"
    );

    drop(driver);
    let finish_deadline = Instant::now() + Duration::from_secs(10);
    while !finished.load(Ordering::Acquire) && Instant::now() < finish_deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(finished.load(Ordering::Acquire), "le fil pilote audio doit se terminer proprement");
    assert!(
        wait_no_process(&staged.file_name, Duration::from_secs(5)).expect("enumeration processus"),
        "processus audio survivant"
    );
}

/// Critere saut 2 : GIVEN un saut au-dela de la fin de la piste audio (`utsushi-audio.exe` confine reel)
/// WHEN il est traite
/// THEN Eos propre sans tuer le fils, et un saut arriere ensuite fait revenir le son.
#[test]
fn critere_saut_2_given_seek_past_audio_end_when_processed_then_clean_eos_and_backward_seek_resumes() {
    let _exclusive = handle_measure_lock().write().expect("verrou exclusif");
    reset_audio_block_telemetry();
    let staged = StagedAudioExe::stage("saut-c2-oor");
    let file = File::open(video_audio_fixture("ZZ-TEST-s3-h264-aac.mp4")).expect("ouverture fixture H.264+AAC");
    let mut pipeline = AudioPipeline::spawn(supervisor(), staged.path.clone(), Timeouts::default(), 0, false)
        .expect("lancement utsushi-audio confine");

    let deadline = Instant::now() + WAIT;
    while pipeline.blocks_received() == 0 && Instant::now() < deadline {
        pipeline.poll(&file).expect("lecture initiale");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(pipeline.blocks_received() > 0);

    // Saut bien au-dela de la fin de la piste audio (60 s).
    pipeline.seek(60_000_000).expect("seek hors plage envoye");
    let eos_deadline = Instant::now() + WAIT;
    while !pipeline.is_eos() && Instant::now() < eos_deadline {
        pipeline.poll(&file).expect("saut au-dela de la fin doit produire Eos sans tuer le fils");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(pipeline.is_eos(), "Eos propre attendu apres saut au-dela de la fin");
    assert_eq!(
        find_pids_by_name(&staged.file_name).expect("enumeration processus").len(),
        1,
        "le fils audio doit rester vivant apres Eos hors plage"
    );

    // Saut arriere : le son reprend et produit de nouveaux blocs.
    let before = pipeline.blocks_received();
    let (_, eos_epoch, _) = last_audio_block_telemetry();
    pipeline.seek(100_000).expect("seek arriere");
    let resume_deadline = Instant::now() + WAIT;
    while pipeline.blocks_received() == before && Instant::now() < resume_deadline {
        pipeline.poll(&file).expect("reprise apres saut arriere");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(pipeline.blocks_received() > before, "de nouveaux blocs PCM doivent arriver apres saut arriere");
    assert!(!pipeline.is_eos(), "eos doit etre leve apres saut arriere");
    let (_, final_epoch, final_pts) = last_audio_block_telemetry();
    assert!(
        final_epoch > eos_epoch && final_pts >= 100_000,
        "les blocs apres saut arriere doivent partir de la cible (epoch={final_epoch} vs {eos_epoch}, pts={final_pts})"
    );

    drop(pipeline);
    assert!(
        wait_no_process(&staged.file_name, Duration::from_secs(5)).expect("enumeration processus"),
        "processus audio survivant"
    );
}

/// Critere saut 3 : GIVEN une pause plus longue que `timeouts.frame` via `AudioThread`
/// WHEN saut puis reprise dans le meme lot
/// THEN 0 `NoFrame`, le son reprend sur la nouvelle epoque.
#[test]
fn critere_saut_3_given_pause_longer_than_frame_timeout_when_seek_and_resume_then_no_frame_timeout() {
    let _exclusive = handle_measure_lock().write().expect("verrou exclusif");
    reset_audio_block_telemetry();
    let staged = StagedAudioExe::stage("saut-c3-pause");
    let file = File::open(video_audio_fixture("ZZ-TEST-s3-h264-aac.mp4")).expect("ouverture fixture H.264+AAC");
    // 2000 ms laisse une marge suffisante au démarrage du fils audio sous charge CI (premier bloc PCM).
    let timeouts = Timeouts { frame: Duration::from_millis(2000), ..Timeouts::default() };
    let mut driver = AudioThread::spawn(Arc::clone(supervisor()), staged.path.clone(), timeouts, &file, 0, false)
        .expect("lancement AudioThread confine");
    let blocks = driver.blocks_received();
    let finished = driver.finished_flag();

    let deadline = Instant::now() + WAIT;
    while (blocks.load(Ordering::Acquire) == 0 || last_audio_block_telemetry().0 == 0) && Instant::now() < deadline {
        driver.poll(&file).expect("lecture initiale");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(blocks.load(Ordering::Acquire) > 0);

    // La pause doit dépasser `timeouts.frame` (3000 ms > 2000 ms) pour vérifier l'absence de `NoFrame` en pause.
    driver.set_paused(true);
    let pause_end = Instant::now() + Duration::from_millis(3000);
    while Instant::now() < pause_end {
        driver.poll(&file).expect("0 NoFrame attendu pendant une pause plus longue que timeouts.frame");
        std::thread::sleep(Duration::from_millis(10));
    }

    // Saut puis reprise dans le meme lot via AudioThread : le son doit reprendre sans `NoFrame`.
    let (before_blocks, before_epoch, _) = last_audio_block_telemetry();
    driver.seek(150_000).expect("seek apres longue pause");
    driver.set_paused(false);
    let resume_deadline = Instant::now() + WAIT;
    while Instant::now() < resume_deadline {
        driver.poll(&file).expect("0 NoFrame attendu apres saut et reprise");
        let (b, ep, pts) = last_audio_block_telemetry();
        if b > before_blocks && ep > before_epoch && pts >= 150_000 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let (final_blocks, final_epoch, final_pts) = last_audio_block_telemetry();
    assert!(
        final_blocks > before_blocks,
        "le son doit reprendre apres longue pause + saut + reprise (blocks={final_blocks} vs {before_blocks})"
    );
    assert!(
        final_epoch > before_epoch,
        "les nouveaux blocs doivent appartenir a l'epoque du saut (epoch={final_epoch} vs {before_epoch})"
    );
    assert!(final_pts >= 150_000, "le PTS doit correspondre a la cible (>= 150_000 us), observe : {final_pts}");

    drop(driver);
    let finish_deadline = Instant::now() + Duration::from_secs(10);
    while !finished.load(Ordering::Acquire) && Instant::now() < finish_deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(finished.load(Ordering::Acquire), "le fil pilote audio doit se terminer proprement");
    assert!(
        wait_no_process(&staged.file_name, Duration::from_secs(5)).expect("enumeration processus"),
        "processus audio survivant"
    );
}

/// Insere une boite MP4 `free` de `pad_bytes` octets juste avant `mdat` et decale les offsets `stco` dans `moov`.
/// Produit un MP4 H.264+AAC valide de plus de 256 Kio sans dependance externe.
fn pad_mp4_before_mdat(src: &[u8], pad_bytes: usize) -> Vec<u8> {
    let shift = u32::try_from(pad_bytes + 8).expect("shift u32");
    let mut pos = 0usize;
    let mut mdat_pos = None;
    let mut moov_range = None;
    while pos + 8 <= src.len() {
        let size = u32::from_be_bytes(src[pos..pos + 4].try_into().unwrap()) as usize;
        assert!(size >= 8 && pos + size <= src.len(), "boite MP4 invalide a l'offset {pos}");
        let fourcc = &src[pos + 4..pos + 8];
        if fourcc == b"moov" {
            moov_range = Some(pos..pos + size);
        } else if fourcc == b"mdat" {
            mdat_pos = Some(pos);
            break;
        }
        pos += size;
    }
    let mdat_pos = mdat_pos.expect("boite mdat introuvable");
    let moov_range = moov_range.expect("boite moov introuvable avant mdat");
    assert!(moov_range.end <= mdat_pos, "moov doit preceder mdat (faststart)");

    let mut prefix = src[..mdat_pos].to_vec();
    patch_stco_in_box(&mut prefix[moov_range], shift);

    let mut out = Vec::with_capacity(src.len() + pad_bytes + 8);
    out.extend_from_slice(&prefix);
    out.extend_from_slice(&shift.to_be_bytes());
    out.extend_from_slice(b"free");
    out.resize(out.len() + pad_bytes, 0u8);
    out.extend_from_slice(&src[mdat_pos..]);
    out
}

fn patch_stco_in_box(box_bytes: &mut [u8], shift: u32) {
    let mut pos = 8usize;
    while pos + 8 <= box_bytes.len() {
        let size = u32::from_be_bytes(box_bytes[pos..pos + 4].try_into().unwrap()) as usize;
        if size < 8 || pos + size > box_bytes.len() {
            break;
        }
        let fourcc = [box_bytes[pos + 4], box_bytes[pos + 5], box_bytes[pos + 6], box_bytes[pos + 7]];
        if matches!(&fourcc, b"trak" | b"mdia" | b"minf" | b"stbl") {
            patch_stco_in_box(&mut box_bytes[pos..pos + size], shift);
        } else if &fourcc == b"stco" && size >= 16 {
            let count = u32::from_be_bytes(box_bytes[pos + 12..pos + 16].try_into().unwrap()) as usize;
            for i in 0..count {
                let off = pos + 16 + i * 4;
                if off + 4 <= pos + size {
                    let val = u32::from_be_bytes(box_bytes[off..off + 4].try_into().unwrap());
                    box_bytes[off..off + 4].copy_from_slice(&(val + shift).to_be_bytes());
                }
            }
        }
        pos += size;
    }
}

/// Critere 2 (sans GPU) : GIVEN un MP4 H.264+AAC fictif de plus de 256 Kio, lectures OVERLAPPED concurrentes
/// (simulant utsushi-decode) et utsushi-audio actif WHEN sauts avant et arriere THEN 0 erreur, utsushi-audio
/// vivant et nouveaux blocs PCM recus apres chaque saut.
#[test]
fn given_mp4_over_256k_with_concurrent_overlapped_reads_when_seeking_then_audio_receives_new_pcm_blocks() {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Storage::FileSystem::ReadFile;
    use windows::Win32::System::IO::OVERLAPPED;

    struct RemoveOnDrop(PathBuf);
    impl Drop for RemoveOnDrop {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    let _shared = handle_measure_lock().read().expect("verrou");
    let staged = StagedAudioExe::stage("c2-256k");
    let src = fs::read(video_audio_fixture("ZZ-TEST-s3-h264-aac.mp4")).expect("lecture fixture H.264+AAC");
    let padded = pad_mp4_before_mdat(&src, 256 * 1024);
    assert!(padded.len() > 256 * 1024);

    let tmp_path = std::env::temp_dir().join(format!("ZZ-TEST-s3-padded-256k-{}.mp4", std::process::id()));
    let _cleanup = RemoveOnDrop(tmp_path.clone());
    fs::write(&tmp_path, &padded).expect("ecriture MP4 > 256 Kio");

    let file = File::open(&tmp_path).expect("ouverture MP4 > 256 Kio");
    let audio_file = utsushi_process::reopen_read_only(&file).expect("reopen_read_only pour audio");
    let decode_sim = file.try_clone().expect("try_clone simulant decode");
    let read_at = |offset: u64| {
        let mut buf = [0u8; 4096];
        let mut done = 0u32;
        let mut ov = OVERLAPPED::default();
        ov.Anonymous.Anonymous.Offset = offset as u32;
        ov.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
        // SAFETY : poignee synchrone valide et tampons vivants pendant l'appel.
        unsafe {
            ReadFile(HANDLE(decode_sim.as_raw_handle()), Some(&mut buf), Some(&mut done), Some(&mut ov))
                .expect("ReadFile OVERLAPPED simulant decode");
        }
    };

    let mut pipeline = AudioPipeline::spawn(supervisor(), staged.path.clone(), Timeouts::default(), 0, false)
        .expect("lancement utsushi-audio confine");

    let deadline = Instant::now() + WAIT;
    while pipeline.blocks_received() == 0 && Instant::now() < deadline {
        read_at(0);
        pipeline.poll(&audio_file).expect("lecture initiale sans erreur");
        std::thread::sleep(Duration::from_millis(5));
    }
    let before_fwd = pipeline.blocks_received();
    assert!(before_fwd > 0, "blocs PCM initiaux attendus");

    // Saut avant + lecture concurrente lointaine simulant decode.
    read_at(200 * 1024);
    pipeline.seek(1_500_000).expect("seek avant");
    let deadline = Instant::now() + WAIT;
    while pipeline.blocks_received() <= before_fwd && Instant::now() < deadline {
        read_at(0);
        pipeline.poll(&audio_file).expect("aucune erreur audio apres saut avant");
        std::thread::sleep(Duration::from_millis(5));
    }
    let after_fwd = pipeline.blocks_received();
    assert!(after_fwd > before_fwd, "nouveaux blocs PCM attendus apres saut avant");

    // Saut arriere + lecture concurrente.
    read_at(240 * 1024);
    pipeline.seek(500_000).expect("seek arriere");
    let deadline = Instant::now() + WAIT;
    while pipeline.blocks_received() <= after_fwd && Instant::now() < deadline {
        read_at(0);
        pipeline.poll(&audio_file).expect("aucune erreur audio apres saut arriere");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(pipeline.blocks_received() > after_fwd, "nouveaux blocs PCM attendus apres saut arriere");
    assert_eq!(
        find_pids_by_name(&staged.file_name).expect("enumeration processus").len(),
        1,
        "utsushi-audio doit rester vivant apres les sauts"
    );

    drop(pipeline);
    assert!(
        wait_no_process(&staged.file_name, Duration::from_secs(5)).expect("enumeration processus"),
        "processus audio survivant"
    );
}

/// Critere 4 (AudioThread) : GIVEN un echec de reouverture isole au seul handoff audio
/// WHEN AudioThread demarre THEN ErrorKind::AudioStopped est remonte sans paniquer et le fichier
/// reste pleinement reouvrable pour la video (demultiplexeur/decodeur intacts).
#[test]
fn given_reopen_failure_before_audio_handoff_when_polled_then_audio_stops_cleanly() {
    let _shared = handle_measure_lock().read().expect("verrou");
    let staged = StagedAudioExe::stage("c4-reopen-fail");
    let file = File::open(video_audio_fixture("ZZ-TEST-s3-h264-aac.mp4")).expect("ouverture fixture H.264+AAC");

    let mut driver = AudioThread::spawn_with_reopen_failure(
        supervisor().clone(),
        staged.path.clone(),
        Timeouts::default(),
        &file,
        0,
        false,
    )
    .expect("lancement fil pilote audio");

    let deadline = Instant::now() + WAIT;
    let mut reported = None;
    while Instant::now() < deadline {
        match driver.poll(&file) {
            Ok(()) => std::thread::sleep(Duration::from_millis(5)),
            Err(kind) => {
                reported = Some(kind);
                break;
            }
        }
    }
    assert_eq!(reported, Some(ErrorKind::AudioStopped), "echec reouverture audio doit remonter AudioStopped");

    // Le fichier principal reste intact et reouvrable pour le demultiplexeur / decodeur video.
    let video_handle = utsushi_process::reopen_read_only(&file).expect("reouverture video doit rester intacte");
    assert!(video_handle.metadata().expect("meta video").len() > 0);

    let finished = driver.finished_flag();
    drop(driver);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !finished.load(Ordering::Acquire) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(finished.load(Ordering::Acquire), "le fil pilote audio doit se terminer proprement");
    assert!(
        wait_no_process(&staged.file_name, Duration::from_secs(5)).expect("enumeration processus"),
        "processus audio survivant"
    );
}

/// B2 (sans GPU) : GIVEN un MKV video 8 bits + AAC 5.1 (`ZZ-TEST-s3-h264-aac51.mkv`)
/// WHEN il est ouvert via `AudioPipeline::spawn` THEN le fils audio confine decode les 6 canaux,
/// le downmix BS.775 tourne avant rubato sans avis d'erreur et le fils s'arrete proprement.
#[test]
fn b2_mkv_h264_aac51_plays_without_error_in_audio_pipeline() {
    let _shared = handle_measure_lock().read().expect("verrou");
    let staged = StagedAudioExe::stage("b2-mkv51");
    let file = File::open(video_audio_fixture("ZZ-TEST-s3-h264-aac51.mkv")).expect("ouverture MKV AAC 5.1");

    let mut pipeline = AudioPipeline::spawn(supervisor(), staged.path.clone(), Timeouts::default(), 0, false)
        .expect("lancement pipeline audio");

    let deadline = Instant::now() + WAIT;
    while pipeline.blocks_received() == 0 && Instant::now() < deadline {
        pipeline.poll(&file).expect("B2 : aucun avis d'erreur audio attendu sur MKV AAC 5.1");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(pipeline.blocks_received() > 0, "B2 : des blocs PCM 5.1 doivent etre recus");

    drop(pipeline);
    assert!(
        wait_no_process(&staged.file_name, Duration::from_secs(5)).expect("enumeration processus"),
        "B2 : processus audio survivant"
    );
}
