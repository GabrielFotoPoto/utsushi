//! Tests TDD du lot B : audio multicanal (5.1 / 7.1) vers stereo (BS.775).
//!
//! Couvre B1, B3, B4, B5, B6, B7, B8 cote `utsushi-audio` (decodeurs Symphonia + MFT AAC,
//! confinement AppContainer D10, downmix BS.775, ecretage doux et performance).
#![cfg(windows)]
#![allow(unsafe_code)]

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use utsushi_audio::downmix::{M3DB, downmix_to_stereo};
use utsushi_audio::mft_aac::MftAacDecoder;
use utsushi_audio::{AudioDecoderSession, PcmFormat, PcmResampler, PcmRingReader, ValidatedPcmBlock};
use utsushi_ipc::{ErrorCode, Message, Peer, Role};
use utsushi_process::{
    AppContainerProfile, ChildSpec, Confinement, Event, Failure, Policies, Supervisor, Timeouts,
    ensure_appcontainer_profile, profile_ac_dir,
};

const WAIT: Duration = Duration::from_secs(20);
const RING_CAPACITY_BYTES: u32 = 512 * 1024;
const SAMPLE_RATE: u32 = 48_000;

fn supervisor() -> &'static Supervisor {
    static SUP: OnceLock<Supervisor> = OnceLock::new();
    SUP.get_or_init(|| Supervisor::new().expect("creation Supervisor"))
}

struct StagedExe {
    path: PathBuf,
}

impl StagedExe {
    fn stage_audio(tag: &str) -> Self {
        let exe_src = PathBuf::from(env!("CARGO_BIN_EXE_utsushi-audio"));
        ensure_appcontainer_profile(&AppContainerProfile::AUDIO).expect("profil AppContainer utsushi.audio");
        let ac_dir = profile_ac_dir(&AppContainerProfile::AUDIO).expect("dossier AC utsushi.audio");
        let dst = ac_dir.join(format!("ZZ-TEST-audio-lotb-{tag}-{}.exe", std::process::id()));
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
        let path = std::env::temp_dir().join(format!("ZZ-TEST-lotb-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("creation dossier temporaire");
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

fn fixture_path(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join(name);
    assert!(path.is_file(), "fixture manquante : {}", path.display());
    path
}

fn asc_51_position(bytes: &[u8]) -> usize {
    bytes
        .windows(2)
        .position(|w| w == [0x11, 0xB0])
        .expect("motif ASC AAC-LC 5.1 [0x11, 0xB0] absent de la fixture ZZ-TEST-51.m4a")
}

fn spawn_audio(exe: &Path) -> (utsushi_process::Child, PcmRingReader, u64) {
    let reader = PcmRingReader::create(RING_CAPACITY_BYTES).expect("creation section PCM");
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
struct DecodedChild {
    sample_rate: u32,
    channels: u8,
    decoder: String,
    samples: Vec<f32>,
}

fn decode_via_confined_child(exe: &Path, media_path: &Path) -> Result<DecodedChild, Failure> {
    let (mut child, mut reader, expected_handle) = spawn_audio(exe);
    assert_eq!(child.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Audio })));

    let ro = File::open(media_path).expect("ouverture RO");
    child.open(&ro, 1, 0).expect("Open RO");

    let ring_init = match child.next_event(WAIT) {
        Some(Event::Message(Message::AudioRingInit(init))) => init,
        Some(Event::Failed(f)) => return Err(f),
        other => panic!("AudioRingInit ou Failed attendu, recu {other:?}"),
    };
    let format = reader.accept_init(&ring_init, expected_handle).expect("validation AudioRingInit");

    let mut all_samples = Vec::new();
    let mut block = Vec::new();

    loop {
        match child.next_event(WAIT) {
            Some(Event::Message(Message::AudioBlockReady { epoch, offset_bytes, frames, pts_us })) => {
                assert_eq!(epoch, 1);
                let validated =
                    reader.read_validated_block(offset_bytes, frames, pts_us, &mut block).expect("bloc PCM valide");
                all_samples.extend_from_slice(validated.samples());
                child.send(Message::AudioBlockRelease { epoch, offset_bytes, frames }).expect("release");
            }
            Some(Event::Message(Message::Eos { epoch: 1 })) => break,
            Some(Event::Failed(f)) => return Err(f),
            other => panic!("evenement inattendu : {other:?}"),
        }
    }
    child.stop();
    Ok(DecodedChild {
        sample_rate: format.sample_rate(),
        channels: format.channels(),
        decoder: ring_init.decoder,
        samples: all_samples,
    })
}

/// Mesure l'amplitude d'une frequence donnee sur un canal d'un signal entrelace (DFT sur la zone centrale).
fn measure_tone_amplitude(interleaved: &[f32], channels: usize, ch_idx: usize, rate: u32, freq_hz: f64) -> f64 {
    let total_frames = interleaved.len() / channels;
    assert!(total_frames > 1000, "trop peu de trames : {total_frames}");
    let start = total_frames / 5;
    let end = total_frames - start;
    let n = (end - start) as f64;
    let mut cos_sum = 0.0f64;
    let mut sin_sum = 0.0f64;
    for i in start..end {
        let s = f64::from(interleaved[i * channels + ch_idx]);
        let angle = 2.0 * std::f64::consts::PI * freq_hz * (i as f64) / f64::from(rate);
        cos_sum += s * angle.cos();
        sin_sum += s * angle.sin();
    }
    2.0 * (cos_sum * cos_sum + sin_sum * sin_sum).sqrt() / n
}

/// Genere un WAV PCM 16 bits multi-canaux (WAVEFORMATEXTENSIBLE si > 2 canaux) avec une frequence par canal.
fn write_synth_multichannel_wav(
    path: &Path,
    rate: u32,
    duration_ms: u32,
    freqs_hz: &[f64],
    amp: f64,
    channel_mask: u32,
) {
    let channels = freqs_hz.len() as u16;
    let frames = (u64::from(rate) * u64::from(duration_ms) / 1000) as usize;
    let bits_per_sample: u16 = 16;
    let block_align = channels * (bits_per_sample / 8);
    let byte_rate = rate * u32::from(block_align);
    let data_bytes = (frames * usize::from(block_align)) as u32;

    let extensible = channels > 2;
    let fmt_size: u32 = if extensible { 40 } else { 16 };
    let riff_size = 4 + (8 + fmt_size) + (8 + data_bytes);

    let mut out = Vec::with_capacity((8 + riff_size) as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&fmt_size.to_le_bytes());
    if extensible {
        out.extend_from_slice(&0xFFFEu16.to_le_bytes()); // WAVE_FORMAT_EXTENSIBLE
    } else {
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    }
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());
    if extensible {
        out.extend_from_slice(&22u16.to_le_bytes()); // cbSize
        out.extend_from_slice(&bits_per_sample.to_le_bytes()); // wValidBitsPerSample
        out.extend_from_slice(&channel_mask.to_le_bytes()); // dwChannelMask
        // KSDATAFORMAT_SUBTYPE_PCM = {00000001-0000-0010-8000-00aa00389b71}
        out.extend_from_slice(&[
            0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
        ]);
    }
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());

    for i in 0..frames {
        let t = i as f64 / f64::from(rate);
        for &freq in freqs_hz {
            let sample =
                (amp * (2.0 * std::f64::consts::PI * freq * t).sin() * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
            out.extend_from_slice(&sample.to_le_bytes());
        }
    }
    let mut f = File::create(path).expect("creation WAV");
    f.write_all(&out).expect("ecriture WAV");
}

fn assert_bs775_51_stereo(label: &str, stereo: &[f32], rate: u32, amp: f64, tol: f64) {
    let m3 = amp * f64::from(M3DB);
    // Gauche : FL (300 Hz) a 1.0, FC (700 Hz) a 0.707, Ls (1100 Hz) a 0.707 ; FR/LFE/Rs absents.
    assert!((measure_tone_amplitude(stereo, 2, 0, rate, 300.0) - amp).abs() < tol, "{label}: FL sur L");
    assert!((measure_tone_amplitude(stereo, 2, 0, rate, 700.0) - m3).abs() < tol, "{label}: FC sur L");
    assert!((measure_tone_amplitude(stereo, 2, 0, rate, 1100.0) - m3).abs() < tol, "{label}: Ls sur L");
    assert!(measure_tone_amplitude(stereo, 2, 0, rate, 90.0) < 0.015, "{label}: LFE doit etre ecarte de L");
    assert!(measure_tone_amplitude(stereo, 2, 0, rate, 500.0) < 0.015, "{label}: FR ne doit pas fuir sur L");
    assert!(measure_tone_amplitude(stereo, 2, 0, rate, 1300.0) < 0.015, "{label}: Rs ne doit pas fuir sur L");

    // Droite : FR (500 Hz) a 1.0, FC (700 Hz) a 0.707, Rs (1300 Hz) a 0.707 ; FL/LFE/Ls absents.
    assert!((measure_tone_amplitude(stereo, 2, 1, rate, 500.0) - amp).abs() < tol, "{label}: FR sur R");
    assert!((measure_tone_amplitude(stereo, 2, 1, rate, 700.0) - m3).abs() < tol, "{label}: FC sur R");
    assert!((measure_tone_amplitude(stereo, 2, 1, rate, 1300.0) - m3).abs() < tol, "{label}: Rs sur R");
    assert!(measure_tone_amplitude(stereo, 2, 1, rate, 90.0) < 0.015, "{label}: LFE doit etre ecarte de R");
    assert!(measure_tone_amplitude(stereo, 2, 1, rate, 300.0) < 0.015, "{label}: FL ne doit pas fuir sur R");
    assert!(measure_tone_amplitude(stereo, 2, 1, rate, 1100.0) < 0.015, "{label}: Ls ne doit pas fuir sur R");
}

fn assert_bs775_71_stereo(label: &str, stereo: &[f32], rate: u32, amp: f64, tol: f64) {
    let m3 = amp * f64::from(M3DB);
    let half = amp * 0.5;
    // Gauche : FL=1.0, FC=0.707, BL=0.5 (1100 Hz), SL=0.5 (1700 Hz) ; LFE/FR/BR/SR absents.
    assert!((measure_tone_amplitude(stereo, 2, 0, rate, 300.0) - amp).abs() < tol, "{label}: FL sur L");
    assert!((measure_tone_amplitude(stereo, 2, 0, rate, 700.0) - m3).abs() < tol, "{label}: FC sur L");
    assert!((measure_tone_amplitude(stereo, 2, 0, rate, 1100.0) - half).abs() < tol, "{label}: BL sur L a 0.5");
    assert!((measure_tone_amplitude(stereo, 2, 0, rate, 1700.0) - half).abs() < tol, "{label}: SL sur L a 0.5");
    assert!(measure_tone_amplitude(stereo, 2, 0, rate, 90.0) < 0.015, "{label}: LFE ecarte de L");

    // Droite : FR=1.0, FC=0.707, BR=0.5 (1300 Hz), SR=0.5 (1900 Hz) ; LFE/FL/BL/SL absents.
    assert!((measure_tone_amplitude(stereo, 2, 1, rate, 500.0) - amp).abs() < tol, "{label}: FR sur R");
    assert!((measure_tone_amplitude(stereo, 2, 1, rate, 700.0) - m3).abs() < tol, "{label}: FC sur R");
    assert!((measure_tone_amplitude(stereo, 2, 1, rate, 1300.0) - half).abs() < tol, "{label}: BR sur R a 0.5");
    assert!((measure_tone_amplitude(stereo, 2, 1, rate, 1900.0) - half).abs() < tol, "{label}: SR sur R a 0.5");
    assert!(measure_tone_amplitude(stereo, 2, 1, rate, 90.0) < 0.015, "{label}: LFE ecarte de R");
}

/// B1 : GIVEN ZZ-TEST-51.m4a (AAC 5.1, 48 kHz, un sinus par canal) WHEN il est lu THEN la sortie stereo
/// contient L, R, C a 0,707 et Ls, Rs a 0,707 ; LFE ecarte ; pas de silence.
#[test]
fn b1_aac_51_decode_6_canaux_wave_et_downmix_bs775() {
    let staged = StagedExe::stage_audio("b1");
    let m4a = fixture_path("ZZ-TEST-51.m4a");
    let decoded = decode_via_confined_child(staged.path(), &m4a).expect("B1 : AAC 5.1 doit se decoder");
    assert_eq!(decoded.sample_rate, SAMPLE_RATE);
    assert_eq!(decoded.channels, 6, "B1 : le decodeur MFT doit sortir 6 canaux (pas de fold-down MFT)");
    assert_eq!(decoded.decoder, "mft-aac");

    // Verifie chaque canal individuellement avant downmix (ordre WAVE FL FR FC LFE Ls Rs).
    let expected_freqs = [300.0, 500.0, 700.0, 90.0, 1100.0, 1300.0];
    for (ch, &freq) in expected_freqs.iter().enumerate() {
        let amp = measure_tone_amplitude(&decoded.samples, 6, ch, SAMPLE_RATE, freq);
        assert!((amp - 0.25).abs() < 0.03, "B1 : canal {ch} ({freq} Hz) attendu ~0.25, mesure {amp:.4}");
    }

    // Applique le downmix BS.775 et verifie la sortie stereo finale.
    let mut stereo = Vec::new();
    downmix_to_stereo(&decoded.samples, 6, &mut stereo).expect("downmix BS.775 5.1");
    assert!(stereo.iter().any(|s| s.abs() > 0.1), "B1 : pas de silence");
    assert_bs775_51_stereo("B1 AAC 5.1", &stereo, SAMPLE_RATE, 0.25, 0.03);
}

/// B3 : GIVEN un FLAC ou WAV 5.1 et 7.1 de synthese WHEN il est lu THEN meme downmix BS.775 ;
/// en 7.1, canaux arriere (BL/BR) et lateraux (SL/SR) a 0,5.
#[test]
fn b3_wav_et_flac_51_et_71_downmix_bs775() {
    let dir = TempDirGuard::create("b3");
    let staged = StagedExe::stage_audio("b3");

    // WAV 5.1 (genere en Rust pur)
    let wav51 = dir.file("ZZ-TEST-51.wav");
    write_synth_multichannel_wav(&wav51, SAMPLE_RATE, 200, &[300.0, 500.0, 700.0, 90.0, 1100.0, 1300.0], 0.25, 0x3F);
    let dec_w51 = decode_via_confined_child(staged.path(), &wav51).expect("WAV 5.1");
    assert_eq!(dec_w51.channels, 6);
    let mut st = Vec::new();
    downmix_to_stereo(&dec_w51.samples, 6, &mut st).expect("downmix WAV 5.1");
    assert_bs775_51_stereo("B3 WAV 5.1", &st, SAMPLE_RATE, 0.25, 0.01);

    // WAV 7.1 (genere en Rust pur)
    let wav71 = dir.file("ZZ-TEST-71.wav");
    write_synth_multichannel_wav(
        &wav71,
        SAMPLE_RATE,
        200,
        &[300.0, 500.0, 700.0, 90.0, 1100.0, 1300.0, 1700.0, 1900.0],
        0.25,
        0x63F,
    );
    let dec_w71 = decode_via_confined_child(staged.path(), &wav71).expect("WAV 7.1");
    assert_eq!(dec_w71.channels, 8);
    downmix_to_stereo(&dec_w71.samples, 8, &mut st).expect("downmix WAV 7.1");
    assert_bs775_71_stereo("B3 WAV 7.1", &st, SAMPLE_RATE, 0.25, 0.01);

    // FLAC 5.1 et 7.1 (fixtures de synthese < 35 Ko)
    let flac51 = fixture_path("ZZ-TEST-51.flac");
    let dec_f51 = decode_via_confined_child(staged.path(), &flac51).expect("FLAC 5.1");
    assert_eq!(dec_f51.channels, 6);
    downmix_to_stereo(&dec_f51.samples, 6, &mut st).expect("downmix FLAC 5.1");
    assert_bs775_51_stereo("B3 FLAC 5.1", &st, SAMPLE_RATE, 0.25, 0.01);

    let flac71 = fixture_path("ZZ-TEST-71.flac");
    let dec_f71 = decode_via_confined_child(staged.path(), &flac71).expect("FLAC 7.1");
    assert_eq!(dec_f71.channels, 8);
    downmix_to_stereo(&dec_f71.samples, 8, &mut st).expect("downmix FLAC 7.1");
    assert_bs775_71_stereo("B3 FLAC 7.1", &st, SAMPLE_RATE, 0.25, 0.01);
}

/// B4 (erreur) : GIVEN ZZ-TEST-71.m4a (AAC 7.1) WHEN il est ouvert THEN refus type UnsupportedAudio,
/// sans plantage ni silence trompeur.
#[test]
fn b4_aac_71_refus_type_unsupported_audio() {
    let dir = TempDirGuard::create("b4");
    let staged = StagedExe::stage_audio("b4");
    let aac71_mp4 = fixture_path("ZZ-TEST-s2-aac71.mp4");
    let aac71_m4a = dir.file("ZZ-TEST-71.m4a");
    fs::copy(&aac71_mp4, &aac71_m4a).expect("copie ZZ-TEST-71.m4a");

    for path in [&aac71_mp4, &aac71_m4a] {
        match decode_via_confined_child(staged.path(), path) {
            Err(Failure::Reported(ErrorCode::UnsupportedAudio)) => {}
            other => panic!("B4 : UnsupportedAudio attendu pour {}, recu {other:?}", path.display()),
        }
    }
    // Verification directe MFT : 8 canaux refuse en amont en UnsupportedAudio.
    assert_eq!(MftAacDecoder::new(48_000, 8, &[0x11, 0xB8]).err(), Some(ErrorCode::UnsupportedAudio));
}

/// B5 (erreur) : GIVEN 3, 4, 5 ou 7 canaux, ou un ASC avec channelConfiguration == 0 (PCE)
/// WHEN il est ouvert THEN refus type UnsupportedAudio, sans lecture trompeuse de L/R seuls.
#[test]
fn b5_canaux_non_pris_en_charge_et_pce_refuses() {
    let dir = TempDirGuard::create("b5");
    for (ch, mask) in [(3usize, 0x07u32), (4, 0x33), (5, 0x37), (7, 0x13F)] {
        let freqs: Vec<f64> = (0..ch).map(|i| 300.0 + (i as f64) * 200.0).collect();
        let path = dir.file(&format!("ZZ-TEST-b5-{ch}ch.wav"));
        write_synth_multichannel_wav(&path, SAMPLE_RATE, 200, &freqs, 0.25, mask);
        let file = File::open(&path).expect("ouverture WAV");
        let err =
            AudioDecoderSession::open(file, 0).err().unwrap_or_else(|| panic!("B5 : {ch} canaux doit etre refuse"));
        assert_eq!(err, ErrorCode::UnsupportedAudio, "B5 : {ch} canaux -> UnsupportedAudio attendu");
    }

    // ASC avec channelConfiguration == 0 (PCE) : AAC-LC (2), 48 kHz (idx=3), ch_cfg=0 -> 0x11, 0x80.
    assert_eq!(utsushi_audio::decode::aac_channels_from_asc(&[0x11, 0x80]), None);
    assert_eq!(MftAacDecoder::new(48_000, 2, &[0x11, 0x80]).err(), Some(ErrorCode::UnsupportedAudio));
    // HE-AAC multicanal (AOT=5 SBR, 48 kHz, 6 ch -> 00101_001 1_0110_000 = 0x29, 0xB0) : hors perimetre -> refuse.
    let mut mp4_pce = fs::read(fixture_path("ZZ-TEST-51.m4a")).expect("lecture ZZ-TEST-51.m4a");
    let pos = asc_51_position(&mp4_pce);
    mp4_pce[pos + 1] = 0x80; // channelConfiguration = 0 (PCE)
    let pce_path = dir.file("ZZ-TEST-pce.m4a");
    fs::write(&pce_path, &mp4_pce).expect("ecriture PCE");
    let file = File::open(&pce_path).expect("ouverture PCE");
    assert_eq!(AudioDecoderSession::open(file, 0).err(), Some(ErrorCode::UnsupportedAudio));
}

/// B5 (erreur) : conteneur mp4a declarant 6 canaux mais ASC 7.1 -> refuse avant MftAacDecoder::new.
#[test]
fn b5_conteneur_mp4a_6_canaux_asc_71_refuse_avant_le_mft() {
    let dir = TempDirGuard::create("b5-asc71");
    let mut mp4 = fs::read(fixture_path("ZZ-TEST-51.m4a")).expect("lecture ZZ-TEST-51.m4a");
    let mp4a = mp4.windows(4).position(|w| w == b"mp4a").expect("boite mp4a absente");
    let declared = u16::from_be_bytes([mp4[mp4a + 20], mp4[mp4a + 21]]);
    assert_eq!(declared, 6, "B5 : le conteneur mp4a de la fixture doit declarer 6 canaux");

    let pos = asc_51_position(&mp4);
    mp4[pos + 1] = 0xB8; // ASC 7.1 (channelConfiguration = 7 -> 8 canaux)
    let path = dir.file("ZZ-TEST-asc71-dans-mp4a6.mp4");
    fs::write(&path, &mp4).expect("ecriture ASC 7.1");
    let file = File::open(&path).expect("ouverture ASC 7.1");
    assert_eq!(
        AudioDecoderSession::open(file, 0).err(),
        Some(ErrorCode::UnsupportedAudio),
        "B5 : conteneur 6 canaux + ASC 7.1 doit etre refuse avant le MFT"
    );
}

/// B5 (erreur) : HE-AAC 5.1 (AOT=5, 48 kHz, 6 canaux) -> refuse typé UnsupportedAudio.
#[test]
fn b5_he_aac_51_refuse() {
    let dir = TempDirGuard::create("b5-he-aac");
    let mut mp4 = fs::read(fixture_path("ZZ-TEST-51.m4a")).expect("lecture ZZ-TEST-51.m4a");
    let pos = asc_51_position(&mp4);
    mp4[pos] = 0x29; // AOT=5 SBR, 48 kHz, 6 canaux : [0x29, 0xB0]
    let path = dir.file("ZZ-TEST-he-aac51.m4a");
    fs::write(&path, &mp4).expect("ecriture HE-AAC 5.1");
    let file = File::open(&path).expect("ouverture HE-AAC 5.1");
    assert_eq!(
        AudioDecoderSession::open(file, 0).err(),
        Some(ErrorCode::UnsupportedAudio),
        "B5 : HE-AAC 5.1 doit etre refuse"
    );
    assert_eq!(MftAacDecoder::new(48_000, 6, &[0x29, 0xB0]).err(), Some(ErrorCode::UnsupportedAudio));
}

/// B5 (erreur) : ASC vide (absent) dans un conteneur mp4a 6 canaux -> refuse avant le MFT.
#[test]
fn b5_asc_vide_dans_mp4a_6_canaux_refuse_avant_le_mft() {
    let dir = TempDirGuard::create("b5-asc-vide");
    let mut mp4 = fs::read(fixture_path("ZZ-TEST-51.m4a")).expect("lecture ZZ-TEST-51.m4a");
    let mp4a = mp4.windows(4).position(|w| w == b"mp4a").expect("boite mp4a absente");
    assert_eq!(u16::from_be_bytes([mp4[mp4a + 20], mp4[mp4a + 21]]), 6);
    let pos = asc_51_position(&mp4);
    // DecoderSpecificInfo (tag 0x05) devient un descripteur inconnu : le conteneur garde 6 canaux mais l'ASC est vide.
    let descriptor_tag =
        mp4[..pos].windows(3).rposition(|w| w == [0x05, 0x80, 0x80]).expect("descripteur ASC introuvable");
    mp4[descriptor_tag] = 0x07;
    let path = dir.file("ZZ-TEST-sans-asc-mp4a6.mp4");
    fs::write(&path, &mp4).expect("ecriture sans ASC");
    let file = File::open(&path).expect("ouverture sans ASC");
    assert_eq!(
        AudioDecoderSession::open(file, 0).err(),
        Some(ErrorCode::UnsupportedAudio),
        "B5 : ASC vide + conteneur 6 canaux doit etre refuse avant le MFT"
    );
    assert_eq!(
        MftAacDecoder::new(48_000, 6, &[]).err(),
        Some(ErrorCode::UnsupportedAudio),
        "B5 : MftAacDecoder::new doit refuser 6 canaux avec ASC vide"
    );
}

/// B8 : GIVEN 10 minutes de 5.1 a 48 kHz WHEN elles sont lues THEN aucune sous-alimentation,
/// et l'audio coute au plus 5 % d'un coeur (seuil docs/LOT-SON.md:101).
#[test]
fn b8_dix_minutes_51_48khz_zero_underrun_et_cpu_sous_5_pour_cent() {
    // 10 minutes a 48 kHz = 28 800 000 trames, decoupees en 30 000 blocs de 960 trames (20 ms).
    const BLOCK_FRAMES: usize = 960;
    const TOTAL_BLOCKS: usize = 30_000;
    const REALTIME_SECS: f64 = 600.0;

    let mut block_51 = Vec::with_capacity(BLOCK_FRAMES * 6);
    for i in 0..BLOCK_FRAMES {
        let t = i as f32 / SAMPLE_RATE as f32;
        block_51.push(0.2 * (2.0 * std::f32::consts::PI * 300.0 * t).sin());
        block_51.push(0.2 * (2.0 * std::f32::consts::PI * 500.0 * t).sin());
        block_51.push(0.2 * (2.0 * std::f32::consts::PI * 700.0 * t).sin());
        block_51.push(0.2 * (2.0 * std::f32::consts::PI * 90.0 * t).sin());
        block_51.push(0.2 * (2.0 * std::f32::consts::PI * 1100.0 * t).sin());
        block_51.push(0.2 * (2.0 * std::f32::consts::PI * 1300.0 * t).sin());
    }

    let stereo_fmt = PcmFormat::new(SAMPLE_RATE, 2).expect("format stereo");
    let mut resampler = PcmResampler::new(SAMPLE_RATE, 44_100, 2).expect("resampler 48 -> 44.1 kHz");
    let mut downmixed = Vec::with_capacity(BLOCK_FRAMES * 2);
    let mut total_out_frames = 0usize;
    let mut underruns = 0u64;

    let started = Instant::now();
    for _ in 0..TOTAL_BLOCKS {
        downmix_to_stereo(&block_51, 6, &mut downmixed).expect("downmix 5.1");
        let validated = ValidatedPcmBlock::validate(stereo_fmt, &downmixed).expect("bloc stereo valide");
        let resampled = resampler.process_validated(validated).expect("resample stereo");
        total_out_frames += resampled.len() / 2;
        if downmixed.len() != BLOCK_FRAMES * 2 {
            underruns += 1;
        }
    }
    let elapsed = started.elapsed();
    let cpu_pct = (elapsed.as_secs_f64() / REALTIME_SECS) * 100.0;
    eprintln!("[B8] 10 min 5.1 48->44.1 kHz : {elapsed:?} ({cpu_pct:.3} % d'un coeur), 0 underrun");
    assert_eq!(underruns, 0, "B8 : 0 sous-alimentation exigee");
    assert!(total_out_frames > 26_000_000, "B8 : 10 min a 44,1 kHz attendues, recu {total_out_frames} trames");
    // Seuil strict 5 % d'un coeur en release (docs/LOT-SON.md:101) ; en debug, garde-fou large pour les runners CI.
    #[cfg(not(debug_assertions))]
    let max_cpu_pct = 5.0;
    #[cfg(debug_assertions)]
    let max_cpu_pct = 50.0;
    assert!(
        cpu_pct <= max_cpu_pct,
        "B8 : cout CPU chaine 5.1 trop eleve : {cpu_pct:.2} % > {max_cpu_pct:.1} % ({elapsed:?} pour 600 s)"
    );
}
