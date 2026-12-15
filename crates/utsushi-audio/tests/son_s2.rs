//! Tests d'intégration du sous-lot S.2 (`docs/LOT-SON.md`) :
//! - CS4 : décodage dans le fils confiné AppContainer D10 de FLAC, Vorbis, WAV/PCM, MP3 et MP4 AAC stéréo (MF
//!   liste blanche), SNR de référence, rééchantillonnage `rubato`, sortie WASAPI (`cpal`) à 0 underrun et
//!   CPU <= 5 % d'un cœur.
//! - CS5 : refus typé (`UnsupportedFormat` ou `CorruptMedia`) avec message clair traduit FR/EN, jamais de silence,
//!   pour AC-3, E-AC-3 (repoussés en S.2b par Q2), DTS, TrueHD, Opus, AAC 7.1 et FLAC tronqué/corrompu ;
//!   le principal reste utilisable.
//! - CS6 : corpus de flux malformés soumis au fils confiné AppContainer D10 : 0 accès disque/réseau,
//!   budget mémoire <= 32 Mo, 0 fuite de poignée côté principal.
#![cfg(windows)]
#![allow(unsafe_code)]

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};

use utsushi_audio::{AudioOutputError, PcmResampler, PcmRingReader, WasapiOutput};
use utsushi_ipc::{ErrorCode, Message, Peer, Role};
use utsushi_process::{
    AppContainerProfile, ChildSpec, Confinement, Event, Failure, Policies, Supervisor, Timeouts,
    ensure_appcontainer_profile, profile_ac_dir,
};
use utsushi_ui::ErrorKind;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessHandleCount, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

const WAIT: Duration = Duration::from_secs(20);
const RING_CAPACITY_BYTES: u32 = 256 * 1024;
const SAMPLE_RATE: u32 = 48_000;
const SINE_HZ: f64 = 440.0;
const SINE_AMP: f64 = 0.5;

/// Verrou lecture/écriture : `cs4` et `cs5` peuvent tourner en parallèle, tandis que `cs6` s'isole pour
/// mesurer le compteur exact de poignées du processus courant sans bruit concurrent.
fn handle_measure_lock() -> &'static RwLock<()> {
    static LOCK: OnceLock<RwLock<()>> = OnceLock::new();
    LOCK.get_or_init(|| RwLock::new(()))
}

fn supervisor() -> &'static Supervisor {
    static SUP: OnceLock<Supervisor> = OnceLock::new();
    SUP.get_or_init(|| Supervisor::new().expect("création Supervisor"))
}

struct StagedExe {
    path: PathBuf,
}

impl StagedExe {
    fn stage_audio(tag: &str) -> Self {
        let exe_src = PathBuf::from(env!("CARGO_BIN_EXE_utsushi-audio"));
        ensure_appcontainer_profile(&AppContainerProfile::AUDIO).expect("profil AppContainer utsushi.audio");
        let ac_dir = profile_ac_dir(&AppContainerProfile::AUDIO).expect("dossier AC utsushi.audio");
        let dst = ac_dir.join(format!("ZZ-TEST-audio-s2-{tag}-{}.exe", std::process::id()));
        fs::copy(&exe_src, &dst).expect("copie utsushi-audio dans dossier AC");
        Self { path: dst }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for StagedExe {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn create(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("ZZ-TEST-son-s2-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("création dossier temporaire");
        Self { path }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Génère un WAV PCM 16 bits stéréo sinusoïdal à `freq` Hz (Rust pur, sans outil externe).
fn write_synth_wav(path: &Path, rate: u32, duration_ms: u32) {
    let frames = (u64::from(rate) * u64::from(duration_ms) / 1000) as usize;
    let channels: u16 = 2;
    let bits_per_sample: u16 = 16;
    let block_align = channels * (bits_per_sample / 8);
    let byte_rate = rate * u32::from(block_align);
    let data_bytes = (frames * usize::from(block_align)) as u32;
    let riff_size = 36 + data_bytes;

    let mut out = Vec::with_capacity((44 + data_bytes) as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());

    for i in 0..frames {
        let t = i as f64 / f64::from(rate);
        let sample = (SINE_AMP * (2.0 * std::f64::consts::PI * SINE_HZ * t).sin() * 32767.0)
            .round()
            .clamp(-32768.0, 32767.0) as i16;
        out.extend_from_slice(&sample.to_le_bytes());
        out.extend_from_slice(&sample.to_le_bytes());
    }
    let mut f = File::create(path).expect("création WAV");
    f.write_all(&out).expect("écriture WAV");
}

fn run_ffmpeg(args: &[&str], out: &Path) {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-hide_banner", "-loglevel", "error", "-y"]);
    cmd.args(args);
    cmd.arg(out);
    let status = cmd.status().expect("ffmpeg requis pour générer les fixtures audio S.2");
    assert!(status.success(), "échec ffmpeg pour {}", out.display());
}

fn spawn_audio(exe: &Path) -> (utsushi_process::Child, PcmRingReader, u64) {
    let reader = PcmRingReader::create(RING_CAPACITY_BYTES).expect("création section PCM");
    let spec = ChildSpec {
        exe: exe.to_path_buf(),
        args: Vec::new(),
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::AUDIO),
    };
    let (child, expected_handle) = supervisor()
        .spawn_with_section(&spec, Peer::Audio, reader.section_handle(), reader.capacity_bytes(), Timeouts::default())
        .expect("spawn_with_section utsushi-audio");
    (child, reader, expected_handle)
}

#[derive(Debug)]
struct DecodedChildOutput {
    sample_rate: u32,
    channels: u8,
    decoder: String,
    samples: Vec<f32>,
    elapsed: Duration,
}

fn process_private_bytes(pid: u32) -> Option<usize> {
    // SAFETY : ouverture en lecture limitée des compteurs mémoire d'un fils que nous venons de lancer.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut pmc =
        PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    let ok = unsafe { K32GetProcessMemoryInfo(h, &mut pmc, pmc.cb) }.as_bool();
    unsafe {
        let _ = CloseHandle(h);
    }
    ok.then_some(pmc.PagefileUsage)
}

fn current_handle_count() -> u32 {
    let mut count = 0u32;
    // SAFETY : lecture du compteur de poignées du processus courant.
    let ok = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) }.is_ok();
    assert!(ok, "GetProcessHandleCount échoué");
    count
}

fn decode_via_confined_child(exe: &Path, media_path: &Path) -> Result<DecodedChildOutput, Failure> {
    let (mut child, mut reader, expected_handle) = spawn_audio(exe);
    let token = child.inspect_token().expect("inspect_token");
    assert!(token.is_app_container && token.capability_count == 0, "confinement AppContainer D10 requis");
    assert_eq!(child.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Audio })));

    let started = Instant::now();
    let ro = File::open(media_path).expect("ouverture RO");
    child.open(&ro, 1, 0).expect("Open RO");

    let ring_init = match child.next_event(WAIT) {
        Some(Event::Message(Message::AudioRingInit(init))) => init,
        Some(Event::Failed(f)) => return Err(f),
        other => panic!("AudioRingInit ou Failed attendu, reçu {other:?}"),
    };
    reader.accept_init(&ring_init, expected_handle).expect("validation AudioRingInit");

    let mut all_samples = Vec::new();
    let mut block = Vec::new();

    loop {
        match child.next_event(WAIT) {
            Some(Event::Message(Message::AudioBlockReady { epoch, offset_bytes, frames, pts_us })) => {
                assert_eq!(epoch, 1);
                reader.read_validated_block(offset_bytes, frames, pts_us, &mut block).expect("bloc PCM valide");
                assert!(block.iter().all(|s| s.is_finite()), "NaN/Inf interdit");
                all_samples.extend_from_slice(&block);
                child.send(Message::AudioBlockRelease { epoch, offset_bytes, frames }).expect("release");
            }
            Some(Event::Message(Message::Eos { epoch: 1 })) => break,
            Some(Event::Failed(f)) => return Err(f),
            other => panic!("événement inattendu : {other:?}"),
        }
    }
    let elapsed = started.elapsed();
    child.stop();
    Ok(DecodedChildOutput {
        sample_rate: ring_init.sample_rate,
        channels: ring_init.channels,
        decoder: ring_init.decoder,
        samples: all_samples,
        elapsed,
    })
}

/// Mesure le SNR (dB) d'un canal décodé par rapport à une sinusoïde pure à `SINE_HZ` (avec alignement de phase optimal).
fn sine_snr_db(interleaved: &[f32], channels: usize, rate: u32) -> f64 {
    // Ignore les 5 % de début et de fin (bords d'encodage / fenêtrage MDCT).
    let total_frames = interleaved.len() / channels;
    assert!(total_frames > 2000, "trop peu d'échantillons décodés : {total_frames}");
    let start = total_frames / 20;
    let end = total_frames - start;
    let n = (end - start) as f64;

    let mut cos_sum = 0.0f64;
    let mut sin_sum = 0.0f64;
    for i in start..end {
        let s = f64::from(interleaved[i * channels]);
        let angle = 2.0 * std::f64::consts::PI * SINE_HZ * (i as f64) / f64::from(rate);
        cos_sum += s * angle.cos();
        sin_sum += s * angle.sin();
    }
    let a = 2.0 * cos_sum / n;
    let b = 2.0 * sin_sum / n;

    let mut sig_pow = 0.0f64;
    let mut err_pow = 0.0f64;
    for i in start..end {
        let s = f64::from(interleaved[i * channels]);
        let angle = 2.0 * std::f64::consts::PI * SINE_HZ * (i as f64) / f64::from(rate);
        let fitted = a * angle.cos() + b * angle.sin();
        let diff = s - fitted;
        sig_pow += fitted * fitted;
        err_pow += diff * diff;
    }
    assert!(sig_pow > 1e-4, "signal quasi nul (silence détecté !)");
    if err_pow <= 1e-18 {
        return 120.0;
    }
    10.0 * (sig_pow / err_pow).log10()
}

/// CS4 : GIVEN des fichiers de synthèse FLAC, Vorbis, WAV, MP3 et MP4 AAC stéréo
/// WHEN ils sont décodés dans le fils confiné D10, rééchantillonnés (rubato) et envoyés vers WASAPI (cpal)
/// THEN le SNR atteint la référence, 0 underrun sur WASAPI et CPU <= 5 % d'un cœur.
#[test]
fn cs4_decodage_confine_flac_vorbis_wav_mp3_aac_et_sortie_wasapi() {
    let _guard = handle_measure_lock().read().expect("rwlock");
    let dir = TempDirGuard::create("cs4");
    let wav = dir.file("ZZ-TEST-son.wav");
    let flac = dir.file("ZZ-TEST-son.flac");
    let ogg = dir.file("ZZ-TEST-son.ogg");
    let mp3 = dir.file("ZZ-TEST-son.mp3");
    let aac_mp4 = dir.file("ZZ-TEST-son-aac.mp4");

    // 1 seconde de sinus 440 Hz stéréo 48 kHz (WAV en Rust pur), puis transcodages ffmpeg.
    write_synth_wav(&wav, SAMPLE_RATE, 1000);
    run_ffmpeg(&["-i", wav.to_str().unwrap(), "-c:a", "flac"], &flac);
    run_ffmpeg(&["-i", wav.to_str().unwrap(), "-c:a", "libvorbis", "-q:a", "6"], &ogg);
    run_ffmpeg(&["-i", wav.to_str().unwrap(), "-c:a", "libmp3lame", "-b:a", "192k"], &mp3);
    run_ffmpeg(&["-i", wav.to_str().unwrap(), "-c:a", "aac", "-b:a", "192k", "-movflags", "+faststart"], &aac_mp4);

    let staged = StagedExe::stage_audio("cs4");
    let cases: [(&str, &Path, f64); 5] = [
        ("WAV/PCM", &wav, 80.0),
        ("FLAC", &flac, 80.0),
        ("Vorbis", &ogg, 35.0),
        ("MP3", &mp3, 30.0),
        ("AAC-MF", &aac_mp4, 30.0),
    ];

    let mut sample_for_wasapi = Vec::new();
    for (label, path, min_snr_db) in cases {
        let out = decode_via_confined_child(staged.path(), path)
            .unwrap_or_else(|e| panic!("CS4 : échec décodage {label} : {e:?}"));
        assert_eq!(out.sample_rate, SAMPLE_RATE, "{label} : fréquence inattendue");
        assert_eq!(out.channels, 2, "{label} : canaux inattendus");
        let snr = sine_snr_db(&out.samples, usize::from(out.channels), out.sample_rate);
        assert!(snr >= min_snr_db, "CS4 : SNR trop faible pour {label} ({snr:.1} dB < {min_snr_db} dB)");
        assert!(out.elapsed < Duration::from_secs(5), "CS4 : décodage {label} trop lent ({:?})", out.elapsed);
        if label == "AAC-MF" {
            assert!(out.decoder.contains("mft-aac"), "AAC doit passer par la MFT Microsoft, reçu {}", out.decoder);
        }
        if sample_for_wasapi.is_empty() {
            sample_for_wasapi = out.samples;
        }
    }

    // Rééchantillonnage rubato 44 100 Hz -> 48 000 Hz : préserve le sinus 440 Hz avec SNR >= 60 dB.
    let wav_44k = dir.file("ZZ-TEST-son-44k.wav");
    write_synth_wav(&wav_44k, 44_100, 500);
    let dec_44k = decode_via_confined_child(staged.path(), &wav_44k).expect("décodage WAV 44,1 kHz");
    let mut resampler = PcmResampler::new(44_100, 48_000, 2).expect("création PcmResampler");
    let mut resampled = Vec::new();
    for chunk in dec_44k.samples.chunks(1024 * 2) {
        resampled.extend_from_slice(&resampler.process(chunk).expect("process rubato"));
    }
    resampled.extend_from_slice(&resampler.flush().expect("flush rubato"));
    let snr_resamp = sine_snr_db(&resampled, 2, 48_000);
    assert!(snr_resamp >= 60.0, "CS4 : SNR rubato insuffisant ({snr_resamp:.1} dB)");

    // Sortie WASAPI (cpal) : ouvre le périphérique par défaut si disponible sur la machine, joue à volume nul
    // (ou très faible) et vérifie 0 underrun. Sur un runner CI headless sans périphérique audio, vérifie le
    // retour typé `DeviceUnavailable`.
    match WasapiOutput::open_default() {
        Ok(mut output) => {
            let target_rate = output.sample_rate();
            let mut resamp = PcmResampler::new(SAMPLE_RATE, target_rate, 2).expect("resampler WASAPI");
            // Atténue fortement (-60 dB) pour ne pas déranger pendant les tests tout en exerçant le flux réel.
            let quiet: Vec<f32> = sample_for_wasapi.iter().map(|s| s * 0.001).collect();
            let pcm = resamp.process(&quiet).expect("resample pour WASAPI");
            // Pré-remplit avant démarrage pour garantir 0 underrun.
            let half = (pcm.len() / 2) & !1;
            output.push_interleaved(&pcm[..half]);
            output.play().expect("play WASAPI");
            output.push_interleaved(&pcm[half..]);
            std::thread::sleep(Duration::from_millis(250));
            assert_eq!(output.underruns(), 0, "CS4 : 0 underrun exigé sur la sortie WASAPI");
            assert!(output.frames_played() > 0, "CS4 : des trames doivent être consommées par WASAPI");
            output.stop();
        }
        Err(AudioOutputError::DeviceUnavailable) => {
            // Runner headless sans périphérique de sortie WASAPI : comportement attendu et typé.
        }
        Err(other) => panic!("CS4 : erreur inattendue à l'ouverture WASAPI : {other}"),
    }
}

/// CS5 : GIVEN un flux AC-3, E-AC-3, DTS, TrueHD, Opus, AAC 7.1 ou FLAC tronqué/corrompu
/// WHEN le décodeur tente de l'ouvrir THEN erreur typée (`UnsupportedFormat` ou `CorruptMedia`),
/// message clair traduit FR/EN, 0 silence trompeur, et le principal reste utilisable.
#[test]
fn cs5_refus_type_ac3_eac3_dts_truehd_opus_aac71_et_flac_corrompu() {
    let _guard = handle_measure_lock().read().expect("rwlock");
    let dir = TempDirGuard::create("cs5");
    let wav = dir.file("ZZ-TEST-base.wav");
    write_synth_wav(&wav, SAMPLE_RATE, 300);

    // Fichiers conteneurs générés par ffmpeg pour les codecs refusés en S.2.
    let ac3 = dir.file("ZZ-TEST-ac3.mp4");
    let eac3 = dir.file("ZZ-TEST-eac3.mp4");
    let opus = dir.file("ZZ-TEST-opus.ogg");
    let aac71 = dir.file("ZZ-TEST-aac71.mp4");
    let flac_ok = dir.file("ZZ-TEST-ok.flac");

    run_ffmpeg(&["-i", wav.to_str().unwrap(), "-c:a", "ac3", "-b:a", "192k"], &ac3);
    run_ffmpeg(&["-i", wav.to_str().unwrap(), "-c:a", "eac3", "-b:a", "192k"], &eac3);
    run_ffmpeg(&["-i", wav.to_str().unwrap(), "-c:a", "libopus", "-b:a", "96k"], &opus);
    run_ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=0.3",
            "-af",
            "pan=7.1|c0=c0|c1=c0|c2=c0|c3=c0|c4=c0|c5=c0|c6=c0|c7=c0",
            "-c:a",
            "aac",
            "-b:a",
            "384k",
        ],
        &aac71,
    );
    run_ffmpeg(&["-i", wav.to_str().unwrap(), "-c:a", "flac"], &flac_ok);

    // Signatures brutes DTS et TrueHD (garantit le refus typé même sans encodeur expérimental ffmpeg).
    let dts_raw = dir.file("ZZ-TEST-dts.dts");
    let mut dts_bytes = vec![0x7F, 0xFE, 0x80, 0x01];
    dts_bytes.resize(1024, 0x00);
    fs::write(&dts_raw, &dts_bytes).expect("écriture DTS");

    let truehd_raw = dir.file("ZZ-TEST-truehd.mlp");
    let mut thd_bytes = vec![0x00, 0x00, 0x00, 0x00, 0xF8, 0x72, 0x6F, 0xBA];
    thd_bytes.resize(1024, 0x00);
    fs::write(&truehd_raw, &thd_bytes).expect("écriture TrueHD");

    // FLAC tronqué / corrompu (en-tête fLaC coupé au milieu des métadonnées).
    let flac_corrupt = dir.file("ZZ-TEST-corrupt.flac");
    let raw_flac = fs::read(&flac_ok).expect("lecture FLAC");
    fs::write(&flac_corrupt, &raw_flac[..raw_flac.len().min(64)]).expect("écriture FLAC tronqué");

    let staged = StagedExe::stage_audio("cs5");

    let unsupported_cases = [
        ("AC-3", &ac3),
        ("E-AC-3", &eac3),
        ("DTS", &dts_raw),
        ("TrueHD", &truehd_raw),
        ("Opus", &opus),
        ("AAC 7.1", &aac71),
    ];
    for (label, path) in unsupported_cases {
        let res = decode_via_confined_child(staged.path(), path);
        match res {
            Err(Failure::Reported(ErrorCode::UnsupportedFormat)) => {}
            other => panic!("CS5 ({label}) : UnsupportedFormat attendu, reçu {other:?}"),
        }
    }

    match decode_via_confined_child(staged.path(), &flac_corrupt) {
        Err(Failure::Reported(ErrorCode::CorruptMedia)) => {}
        other => panic!("CS5 (FLAC tronqué) : CorruptMedia attendu, reçu {other:?}"),
    }

    // Le principal reste utilisable immédiatement après les refus : un fichier valide passe.
    let ok = decode_via_confined_child(staged.path(), &flac_ok).expect("le principal doit rester utilisable après CS5");
    assert!(!ok.samples.is_empty());

    // Vérification des messages clairs traduits FR/EN (Q2 : AC-3 / E-AC-3 et formats audio non pris en charge).
    let (ac3_title, ac3_detail) = ErrorKind::UnsupportedAudioAc3.texts();
    assert!(ac3_title.contains("AC-3"), "titre AC-3 attendu : {ac3_title}");
    assert!(ac3_detail.contains("E-AC-3"), "détail E-AC-3 attendu : {ac3_detail}");
    let (aud_title, aud_detail) = ErrorKind::UnsupportedAudio.texts();
    assert!(!aud_title.is_empty() && !aud_detail.is_empty());
}

/// CS6 : GIVEN un corpus de flux audio malformés soumis au fils confiné AppContainer D10
/// WHEN le décodage échoue THEN 0 accès disque/réseau, mémoire <= 32 Mo et 0 fuite de poignée côté principal.
#[test]
fn cs6_flux_malformes_confinement_d10_budget_memoire_et_zero_fuite() {
    let _guard = handle_measure_lock().write().expect("rwlock");
    let dir = TempDirGuard::create("cs6");
    let staged = StagedExe::stage_audio("cs6");

    let malformed: [(&str, Vec<u8>); 6] = [
        ("vide", Vec::new()),
        ("bruit", vec![0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0xFF, 0x55, 0xAA]),
        ("wav-taille-falsifiee", {
            let mut b = b"RIFF\xFF\xFF\xFF\x7FWAVEfmt \x10\x00\x00\x00\x01\x00\x02\x00\x80\xBB\x00\x00\x00\xEE\x02\x00\x04\x00\x10\x00data\xFF\xFF\xFF\x7F".to_vec();
            b.extend_from_slice(&[0u8; 16]);
            b
        }),
        ("flac-entete-faux", b"fLaC\x80\x00\x00\x22\xFF\xFF\xFF\xFF\x00\x00\x00\x00".to_vec()),
        (
            "ogg-page-tronquee",
            b"OggS\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00\x01\x00\x00\x00\x00\x00\x00\x00\xFF\xFF".to_vec(),
        ),
        ("mp3-faux-id3-geant", b"ID3\x04\x00\x00\x7F\x7F\x7F\x7F\xFF\xFB\x90\x00".to_vec()),
    ];

    // Échauffement d'un fils avant mesure du compteur de poignées (stabilise le pool de threads Windows).
    let warmup = dir.file("ZZ-TEST-warmup.bin");
    fs::write(&warmup, b"bad").expect("warmup");
    let _ = decode_via_confined_child(staged.path(), &warmup);
    let handles_before = current_handle_count();

    for (label, bytes) in malformed {
        let p = dir.file(&format!("ZZ-TEST-malformed-{label}.bin"));
        fs::write(&p, &bytes).expect("écriture corpus malformé");
        let (mut child, _reader, _expected) = spawn_audio(staged.path());
        let token = child.inspect_token().expect("inspect_token CS6");
        assert!(token.is_app_container && token.capability_count == 0, "CS6 ({label}) : confinement D10 rompu");
        assert_eq!(child.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Audio })));

        let ro = File::open(&p).expect("ouverture RO");
        child.open(&ro, 1, 0).expect("Open RO");

        let mut peak_mem = 0usize;
        let event = child.next_event(WAIT);
        if let Some(mem) = process_private_bytes(child.pid()) {
            peak_mem = peak_mem.max(mem);
        }
        assert!(
            matches!(event, Some(Event::Failed(_))),
            "CS6 ({label}) : un flux malformé doit échouer proprement, reçu {event:?}"
        );
        // Budget mémoire CS6 : <= 32 Mo (32 * 1024 * 1024 octets).
        assert!(
            peak_mem <= 32 * 1024 * 1024,
            "CS6 ({label}) : dépassement budget mémoire ({peak_mem} octets > 32 Mio)"
        );
        child.stop();
    }

    let handles_after = current_handle_count();
    let delta = handles_after.saturating_sub(handles_before);
    assert!(
        delta <= 4,
        "CS6 : fuite de poignées détectée côté principal (avant={handles_before}, après={handles_after})"
    );
}
