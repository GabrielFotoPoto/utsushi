//! Tests d'intégration de la mesure de volume EBU R128 (#7, PR 2).
//!
//! Fichiers de test fabriqués en mémoire ou temporaires (aucun son joué, aucune fenêtre ouverte).
#![allow(unsafe_code)]

use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::time::{Duration, Instant};

use symphonia::core::io::MediaSource;
use utsushi_audio::{
    AudioDecoderSession, FULL_MEASURE_LIMIT_US, SAMPLE_WINDOW_COUNT, SAMPLE_WINDOW_US, measure_session,
    measure_session_full, revalidate_measure, window_starts_us,
};

/// Fabrique un WAV PCM 16 bits entrelacé à partir d'une fonction `(frame_idx, channel) -> f32` dans `[-1.0, 1.0]`.
fn build_wav_i16(
    sample_rate: u32,
    channels: u16,
    total_frames: usize,
    mut sample_fn: impl FnMut(usize, u16) -> f32,
) -> Vec<u8> {
    let data_bytes = (total_frames as u32) * u32::from(channels) * 2;
    let riff_size = 36u32.checked_add(data_bytes).expect("taille WAV < 4 Gio");
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    let byte_rate = sample_rate * u32::from(channels) * 2;
    out.extend_from_slice(&byte_rate.to_le_bytes());
    let block_align = channels * 2;
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());

    for frame in 0..total_frames {
        for ch in 0..channels {
            let s = sample_fn(frame, ch).clamp(-1.0, 1.0);
            let q = (s * 32767.0).round() as i16;
            out.extend_from_slice(&q.to_le_bytes());
        }
    }
    out
}

/// Source WAV non repositionnable (simule un flux sans index où le saut est impossible).
struct UnseekableSource {
    inner: Cursor<Vec<u8>>,
}

impl Read for UnseekableSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Seek for UnseekableSource {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        // Autorise uniquement le rembobinage d'en-tête lors de la détection initiale ; tout saut ultérieur échoue.
        if matches!(pos, SeekFrom::Start(0)) && self.inner.position() <= 64 {
            return self.inner.seek(pos);
        }
        Err(io::Error::new(io::ErrorKind::Unsupported, "unseekable"))
    }
}

impl MediaSource for UnseekableSource {
    fn is_seekable(&self) -> bool {
        false
    }

    fn byte_len(&self) -> Option<u64> {
        None
    }
}

fn sine_at_db(frame: usize, sample_rate: u32, freq_hz: f32, peak_db: f32) -> f32 {
    let amp = 10.0f32.powf(peak_db / 20.0);
    let phase = 2.0 * std::f32::consts::PI * freq_hz * (frame as f32) / (sample_rate as f32);
    amp * phase.sin()
}

#[test]
fn revalidate_measure_accepte_bornes_et_rejette_hors_bornes_et_non_finis() {
    assert!(revalidate_measure(-18.0, -1.0).is_some());
    assert!(revalidate_measure(-70.0, -90.0).is_some());
    assert!(revalidate_measure(0.0, 20.0).is_some());

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -70.01, 0.01] {
        assert!(revalidate_measure(bad, -1.0).is_none(), "lufs={bad}");
    }
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -90.01, 20.01] {
        assert!(revalidate_measure(-18.0, bad).is_none(), "peak={bad}");
    }
}

#[test]
fn window_starts_couvre_40_fenetres_ordonnees_dans_les_bornes() {
    let dur = 7_200_000_000i64; // 2 h
    let starts = window_starts_us(dur);
    assert_eq!(starts.len(), SAMPLE_WINDOW_COUNT);
    for w in starts.windows(2) {
        assert!(w[1] > w[0], "fenêtres strictement croissantes : {w:?}");
    }
    assert!(starts[0] >= 0);
    assert!(starts[SAMPLE_WINDOW_COUNT - 1] + SAMPLE_WINDOW_US <= dur);
}

#[test]
fn mesure_integrale_stereo_court_coherent_avec_niveau() {
    let sr = 48_000u32;
    let frames = (sr * 3) as usize; // 3 s (< 7 min)
    let wav_quiet = build_wav_i16(sr, 2, frames, |i, _| sine_at_db(i, sr, 1_000.0, -30.0));
    let wav_loud = build_wav_i16(sr, 2, frames, |i, _| sine_at_db(i, sr, 1_000.0, -12.0));

    let mut s_quiet = AudioDecoderSession::open_bytes(wav_quiet, Some("wav")).expect("open quiet");
    let mut s_loud = AudioDecoderSession::open_bytes(wav_loud, Some("wav")).expect("open loud");
    assert!(s_quiet.duration_us().unwrap() < FULL_MEASURE_LIMIT_US);

    let m_quiet = measure_session(&mut s_quiet).expect("measure quiet").expect("some quiet");
    let m_loud = measure_session(&mut s_loud).expect("measure loud").expect("some loud");

    // Un sinus 1 kHz à -12 dBFS en stéréo (2 ch identiques) est 18 dB plus fort qu'à -30 dBFS.
    let diff = m_loud.integrated_lufs - m_quiet.integrated_lufs;
    assert!((diff - 18.0).abs() < 0.25, "écart attendu ~18 LU, mesuré {diff:.2}");
    assert!(
        (m_loud.true_peak_dbtp - (-12.0)).abs() < 0.3,
        "crête attendue ~-12 dBTP, mesurée {:.2}",
        m_loud.true_peak_dbtp
    );
}

#[test]
fn mesure_silence_complet_retourne_none() {
    let sr = 48_000u32;
    let wav = build_wav_i16(sr, 2, (sr * 2) as usize, |_, _| 0.0);
    let mut session = AudioDecoderSession::open_bytes(wav, Some("wav")).expect("open silence");
    assert!(measure_session(&mut session).expect("measure silence").is_none());
}

#[test]
fn mesure_downmix_neutre_mono_et_5_1() {
    let sr = 48_000u32;
    let frames = (sr * 2) as usize;

    // 1. Mono dupliqué sur L+R doit donner la même sonie qu'un stéréo identique.
    let wav_mono = build_wav_i16(sr, 1, frames, |i, _| sine_at_db(i, sr, 1_000.0, -20.0));
    let wav_stereo = build_wav_i16(sr, 2, frames, |i, _| sine_at_db(i, sr, 1_000.0, -20.0));
    let m_mono =
        measure_session(&mut AudioDecoderSession::open_bytes(wav_mono, Some("wav")).unwrap()).unwrap().expect("mono");
    let m_stereo = measure_session(&mut AudioDecoderSession::open_bytes(wav_stereo, Some("wav")).unwrap())
        .unwrap()
        .expect("stereo");
    assert!(
        (m_mono.integrated_lufs - m_stereo.integrated_lufs).abs() < 0.1,
        "mono={} vs stereo={}",
        m_mono.integrated_lufs,
        m_stereo.integrated_lufs
    );

    // 2. 5.1 : LFE (canal 3) seul -> silence (LFE écarté par BS.775 neutre).
    let wav_lfe = build_wav_i16(sr, 6, frames, |i, ch| if ch == 3 { sine_at_db(i, sr, 80.0, -6.0) } else { 0.0 });
    let m_lfe = measure_session(&mut AudioDecoderSession::open_bytes(wav_lfe, Some("wav")).unwrap()).unwrap();
    assert!(m_lfe.is_none(), "LFE seul doit être écarté par le downmix neutre");

    // 3. 5.1 : canal central FC (canal 2) à -20 dBFS -> BS.775 neutre applique -3 dB sur L et R.
    let wav_fc = build_wav_i16(sr, 6, frames, |i, ch| if ch == 2 { sine_at_db(i, sr, 1_000.0, -20.0) } else { 0.0 });
    let m_fc =
        measure_session(&mut AudioDecoderSession::open_bytes(wav_fc, Some("wav")).unwrap()).unwrap().expect("fc 5.1");
    let diff = m_stereo.integrated_lufs - m_fc.integrated_lufs;
    assert!((diff - 3.01).abs() < 0.2, "FC neutre attendu à -3.01 LU du stéréo, écart={diff:.2}");
}

#[test]
fn fichier_plus_de_7_min_sans_saut_possible_retourne_none() {
    // 8 kHz mono (plus léger en RAM : 8 min = 480 s * 8000 * 2 = 7,68 Mo).
    let sr = 8_000u32;
    let frames = (sr * 480) as usize;
    let wav = build_wav_i16(sr, 1, frames, |i, _| sine_at_db(i, sr, 1_000.0, -20.0));
    let source = Box::new(UnseekableSource { inner: Cursor::new(wav) });
    let mut session = AudioDecoderSession::open_media_source(source, Some("wav")).expect("open unseekable");
    assert!(session.duration_us().unwrap() > FULL_MEASURE_LIMIT_US);
    let result = measure_session(&mut session).expect("no hard error on unseekable");
    assert!(result.is_none(), "saut impossible au-delà de 7 min doit retourner None, jamais mesurer le début seul");
}

#[test]
fn erreur_echantillonnage_et_duree_sur_programmes_variables_plus_de_7_min() {
    // 8 kHz stéréo 16 bits : 8 à 10 min restent rapides même en profil debug tout en exerçant 40 fenêtres de 10 s.
    let sr = 8_000u32;

    struct Profile {
        name: &'static str,
        duration_s: usize,
        level_db: fn(usize) -> f32,
    }

    let profiles = [
        Profile {
            name: "intro_calme_90s_puis_corps_fort_8min",
            duration_s: 480,
            level_db: |sec| if sec < 90 { -35.0 } else { -16.0 },
        },
        Profile {
            name: "alternances_dialogue_action_10min",
            duration_s: 600,
            level_db: |sec| if (sec % 45) < 25 { -30.0 } else { -14.0 },
        },
        Profile {
            name: "constant_avec_pic_isole_8min",
            duration_s: 480,
            level_db: |sec| if (200..202).contains(&sec) { -1.0 } else { -20.0 },
        },
        Profile {
            name: "crescendo_progressif_10min",
            duration_s: 600,
            level_db: |sec| -36.0 + 24.0 * (sec as f32 / 600.0),
        },
    ];

    for p in profiles {
        let total_frames = (sr as usize) * p.duration_s;
        let wav = build_wav_i16(sr, 2, total_frames, |frame, _| {
            let sec = frame / (sr as usize);
            sine_at_db(frame, sr, 1_000.0, (p.level_db)(sec))
        });

        let mut full_session = AudioDecoderSession::open_bytes(wav.clone(), Some("wav")).expect("open full");
        let full = measure_session_full(&mut full_session).expect("full").expect("full some");

        let t0 = Instant::now();
        let mut sampled_session = AudioDecoderSession::open_bytes(wav, Some("wav")).expect("open sampled");
        let sampled = measure_session(&mut sampled_session).expect("sampled").expect("sampled some");
        let elapsed_ms = t0.elapsed().as_millis();

        let err_lu = (sampled.integrated_lufs - full.integrated_lufs).abs();
        eprintln!(
            "[echantillonnage] {}: ref={:.2} LUFS, 40x10s={:.2} LUFS, ecart={:.2} LU, duree={} ms",
            p.name, full.integrated_lufs, sampled.integrated_lufs, err_lu, elapsed_ms
        );
        assert!(
            err_lu <= 2.0,
            "ecart d'echantillonnage > 2 LU sur {} : ref={:.2}, sampled={:.2}, ecart={:.2} LU",
            p.name,
            full.integrated_lufs,
            sampled.integrated_lufs,
            err_lu
        );
    }
}

#[cfg(windows)]
mod confined_windows {
    use super::*;
    use std::fs::{self, File};
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::OnceLock;
    use utsushi_audio::measure_file_confined;
    use utsushi_ipc::{Message, Peer, Role};
    use utsushi_process::{
        AppContainerProfile, ChildSpec, Confinement, Event, Policies, Supervisor, Timeouts,
        ensure_appcontainer_profile, profile_ac_dir,
    };
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        BELOW_NORMAL_PRIORITY_CLASS, GetPriorityClass, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    fn supervisor() -> &'static Supervisor {
        static SUP: OnceLock<Supervisor> = OnceLock::new();
        SUP.get_or_init(|| Supervisor::new().expect("Supervisor"))
    }

    struct StagedAudioExe {
        path: PathBuf,
    }

    impl StagedAudioExe {
        fn stage(tag: &str) -> Self {
            let exe_src = PathBuf::from(env!("CARGO_BIN_EXE_utsushi-audio"));
            ensure_appcontainer_profile(&AppContainerProfile::AUDIO).expect("profil AppContainer");
            let ac_dir = profile_ac_dir(&AppContainerProfile::AUDIO).expect("dossier AC");
            let dst = ac_dir.join(format!("ZZ-TEST-audio-measure-{tag}-{}.exe", std::process::id()));
            fs::copy(&exe_src, &dst).expect("copie utsushi-audio");
            Self { path: dst }
        }
    }

    impl Drop for StagedAudioExe {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.path);
        }
    }

    struct TempWav {
        path: PathBuf,
    }

    impl TempWav {
        fn create(tag: &str, bytes: &[u8]) -> Self {
            let path = std::env::temp_dir().join(format!("ZZ-TEST-measure-{tag}-{}.wav", std::process::id()));
            let mut f = File::create(&path).expect("create temp wav");
            f.write_all(bytes).expect("write temp wav");
            Self { path }
        }
    }

    impl Drop for TempWav {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.path);
        }
    }

    #[test]
    fn fils_confine_mesure_volume_priorite_basse_et_revalidation() {
        let staged = StagedAudioExe::stage("nominal");
        let sr = 48_000u32;
        let wav = build_wav_i16(sr, 2, (sr * 3) as usize, |i, _| sine_at_db(i, sr, 1_000.0, -20.0));
        let tmp = TempWav::create("nominal", &wav);
        let file = File::open(&tmp.path).expect("open temp wav");

        // 1. Vérifier la priorité basse (BELOW_NORMAL_PRIORITY_CLASS) sur un fils réel confiné.
        let spec = ChildSpec {
            exe: staged.path.clone(),
            args: vec!["--measure".into()],
            work_dir: None,
            policies: Policies::STRICT,
            confinement: Confinement::AppContainer(AppContainerProfile::AUDIO),
        };
        let mut child = supervisor().spawn(&spec, Peer::AudioMeasure, Timeouts::default()).expect("spawn measure");
        let pid = child.pid();
        let priority = unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).expect("OpenProcess");
            let cls = GetPriorityClass(h);
            let _ = CloseHandle(h);
            cls
        };
        assert_eq!(priority, BELOW_NORMAL_PRIORITY_CLASS.0, "le fils mesure doit tourner en priorité basse");

        assert!(matches!(
            child.next_event(Duration::from_secs(10)),
            Some(Event::Message(Message::Hello { role: Role::Audio }))
        ));
        child.open_measure(&file, 1, None).expect("open_measure");
        match child.next_event(Duration::from_secs(15)) {
            Some(Event::Message(Message::AudioLoudness { epoch: 1, integrated_lufs, true_peak_dbtp })) => {
                assert!(revalidate_measure(integrated_lufs, true_peak_dbtp).is_some());
                assert!((true_peak_dbtp - (-20.0)).abs() < 0.4, "true_peak={true_peak_dbtp}");
            }
            other => panic!("attendu AudioLoudness, reçu {other:?}"),
        }
        child.stop();

        // 2. Helper principal complet `measure_file_confined`.
        let file2 = File::open(&tmp.path).expect("reopen temp wav");
        let measured = measure_file_confined(supervisor(), &staged.path, &file2, None, Duration::from_secs(30))
            .expect("mesure confinée valide");
        assert!((-70.0..=0.0).contains(&measured.integrated_lufs));
        assert!((-90.0..=20.0).contains(&measured.true_peak_dbtp));

        // 3. Fichier silencieux -> None (aucune mesure).
        let silent = build_wav_i16(sr, 2, (sr * 2) as usize, |_, _| 0.0);
        let tmp_silent = TempWav::create("silent", &silent);
        let f_silent = File::open(&tmp_silent.path).expect("open silent");
        assert!(measure_file_confined(supervisor(), &staged.path, &f_silent, None, Duration::from_secs(15)).is_none());

        // 4. Budget dépassé (timeout nul) -> None, jamais de blocage.
        let file3 = File::open(&tmp.path).expect("reopen temp wav timeout");
        assert!(measure_file_confined(supervisor(), &staged.path, &file3, None, Duration::from_millis(0)).is_none());
    }
}
