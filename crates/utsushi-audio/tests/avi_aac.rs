//! Son AAC des fichiers AVI : AAC brut (configuration dans `strf`) et ADTS.
//!
//! Données fictives (`ZZ-TEST-*`, salves de sinus à 0,5 s, 3 s et 5,5 s générées par ffmpeg), aucun son joué.
#![cfg(any(windows, target_os = "macos"))]

use std::path::PathBuf;

use utsushi_audio::AudioDecoderSession;
use utsushi_ipc::ErrorCode;

const BURSTS_S: [f64; 3] = [0.5, 3.0, 5.5];
const TOLERANCE_S: f64 = 0.040;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

fn fixture_bytes(name: &str) -> Vec<u8> {
    std::fs::read(fixture(name)).unwrap()
}

fn open(name: &str) -> AudioDecoderSession {
    AudioDecoderSession::open(std::fs::File::open(fixture(name)).unwrap(), 0).expect("ouverture AVI AAC")
}

/// PCM restant : `(pts en secondes, échantillon du canal gauche)` par trame.
fn drain(session: &mut AudioDecoderSession) -> Vec<(f64, f32)> {
    let rate = f64::from(session.sample_rate());
    let channels = usize::from(session.channels());
    let mut block = Vec::new();
    let mut out = Vec::new();
    while let Some((_, pts_us)) = session.next_block(&mut block).expect("décodage") {
        for (i, frame) in block.chunks(channels).enumerate() {
            out.push((pts_us as f64 / 1e6 + i as f64 / rate, frame[0]));
        }
    }
    out
}

/// Début de chaque salve : premier échantillon au-dessus du seuil après au moins 0,5 s de silence.
fn onsets(pcm: &[(f64, f32)]) -> Vec<f64> {
    let mut found = Vec::new();
    let mut last_loud = f64::NEG_INFINITY;
    for &(t, s) in pcm {
        if s.abs() > 0.2 {
            if t - last_loud > 0.5 {
                found.push(t);
            }
            last_loud = t;
        }
    }
    found
}

fn assert_onsets(pcm: &[(f64, f32)], expected: &[f64]) {
    let found = onsets(pcm);
    assert_eq!(found.len(), expected.len(), "salves trouvées : {found:?}");
    for (f, e) in found.iter().zip(expected) {
        assert!((f - e).abs() <= TOLERANCE_S, "salve à {f:.4} s, attendue à {e} s");
    }
}

/// Charges utiles des chunks son (`01wb`) d'une fixture.
fn audio_chunks(name: &str) -> Vec<Vec<u8>> {
    let data = fixture_bytes(name);
    let movi = data.windows(4).position(|w| w == b"movi").unwrap();
    let movi_len = u32::from_le_bytes(data[movi - 4..movi].try_into().unwrap()) as usize;
    let end = movi + movi_len;
    let mut pos = movi + 4;
    let mut chunks = Vec::new();
    while pos + 8 <= end {
        let len = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().unwrap()) as usize;
        // Les chunks vides (bourrage de ffmpeg) ne portent ni son ni temps, comme pour le MP3.
        if &data[pos + 2..pos + 4] == b"wb" && len > 0 {
            chunks.push(data[pos + 8..pos + 8 + len].to_vec());
        }
        pos += 8 + len + (len & 1);
    }
    assert!(!chunks.is_empty());
    chunks
}

fn push_chunk(dst: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) {
    dst.extend_from_slice(id);
    dst.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
    dst.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        dst.push(0);
    }
}

fn list(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut payload = kind.to_vec();
    payload.extend_from_slice(body);
    let mut out = Vec::new();
    push_chunk(&mut out, b"LIST", &payload);
    out
}

/// `WAVEFORMATEX` ; `extra` est précédé de sa taille `cbSize`.
fn wfx(tag: u16, channels: u16, rate: u32, extra: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&tag.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&12_000u32.to_le_bytes());
    out.extend_from_slice(&[0, 0, 16, 0]);
    out.extend_from_slice(&u16::try_from(extra.len()).unwrap().to_le_bytes());
    out.extend_from_slice(extra);
    out
}

/// AVI de synthèse à une seule piste son (`00wb`), sans index.
fn avi(strf: &[u8], chunks: &[Vec<u8>]) -> Vec<u8> {
    avi_tracks(&[(strf, chunks)])
}

/// AVI de synthèse à plusieurs pistes son (`00wb`, `01wb`...), sans index.
fn avi_tracks(tracks: &[(&[u8], &[Vec<u8>])]) -> Vec<u8> {
    let mut hdrl = Vec::new();
    push_chunk(&mut hdrl, b"avih", &[0u8; 56]);
    let mut movi = Vec::new();
    for (index, (strf, chunks)) in tracks.iter().enumerate() {
        let mut strh = [0u8; 56];
        strh[0..4].copy_from_slice(b"auds");
        strh[20..24].copy_from_slice(&1024u32.to_le_bytes());
        strh[24..28].copy_from_slice(&48_000u32.to_le_bytes());
        let mut strl = Vec::new();
        push_chunk(&mut strl, b"strh", &strh);
        push_chunk(&mut strl, b"strf", strf);
        hdrl.extend(list(b"strl", &strl));
        let id = [b'0', b'0' + u8::try_from(index).unwrap(), b'w', b'b'];
        for chunk in *chunks {
            push_chunk(&mut movi, &id, chunk);
        }
    }
    let mut riff = b"AVI ".to_vec();
    riff.extend(list(b"hdrl", &hdrl));
    riff.extend(list(b"movi", &movi));
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&u32::try_from(riff.len()).unwrap().to_le_bytes());
    out.extend(riff);
    out
}

const ASC_LC_48K_STEREO: [u8; 2] = [0x11, 0x90];

fn open_err(strf: &[u8], chunks: &[Vec<u8>]) -> ErrorCode {
    match AudioDecoderSession::open_bytes(avi(strf, chunks), Some("avi")) {
        Ok(_) => panic!("ouverture acceptée"),
        Err(code) => code,
    }
}

fn open_synthetic(strf: &[u8], chunks: &[Vec<u8>]) -> AudioDecoderSession {
    AudioDecoderSession::open_bytes(avi(strf, chunks), Some("avi")).expect("ouverture AVI AAC de synthèse")
}

fn check_full_read_and_seeks(name: &str) {
    let mut session = open(name);
    assert_eq!((session.sample_rate(), session.channels()), (48_000, 2));
    let frames = audio_chunks(name).len() * 1024;
    let continuous = drain(&mut session);
    assert_eq!(continuous.len(), frames, "un bloc de 1024 trames par chunk");
    assert_onsets(&continuous, &BURSTS_S);

    // Avant, arrière, puis de nouveau avant, y compris après la fin de flux.
    for (target, expected) in [(2.9, &BURSTS_S[1..]), (0.25, &BURSTS_S[..]), (5.4, &BURSTS_S[2..])] {
        session.seek((target * 1e6) as i64).expect("saut");
        let pcm = drain(&mut session);
        assert!((pcm[0].0 - target).abs() < 0.001, "premier PTS {} pour la cible {target}", pcm[0].0);
        assert_onsets(&pcm, expected);
        // Même son que la lecture continue au même instant.
        let start = (target * 48_000.0) as usize;
        for (i, &(_, s)) in pcm.iter().take(9_600).enumerate() {
            assert!((s - continuous[start + i].1).abs() < 0.01, "écart au saut {target}, trame {i}");
        }
    }
    session.seek(60_000_000).expect("saut hors plage");
    assert_eq!(session.next_block(&mut Vec::new()).unwrap(), None);
}

#[test]
fn given_avi_aac_lc_stereo_when_read_and_seeked_then_synchronised() {
    check_full_read_and_seeks("ZZ-TEST-aac-avi-lc.avi");
}

#[test]
fn given_avi_adts_tag_1610_when_read_and_seeked_then_synchronised() {
    check_full_read_and_seeks("ZZ-TEST-aac-avi-adts.avi");
}

#[test]
fn given_other_headers_when_opened_then_read() {
    let raw = audio_chunks("ZZ-TEST-aac-avi-lc.avi");
    let adts = audio_chunks("ZZ-TEST-aac-avi-adts.avi");
    let mut heaac_raw = vec![0u8; 12];
    heaac_raw.extend_from_slice(&ASC_LC_48K_STEREO);
    for (name, strf, chunks) in [
        ("0x00FF avec configuration", wfx(0x00FF, 2, 48_000, &ASC_LC_48K_STEREO), &raw),
        ("0x00FF sans configuration, ADTS", wfx(0x00FF, 2, 48_000, &[]), &adts),
        ("0x1600 ADTS", wfx(0x1600, 2, 48_000, &[]), &adts),
        ("0x1610 brut", wfx(0x1610, 2, 48_000, &heaac_raw), &raw),
    ] {
        let mut session = open_synthetic(&strf, chunks);
        let pcm = drain(&mut session);
        assert_eq!(pcm.len(), chunks.len() * 1024, "{name}");
        assert_onsets(&pcm, &BURSTS_S);
    }
}

#[test]
fn given_missing_truncated_or_inconsistent_config_when_opened_then_typed_error() {
    let raw = audio_chunks("ZZ-TEST-aac-avi-lc.avi");
    let adts = audio_chunks("ZZ-TEST-aac-avi-adts.avi");
    let mut short_1610 = vec![0u8; 12];
    short_1610.truncate(6);
    let mut latm = vec![0u8; 12];
    latm[0] = 3;
    let mut lying_cb = wfx(0x00FF, 2, 48_000, &ASC_LC_48K_STEREO);
    lying_cb[16..18].copy_from_slice(&u16::MAX.to_le_bytes());

    for (name, strf) in [
        ("brut sans configuration", wfx(0x00FF, 2, 48_000, &[])),
        ("configuration tronquée", wfx(0x00FF, 2, 48_000, &[0x11])),
        ("fréquence incohérente", wfx(0x00FF, 2, 44_100, &ASC_LC_48K_STEREO)),
        ("canaux incohérents", wfx(0x00FF, 1, 48_000, &ASC_LC_48K_STEREO)),
        ("fréquence réservée", wfx(0x00FF, 2, 48_000, &[0x16, 0x90])),
        ("fréquence explicite tronquée", wfx(0x00FF, 2, 48_000, &[0x17, 0x80])),
        ("canaux en PCE", wfx(0x00FF, 2, 48_000, &[0x11, 0x80])),
        ("type d'objet inconnu", wfx(0x00FF, 2, 48_000, &[0x01, 0x90])),
        ("canaux nuls", wfx(0x00FF, 0, 48_000, &ASC_LC_48K_STEREO)),
        ("fréquence démesurée", wfx(0x00FF, 2, u32::MAX, &ASC_LC_48K_STEREO)),
        ("extension 0x1610 tronquée", wfx(0x1610, 2, 48_000, &short_1610)),
        ("0x1610 LATM", wfx(0x1610, 2, 48_000, &latm)),
        ("cbSize mensonger", lying_cb),
    ] {
        let code = open_err(&strf, &raw);
        assert!(matches!(code, ErrorCode::UnsupportedAudio | ErrorCode::CorruptMedia), "{name} : {code:?}");
    }

    // ADTS : en-tête incohérent avec `strf`, plusieurs trames ou trame tronquée dans un chunk.
    let two_frames = [adts[0].clone(), adts[1].clone()].concat();
    let truncated = adts[0][..adts[0].len() - 1].to_vec();
    for (name, strf, chunks) in [
        ("canaux", wfx(0x1600, 1, 48_000, &[]), adts.clone()),
        ("fréquence", wfx(0x1600, 2, 44_100, &[]), adts.clone()),
        ("deux trames par chunk", wfx(0x1600, 2, 48_000, &[]), vec![two_frames]),
        ("trame tronquée", wfx(0x1600, 2, 48_000, &[]), vec![truncated]),
        ("en-tête tronqué", wfx(0x1600, 2, 48_000, &[]), vec![vec![0xFF, 0xF1, 0x4C]]),
        ("pas d'ADTS", wfx(0x1600, 2, 48_000, &[]), raw.clone()),
    ] {
        let code = open_err(&strf, &chunks);
        assert!(matches!(code, ErrorCode::UnsupportedAudio | ErrorCode::CorruptMedia), "{name} : {code:?}");
    }
}

/// Même AVI, avec la cadence `strh` (`dwScale`, `dwRate`) donnée.
fn paced(strf: &[u8], chunks: &[Vec<u8>], scale: u32, rate: u32) -> Vec<u8> {
    let mut out = avi(strf, chunks);
    let strh = out.windows(4).position(|w| w == b"auds").unwrap();
    out[strh + 20..strh + 24].copy_from_slice(&scale.to_le_bytes());
    out[strh + 24..strh + 28].copy_from_slice(&rate.to_le_bytes());
    out
}

#[test]
fn given_container_rate_of_1024_samples_per_chunk_when_opened_then_read() {
    let raw = audio_chunks("ZZ-TEST-aac-avi-lc.avi");
    let strf = wfx(0x00FF, 2, 48_000, &ASC_LC_48K_STEREO);
    // 8/375 est la cadence écrite par ffmpeg à 48 kHz.
    for (scale, rate) in [(1024, 48_000), (8, 375)] {
        let bytes = paced(&strf, &raw, scale, rate);
        let mut session = AudioDecoderSession::open_bytes(bytes, Some("avi")).expect("cadence juste");
        assert_onsets(&drain(&mut session), &BURSTS_S);
    }
}

#[test]
fn given_container_rate_other_than_1024_samples_per_chunk_when_opened_then_unsupported() {
    let raw = audio_chunks("ZZ-TEST-aac-avi-lc.avi");
    let adts = audio_chunks("ZZ-TEST-aac-avi-adts.avi");
    let lc = wfx(0x00FF, 2, 48_000, &ASC_LC_48K_STEREO);
    for (strf, chunks) in [(&lc, &raw), (&wfx(0x1600, 2, 48_000, &[]), &adts)] {
        for (scale, rate) in [(2048, 48_000), (1024, 96_000), (1024, 44_100), (u32::MAX, u32::MAX)] {
            match AudioDecoderSession::open_bytes(paced(strf, chunks, scale, rate), Some("avi")) {
                Ok(_) => panic!("cadence {scale}/{rate} acceptée"),
                Err(code) => assert_eq!(code, ErrorCode::UnsupportedAudio, "{scale}/{rate}"),
            }
        }
    }
}

#[test]
fn given_44100_hz_avi_made_by_ffmpeg_when_read_then_accepted() {
    let mut session = open("ZZ-TEST-aac-avi-441.avi");
    assert_eq!(session.sample_rate(), 44_100);
    assert_eq!(drain(&mut session).len(), audio_chunks("ZZ-TEST-aac-avi-441.avi").len() * 1024);
}

#[test]
fn given_oversized_chunk_when_read_then_refused() {
    let strf = wfx(0x00FF, 2, 48_000, &ASC_LC_48K_STEREO);
    let code = open_err(&strf, &[vec![0u8; 64 * 1024]]);
    assert_eq!(code, ErrorCode::CorruptMedia);
}

/// Une piste AAC abîmée n'empêche pas de lire l'autre, et le changement de piste reste possible entre deux AAC.
#[test]
fn given_two_tracks_when_one_is_unreadable_or_selected_then_the_other_plays() {
    let raw = audio_chunks("ZZ-TEST-aac-avi-lc.avi");
    let adts = audio_chunks("ZZ-TEST-aac-avi-adts.avi");
    let good = wfx(0x00FF, 2, 48_000, &ASC_LC_48K_STEREO);
    // Configuration tronquée : refusée dès les en-têtes, la piste suivante est prise par défaut.
    let broken = wfx(0x00FF, 2, 48_000, &[0x11]);

    let bytes = avi_tracks(&[(&broken, &raw), (&good, &raw)]);
    let mut session = AudioDecoderSession::open_bytes(bytes, Some("avi")).expect("la seconde piste est lisible");
    assert_eq!(session.track_id(), 2);
    assert_onsets(&drain(&mut session), &BURSTS_S);

    let path = std::env::temp_dir().join(format!("ZZ-TEST-avi-aac-pistes-{}.avi", std::process::id()));
    std::fs::write(&path, avi_tracks(&[(&good, &raw), (&wfx(0x1600, 2, 48_000, &[]), &adts)])).unwrap();
    let mut session = AudioDecoderSession::open(std::fs::File::open(&path).unwrap(), 0).expect("ouverture");
    session.select_track(2).expect("changement de piste");
    assert_eq!(session.track_id(), 2);
    assert_onsets(&drain(&mut session), &BURSTS_S);
    drop(session);
    let _ = std::fs::remove_file(&path);
}

/// `WAVEFORMATEX` MP3 (`nBlockAlign` non nul, sans extension).
fn wfx_mp3() -> Vec<u8> {
    let mut out = wfx(0x0055, 2, 44_100, &[]);
    out[12..14].copy_from_slice(&1152u16.to_le_bytes());
    out
}

fn mp3_chunks() -> Vec<Vec<u8>> {
    vec![fixture_bytes("ZZ-TEST-s2-sine.mp3")]
}

/// Une piste AAC que le décodeur refuserait est écartée dès les en-têtes : le MP3 qui la suit est joué.
#[test]
fn given_unplayable_aac_track_then_mp3_when_opened_then_mp3_plays() {
    let raw = audio_chunks("ZZ-TEST-aac-avi-lc.avi");
    let mp3 = mp3_chunks();
    // AAC-LC 48 kHz en 7.1, puis stéréo à une cadence double de 1 024 échantillons par chunk.
    let surround = wfx(0x00FF, 8, 48_000, &[0x11, 0xB8]);
    let good = wfx(0x00FF, 2, 48_000, &ASC_LC_48K_STEREO);
    let mp3_strf = wfx_mp3();
    let seven_one = avi_tracks(&[(&surround, &raw), (&mp3_strf, &mp3)]);
    let double_rate = paced(&good, &raw, 2048, 48_000);
    // `paced` ne produit qu'une piste : on change la cadence de la première piste d'un AVI à deux pistes.
    let mut double_rate_then_mp3 = avi_tracks(&[(&good, &raw), (&mp3_strf, &mp3)]);
    let strh = double_rate_then_mp3.windows(4).position(|w| w == b"auds").unwrap();
    double_rate_then_mp3[strh + 20..strh + 24].copy_from_slice(&double_rate[strh + 20..strh + 24]);

    for (name, bytes) in [("AAC 7.1", seven_one), ("cadence double", double_rate_then_mp3)] {
        let mut session = AudioDecoderSession::open_bytes(bytes, Some("avi")).expect(name);
        assert_eq!(session.track_id(), 2, "{name}");
        assert!(!drain(&mut session).is_empty(), "{name}");
    }
}

/// Deux `strf` dans la même piste : le dernier (MP3) fait foi, la configuration AAC est oubliée.
#[test]
fn given_aac_then_mp3_strf_in_one_track_when_opened_then_read_as_mp3() {
    let mut strh = [0u8; 56];
    strh[0..4].copy_from_slice(b"auds");
    strh[20..24].copy_from_slice(&1024u32.to_le_bytes());
    strh[24..28].copy_from_slice(&48_000u32.to_le_bytes());
    let mut strl = Vec::new();
    push_chunk(&mut strl, b"strh", &strh);
    push_chunk(&mut strl, b"strf", &wfx(0x00FF, 2, 48_000, &ASC_LC_48K_STEREO));
    push_chunk(&mut strl, b"strf", &wfx_mp3());
    let mut hdrl = Vec::new();
    push_chunk(&mut hdrl, b"avih", &[0u8; 56]);
    hdrl.extend(list(b"strl", &strl));
    let mut movi = Vec::new();
    push_chunk(&mut movi, b"00wb", &mp3_chunks()[0]);
    let mut riff = b"AVI ".to_vec();
    riff.extend(list(b"hdrl", &hdrl));
    riff.extend(list(b"movi", &movi));
    let mut bytes = b"RIFF".to_vec();
    bytes.extend_from_slice(&u32::try_from(riff.len()).unwrap().to_le_bytes());
    bytes.extend(riff);

    let mut session = AudioDecoderSession::open_bytes(bytes, Some("avi")).expect("lu en MP3");
    assert!(!drain(&mut session).is_empty());
}
