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

/// Construit un MKV synthétique PCM 16 bits stéréo 8 kHz avec Cues (même structure EBML que `saut_mkv.rs`).
fn build_mkv_pcm_stereo_8k(duration_s: usize, level_db: impl Fn(usize) -> f32) -> Vec<u8> {
    fn ebml_elem(id: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(id.len() + 8 + payload.len());
        out.extend_from_slice(id);
        out.push(0x01);
        out.extend_from_slice(&(payload.len() as u64).to_be_bytes()[1..]);
        out.extend_from_slice(payload);
        out
    }
    fn ebml_u64(id: &[u8], val: u64) -> Vec<u8> {
        ebml_elem(id, &val.to_be_bytes())
    }
    fn ebml_f64(id: &[u8], val: f64) -> Vec<u8> {
        ebml_elem(id, &val.to_be_bytes())
    }

    const SR: u32 = 8_000;
    const CH: usize = 2;
    const CLUSTER_S: usize = 10;
    const BLOC_MS: usize = 100;
    const FRAMES_PER_BLOC: usize = (SR as usize * BLOC_MS) / 1_000;
    const BLOCS_PER_CLUSTER: usize = (CLUSTER_S * 1_000) / BLOC_MS;

    let mut ebml = ebml_elem(&[0x42, 0x82], b"matroska");
    ebml.extend_from_slice(&ebml_u64(&[0x42, 0x87], 4));
    ebml.extend_from_slice(&ebml_u64(&[0x42, 0x85], 2));
    let ebml = ebml_elem(&[0x1A, 0x45, 0xDF, 0xA3], &ebml);

    let mut info = ebml_u64(&[0x2A, 0xD7, 0xB1], 1_000_000); // TimestampScale = 1 ms
    info.extend_from_slice(&ebml_elem(&[0x4D, 0x80], b"ZZ-TEST"));
    info.extend_from_slice(&ebml_elem(&[0x57, 0x41], b"ZZ-TEST"));
    info.extend_from_slice(&ebml_f64(&[0x44, 0x89], (duration_s * 1_000) as f64));
    let info = ebml_elem(&[0x15, 0x49, 0xA9, 0x66], &info);

    let mut audio = ebml_f64(&[0xB5], f64::from(SR));
    audio.extend_from_slice(&ebml_u64(&[0x9F], CH as u64));
    audio.extend_from_slice(&ebml_u64(&[0x62, 0x64], 16));
    let audio = ebml_elem(&[0xE1], &audio);

    let mut track = ebml_u64(&[0xD7], 1);
    track.extend_from_slice(&ebml_u64(&[0x73, 0xC5], 1));
    track.extend_from_slice(&ebml_u64(&[0x83], 2));
    track.extend_from_slice(&ebml_u64(&[0x88], 1));
    track.extend_from_slice(&ebml_elem(&[0x86], b"A_PCM/INT/LIT"));
    track.extend_from_slice(&ebml_u64(&[0x23, 0xE3, 0x83], (BLOC_MS as u64) * 1_000_000));
    track.extend_from_slice(&audio);
    let tracks = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &ebml_elem(&[0xAE], &track));

    let num_clusters = duration_s / CLUSTER_S;
    let mut clusters = Vec::with_capacity(num_clusters);
    let mut cluster_times = Vec::with_capacity(num_clusters);
    for c in 0..num_clusters {
        let start_sec = c * CLUSTER_S;
        let ts_ms = (start_sec * 1_000) as u64;
        cluster_times.push(ts_ms);
        let mut body = ebml_u64(&[0xE7], ts_ms);
        for b in 0..BLOCS_PER_CLUSTER {
            let rel_ms = (b * BLOC_MS) as i16;
            let mut charge = Vec::with_capacity(4 + FRAMES_PER_BLOC * CH * 2);
            charge.push(0x81);
            charge.extend_from_slice(&rel_ms.to_be_bytes());
            charge.push(0x80);
            let db = level_db(start_sec + (b * BLOC_MS) / 1_000);
            let base_frame = (start_sec * SR as usize) + b * FRAMES_PER_BLOC;
            for f in 0..FRAMES_PER_BLOC {
                let s = sine_at_db(base_frame + f, SR, 1_000.0, db).clamp(-1.0, 1.0);
                let q = (s * 32767.0).round() as i16;
                for _ in 0..CH {
                    charge.extend_from_slice(&q.to_le_bytes());
                }
            }
            body.extend_from_slice(&ebml_elem(&[0xA3], &charge));
        }
        clusters.push(ebml_elem(&[0x1F, 0x43, 0xB6, 0x75], &body));
    }

    let mut offsets = Vec::with_capacity(num_clusters);
    let mut cur = 0u64;
    for c in &clusters {
        offsets.push(cur);
        cur += c.len() as u64;
    }

    let build_cues = |base_offset: u64| -> Vec<u8> {
        let mut body = Vec::new();
        for (&ts_ms, &rel_off) in cluster_times.iter().zip(offsets.iter()) {
            let mut pos = ebml_u64(&[0xF7], 1);
            pos.extend_from_slice(&ebml_u64(&[0xF1], base_offset + rel_off));
            let mut pt = ebml_u64(&[0xB3], ts_ms);
            pt.extend_from_slice(&ebml_elem(&[0xB7], &pos));
            body.extend_from_slice(&ebml_elem(&[0xBB], &pt));
        }
        ebml_elem(&[0x1C, 0x53, 0xBB, 0x6B], &body)
    };

    let mut segment = info;
    segment.extend_from_slice(&tracks);
    let cues_size = build_cues(0).len() as u64;
    let first_cluster_off = segment.len() as u64 + cues_size;
    segment.extend_from_slice(&build_cues(first_cluster_off));
    for c in clusters {
        segment.extend_from_slice(&c);
    }

    let mut out = ebml;
    out.extend_from_slice(&ebml_elem(&[0x18, 0x53, 0x80, 0x67], &segment));
    out
}

/// Construit un AVI MP3 synthétique (48 kHz stéréo, VBR 1152/48000, avec `idx1`) à partir d'une suite de trames MP3.
fn build_avi_mp3_48k_stereo(chunks: &[&[u8]]) -> Vec<u8> {
    fn push_chunk(dst: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) {
        dst.extend_from_slice(id);
        dst.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
        dst.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            dst.push(0);
        }
    }
    fn make_list(list_type: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut payload = Vec::with_capacity(4 + body.len());
        payload.extend_from_slice(list_type);
        payload.extend_from_slice(body);
        let mut out = Vec::new();
        push_chunk(&mut out, b"LIST", &payload);
        out
    }

    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&33_333u32.to_le_bytes());
    avih[16..20].copy_from_slice(&1u32.to_le_bytes());
    avih[24..28].copy_from_slice(&1u32.to_le_bytes());
    avih[32..36].copy_from_slice(&320u32.to_le_bytes());
    avih[36..40].copy_from_slice(&240u32.to_le_bytes());

    let mut aud_strh = [0u8; 56];
    aud_strh[0..4].copy_from_slice(b"auds");
    aud_strh[20..24].copy_from_slice(&1152u32.to_le_bytes()); // dwScale
    aud_strh[24..28].copy_from_slice(&48_000u32.to_le_bytes()); // dwRate
    aud_strh[32..36].copy_from_slice(&u32::try_from(chunks.len()).unwrap().to_le_bytes()); // dwLength
    aud_strh[44..48].copy_from_slice(&0u32.to_le_bytes()); // dwSampleSize = 0 (VBR par trames)

    let mut aud_strf = [0u8; 30];
    aud_strf[0..2].copy_from_slice(&0x0055u16.to_le_bytes()); // MP3
    aud_strf[2..4].copy_from_slice(&2u16.to_le_bytes());
    aud_strf[4..8].copy_from_slice(&48_000u32.to_le_bytes());
    aud_strf[8..12].copy_from_slice(&16_000u32.to_le_bytes());
    aud_strf[12..14].copy_from_slice(&1152u16.to_le_bytes());
    aud_strf[16..18].copy_from_slice(&12u16.to_le_bytes());

    let mut aud_strl = Vec::new();
    push_chunk(&mut aud_strl, b"strh", &aud_strh);
    push_chunk(&mut aud_strl, b"strf", &aud_strf);

    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&make_list(b"strl", &aud_strl));

    let mut movi_body = Vec::new();
    let mut idx1_body = Vec::with_capacity(chunks.len() * 16);
    for chunk in chunks {
        let off = 4u32 + u32::try_from(movi_body.len()).unwrap();
        push_chunk(&mut movi_body, b"00wb", chunk);
        idx1_body.extend_from_slice(b"00wb");
        idx1_body.extend_from_slice(&0x10u32.to_le_bytes());
        idx1_body.extend_from_slice(&off.to_le_bytes());
        idx1_body.extend_from_slice(&u32::try_from(chunk.len()).unwrap().to_le_bytes());
    }

    let mut riff_payload = b"AVI ".to_vec();
    riff_payload.extend_from_slice(&make_list(b"hdrl", &hdrl_body));
    riff_payload.extend_from_slice(&make_list(b"movi", &movi_body));
    push_chunk(&mut riff_payload, b"idx1", &idx1_body);

    let mut avi = b"RIFF".to_vec();
    avi.extend_from_slice(&u32::try_from(riff_payload.len()).unwrap().to_le_bytes());
    avi.extend_from_slice(&riff_payload);
    avi
}

fn split_mp3_frames(raw: &[u8]) -> Vec<Vec<u8>> {
    const BITRATES: [u32; 16] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0];
    const RATES: [u32; 3] = [44_100, 48_000, 32_000];
    let mut frames = Vec::new();
    let mut pos = 0usize;
    while pos + 4 <= raw.len() {
        if raw[pos] == 0xFF && (raw[pos + 1] & 0xE6) == 0xE2 {
            let br_idx = usize::from((raw[pos + 2] >> 4) & 0x0F);
            let sr_idx = usize::from((raw[pos + 2] >> 2) & 0x03);
            let pad = u32::from((raw[pos + 2] >> 1) & 0x01);
            if br_idx > 0 && br_idx < 15 && sr_idx < 3 {
                let len = (144 * BITRATES[br_idx] * 1000 / RATES[sr_idx] + pad) as usize;
                if pos + len <= raw.len() {
                    frames.push(raw[pos..pos + len].to_vec());
                    pos += len;
                    continue;
                }
            }
        }
        pos += 1;
    }
    frames
}

#[test]
fn mkv_plus_de_7_min_mesure_suite_forte_et_pas_debut_seul() {
    // 8 min : 2 premières minutes calmes (-35 dBFS), 6 minutes suivantes fortes (-14 dBFS).
    let mkv = build_mkv_pcm_stereo_8k(480, |sec| if sec < 120 { -35.0 } else { -14.0 });
    let mut session = AudioDecoderSession::open_bytes(mkv, Some("mkv")).expect("open mkv > 7 min");
    let dur = session.duration_us().expect("duree MKV doit etre lue via media_info");
    assert!(dur > FULL_MEASURE_LIMIT_US, "duree MKV attendue > 7 min, recu {dur} us");

    let m = measure_session(&mut session).expect("measure mkv").expect("MKV > 7 min doit retourner Some");
    assert!(
        m.integrated_lufs > -20.0,
        "la mesure MKV > 7 min doit refleter la suite forte (-14 dBFS), pas le debut calme (-35 dBFS) : {:.2} LUFS",
        m.integrated_lufs
    );
}

#[test]
fn avi_plus_de_7_min_mesure_suite_forte_et_pas_debut_seul() {
    // 8 min (20 000 trames de 24 ms à 48 kHz) : 2 min de silence au début, 6 min de sinus MP3 ensuite.
    let fixture_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ZZ-TEST-s2-sine.mp3");
    let raw_mp3 = std::fs::read(&fixture_path).expect("lecture ZZ-TEST-s2-sine.mp3");
    let sine_frames = split_mp3_frames(&raw_mp3);
    assert!(sine_frames.len() >= 4, "fixture MP3 trop courte");
    // Ignore la 1re trame (Xing/amorçage) pour ne garder que le sinus établi.
    let loud_pool = &sine_frames[2..sine_frames.len() - 1];

    // Trame MP3 silencieuse 48 kHz stéréo 128 kbps (384 octets).
    let mut silent_frame = vec![0u8; 384];
    silent_frame[0] = 0xFF;
    silent_frame[1] = 0xFB;
    silent_frame[2] = (9 << 4) | 0x04;
    silent_frame[3] = 0x04;

    let mut chunks: Vec<&[u8]> = Vec::with_capacity(20_000);
    for _ in 0..5_000 {
        chunks.push(&silent_frame);
    }
    for i in 0..15_000 {
        chunks.push(&loud_pool[i % loud_pool.len()]);
    }

    let avi = build_avi_mp3_48k_stereo(&chunks);
    let mut session = AudioDecoderSession::open_bytes(avi, Some("avi")).expect("open avi > 7 min");
    let dur = session.duration_us().expect("duree AVI doit etre renseignee");
    assert!(dur > FULL_MEASURE_LIMIT_US, "duree AVI attendue > 7 min, recu {dur} us");

    let m = measure_session(&mut session).expect("measure avi").expect("AVI > 7 min doit retourner Some");
    assert!(
        m.integrated_lufs > -30.0,
        "la mesure AVI > 7 min doit refleter la suite forte, pas le debut silencieux : {:.2} LUFS",
        m.integrated_lufs
    );
}

#[test]
fn avi_duree_bornee_sur_entetes_aberrants() {
    // Petit AVI MP3 de 10 trames (~240 ms) mais avec dwScale = u32::MAX, dwRate = 1 (en-tete falsifie).
    let mut frame = vec![0u8; 384];
    frame[0] = 0xFF;
    frame[1] = 0xFB;
    frame[2] = (9 << 4) | 0x04;
    frame[3] = 0x04;
    let chunks: Vec<&[u8]> = vec![&frame; 10];
    let mut avi = build_avi_mp3_48k_stereo(&chunks);
    // Patch dwScale (offset dans strh auds) : cherche "auds" puis modifie +20 (dwScale) et +24 (dwRate).
    let auds_pos = avi.windows(4).position(|w| w == b"auds").expect("strh auds");
    avi[auds_pos + 20..auds_pos + 24].copy_from_slice(&u32::MAX.to_le_bytes());
    avi[auds_pos + 24..auds_pos + 28].copy_from_slice(&1u32.to_le_bytes());

    let session = AudioDecoderSession::open_bytes(avi, Some("avi")).expect("open avi aberrant");
    let dur = session.duration_us().expect("duree bornee");
    // 10 * 384 = 3 840 octets -> borne physique <= 3 840 * 1 050 = 4 032 000 us (~4 s), jamais > 7 min ni overflow.
    assert!(dur <= 5_000_000, "duree AVI aberrante non bornee : {dur} us");
    assert!(dur < FULL_MEASURE_LIMIT_US);
}

/// Source WAV PCM 16 bits stéréo générée à la volée (sans tampon PCM en RAM) pour mesurer l'erreur
/// d'échantillonnage 40 x 10 s vs intégrale sur des programmes de 2 heures.
struct StreamingWavSource {
    sample_rate: u32,
    total_frames: u64,
    header: [u8; 44],
    pos: u64,
    /// Scènes `(fin_trame_exclusive, amplitude_lineaire, freq_hz)`.
    scenes: Vec<(u64, f32, f32)>,
}

impl StreamingWavSource {
    fn new(sample_rate: u32, duration_s: u64, seed: u64) -> Self {
        let total_frames = duration_s * u64::from(sample_rate);
        let data_bytes = (total_frames * 4) as u32;
        let riff_size = 36u32.checked_add(data_bytes).expect("WAV < 4 Gio");
        let mut header = [0u8; 44];
        header[0..4].copy_from_slice(b"RIFF");
        header[4..8].copy_from_slice(&riff_size.to_le_bytes());
        header[8..12].copy_from_slice(b"WAVE");
        header[12..16].copy_from_slice(b"fmt ");
        header[16..20].copy_from_slice(&16u32.to_le_bytes());
        header[20..22].copy_from_slice(&1u16.to_le_bytes());
        header[22..24].copy_from_slice(&2u16.to_le_bytes());
        header[24..28].copy_from_slice(&sample_rate.to_le_bytes());
        header[28..32].copy_from_slice(&(sample_rate * 4).to_le_bytes());
        header[32..34].copy_from_slice(&4u16.to_le_bytes());
        header[34..36].copy_from_slice(&16u16.to_le_bytes());
        header[36..40].copy_from_slice(b"data");
        header[40..44].copy_from_slice(&data_bytes.to_le_bytes());

        // SplitMix64 déterministe pour scènes de durée (10..180 s) et de niveau (-44..-10 dBFS) irréguliers.
        let mut state = seed;
        let mut next_u64 = || {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };

        let mut scenes = Vec::new();
        let mut cur_s = 0u64;
        while cur_s < duration_s {
            let len_s = 10 + (next_u64() % 171); // 10..=180 s
            cur_s = (cur_s + len_s).min(duration_s);
            let bucket = next_u64() % 10;
            let db = match bucket {
                0..=1 => -44.0 + (next_u64() % 9) as f32,  // calme / ambiance (-44..-36 dBFS)
                2..=6 => -30.0 + (next_u64() % 11) as f32, // dialogue (-30..-20 dBFS)
                _ => -18.0 + (next_u64() % 9) as f32,      // action / musique (-18..-10 dBFS)
            };
            let freq = 250.0 + (next_u64() % 1_250) as f32;
            let amp = 10.0f32.powf(db / 20.0);
            scenes.push((cur_s * u64::from(sample_rate), amp, freq));
        }

        Self { sample_rate, total_frames, header, pos: 0, scenes }
    }

    fn byte_len_u64(&self) -> u64 {
        44 + self.total_frames * 4
    }

    fn sample_at(&self, frame: u64) -> i16 {
        let idx = self.scenes.partition_point(|&(end, _, _)| end <= frame);
        let &(_, amp, freq) = self.scenes.get(idx).unwrap_or_else(|| self.scenes.last().unwrap());
        let phase = 2.0 * std::f32::consts::PI * freq * (frame as f32) / (self.sample_rate as f32);
        ((amp * phase.sin()).clamp(-1.0, 1.0) * 32767.0).round() as i16
    }
}

impl Read for StreamingWavSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let total = self.byte_len_u64();
        if self.pos >= total || buf.is_empty() {
            return Ok(0);
        }
        let mut written = 0usize;
        if self.pos < 44 {
            let avail = (44 - self.pos) as usize;
            let n = avail.min(buf.len());
            buf[..n].copy_from_slice(&self.header[self.pos as usize..self.pos as usize + n]);
            self.pos += n as u64;
            written += n;
        }
        while written < buf.len() && self.pos < total {
            let data_off = self.pos - 44;
            let frame = data_off / 4;
            let rem = (data_off % 4) as usize;
            let q = self.sample_at(frame).to_le_bytes();
            let frame_bytes = [q[0], q[1], q[0], q[1]];
            let n = (4 - rem).min(buf.len() - written);
            buf[written..written + n].copy_from_slice(&frame_bytes[rem..rem + n]);
            self.pos += n as u64;
            written += n;
        }
        Ok(written)
    }
}

impl Seek for StreamingWavSource {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let total = self.byte_len_u64() as i64;
        let next = match pos {
            SeekFrom::Start(n) => n as i64,
            SeekFrom::End(off) => total + off,
            SeekFrom::Current(off) => self.pos as i64 + off,
        };
        if next < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "negative seek"));
        }
        self.pos = (next as u64).min(self.byte_len_u64());
        Ok(self.pos)
    }
}

impl MediaSource for StreamingWavSource {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.byte_len_u64())
    }
}

#[test]
#[ignore = "bench 2 h sur 5 graines (lancer avec CARGO_PROFILE_DEV_OPT_LEVEL=3 --ignored --nocapture)"]
fn erreur_echantillonnage_2h_cinq_graines_a_la_volee() {
    let sr = 8_000u32;
    let duration_s = 7_200u64; // 2 heures
    let seeds: [u64; 5] = [0x1001, 0x2002, 0x3003, 0x4004, 0x5005];
    let mut max_err_lu = 0.0f32;

    for seed in seeds {
        let mut full_session = AudioDecoderSession::open_media_source(
            Box::new(StreamingWavSource::new(sr, duration_s, seed)),
            Some("wav"),
        )
        .expect("open full 2h");
        let full = measure_session_full(&mut full_session).expect("full 2h").expect("full 2h some");

        let t0 = Instant::now();
        let mut sampled_session = AudioDecoderSession::open_media_source(
            Box::new(StreamingWavSource::new(sr, duration_s, seed)),
            Some("wav"),
        )
        .expect("open sampled 2h");
        let sampled = measure_session(&mut sampled_session).expect("sampled 2h").expect("sampled 2h some");
        let elapsed_ms = t0.elapsed().as_millis();

        let err_lu = (sampled.integrated_lufs - full.integrated_lufs).abs();
        max_err_lu = max_err_lu.max(err_lu);
        eprintln!(
            "[2h-echantillonnage] seed=0x{seed:04x}: ref={:.2} LUFS, 40x10s={:.2} LUFS, ecart={:.2} LU, duree={} ms",
            full.integrated_lufs, sampled.integrated_lufs, err_lu, elapsed_ms
        );
        assert!(
            err_lu <= 2.0,
            "ecart > 2.0 LU sur 2 h (seed 0x{seed:04x}) : ref={:.2}, sampled={:.2}, ecart={:.2} LU",
            full.integrated_lufs,
            sampled.integrated_lufs,
            err_lu
        );
    }
    eprintln!("[2h-echantillonnage] ecart maximal sur 5 graines = {:.2} LU", max_err_lu);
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

mod avi_mp3_coarse {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    const SINE_MP3_FIXTURE: &[u8] = include_bytes!("fixtures/ZZ-TEST-s2-sine.mp3");

    /// Extrait les trames MPEG-1 Layer III 48 kHz stereo 128 kbps (384 octets) d'une fixture MP3.
    fn extract_sine_mp3_frames() -> Vec<Vec<u8>> {
        let mut frames = Vec::new();
        let mut i = 0usize;
        while i + 4 <= SINE_MP3_FIXTURE.len() {
            if SINE_MP3_FIXTURE[i] == 0xFF
                && (SINE_MP3_FIXTURE[i + 1] & 0xFE) == 0xFA
                && (SINE_MP3_FIXTURE[i + 2] & 0xFC) == 0x94
            {
                let padding = usize::from((SINE_MP3_FIXTURE[i + 2] >> 1) & 0x01);
                let len = 384 + padding;
                if i + len <= SINE_MP3_FIXTURE.len() {
                    frames.push(SINE_MP3_FIXTURE[i..i + len].to_vec());
                    i += len;
                    continue;
                }
            }
            i += 1;
        }
        assert!(frames.len() >= 4, "fixture MP3 trop courte : {} trames", frames.len());
        // Retire les trames de bord (rampe/Xing eventuelle) pour garder un sinus propre.
        frames[1..frames.len() - 1].to_vec()
    }

    fn silent_mp3_frame_48k_128k() -> Vec<u8> {
        let mut frame = vec![0u8; 384];
        frame[0] = 0xFF;
        frame[1] = 0xFB;
        frame[2] = 0x94; // 128 kbps, 48 kHz, padding 0
        frame[3] = 0x04; // stereo
        frame
    }

    fn push_chunk(dst: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) {
        dst.extend_from_slice(id);
        dst.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
        dst.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            dst.push(0);
        }
    }

    fn make_list(list_type: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut payload = Vec::with_capacity(4 + body.len());
        payload.extend_from_slice(list_type);
        payload.extend_from_slice(body);
        let mut out = Vec::new();
        push_chunk(&mut out, b"LIST", &payload);
        out
    }

    fn build_avi_mp3(scale: u32, rate: u32, sample_size: u32, chunks: &[Vec<u8>]) -> (Vec<u8>, u64) {
        let mut avih = [0u8; 56];
        avih[0..4].copy_from_slice(&40_000u32.to_le_bytes());
        avih[16..20].copy_from_slice(&1u32.to_le_bytes());
        avih[24..28].copy_from_slice(&1u32.to_le_bytes());

        let mut aud_strh = [0u8; 56];
        aud_strh[0..4].copy_from_slice(b"auds");
        aud_strh[20..24].copy_from_slice(&scale.to_le_bytes());
        aud_strh[24..28].copy_from_slice(&rate.to_le_bytes());
        aud_strh[32..36].copy_from_slice(&u32::try_from(chunks.len()).unwrap().to_le_bytes());
        aud_strh[44..48].copy_from_slice(&sample_size.to_le_bytes());

        let mut aud_strf = [0u8; 30];
        aud_strf[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
        aud_strf[2..4].copy_from_slice(&2u16.to_le_bytes());
        aud_strf[4..8].copy_from_slice(&48_000u32.to_le_bytes());
        aud_strf[8..12].copy_from_slice(&16_000u32.to_le_bytes());
        aud_strf[12..14].copy_from_slice(&1u16.to_le_bytes());
        aud_strf[16..18].copy_from_slice(&12u16.to_le_bytes());

        let mut aud_strl = Vec::new();
        push_chunk(&mut aud_strl, b"strh", &aud_strh);
        push_chunk(&mut aud_strl, b"strf", &aud_strf);

        let mut hdrl_body = Vec::new();
        push_chunk(&mut hdrl_body, b"avih", &avih);
        hdrl_body.extend_from_slice(&make_list(b"strl", &aud_strl));

        let mut movi_body = Vec::new();
        let mut idx1_body = Vec::new();
        for chunk in chunks {
            let off = 4u32 + u32::try_from(movi_body.len()).unwrap();
            push_chunk(&mut movi_body, b"00wb", chunk);
            idx1_body.extend_from_slice(b"00wb");
            idx1_body.extend_from_slice(&0x10u32.to_le_bytes());
            idx1_body.extend_from_slice(&off.to_le_bytes());
            idx1_body.extend_from_slice(&u32::try_from(chunk.len()).unwrap().to_le_bytes());
        }
        let idx1_len = idx1_body.len() as u64;

        let mut riff_payload = b"AVI ".to_vec();
        riff_payload.extend_from_slice(&make_list(b"hdrl", &hdrl_body));
        riff_payload.extend_from_slice(&make_list(b"movi", &movi_body));
        push_chunk(&mut riff_payload, b"idx1", &idx1_body);

        let mut avi = b"RIFF".to_vec();
        avi.extend_from_slice(&u32::try_from(riff_payload.len()).unwrap().to_le_bytes());
        avi.extend_from_slice(&riff_payload);
        (avi, idx1_len)
    }

    /// Fabrique `total_frames` trames MP3 (24 ms chacune a 48 kHz) en alternant silence et sinus
    /// pour verifier que le positionnement des fenetres influe reellement sur la mesure.
    fn make_patterned_mp3_frames(total_frames: usize) -> Vec<Vec<u8>> {
        let sine_frames = extract_sine_mp3_frames();
        let silent = silent_mp3_frame_48k_128k();
        let mut out = Vec::with_capacity(total_frames);
        for i in 0..total_frames {
            // Premier quart silencieux, puis alternance 15 s actif / 5 s silencieux (~41.67 trames/s).
            let active = i >= total_frames / 4 && ((i / 208) % 4) != 0;
            if active {
                out.push(sine_frames[i % sine_frames.len()].clone());
            } else {
                out.push(silent.clone());
            }
        }
        out
    }

    struct CountingMediaSource {
        inner: Cursor<Vec<u8>>,
        bytes_read: Arc<AtomicU64>,
    }

    impl Read for CountingMediaSource {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.bytes_read.fetch_add(n as u64, Ordering::Relaxed);
            Ok(n)
        }
    }

    impl Seek for CountingMediaSource {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.inner.seek(pos)
        }
    }

    impl MediaSource for CountingMediaSource {
        fn is_seekable(&self) -> bool {
            true
        }

        fn byte_len(&self) -> Option<u64> {
            Some(self.inner.get_ref().len() as u64)
        }
    }

    /// Mesure de reference utilisant le `seek` public (`SeekMode::Accurate`) sur les 40 memes fenetres.
    fn measure_with_accurate_seeks(session: &mut AudioDecoderSession) -> utsushi_audio::LoudnessMeasure {
        let duration_us = session.duration_us().expect("duration_us");
        let sr = session.sample_rate();
        let ch = usize::from(session.channels());
        let window_frames = ((u128::from(SAMPLE_WINDOW_US as u64) * u128::from(sr)) / 1_000_000) as u64;
        let mut meter =
            ebur128::EbuR128::new(2, sr, ebur128::Mode::I | ebur128::Mode::TRUE_PEAK | ebur128::Mode::HISTOGRAM)
                .expect("meter");
        let mut raw = Vec::new();
        for start_us in window_starts_us(duration_us) {
            session.seek(start_us).expect("accurate seek");
            let mut read_frames = 0u64;
            while read_frames < window_frames {
                let Some((frames, _)) = session.next_block(&mut raw).expect("next_block") else { break };
                let need = (window_frames - read_frames).min(u64::from(frames)) as usize;
                meter.add_frames_f32(&raw[..need * ch]).expect("add_frames");
                read_frames += need as u64;
            }
        }
        let lufs = meter.loudness_global().expect("lufs") as f32;
        let tp = (0..2).map(|c| meter.true_peak(c).unwrap_or(0.0)).fold(0.0f64, f64::max);
        let tp_db = if tp > 0.0 { (20.0 * tp.log10()) as f32 } else { -90.0 };
        revalidate_measure(lufs, tp_db).expect("valid reference measure")
    }

    #[test]
    fn test1_avi_mp3_long_octets_lus_proches_de_index_plus_40_fenetres() {
        // 15 min = 900 s = 37 500 trames de 24 ms (~15,3 Mo) : contraste net entre Coarse (~7-8 Mo) et Accurate (~290 Mo).
        let frames = make_patterned_mp3_frames(37_500);
        let (avi, idx1_len) = build_avi_mp3(1152, 48_000, 0, &frames);
        let file_len = avi.len() as u64;
        let counter = Arc::new(AtomicU64::new(0));
        let source = Box::new(CountingMediaSource { inner: Cursor::new(avi), bytes_read: Arc::clone(&counter) });
        let mut session = AudioDecoderSession::open_media_source(source, Some("avi")).expect("open avi");
        assert!(session.duration_us().unwrap() > FULL_MEASURE_LIMIT_US);

        let measured = measure_session(&mut session).expect("measure").expect("some measure");
        let total_read = counter.load(Ordering::Relaxed);
        // 40 fenetres * 10 s * 16 Ko/s = 6,4 Mo + ~0,5 s pre-roll par fenetre + en-tetes de chunks + idx1.
        let windows_bytes = 40u64 * 10 * 16_000;
        let budget = idx1_len + (windows_bytes * 15) / 10 + 512 * 1024;
        eprintln!(
            "[test1-avi-coarse] file_len={file_len} idx1_len={idx1_len} total_read={total_read} budget={budget} measure={measured:?}"
        );
        assert!(
            total_read <= budget,
            "trop d'octets lus en mesure AVI MP3 : {total_read} > budget {budget} (taille fichier {file_len})"
        );
    }

    #[test]
    fn test2_avi_mp3_coarse_egal_accurate_a_0_5_lu_pres_dw_sample_size_zero_et_non_nul() {
        // 8 min = 480 s = 20 000 trames de 24 ms.
        let frames = make_patterned_mp3_frames(20_000);

        // a) dwSampleSize = 0 (un chunk par trame)
        let (avi_zero, _) = build_avi_mp3(1152, 48_000, 0, &frames);
        let mut s_coarse_0 = AudioDecoderSession::open_bytes(avi_zero.clone(), Some("avi")).expect("open coarse 0");
        let mut s_acc_0 = AudioDecoderSession::open_bytes(avi_zero, Some("avi")).expect("open acc 0");
        let m_coarse_0 = measure_session(&mut s_coarse_0).expect("measure coarse 0").expect("some coarse 0");
        let m_acc_0 = measure_with_accurate_seeks(&mut s_acc_0);
        let diff_0 = (m_coarse_0.integrated_lufs - m_acc_0.integrated_lufs).abs();
        eprintln!(
            "[test2a-dwSampleSize=0] coarse={:.2} LUFS accurate={:.2} LUFS ecart={:.3} LU",
            m_coarse_0.integrated_lufs, m_acc_0.integrated_lufs, diff_0
        );
        assert!(diff_0 <= 0.5, "ecart dwSampleSize=0 trop grand : {diff_0:.3} LU");

        // b) dwSampleSize = 1 avec chunks de 1 000 octets (coupe les trames de 384 octets en plein milieu).
        let raw_stream: Vec<u8> = frames.into_iter().flatten().collect();
        let split_chunks: Vec<Vec<u8>> = raw_stream.chunks(1_000).map(|c| c.to_vec()).collect();
        let (avi_split, _) = build_avi_mp3(1, 16_000, 1, &split_chunks);
        let mut s_coarse_nz = AudioDecoderSession::open_bytes(avi_split.clone(), Some("avi")).expect("open coarse nz");
        let mut s_acc_nz = AudioDecoderSession::open_bytes(avi_split, Some("avi")).expect("open acc nz");
        let m_coarse_nz = measure_session(&mut s_coarse_nz).expect("measure coarse nz").expect("some coarse nz");
        let m_acc_nz = measure_with_accurate_seeks(&mut s_acc_nz);
        let diff_nz = (m_coarse_nz.integrated_lufs - m_acc_nz.integrated_lufs).abs();
        eprintln!(
            "[test2b-dwSampleSize=1-coupe] coarse={:.2} LUFS accurate={:.2} LUFS ecart={:.3} LU",
            m_coarse_nz.integrated_lufs, m_acc_nz.integrated_lufs, diff_nz
        );
        assert!(diff_nz <= 0.5, "ecart dwSampleSize!=0 trop grand : {diff_nz:.3} LU");
    }

    #[test]
    fn test3_avi_mp3_strh_aberrants_et_chunks_invalides_sans_panique_ni_boucle() {
        // 1 200 trames (~460 Ko) suffisent pour que `max_by_bytes` depasse 7 min (~483 s) sur les `strh`
        // a grande echelle et exerce `seek_mp3_coarse`, tout en gardant les cas < 7 min rapides en debug.
        let frames_short = make_patterned_mp3_frames(1_200);

        // 1. dwRate = 0 et dwScale = 0 : rejet propre a l'ouverture.
        for (scale, rate, sample_size) in [(1152, 0, 0), (0, 48_000, 0), (0, 0, 1)] {
            let (avi, _) = build_avi_mp3(scale, rate, sample_size, &frames_short[..100]);
            assert!(AudioDecoderSession::open_bytes(avi, Some("avi")).is_err());
        }

        // 2. Valeurs extremes / overflow potentiel : ni panique ni boucle, None ou mesure bornee.
        let extreme_cases = [
            (u32::MAX, 1, 0),
            (1, u32::MAX, 0),
            (u32::MAX, u32::MAX, 0),
            (1, 16_000, u32::MAX),
            (u32::MAX, 1, 1),
            (1, u32::MAX, 1),
        ];
        for (scale, rate, sample_size) in extreme_cases {
            let (avi, _) = build_avi_mp3(scale, rate, sample_size, &frames_short);
            if let Ok(mut session) = AudioDecoderSession::open_bytes(avi, Some("avi")) {
                let res = measure_session(&mut session);
                if let Ok(Some(m)) = res {
                    assert!(revalidate_measure(m.integrated_lufs, m.true_peak_dbtp).is_some());
                }
            }
        }

        // 3. Chunks invalides (bruit sans syncword MP3) au milieu d'un AVI > 7 min : ni panique ni boucle.
        let mut corrupted = make_patterned_mp3_frames(18_000);
        for chunk in corrupted.iter_mut().skip(200).take(10_000) {
            chunk.fill(0x55);
        }
        let (avi_bad, _) = build_avi_mp3(1152, 48_000, 0, &corrupted);
        if let Ok(mut session) = AudioDecoderSession::open_bytes(avi_bad, Some("avi")) {
            let res = measure_session(&mut session);
            if let Ok(Some(m)) = res {
                assert!(revalidate_measure(m.integrated_lufs, m.true_peak_dbtp).is_some());
            }
        }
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

#[cfg(target_os = "macos")]
mod confined_macos {
    use super::*;
    use std::fs::{self, File};
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use utsushi_audio::measure_file_confined;
    use utsushi_process::Launcher;

    struct TempWav(PathBuf);

    impl TempWav {
        fn create(tag: &str, bytes: &[u8]) -> Self {
            let path = std::env::temp_dir().join(format!("ZZ-TEST-measure-macos-{tag}-{}.wav", std::process::id()));
            let mut f = File::create(&path).expect("create temp wav");
            f.write_all(bytes).expect("write temp wav");
            Self(path)
        }
    }

    impl Drop for TempWav {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    #[test]
    fn fils_confine_macos_mesure_volume_et_revalidation() {
        let launcher = Launcher::start(Path::new(env!("CARGO_BIN_EXE_reaper-test-audio"))).expect("Launcher");
        let audio_exe = Path::new(env!("CARGO_BIN_EXE_utsushi-audio"));

        let sr = 48_000u32;
        let wav = build_wav_i16(sr, 2, (sr * 3) as usize, |i, _| sine_at_db(i, sr, 1_000.0, -20.0));
        let tmp = TempWav::create("nominal", &wav);
        let file = File::open(&tmp.0).expect("open temp wav");

        let measured = measure_file_confined(&launcher, audio_exe, &file, None, Duration::from_secs(30))
            .expect("mesure confinée macOS valide");
        assert!((-70.0..=0.0).contains(&measured.integrated_lufs));
        assert!((measured.true_peak_dbtp - (-20.0)).abs() < 0.4, "true_peak={}", measured.true_peak_dbtp);

        let silent = build_wav_i16(sr, 2, (sr * 2) as usize, |_, _| 0.0);
        let tmp_silent = TempWav::create("silent", &silent);
        let f_silent = File::open(&tmp_silent.0).expect("open silent");
        assert!(measure_file_confined(&launcher, audio_exe, &f_silent, None, Duration::from_secs(15)).is_none());

        let file2 = File::open(&tmp.0).expect("reopen temp wav timeout");
        assert!(measure_file_confined(&launcher, audio_exe, &file2, None, Duration::from_millis(0)).is_none());
    }
}
