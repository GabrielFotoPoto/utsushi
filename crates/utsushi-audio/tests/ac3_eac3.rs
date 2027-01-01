//! Tests TDD du lot AC-3 / E-AC-3 (`docs/LOT-AC3.md`) : décodage dans le fils confiné (ici en processus pour la
//! logique pure), refus typés, aucun panic ni blocage sur flux hostile, mémoire bornée.
//! Données 100 % fictives (ZZ-TEST-*, sinus 440 Hz sur FL et 880 Hz sur FC, générés par `generate.ps1`).
use std::fs::{self, File};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use utsushi_audio::ac3::{
    Ac3Decoder, Ac3Error, MAX_AC3_PACKET_BYTES, negotiate_channels, packet_sample_rate, remap_71_to_wave,
};
use utsushi_audio::downmix::downmix_to_stereo;
use utsushi_audio::{AudioDecoderSession, STREAM_BLOCK_FRAMES};
use utsushi_ipc::ErrorCode;

fn fixture(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join(name);
    assert!(path.is_file(), "fixture manquante : {}", path.display());
    path
}

struct Decoded {
    channels: u8,
    sample_rate: u32,
    samples: Vec<f32>,
    name: String,
}

fn decode_all(path: &PathBuf) -> Result<Decoded, ErrorCode> {
    let mut session = AudioDecoderSession::open(File::open(path).expect("ouverture"), 0)?;
    let (channels, sample_rate, name) = (session.channels(), session.sample_rate(), session.decoder_name().to_string());
    let mut samples = Vec::new();
    let mut block = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    while session.next_block(&mut block)?.is_some() {
        samples.extend_from_slice(&block);
        assert!(Instant::now() < deadline, "decodage bloque");
    }
    Ok(Decoded { channels, sample_rate, samples, name })
}

fn channel_rms(samples: &[f32], channels: usize, ch: usize) -> f64 {
    // Ignore les 2000 premieres trames (amorcage) pour mesurer le regime etabli.
    let it: Vec<f64> = samples.chunks_exact(channels).skip(2000).map(|f| f64::from(f[ch])).collect();
    (it.iter().map(|s| s * s).sum::<f64>() / it.len().max(1) as f64).sqrt()
}

fn check_51(label: &str, d: &Decoded) {
    assert_eq!(d.channels, 6, "{label}");
    assert_eq!(d.sample_rate, 48_000, "{label}");
    assert!(d.name.contains("ac3"), "{label} : decodeur {}", d.name);
    assert!(d.samples.len() / 6 >= 20_000, "{label} : {} trames", d.samples.len() / 6);
    let (fl, fr, fc) = (channel_rms(&d.samples, 6, 0), channel_rms(&d.samples, 6, 1), channel_rms(&d.samples, 6, 2));
    // Sinus d'amplitude 0,5 : RMS 0,354 ; ordre WAVE FL FR FC LFE BL BR.
    assert!((fl - 0.354).abs() < 0.04, "{label} : FL {fl}");
    assert!(fr < 0.02, "{label} : FR {fr}");
    assert!((fc - 0.354).abs() < 0.04, "{label} : FC {fc}");
    for ch in 3..6 {
        assert!(channel_rms(&d.samples, 6, ch) < 0.02, "{label} : canal {ch}");
    }
}

/// GIVEN un MKV E-AC-3 5.1 WHEN on le decode THEN 6 canaux en ordre WAVE, 48 kHz, signal attendu.
#[test]
fn given_eac3_51_mkv_when_decoded_then_six_channels_in_wave_order() {
    check_51("E-AC-3 5.1", &decode_all(&fixture("ZZ-TEST-lotac3-eac3-51.mkv")).expect("decodage"));
}

/// GIVEN un MKV AC-3 5.1 WHEN on le decode THEN meme resultat.
#[test]
fn given_ac3_51_mkv_when_decoded_then_six_channels_in_wave_order() {
    check_51("AC-3 5.1", &decode_all(&fixture("ZZ-TEST-lotac3-ac3-51.mkv")).expect("decodage"));
}

/// GIVEN un MKV E-AC-3 stereo WHEN on le decode THEN 2 canaux (chemin stereo inchange).
#[test]
fn given_eac3_stereo_mkv_when_decoded_then_two_channels() {
    let d = decode_all(&fixture("ZZ-TEST-lotac3-eac3-stereo.mkv")).expect("decodage");
    assert_eq!((d.channels, d.sample_rate), (2, 48_000));
    assert!((channel_rms(&d.samples, 2, 0) - 0.354).abs() < 0.04);
    assert!((channel_rms(&d.samples, 2, 1) - 0.177).abs() < 0.04);
}

/// GIVEN un E-AC-3 5.1 decode WHEN le downmix BS.775 (#213) s'applique THEN stereo : R = 0,707 x FC (RMS 0,25).
#[test]
fn given_eac3_51_decoded_when_downmixed_then_stereo_follows_bs775() {
    let d = decode_all(&fixture("ZZ-TEST-lotac3-eac3-51.mkv")).expect("decodage");
    let mut stereo = Vec::new();
    downmix_to_stereo(&d.samples, 6, &mut stereo).expect("downmix");
    let (l, r) = (channel_rms(&stereo, 2, 0), channel_rms(&stereo, 2, 1));
    assert!((r - 0.25).abs() < 0.04, "R {r}");
    assert!((l - 0.433).abs() < 0.05, "L {l}");
}

/// GIVEN un 7.1 dans l'ordre du decodeur (FL FC FR SL SR LFE BL BR) WHEN remappe THEN ordre WAVE.
#[test]
fn given_decoder_order_71_when_remapped_then_wave_order() {
    let mut frame = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]; // FL FC FR SL SR LFE BL BR
    remap_71_to_wave(&mut frame);
    assert_eq!(frame, [1.0, 3.0, 2.0, 6.0, 7.0, 8.0, 4.0, 5.0]); // FL FR FC LFE BL BR SL SR
    let mut two = [0.0f32; 16];
    two[8..].copy_from_slice(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]);
    remap_71_to_wave(&mut two);
    assert_eq!(&two[8..], &[1.0, 3.0, 2.0, 6.0, 7.0, 8.0, 4.0, 5.0]);
}

/// GIVEN un 7.1 declare mais decode sur 6 canaux (sous-flux dependant ignore) WHEN on negocie THEN chemin 5.1.
#[test]
fn given_71_declared_but_decoded_as_six_when_negotiating_then_follows_51_path() {
    assert_eq!(negotiate_channels(8, 6), Ok(6));
    assert_eq!(negotiate_channels(6, 6), Ok(6));
    assert_eq!(negotiate_channels(2, 2), Ok(2));
    assert_eq!(negotiate_channels(8, 8), Ok(8));
    assert_eq!(negotiate_channels(6, 8), Ok(8));
    assert_eq!(negotiate_channels(2, 6), Ok(6));
    assert_eq!(negotiate_channels(6, 3), Err(ErrorCode::UnsupportedAudio));
    assert_eq!(negotiate_channels(6, 5), Err(ErrorCode::UnsupportedAudio));
    assert_eq!(negotiate_channels(8, 7), Err(ErrorCode::UnsupportedAudio));
    assert_eq!(negotiate_channels(6, 0), Err(ErrorCode::UnsupportedAudio));
    assert_eq!(negotiate_channels(6, 9), Err(ErrorCode::UnsupportedAudio));
}

/// GIVEN des en-tetes de trame WHEN on lit le fscod THEN la frequence d'echantillonnage (AC-3 et E-AC-3).
#[test]
fn given_syncframe_headers_when_reading_fscod_then_sample_rate() {
    assert_eq!(packet_sample_rate(&[0x0B, 0x77, 0, 0, 0x00, 0x40]), Some(48_000));
    assert_eq!(packet_sample_rate(&[0x0B, 0x77, 0, 0, 0x40, 0x40]), Some(44_100));
    assert_eq!(packet_sample_rate(&[0x0B, 0x77, 0, 0, 0x80, 0x40]), Some(32_000));
    assert_eq!(packet_sample_rate(&[0x0B, 0x77, 0, 0, 0xC0, 0x40]), None); // reserve AC-3 ; E-AC-3 : fscod2 ci-dessous
    assert_eq!(packet_sample_rate(&[0x0B, 0x77, 0, 0, 0xC0, 0x80]), Some(24_000)); // bsid 16 : E-AC-3, fscod2 = 0
    assert_eq!(packet_sample_rate(&[0x0B, 0x77, 0, 0]), None);
    assert_eq!(packet_sample_rate(&[0x12, 0x34, 0, 0, 0, 0]), None);
}

/// GIVEN une trame dont le fscod est reecrit (autre frequence) WHEN decodee THEN CorruptMedia, jamais lue a la
/// mauvaise frequence (changement de frequence en cours de flux).
#[test]
fn given_packet_with_other_sample_rate_when_decoding_then_corrupt_media() {
    let mut dec = Ac3Decoder::new(true, 48_000, 6).expect("decodeur");
    let mut out = Vec::new();
    let mut packet = vec![0u8; 1024];
    packet[0] = 0x0B;
    packet[1] = 0x77;
    packet[4] = 0x40; // 44,1 kHz
    packet[5] = 0x80; // bsid 16
    assert_eq!(dec.decode_packet(&packet, &mut out), Err(Ac3Error::StreamChanged));
    assert!(out.is_empty());
}

/// GIVEN un paquet hostile plus gros qu'une trame E-AC-3 possible WHEN decode THEN LimitExceeded sans allocation
/// proportionnelle (memoire bornee : plafond de paquet, pas de decodage).
#[test]
fn given_oversized_packet_when_decoding_then_limit_exceeded_without_decoding() {
    let mut dec = Ac3Decoder::new(true, 48_000, 6).expect("decodeur");
    let mut out = Vec::new();
    let mut big = vec![0u8; MAX_AC3_PACKET_BYTES + 1];
    big[0] = 0x0B;
    big[1] = 0x77;
    assert_eq!(dec.decode_packet(&big, &mut out), Err(Ac3Error::Fatal(ErrorCode::LimitExceeded)));
    assert!(out.is_empty());
}

/// GIVEN des octets aleatoires (graine fixe) WHEN decodes paquet par paquet THEN aucune panique, aucun blocage,
/// aucune sortie hors bornes, erreurs typees.
#[test]
fn given_random_packets_when_decoding_then_no_panic_and_bounded_output() {
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let start = Instant::now();
    for eac3 in [false, true] {
        let mut dec = Ac3Decoder::new(eac3, 48_000, 6).expect("decodeur");
        let mut out = Vec::new();
        for _ in 0..600 {
            let len = (next() % 4096) as usize + 1;
            let mut p: Vec<u8> = (0..len).map(|_| next() as u8).collect();
            if next() % 2 == 0 && p.len() > 6 {
                p[0] = 0x0B;
                p[1] = 0x77;
            }
            out.clear();
            let _ = dec.decode_packet(&p, &mut out);
            assert!(out.len() <= 6 * 1536 * 8 * 2, "sortie non bornee : {}", out.len());
        }
    }
    assert!(start.elapsed() < Duration::from_secs(20));
}

/// GIVEN un E-AC-3 5.1 dont des octets sont alteres (graine fixe) WHEN on le lit THEN erreur typee ou lecture
/// jusqu'au bout, sans panique ni blocage.
#[test]
fn given_corrupted_eac3_file_when_decoded_then_typed_error_or_clean_end() {
    let original = fs::read(fixture("ZZ-TEST-lotac3-eac3-51.mkv")).expect("lecture");
    let dir = std::env::temp_dir();
    let mut seed = 12345u64;
    for round in 0..12 {
        let mut bytes = original.clone();
        for _ in 0..(round + 1) * 6 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let at = 400 + (seed >> 33) as usize % (bytes.len() - 400);
            bytes[at] ^= (seed >> 8) as u8 | 1;
        }
        let path = dir.join(format!("ZZ-TEST-lotac3-corrompu-{}-{round}.mkv", std::process::id()));
        fs::write(&path, &bytes).expect("ecriture");
        let result = decode_all(&path);
        let _ = fs::remove_file(&path);
        if let Err(code) = result {
            assert!(
                matches!(code, ErrorCode::CorruptMedia | ErrorCode::UnsupportedAudio | ErrorCode::LimitExceeded),
                "code inattendu {code:?}"
            );
        }
    }
}

/// Le decodage ne produit jamais plus d'un bloc PCM de taille bornee par appel (aucune file non bornee).
#[test]
fn given_eac3_51_when_reading_blocks_then_block_size_is_bounded() {
    let mut session = AudioDecoderSession::open(File::open(fixture("ZZ-TEST-lotac3-eac3-51.mkv")).unwrap(), 0).unwrap();
    let mut block = Vec::new();
    while let Some((frames, _)) = session.next_block(&mut block).unwrap() {
        assert!(frames <= STREAM_BLOCK_FRAMES);
        assert_eq!(block.len(), frames as usize * 6);
    }
}

/// GIVEN un flux AC-3 ou E-AC-3 brut hors conteneur (mot de synchronisation dans les deux ordres d'octets) WHEN il est
/// ouvert THEN il est refusé avec le code du flux brut, distinct des autres formats refusés.
#[test]
fn given_a_raw_ac3_stream_outside_any_container_when_opened_then_it_is_refused_with_its_own_code() {
    for sync in [[0x0B, 0x77], [0x77, 0x0B]] {
        let mut raw = sync.to_vec();
        raw.resize(1024, 0);
        assert_eq!(AudioDecoderSession::open_bytes(raw, None).err(), Some(ErrorCode::UnsupportedAudioAc3), "{sync:?}");
    }
}

/// GIVEN la trame `issue21_frame.ac3` d'oxideav-ac3 (couplage desactive en bloc 2, reactive en bloc 4) WHEN decodee
/// par Utsushi THEN aucun echantillon ne sature ni n'est non fini (regression corrigee en 0.0.14).
#[test]
fn given_issue21_frame_when_decoded_then_no_clipping() {
    let frame = fs::read(fixture("ZZ-TEST-issue21_frame.ac3")).expect("lecture fixture issue21");
    let mut dec = Ac3Decoder::new(false, 48_000, 2).expect("decodeur");
    let mut out = Vec::new();
    dec.decode_packet(&frame, &mut out).expect("decodage issue21");
    let peak = out.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
    let rms = (out.iter().map(|s| f64::from(*s) * f64::from(*s)).sum::<f64>() / out.len().max(1) as f64).sqrt();
    eprintln!("ISSUE21: len={} ch={:?} peak={peak:.6} rms={rms:.6}", out.len(), dec.channels());
    assert_eq!(dec.channels(), Some(2));
    assert_eq!(out.len(), 1536 * 2);
    assert!(out.iter().all(|s| s.is_finite()));
    assert!(peak <= 1.0, "saturation detectee sur issue21_frame.ac3 : peak={peak}");
}
