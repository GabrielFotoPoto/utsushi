//! Essais d'intégration des critères du cadrage #7 (PR 3 : normalisation entre fichiers).
//!
//! Tous les essais tournent sur PC muet, sortie capturée en mémoire, sans ouvrir de fenêtre ni de périphérique audio.

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(windows)]
use std::time::{Duration, Instant};

use utsushi_app::data::{Change, Data};
#[cfg(windows)]
use utsushi_app::normalization::ConfinedMeasureRunner;
use utsushi_app::normalization::{MeasureRunner, NormalizationController, NormalizationSettings, NormalizationStatus};
use utsushi_audio::TruePeakLimiter;
use utsushi_audio::measure::measure_file;
#[cfg(windows)]
use utsushi_audio::measure::measure_file_confined_cancellable;
use utsushi_audio::normalize::{DEFAULT_TARGET_LUFS, LoudnessMeasure, NormalizationGain, normalization_gain_db};
#[cfg(windows)]
use utsushi_ipc::limits::AUDIO_MEASURE_TIMEOUT;
#[cfg(windows)]
use utsushi_process::{AppContainerProfile, Supervisor, ensure_appcontainer_profile, profile_ac_dir};
use utsushi_ui::menu::MenuNormalizationStatus;
use utsushi_ui::osd::OsdMessage;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct TempFile {
    path: PathBuf,
}

impl TempFile {
    fn new(prefix: &str, ext: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("utsushi-{prefix}-{}-{id}.{ext}", std::process::id()));
        Self { path }
    }

    fn open_read(&self) -> File {
        File::open(&self.path).expect("ouverture lecture fichier temporaire")
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Écrit un WAV PCM 16 bits stéréo 48 kHz depuis des échantillons f32 entrelacés.
fn write_wav_stereo_48k(samples: &[f32], prefix: &str) -> TempFile {
    let tmp = TempFile::new(prefix, "wav");
    let mut file = File::create(&tmp.path).expect("creation wav");
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);
    file.write_all(b"RIFF").unwrap();
    file.write_all(&riff_size.to_le_bytes()).unwrap();
    file.write_all(b"WAVE").unwrap();
    file.write_all(b"fmt ").unwrap();
    file.write_all(&16u32.to_le_bytes()).unwrap();
    file.write_all(&1u16.to_le_bytes()).unwrap(); // PCM
    file.write_all(&2u16.to_le_bytes()).unwrap(); // stéréo
    file.write_all(&48_000u32.to_le_bytes()).unwrap();
    file.write_all(&(48_000u32 * 4).to_le_bytes()).unwrap();
    file.write_all(&4u16.to_le_bytes()).unwrap();
    file.write_all(&16u16.to_le_bytes()).unwrap();
    file.write_all(b"data").unwrap();
    file.write_all(&data_bytes.to_le_bytes()).unwrap();
    let mut pcm = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        let clamped = s.clamp(-1.0, 1.0);
        let q = (clamped * 32767.0).round() as i16;
        pcm.extend_from_slice(&q.to_le_bytes());
    }
    file.write_all(&pcm).unwrap();
    tmp
}

/// Génère une sinusoïde 1 kHz stéréo 48 kHz d'amplitude `amp` et durée `secs`.
fn sine_stereo_48k(amp: f32, secs: usize) -> Vec<f32> {
    let frames = 48_000 * secs;
    let mut out = Vec::with_capacity(frames * 2);
    let omega = 2.0 * std::f32::consts::PI * 1000.0 / 48_000.0;
    for i in 0..frames {
        let s = amp * (omega * i as f32).sin();
        out.push(s);
        out.push(s);
    }
    out
}

/// Applique la chaîne normalisation + limiteur vraie crête (-1 dBTP) comme `AudioPipeline`.
fn apply_normalization_chain(samples: &[f32], gain_db: f32) -> Vec<f32> {
    let mut buf = samples.to_vec();
    let mut stage = NormalizationGain::default();
    stage.set_target_db(gain_db);
    let mut limiter = TruePeakLimiter::new(48_000, 2).expect("limiteur");
    let mut limited = Vec::new();
    let mut out = Vec::with_capacity(samples.len());
    for chunk in buf.chunks_mut(960 * 2) {
        stage.process_in_place(chunk, 48_000, 2);
        if stage.may_boost() {
            limiter.process_interleaved(chunk, &mut limited).expect("limiteur");
            out.extend_from_slice(&limited);
        } else {
            out.extend_from_slice(chunk);
        }
    }
    out
}

fn rms_db(samples: &[f32]) -> f64 {
    let sum_sq: f64 = samples.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    let mean_sq = sum_sq / samples.len().max(1) as f64;
    10.0 * mean_sq.max(1e-20).log10()
}

/// Critère 1 : deux fichiers fabriqués à -30 et -12 LUFS (crêtes basses) -> sortie à -18 LUFS à 1 LU près,
/// vraie crête <= -1 dBTP.
#[test]
fn given_two_files_at_minus_30_and_minus_12_lufs_when_normalized_then_both_reach_minus_18_lufs_within_1_lu() {
    // Amplitude pour une sinusoïde 1 kHz stéréo : ~0.032 donne ~-30 LUFS, ~0.255 donne ~-12 LUFS.
    let quiet_pcm = sine_stereo_48k(0.032, 3);
    let loud_pcm = sine_stereo_48k(0.255, 3);
    let quiet_wav = write_wav_stereo_48k(&quiet_pcm, "c1-quiet");
    let loud_wav = write_wav_stereo_48k(&loud_pcm, "c1-loud");

    let m_quiet = measure_file(quiet_wav.open_read(), None).expect("mesure quiet").expect("mesure exploitable");
    let m_loud = measure_file(loud_wav.open_read(), None).expect("mesure loud").expect("mesure exploitable");
    assert!((-32.0..=-28.0).contains(&m_quiet.integrated_lufs), "quiet={m_quiet:?}");
    assert!((-14.0..=-10.0).contains(&m_loud.integrated_lufs), "loud={m_loud:?}");

    let g_quiet = normalization_gain_db(m_quiet, DEFAULT_TARGET_LUFS);
    let g_loud = normalization_gain_db(m_loud, DEFAULT_TARGET_LUFS);
    assert!(g_quiet > 8.0, "gain quiet attendu positif : {g_quiet}");
    assert!(g_loud < -3.0, "gain loud attendu négatif : {g_loud}");

    let out_quiet_wav = write_wav_stereo_48k(&apply_normalization_chain(&quiet_pcm, g_quiet), "c1-out-quiet");
    let out_loud_wav = write_wav_stereo_48k(&apply_normalization_chain(&loud_pcm, g_loud), "c1-out-loud");

    let after_quiet = measure_file(out_quiet_wav.open_read(), None).expect("mesure out quiet").expect("mesure");
    let after_loud = measure_file(out_loud_wav.open_read(), None).expect("mesure out loud").expect("mesure");

    assert!(
        (after_quiet.integrated_lufs - DEFAULT_TARGET_LUFS).abs() <= 1.0,
        "sortie quiet attendue vers -18 LUFS : {after_quiet:?}"
    );
    assert!(
        (after_loud.integrated_lufs - DEFAULT_TARGET_LUFS).abs() <= 1.0,
        "sortie loud attendue vers -18 LUFS : {after_loud:?}"
    );
    assert!(after_quiet.true_peak_dbtp <= -1.0 + 0.05, "crête quiet={after_quiet:?}");
    assert!(after_loud.true_peak_dbtp <= -1.0 + 0.05, "crête loud={after_loud:?}");
}

/// Critère 2 : 30 s de dialogue à -40 dB sous l'action -> l'écart entre les deux passages reste inchangé à 0,5 dB près.
#[test]
fn given_30s_dialogue_40db_below_action_when_normalized_then_dynamic_gap_is_preserved() {
    let mut pcm = sine_stereo_48k(0.002, 30); // dialogue calme (-40 dB sous l'action)
    pcm.extend_from_slice(&sine_stereo_48k(0.2, 5)); // action (+40 dB au-dessus)
    let split = 48_000 * 30 * 2;
    let gap_before = rms_db(&pcm[split..]) - rms_db(&pcm[..split]);

    let wav = write_wav_stereo_48k(&pcm, "c2-dynamic");
    let measure = measure_file(wav.open_read(), None).expect("mesure").expect("mesure");
    let gain_db = normalization_gain_db(measure, DEFAULT_TARGET_LUFS);
    let processed = apply_normalization_chain(&pcm, gain_db);
    let gap_after = rms_db(&processed[split..]) - rms_db(&processed[..split]);

    assert!(
        (gap_after - gap_before).abs() <= 0.5,
        "écart dynamique modifié : avant={gap_before:.2} dB, après={gap_after:.2} dB (gain={gain_db:.2} dB)"
    );
}

/// Critère 3 : silence complet ou sonie sous -50 LUFS -> gain 0 dB.
#[test]
fn given_silence_or_below_minus_50_lufs_when_analyzed_then_gain_is_zero() {
    let silence = vec![0.0f32; 48_000 * 2 * 2];
    let wav_sil = write_wav_stereo_48k(&silence, "c3-silence");
    let m_sil = measure_file(wav_sil.open_read(), None).expect("mesure silence");
    assert_eq!(m_sil.map_or(0.0, |m| normalization_gain_db(m, DEFAULT_TARGET_LUFS)), 0.0);

    // -55 LUFS environ (amplitude ~0.0018)
    let very_quiet = sine_stereo_48k(0.0015, 2);
    let wav_q = write_wav_stereo_48k(&very_quiet, "c3-very-quiet");
    let m_q = measure_file(wav_q.open_read(), None).expect("mesure very quiet");
    assert_eq!(m_q.map_or(0.0, |m| normalization_gain_db(m, DEFAULT_TARGET_LUFS)), 0.0);
}

/// Critère 5 : case décochée -> échantillons identiques au bit près et aucune analyse lancée.
#[test]
fn given_normalize_disabled_when_played_then_samples_are_bit_exact_and_no_analysis_runs() {
    struct CountingRunner(Arc<AtomicU64>);
    impl MeasureRunner for CountingRunner {
        fn measure(&self, _file: File, _track_id: Option<u32>, _cancelled: Arc<AtomicBool>) -> Option<LoudnessMeasure> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Some(LoudnessMeasure { integrated_lufs: -30.0, true_peak_dbtp: -15.0 })
        }
    }

    let calls = Arc::new(AtomicU64::new(0));
    let mut ctrl = NormalizationController::new(
        NormalizationSettings { enabled: false, target_lufs: DEFAULT_TARGET_LUFS },
        Arc::new(CountingRunner(Arc::clone(&calls))),
    );
    let pcm = sine_stereo_48k(0.1, 1);
    let wav = write_wav_stereo_48k(&pcm, "c5-disabled");
    let update = ctrl.start_source(&wav.open_read(), None);
    assert_eq!(update.gain_db, 0.0);
    assert_eq!(update.status, NormalizationStatus::Off);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let mut stage = NormalizationGain::default();
    stage.set_target_db(update.gain_db);
    let mut out = pcm.clone();
    stage.process_in_place(&mut out, 48_000, 2);
    for (a, b) in out.iter().zip(pcm.iter()) {
        assert_eq!(a.to_bits(), b.to_bits());
    }
}

/// Critère 7 : mode privé -> rien n'est écrit dans le dossier de données lors de la lecture ou d'un réglage.
#[test]
fn given_private_mode_when_reading_or_toggling_normalize_then_nothing_is_written() {
    let dir = std::env::temp_dir().join(format!(
        "utsushi-private-norm-{}-{}",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let mut data = Data::from_dir(Ok(dir.clone()), 1_700_000_000);
    let _ = data.apply(Change::Private(true));
    assert!(data.is_private());

    let _ = data.apply(Change::AudioNormalize(false));
    let _ = data.apply(Change::AudioNormalizeTarget(-21));
    assert!(!data.preferences().audio_normalize);
    assert_eq!(data.preferences().audio_normalize_target, -21);
    assert!(!dir.exists(), "mode privé ne doit rien créer ni écrire sur disque : {dir:?}");
}

#[cfg(windows)]
fn build_audio_exe() -> PathBuf {
    let exe = std::env::current_exe().expect("exécutable de test");
    let dir = exe
        .ancestors()
        .find(|d| d.file_name().is_some_and(|n| n == "debug" || n == "release"))
        .expect("dossier profil cargo")
        .to_path_buf();
    let path = dir.join("utsushi-audio.exe");
    if !path.exists() {
        let mut cmd = std::process::Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
        cmd.args(["build", "--locked", "-p", "utsushi-audio"]);
        if dir.ends_with("release") {
            cmd.arg("--release");
        }
        assert!(cmd.status().expect("cargo build utsushi-audio").success(), "échec compilation utsushi-audio");
    }
    assert!(path.is_file(), "utsushi-audio.exe introuvable : {}", path.display());
    path
}

#[cfg(windows)]
fn process_running(image_name: &str) -> bool {
    let out = std::process::Command::new("tasklist")
        .args(["/FI", &format!("IMAGENAME eq {image_name}"), "/NH", "/FO", "CSV"])
        .output()
        .expect("tasklist");
    let stdout = String::from_utf8_lossy(&out.stdout);
    stdout.contains(&format!("\"{image_name}\""))
}

/// Écrit un WAV PCM 16 bits stéréo 48 kHz de `secs` secondes en répétant un bloc de 1 s (faible mémoire).
#[cfg(windows)]
fn write_long_wav_stereo_48k(amp: f32, secs: u32, prefix: &str) -> TempFile {
    let tmp = TempFile::new(prefix, "wav");
    let mut file = File::create(&tmp.path).expect("creation long wav");
    let one_sec_samples = sine_stereo_48k(amp, 1);
    let mut one_sec_pcm = Vec::with_capacity(one_sec_samples.len() * 2);
    for &s in &one_sec_samples {
        let q = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        one_sec_pcm.extend_from_slice(&q.to_le_bytes());
    }
    let data_bytes = (one_sec_pcm.len() as u32).checked_mul(secs).expect("taille wav");
    let riff_size = 36u32.checked_add(data_bytes).expect("taille riff");
    file.write_all(b"RIFF").unwrap();
    file.write_all(&riff_size.to_le_bytes()).unwrap();
    file.write_all(b"WAVE").unwrap();
    file.write_all(b"fmt ").unwrap();
    file.write_all(&16u32.to_le_bytes()).unwrap();
    file.write_all(&1u16.to_le_bytes()).unwrap();
    file.write_all(&2u16.to_le_bytes()).unwrap();
    file.write_all(&48_000u32.to_le_bytes()).unwrap();
    file.write_all(&(48_000u32 * 4).to_le_bytes()).unwrap();
    file.write_all(&4u16.to_le_bytes()).unwrap();
    file.write_all(&16u16.to_le_bytes()).unwrap();
    file.write_all(b"data").unwrap();
    file.write_all(&data_bytes.to_le_bytes()).unwrap();
    for _ in 0..secs {
        file.write_all(&one_sec_pcm).unwrap();
    }
    tmp
}

/// Vérification de bout en bout avec le vrai exécutable `utsushi-audio` confiné :
/// annulation d'une vraie mesure EN COURS (processus confiné démarré et observé vivant), puis preuve qu'il a disparu.
#[cfg(windows)]
#[test]
fn given_confined_measure_process_when_cancelled_then_it_stops_cleanly() {
    let audio_exe_src = build_audio_exe();
    ensure_appcontainer_profile(&AppContainerProfile::AUDIO).expect("profil AppContainer utsushi.audio");
    let ac_dir = profile_ac_dir(&AppContainerProfile::AUDIO).expect("dossier AC utsushi.audio");
    let image_name = format!("ZZ-TEST-measure-cancel-{}.exe", std::process::id());
    let staged_exe = ac_dir.join(&image_name);
    std::fs::copy(&audio_exe_src, &staged_exe).expect("copie utsushi-audio dans dossier AC");

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = Cleanup(staged_exe.clone());
    assert!(!process_running(&image_name), "aucun processus {image_name} ne doit tourner avant le test");

    let supervisor = Arc::new(Supervisor::new().expect("supervisor"));
    // 6 minutes (< 7 min -> analyse intégrale) : laisse largement le temps d'observer le processus en cours d'analyse.
    let long_wav = write_long_wav_stereo_48k(0.1, 360, "c-confined-long");

    // 1. Annulation d'une VRAIE mesure en cours : attendre que le processus tourne, annuler, vérifier arrêt et disparition.
    let cancelled = Arc::new(AtomicBool::new(false));
    let sup_clone = Arc::clone(&supervisor);
    let exe_clone = staged_exe.clone();
    let file_clone = long_wav.open_read();
    let cancel_clone = Arc::clone(&cancelled);
    let handle = std::thread::spawn(move || {
        measure_file_confined_cancellable(
            &sup_clone,
            &exe_clone,
            &file_clone,
            None,
            AUDIO_MEASURE_TIMEOUT,
            &cancel_clone,
        )
    });

    let start_deadline = Instant::now() + Duration::from_secs(10);
    let mut observed_running = false;
    while Instant::now() < start_deadline {
        if process_running(&image_name) {
            observed_running = true;
            break;
        }
        assert!(!handle.is_finished(), "la mesure s'est terminée avant que le processus ne soit observé en cours");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(observed_running, "le processus confiné {image_name} doit avoir démarré et été observé vivant");

    let cancel_at = Instant::now();
    cancelled.store(true, Ordering::Release);
    let result = handle.join().expect("thread mesure confinée");
    assert!(result.is_none(), "la mesure annulée en cours ne doit pas renvoyer de résultat");
    assert!(
        cancel_at.elapsed() < Duration::from_secs(3),
        "l'arrêt après annulation doit être rapide (écoulé : {:?})",
        cancel_at.elapsed()
    );
    assert!(!process_running(&image_name), "le processus confiné {image_name} doit avoir disparu après annulation");

    // 2. Exécution nominale courte via NormalizationController + fermeture propre (cancel_and_wait).
    let short_wav = write_wav_stereo_48k(&sine_stereo_48k(0.1, 2), "c-confined-short");
    let runner = Arc::new(ConfinedMeasureRunner::new(supervisor, staged_exe.clone()));
    let mut ctrl = NormalizationController::new(NormalizationSettings::default(), runner);
    let start = ctrl.start_source(&short_wav.open_read(), None);
    assert_eq!(start.status, NormalizationStatus::Analyzing);
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut got = None;
    while Instant::now() < deadline {
        if let Some(u) = ctrl.poll() {
            got = Some(u);
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let update = got.expect("la mesure confinée doit répondre en moins de 15 s");
    assert!(update.gain_db.is_finite());
    ctrl.cancel_and_wait();
    assert!(!process_running(&image_name), "aucun processus confiné ne doit rester après cancel_and_wait");
    // Sous Windows, la suppression immédiate du binaire prouve qu'aucun processus ne le détient encore.
    std::fs::remove_file(&staged_exe).expect("le binaire stagé doit être supprimable après arrêt du processus");
}

/// Journal sans chemin ni nom de fichier (C29) pour les types OSD / normalisation.
#[test]
fn given_osd_normalize_messages_when_formatted_then_kinds_and_amounts_match_spec() {
    let off = OsdMessage::Normalize { status: MenuNormalizationStatus::Off };
    assert_eq!((off.kind(), off.amount()), ("audio-normalize-off", 0));

    let analyzing = OsdMessage::Normalize { status: MenuNormalizationStatus::Analyzing };
    assert_eq!((analyzing.kind(), analyzing.amount()), ("audio-normalize-analyzing", 0));

    let no_effect = OsdMessage::Normalize { status: MenuNormalizationStatus::NoEffect };
    assert_eq!((no_effect.kind(), no_effect.amount()), ("audio-normalize-no-effect", 0));

    let plus = OsdMessage::Normalize { status: MenuNormalizationStatus::Applied(6) };
    assert_eq!((plus.kind(), plus.amount()), ("audio-normalize-plus", 6));

    let minus = OsdMessage::Normalize { status: MenuNormalizationStatus::Applied(-4) };
    assert_eq!((minus.kind(), minus.amount()), ("audio-normalize-minus", 4));
}
