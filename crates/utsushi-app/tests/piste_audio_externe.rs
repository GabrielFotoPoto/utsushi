//! Tests d'intégration réels de la piste audio externe (PR 5, CB2, CB3, cas 5) :
//! vrai fils `utsushi-audio.exe` confiné en AppContainer `utsushi.audio` (`Policies::STRICT`), sans GPU requis.
#![cfg(windows)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use utsushi_app::audio::{AudioControl, AudioThread};
use utsushi_app::piste_audio::open_external_audio_file;
use utsushi_process::{AppContainerProfile, Supervisor, Timeouts, ensure_appcontainer_profile, profile_ac_dir};
use utsushi_ui::ErrorKind;

const WAIT: Duration = Duration::from_secs(15);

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
}

impl StagedAudioExe {
    fn stage(tag: &str) -> Self {
        let src = build_audio_exe();
        ensure_appcontainer_profile(&AppContainerProfile::AUDIO).expect("profil AppContainer utsushi.audio");
        let ac_dir = profile_ac_dir(&AppContainerProfile::AUDIO).expect("dossier AC utsushi.audio");
        let file_name = format!("ZZ-TEST-ext-audio-{tag}-{}.exe", std::process::id());
        let path = ac_dir.join(file_name);
        fs::copy(&src, &path).expect("copie utsushi-audio dans dossier AC");
        Self { path }
    }
}

impl Drop for StagedAudioExe {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Écrit un fichier WAV PCM 16 bits stéréo 48 kHz valide de `duration_ms` ms.
fn write_pcm_wav(path: &Path, duration_ms: u32) {
    let sample_rate: u32 = 48_000;
    let channels: u16 = 2;
    let bits_per_sample: u16 = 16;
    let num_frames = (sample_rate as u64 * duration_ms as u64 / 1000) as usize;
    let data_bytes = (num_frames * usize::from(channels) * usize::from(bits_per_sample / 8)) as u32;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&channels.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    let byte_rate = sample_rate * u32::from(channels) * u32::from(bits_per_sample / 8);
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    let block_align = channels * (bits_per_sample / 8);
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&bits_per_sample.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for i in 0..num_frames {
        let s = ((i as f32 * 440.0 * 2.0 * std::f32::consts::PI / sample_rate as f32).sin() * 8000.0) as i16;
        wav.extend_from_slice(&s.to_le_bytes());
        wav.extend_from_slice(&s.to_le_bytes());
    }
    fs::write(path, &wav).expect("écriture WAV de test");
}

/// CB3 + Cas 5 : le fichier audio externe est ouvert en RO via `open_external_audio_file`, remis au vrai fils
/// confiné AppContainer `utsushi.audio`, validé sur un vrai WAV et refusé proprement sur un flux brut `.ac3` ou `.dts`.
#[test]
fn given_external_wav_and_unsupported_raw_files_when_spawned_in_confined_child_then_wav_decodes_and_raw_is_refused() {
    let dir = std::env::temp_dir().join(format!("ZZ-TEST-ext-audio-real-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("dossier de test");

    let wav_path = dir.join("ZZ-TEST-vf-externe.wav");
    write_pcm_wav(&wav_path, 300);

    let ac3_path = dir.join("ZZ-TEST-brut.ac3");
    let mut ac3_bytes = vec![0x0B, 0x77, 0x00, 0x00];
    ac3_bytes.resize(128, 0);
    fs::write(&ac3_path, &ac3_bytes).expect("écriture AC-3 brut");

    let dts_path = dir.join("ZZ-TEST-corrompu.dts");
    let mut dts_bytes = vec![0x7F, 0xFE, 0x80, 0x01];
    dts_bytes.resize(128, 0);
    fs::write(&dts_path, &dts_bytes).expect("écriture DTS brut");

    let staged = StagedAudioExe::stage("cb3");

    // 1. WAV valide : ouvert en RO, libelle assaini sans chemin, fils confine AppContainer decode >= 1 bloc PCM.
    let (wav_file, wav_label) = open_external_audio_file(&wav_path).expect("WAV local valide");
    assert_eq!(wav_label, "ZZ-TEST-vf-externe.wav");
    let mut driver = AudioThread::spawn_with_track(
        Arc::clone(supervisor()),
        staged.path.clone(),
        Timeouts::default(),
        &wav_file,
        0,
        true, // en pause, comme le candidat pendant le swap
        80,
        None,
    )
    .expect("démarrage fils audio confiné");

    let deadline = Instant::now() + WAIT;
    let mut got_block = false;
    while Instant::now() < deadline {
        driver.poll(&wav_file).expect("le WAV valide ne doit pas échouer");
        if driver.blocks_received().load(std::sync::atomic::Ordering::Acquire) > 0 {
            got_block = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(got_block, "le vrai fils confine AppContainer doit produire au moins un bloc PCM sur le WAV externe");
    let finished = driver.finished_flag();
    drop(driver);
    let stop_deadline = Instant::now() + Duration::from_secs(5);
    while !finished.load(std::sync::atomic::Ordering::Acquire) && Instant::now() < stop_deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(finished.load(std::sync::atomic::Ordering::Acquire), "le fils audio doit s'arreter proprement au Drop");

    // 2. AC-3 brut (non annonce dans le filtre) : refuse par detect_unsupported_raw_header dans le fils confine.
    let (ac3_file, _) = open_external_audio_file(&ac3_path).expect("AC-3 brut local ouvert RO");
    let mut ac3_driver = AudioThread::spawn_with_track(
        Arc::clone(supervisor()),
        staged.path.clone(),
        Timeouts::default(),
        &ac3_file,
        0,
        true,
        80,
        None,
    )
    .expect("démarrage fils sur AC-3 brut");
    let deadline = Instant::now() + WAIT;
    let mut ac3_err = None;
    while Instant::now() < deadline {
        if let Err(kind) = ac3_driver.poll(&ac3_file) {
            ac3_err = Some(kind);
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(ac3_err, Some(ErrorKind::UnsupportedAudioAc3), "AC-3 brut refuse dans le fils confine");
    drop(ac3_driver);

    // 3. DTS brut : refuse proprement dans le fils confine.
    let (dts_file, _) = open_external_audio_file(&dts_path).expect("DTS brut local ouvert RO");
    let mut dts_driver = AudioThread::spawn_with_track(
        Arc::clone(supervisor()),
        staged.path.clone(),
        Timeouts::default(),
        &dts_file,
        0,
        true,
        80,
        None,
    )
    .expect("démarrage fils sur DTS brut");
    let deadline = Instant::now() + WAIT;
    let mut dts_err = None;
    while Instant::now() < deadline {
        if let Err(kind) = dts_driver.poll(&dts_file) {
            dts_err = Some(kind);
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(dts_err, Some(ErrorKind::UnsupportedAudio), "DTS brut refuse dans le fils confine");
    drop(dts_driver);

    let _ = fs::remove_dir_all(&dir);
}

/// Point 3 (vrais processus sans GPU) : avec un fils actif en vie et un candidat remplace, attendre
/// `exit_flag()` (le vrai `finished_flag` de `AudioThread`) avant de lancer le candidat suivant garantit
/// qu'au plus 2 processus `utsushi-audio` coexistent, sans couper le son actif.
#[test]
fn given_real_confined_audio_children_when_waiting_exit_flag_before_respawn_then_at_most_two_live_and_active_stays_healthy()
 {
    use std::sync::atomic::Ordering;

    let dir = std::env::temp_dir().join(format!("ZZ-TEST-ext-audio-max2-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("dossier de test");

    let wav_active = dir.join("ZZ-TEST-actif.wav");
    let wav_cand1 = dir.join("ZZ-TEST-cand1.wav");
    let wav_cand2 = dir.join("ZZ-TEST-cand2.wav");
    write_pcm_wav(&wav_active, 600);
    write_pcm_wav(&wav_cand1, 300);
    write_pcm_wav(&wav_cand2, 300);

    let staged = StagedAudioExe::stage("max2");

    let (active_file, _) = open_external_audio_file(&wav_active).expect("WAV actif");
    let mut active = AudioThread::spawn_with_track(
        Arc::clone(supervisor()),
        staged.path.clone(),
        Timeouts::default(),
        &active_file,
        0,
        true,
        80,
        None,
    )
    .expect("fils actif");

    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline {
        active.poll(&active_file).expect("actif sain");
        if active.blocks_received().load(Ordering::Acquire) > 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(active.blocks_received().load(Ordering::Acquire) > 0, "le fils actif doit produire un bloc");

    // Candidat 1 demarre (2 processus en vie : actif + cand1).
    let (cand1_file, _) = open_external_audio_file(&wav_cand1).expect("WAV cand1");
    let cand1 = AudioThread::spawn_with_track(
        Arc::clone(supervisor()),
        staged.path.clone(),
        Timeouts::default(),
        &cand1_file,
        0,
        true,
        80,
        None,
    )
    .expect("fils cand1");
    let cand1_exit = AudioControl::exit_flag(&cand1).expect("AudioThread expose exit_flag");

    // Arret asynchrone de cand1 : on attend la fin reelle avant de lancer cand2 (jamais 3 processus).
    drop(cand1);
    drop(cand1_file);
    let stop_deadline = Instant::now() + Duration::from_secs(5);
    while !cand1_exit.load(Ordering::Acquire) && Instant::now() < stop_deadline {
        // Pendant l'attente, le fils actif continue sans erreur ni coupure.
        active.poll(&active_file).expect("fils actif intact pendant l'arret de cand1");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(cand1_exit.load(Ordering::Acquire), "cand1 doit etre reellement termine avant le spawn de cand2");

    // Candidat 2 demarre seulement maintenant (toujours <= 2 processus : actif + cand2).
    let (cand2_file, _) = open_external_audio_file(&wav_cand2).expect("WAV cand2");
    let mut cand2 = AudioThread::spawn_with_track(
        Arc::clone(supervisor()),
        staged.path.clone(),
        Timeouts::default(),
        &cand2_file,
        0,
        true,
        80,
        None,
    )
    .expect("fils cand2");
    let deadline = Instant::now() + WAIT;
    let mut cand2_ok = false;
    while Instant::now() < deadline {
        active.poll(&active_file).expect("fils actif toujours sain");
        cand2.poll(&cand2_file).expect("fils cand2 sain");
        if cand2.blocks_received().load(Ordering::Acquire) > 0 {
            cand2_ok = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(cand2_ok, "cand2 doit decoder au moins un bloc apres arret reel de cand1");

    let active_exit = AudioControl::exit_flag(&active).expect("exit_flag actif");
    let cand2_exit = AudioControl::exit_flag(&cand2).expect("exit_flag cand2");
    drop(active);
    drop(cand2);
    let cleanup_deadline = Instant::now() + Duration::from_secs(5);
    while (!active_exit.load(Ordering::Acquire) || !cand2_exit.load(Ordering::Acquire))
        && Instant::now() < cleanup_deadline
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(active_exit.load(Ordering::Acquire) && cand2_exit.load(Ordering::Acquire));
    let _ = fs::remove_dir_all(&dir);
}
