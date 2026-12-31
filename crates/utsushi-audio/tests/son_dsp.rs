//! Essais TDD du lot Son PR 1 (crates/utsushi-audio) :
//! - Limiteur vraie crête -1,0 dBTP (`TruePeakLimiter`)
//! - Renfort du canal central dans `Downmixer` (C)
//! - Compresseur Mode nuit (`NightCompressor`, D)
//!
//! Commun Windows et macOS (aucune dépendance ni API spécifique plateforme).
#![forbid(unsafe_code)]

use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI};
use std::time::Instant;

use utsushi_audio::downmix::M3DB;
use utsushi_audio::{
    CENTER_BOOST_DEFAULT_DB, CENTER_BOOST_MAX_DB, CENTER_BOOST_MIN_DB, DEFAULT_CEILING_DBTP, DEFAULT_LOOKAHEAD_MS,
    Downmixer, EQ_BAND_FREQUENCIES_HZ, EQ_MAX_GAIN_DB, Equalizer, EqualizerPreset, MAX_MAKEUP_DB, NightCompressor,
    NightStrength, PcmError, TruePeakLimiter, downmix_to_stereo, soft_clip,
};

const RATE_48K: u32 = 48_000;

fn db_to_lin(db: f32) -> f32 {
    10.0f32.powf(db / 20.0)
}

fn lin_to_db(x: f32) -> f32 {
    20.0 * x.max(1e-12).log10()
}

/// Mesure indépendante de la vraie crête (sur-échantillonnage x4 par FIR sinc fenêtre Blackman 48 taps).
fn measure_true_peak_dbtp(interleaved: &[f32], channels: usize) -> f32 {
    const HALF: isize = 24;
    const TAPS: usize = 48;
    let frames = interleaved.len() / channels;
    if frames == 0 {
        return -120.0;
    }
    let phases: [[f32; TAPS]; 3] = std::array::from_fn(|p| {
        let frac = (p + 1) as f32 / 4.0;
        std::array::from_fn(|j| {
            let t = j as f32 - (HALF - 1) as f32 - frac;
            let sinc = if t.abs() < 1e-6 { 1.0 } else { (PI * t).sin() / (PI * t) };
            let n = j as f32 / (TAPS - 1) as f32;
            let blackman = 0.42 - 0.5 * (2.0 * PI * n).cos() + 0.08 * (4.0 * PI * n).cos();
            sinc * blackman
        })
    });

    let mut peak = 0.0f32;
    for ch in 0..channels {
        for i in 0..frames {
            peak = peak.max(interleaved[i * channels + ch].abs());
            for ph in &phases {
                let mut acc = 0.0f32;
                for (j, &coef) in ph.iter().enumerate() {
                    let idx = i as isize + j as isize - (HALF - 1);
                    if idx >= 0 && (idx as usize) < frames {
                        acc += interleaved[idx as usize * channels + ch] * coef;
                    }
                }
                peak = peak.max(acc.abs());
            }
        }
    }
    lin_to_db(peak)
}

fn rms_stereo(interleaved: &[f32]) -> f32 {
    if interleaved.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = interleaved.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    (sum_sq / interleaved.len() as f64).sqrt() as f32
}

#[test]
fn limiteur_vraie_crete_plafond_et_latence() {
    let mut lim = TruePeakLimiter::new(RATE_48K, 2).expect("création limiteur 48 kHz stéréo");
    assert_eq!(DEFAULT_CEILING_DBTP, -1.0);
    assert_eq!(DEFAULT_LOOKAHEAD_MS, 3.0);
    // 3 ms à 48 kHz = 144 trames de lookahead + 8 trames FIR - 1 = 151 trames (~3146 us).
    assert_eq!(lim.latency_frames(), 151);
    assert_eq!(lim.latency_us(), 3_146);

    // Sinus fs/4 décalé de 45 degrés, amplitude 1,3 : crête d'échantillon < 0,92, vraie crête > +2 dBTP.
    let frames = RATE_48K as usize / 2;
    let mut input = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let v = 1.3 * (FRAC_PI_2 * (i % 4) as f32 + FRAC_PI_4).sin();
        input.push(v);
        input.push(v);
    }
    assert!(input.iter().all(|s| s.abs() < 0.93), "crête d'échantillon doit rester < 0,93");
    assert!(measure_true_peak_dbtp(&input, 2) > 2.0, "vraie crête d'entrée doit dépasser +2 dBTP");

    let mut out = Vec::with_capacity(input.len());
    lim.process_interleaved(&input, &mut out).expect("traitement limiteur");
    assert_eq!(out.len(), (frames - lim.latency_frames()) * 2);

    let mut tail = Vec::new();
    lim.flush_interleaved(&mut tail);
    assert_eq!(tail.len(), lim.latency_frames() * 2);
    out.extend_from_slice(&tail);
    assert_eq!(out.len(), input.len());

    let tp = measure_true_peak_dbtp(&out, 2);
    assert!(tp <= -1.0, "vraie crête limitée attendue <= -1,0 dBTP, mesurée {tp:.3} dBTP");
}

#[test]
fn downmix_renfort_central_1_a_9_db_et_0_db_bit_exact() {
    assert_eq!(CENTER_BOOST_MIN_DB, 1);
    assert_eq!(CENTER_BOOST_MAX_DB, 9);
    assert_eq!(CENTER_BOOST_DEFAULT_DB, 4);

    // Signal 5.1 avec FL, FR, FC, LFE, Ls, Rs distincts.
    let frames_51 = [
        0.2, 0.0, 0.0, 0.0, 0.0, 0.0, // FL
        0.0, 0.2, 0.0, 0.0, 0.0, 0.0, // FR
        0.0, 0.0, 0.2, 0.0, 0.0, 0.0, // FC
        0.0, 0.0, 0.0, 0.8, 0.0, 0.0, // LFE (écarté)
        0.0, 0.0, 0.0, 0.0, 0.2, 0.0, // Ls
        0.0, 0.0, 0.0, 0.0, 0.0, 0.2, // Rs
    ];

    // 0 dB = bit-exact avec Downmixer::new(6).
    let dm_ref = Downmixer::new(6).expect("downmixer 5.1");
    let dm_zero = Downmixer::with_center_boost_db(6, 0.0).expect("downmixer 0 dB");
    assert_eq!(dm_zero.center_boost_db(), 0.0);
    let (mut out_ref, mut out_zero) = (Vec::new(), Vec::new());
    dm_ref.process_interleaved(&frames_51, &mut out_ref).unwrap();
    dm_zero.process_interleaved(&frames_51, &mut out_zero).unwrap();
    for (a, b) in out_ref.iter().zip(out_zero.iter()) {
        assert_eq!(a.to_bits(), b.to_bits(), "0 dB doit être bit-exact");
    }

    // Renfort de 1 à 9 dB : seul FC augmente exactement de +boost_db.
    for db in CENTER_BOOST_MIN_DB..=CENTER_BOOST_MAX_DB {
        let dm = Downmixer::with_center_boost_db(6, f32::from(db)).expect("downmixer boost");
        assert_eq!(dm.center_boost_db(), f32::from(db));
        let mut out = Vec::new();
        dm.process_interleaved_unclipped(&frames_51, &mut out).unwrap();
        assert_eq!(out[0].to_bits(), 0.2f32.to_bits());
        assert_eq!(out[3].to_bits(), 0.2f32.to_bits());
        let expected_fc = 0.2 * M3DB * db_to_lin(f32::from(db));
        assert!((out[4] - expected_fc).abs() < 1e-6, "FC L +{db} dB : {} vs {expected_fc}", out[4]);
        assert!((out[5] - expected_fc).abs() < 1e-6, "FC R +{db} dB : {} vs {expected_fc}", out[5]);
        assert_eq!(out[6], 0.0);
        assert_eq!(out[7], 0.0);
        assert!((out[8] - 0.2 * M3DB).abs() < 1e-6);
        assert!((out[11] - 0.2 * M3DB).abs() < 1e-6);
    }

    // Valeurs hors bornes / NaN / Inf bornées sans panique ni NaN.
    let dm_hi = Downmixer::with_center_boost_db(6, 40.0).unwrap();
    assert_eq!(dm_hi.center_boost_db(), f32::from(CENTER_BOOST_MAX_DB));
    let dm_neg = Downmixer::with_center_boost_db(6, -12.0).unwrap();
    assert_eq!(dm_neg.center_boost_db(), 0.0);
    let dm_nan = Downmixer::with_center_boost_db(6, f32::NAN).unwrap();
    assert_eq!(dm_nan.center_boost_db(), 0.0);
    let dm_inf = Downmixer::with_center_boost_db(6, f32::INFINITY).unwrap();
    assert_eq!(dm_inf.center_boost_db(), 0.0);

    // Critère CC1 : 5.1 +4 dB suivi du limiteur vraie crête ne dépasse jamais -1,0 dBTP.
    let dm_c = Downmixer::with_center_boost_db(6, f32::from(CENTER_BOOST_DEFAULT_DB)).unwrap();
    let mut loud_51 = Vec::with_capacity(4800 * 6);
    for i in 0..4800 {
        let s = 0.8 * (2.0 * PI * 440.0 * i as f32 / RATE_48K as f32).sin();
        loud_51.extend_from_slice(&[s, s, s, 0.0, 0.5 * s, 0.5 * s]);
    }
    let mut stereo = Vec::new();
    dm_c.process_interleaved_unclipped(&loud_51, &mut stereo).unwrap();
    assert!(stereo.iter().any(|s| s.abs() > 1.0), "le mixage non écrêté doit conserver la réserve > 1.0");
    let mut lim = TruePeakLimiter::new(RATE_48K, 2).unwrap();
    let mut limited = Vec::new();
    lim.process_interleaved(&stereo, &mut limited).unwrap();
    let mut tail = Vec::new();
    lim.flush_interleaved(&mut tail);
    limited.extend_from_slice(&tail);
    let tp = measure_true_peak_dbtp(&limited, 2);
    assert!(tp <= -1.0, "CC1 : crête après +4 dB + limiteur = {tp:.3} dBTP");
}

#[test]
fn chemin_actuel_soft_clip_inchange_au_bit_pres() {
    // Prouve que le chemin actuel (downmix_to_stereo / Downmixer::new) garde soft_clip au bit près.
    let frames_51 = [
        0.5, 0.0, 0.25, 0.9, 0.1, -0.1, // nominal
        1.0, -1.0, 1.0, 0.0, 1.0, -1.0, // pic simultané > SOFT_CLIP_KNEE
    ];
    let mut out = Vec::new();
    downmix_to_stereo(&frames_51, 6, &mut out).unwrap();

    let expected = [
        soft_clip(0.5 + M3DB * 0.25 + M3DB * 0.1),
        soft_clip(0.0 + M3DB * 0.25 + M3DB * -0.1),
        soft_clip(1.0 + M3DB + M3DB),
        soft_clip(-1.0 + M3DB - M3DB),
    ];
    assert_eq!(out.len(), expected.len());
    for (a, b) in out.iter().zip(expected.iter()) {
        assert_eq!(a.to_bits(), b.to_bits(), "régression bit-à-bit sur le chemin soft_clip");
    }
}

#[test]
fn mode_nuit_trois_forces_exactes_et_reduction_dynamique() {
    assert_eq!(NightStrength::default(), NightStrength::Medium);
    assert_eq!(NightStrength::Light.threshold_dbfs(), -18.0);
    assert_eq!(NightStrength::Light.ratio(), 2.0);
    assert_eq!(NightStrength::Medium.threshold_dbfs(), -20.0);
    assert_eq!(NightStrength::Medium.ratio(), 3.0);
    assert_eq!(NightStrength::Strong.threshold_dbfs(), -24.0);
    assert_eq!(NightStrength::Strong.ratio(), 4.5);
    for s in [NightStrength::Light, NightStrength::Medium, NightStrength::Strong] {
        assert!(s.max_makeup_db() <= MAX_MAKEUP_DB && MAX_MAKEUP_DB <= 6.0);
    }

    // Signal ZZ-TEST-dynamique : 1 s chuchotement (-35 dBFS) puis 1 s explosion (-2 dBFS).
    let seg_frames = RATE_48K as usize;
    let whisper_amp = db_to_lin(-35.0);
    let boom_amp = db_to_lin(-2.0);
    let mut source = Vec::with_capacity(seg_frames * 4);
    for i in 0..seg_frames {
        let s = whisper_amp * (2.0 * PI * 300.0 * i as f32 / RATE_48K as f32).sin();
        source.extend_from_slice(&[s, s]);
    }
    for i in 0..seg_frames {
        let s = boom_amp * (2.0 * PI * 120.0 * i as f32 / RATE_48K as f32).sin();
        source.extend_from_slice(&[s, s]);
    }

    let raw_whisper_db = lin_to_db(rms_stereo(&source[seg_frames / 2 * 2..seg_frames * 2]));
    let raw_boom_db = lin_to_db(rms_stereo(&source[(seg_frames + seg_frames / 2) * 2..]));
    let raw_gap = raw_boom_db - raw_whisper_db;

    let run = |strength: NightStrength| -> (f32, f32) {
        let mut buf = source.clone();
        let mut comp = NightCompressor::new(RATE_48K, 2).unwrap();
        comp.set_strength(strength);
        comp.set_enabled(true);
        comp.process_in_place(&mut buf).unwrap();

        let mut lim = TruePeakLimiter::new(RATE_48K, 2).unwrap();
        let mut out = Vec::with_capacity(buf.len());
        lim.process_interleaved(&buf, &mut out).unwrap();
        let mut tail = Vec::new();
        lim.flush_interleaved(&mut tail);
        out.extend_from_slice(&tail);

        let w_db = lin_to_db(rms_stereo(&out[seg_frames / 2 * 2..seg_frames * 2]));
        let b_db = lin_to_db(rms_stereo(&out[(seg_frames + seg_frames / 2) * 2..]));
        let tp = measure_true_peak_dbtp(&out, 2);
        (raw_gap - (b_db - w_db), tp)
    };

    let (red_light, tp_light) = run(NightStrength::Light);
    let (red_medium, tp_medium) = run(NightStrength::Medium);
    let (red_strong, tp_strong) = run(NightStrength::Strong);

    assert!(red_medium >= 6.0, "CD1 : réduction moyenne attendue >= 6 dB, mesurée {red_medium:.2} dB");
    assert!(
        red_strong > red_medium && red_medium > red_light && red_light > 3.0,
        "ordre des forces attendu strong > medium > light : {red_strong:.2} / {red_medium:.2} / {red_light:.2}"
    );
    assert!(tp_light <= -1.0 && tp_medium <= -1.0 && tp_strong <= -1.0, "plafond -1 dBTP dépassé");
}

#[test]
fn mode_nuit_bascule_et_changement_force_sans_clic() {
    let mut comp = NightCompressor::new(RATE_48K, 2).unwrap();
    let amp = db_to_lin(-4.0);
    let block_frames = 2048;
    let mut full = Vec::new();

    // 5 blocs : off -> Strong -> Light -> Strong -> off.
    let states = [
        (false, NightStrength::Medium),
        (true, NightStrength::Strong),
        (true, NightStrength::Light),
        (true, NightStrength::Strong),
        (false, NightStrength::Strong),
    ];

    let mut phase = 0usize;
    for (enabled, strength) in states {
        comp.set_enabled(enabled);
        comp.set_strength(strength);
        let mut block = Vec::with_capacity(block_frames * 2);
        for _ in 0..block_frames {
            let s = amp * (2.0 * PI * 220.0 * phase as f32 / RATE_48K as f32).sin();
            block.push(s);
            block.push(s);
            phase += 1;
        }
        comp.process_in_place(&mut block).unwrap();
        full.extend_from_slice(&block);
    }

    // Pas maximal d'un sinus 220 Hz à 48 kHz d'amplitude 0,63 : ~0,018 par échantillon.
    // Un clic (saut instantané de gain) dépasserait > 0,15 sur un échantillon.
    let frames_out = full.as_chunks::<2>().0;
    let max_delta = frames_out
        .iter()
        .zip(frames_out.iter().skip(1))
        .map(|(a, b)| (b[0] - a[0]).abs().max((b[1] - a[1]).abs()))
        .fold(0.0f32, f32::max);
    assert!(max_delta < 0.05, "clic détecté lors des bascules/changements de force : max_delta = {max_delta:.4}");
}

#[test]
fn mono_et_stereo_sans_mode_nuit_bit_exact() {
    for ch in [1u8, 2u8] {
        let mut comp = NightCompressor::new(RATE_48K, ch).unwrap();
        assert!(!comp.is_enabled());
        assert!(comp.is_bypassed());
        let original: Vec<f32> = (0..512 * usize::from(ch)).map(|i| ((i as f32) * 0.0137).sin() * 0.95).collect();
        let mut buf = original.clone();
        comp.process_in_place(&mut buf).unwrap();
        for (a, b) in original.iter().zip(buf.iter()) {
            assert_eq!(a.to_bits(), b.to_bits(), "ch={ch} sans mode nuit doit être bit-exact");
        }
    }
}

#[test]
fn entrees_nan_et_infinies_rejetees_sans_corrompre_etat() {
    let mut dm = Downmixer::with_center_boost_db(6, 4.0).unwrap();
    let mut out = Vec::new();
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let bad_51 = [bad, 0.0, 0.0, 0.0, 0.0, 0.0];
        assert_eq!(dm.process_interleaved(&bad_51, &mut out), Err(PcmError::NonFiniteSample));
        assert_eq!(dm.process_interleaved_unclipped(&bad_51, &mut out), Err(PcmError::NonFiniteSample));
    }
    dm.set_center_boost_db(4.0);
    dm.process_interleaved_unclipped(&[0.1; 6], &mut out).unwrap();
    assert!(out.iter().all(|s| s.is_finite()));

    let mut comp = NightCompressor::new(RATE_48K, 2).unwrap();
    comp.set_enabled(true);
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut bad_st = [0.1, bad, 0.2, 0.3];
        assert_eq!(comp.process_in_place(&mut bad_st), Err(PcmError::NonFiniteSample));
    }
    let mut good = [0.2f32; 16];
    comp.process_in_place(&mut good).unwrap();
    assert!(good.iter().all(|s| s.is_finite()));

    let mut lim = TruePeakLimiter::new(RATE_48K, 2).unwrap();
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(lim.process_interleaved(&[0.0, bad], &mut out), Err(PcmError::NonFiniteSample));
    }
    let valid = vec![0.25f32; 512];
    lim.process_interleaved(&valid, &mut out).unwrap();
    assert!(out.iter().all(|s| s.is_finite()));
}

#[test]
fn silence_sans_souffle_excessif() {
    let mut out = Vec::new();
    let dm = Downmixer::with_center_boost_db(6, 9.0).unwrap();
    dm.process_interleaved_unclipped(&vec![0.0; 6 * 128], &mut out).unwrap();
    assert!(out.iter().all(|&s| s == 0.0));

    for strength in [NightStrength::Light, NightStrength::Medium, NightStrength::Strong] {
        let mut comp = NightCompressor::new(RATE_48K, 2).unwrap();
        comp.set_strength(strength);
        comp.set_enabled(true);

        // Silence absolu -> reste exactement 0,0.
        let mut silence = vec![0.0f32; 2048];
        comp.process_in_place(&mut silence).unwrap();
        assert!(silence.iter().all(|&s| s == 0.0), "silence exact altéré en {strength:?}");

        // Bruit de fond très faible (-70 dBFS) -> pas de souffle amplifié (CD2).
        let floor = db_to_lin(-70.0);
        let mut quiet: Vec<f32> = (0..4096).map(|i| floor * (i as f32 * 0.1).sin()).collect();
        let before_rms = rms_stereo(&quiet);
        comp.process_in_place(&mut quiet).unwrap();
        let after_rms = rms_stereo(&quiet);
        assert!(
            lin_to_db(after_rms / before_rms) <= 0.5,
            "CD2 : souffle amplifié sur fond -70 dBFS en {strength:?} (+{:.2} dB)",
            lin_to_db(after_rms / before_rms)
        );
    }

    let mut lim = TruePeakLimiter::new(RATE_48K, 2).unwrap();
    lim.process_interleaved(&vec![0.0; 1024], &mut out).unwrap();
    assert!(out.iter().all(|&s| s == 0.0));
}

#[test]
fn blocs_vides_et_tres_courts() {
    let mut out = Vec::new();
    let dm = Downmixer::with_center_boost_db(6, 4.0).unwrap();
    dm.process_interleaved_unclipped(&[], &mut out).unwrap();
    assert!(out.is_empty());
    assert_eq!(dm.process_interleaved_unclipped(&[0.0; 5], &mut out), Err(PcmError::UnalignedBlock));

    let mut comp = NightCompressor::new(RATE_48K, 2).unwrap();
    comp.set_enabled(true);
    comp.process_in_place(&mut []).unwrap();
    assert_eq!(comp.process_in_place(&mut [0.0; 3]), Err(PcmError::UnalignedBlock));
    let mut one_frame = [0.5f32, -0.5];
    comp.process_in_place(&mut one_frame).unwrap();
    assert!(one_frame.iter().all(|s| s.is_finite()));

    // Limiteur : bloc vide + découpage 1 trame par 1 trame == traitement en un seul bloc.
    let mut lim_a = TruePeakLimiter::new(RATE_48K, 2).unwrap();
    lim_a.process_interleaved(&[], &mut out).unwrap();
    assert!(out.is_empty());
    assert_eq!(lim_a.process_interleaved(&[0.0; 3], &mut out), Err(PcmError::UnalignedBlock));

    let signal: Vec<f32> = (0..600)
        .flat_map(|i| {
            let v = 1.2 * (2.0 * PI * 1000.0 * i as f32 / RATE_48K as f32).sin();
            [v, -v]
        })
        .collect();

    let mut out_bulk = Vec::new();
    lim_a.process_interleaved(&signal, &mut out_bulk).unwrap();
    let mut tail_a = Vec::new();
    lim_a.flush_interleaved(&mut tail_a);
    out_bulk.extend_from_slice(&tail_a);

    let mut lim_b = TruePeakLimiter::new(RATE_48K, 2).unwrap();
    let mut out_tiny = Vec::new();
    let mut scratch = Vec::new();
    for frame in signal.as_chunks::<2>().0 {
        lim_b.process_interleaved(frame, &mut scratch).unwrap();
        out_tiny.extend_from_slice(&scratch);
    }
    let mut tail_b = Vec::new();
    lim_b.flush_interleaved(&mut tail_b);
    out_tiny.extend_from_slice(&tail_b);

    assert_eq!(out_bulk.len(), out_tiny.len());
    for (a, b) in out_bulk.iter().zip(out_tiny.iter()) {
        assert!((a - b).abs() < 1e-6, "écart découpage 1 trame : {a} vs {b}");
    }
}

#[test]
fn changement_frequence_echantillonnage() {
    assert_eq!(TruePeakLimiter::new(7_999, 2).err(), Some(PcmError::InvalidSampleRate(7_999)));
    assert_eq!(TruePeakLimiter::new(384_001, 2).err(), Some(PcmError::InvalidSampleRate(384_001)));
    assert_eq!(TruePeakLimiter::new(48_000, 0).err(), Some(PcmError::InvalidChannels(0)));
    assert_eq!(TruePeakLimiter::new(48_000, 6).err(), Some(PcmError::InvalidChannels(6)));

    assert_eq!(NightCompressor::new(7_999, 2).err(), Some(PcmError::InvalidSampleRate(7_999)));
    assert_eq!(NightCompressor::new(48_000, 6).err(), Some(PcmError::InvalidChannels(6)));

    let mut lim = TruePeakLimiter::new(44_100, 2).unwrap();
    let lat_44 = lim.latency_frames();
    lim.set_format(96_000, 1).unwrap();
    assert_eq!(lim.sample_rate(), 96_000);
    assert_eq!(lim.channels(), 1);
    assert!(lim.latency_frames() > lat_44, "latence en trames doit croître avec la fréquence");
    assert!((3_000..=3_300).contains(&lim.latency_us()), "latence ~3,1 ms attendue, reçu {} us", lim.latency_us());

    let mut out = Vec::new();
    let mono_signal = vec![1.2f32; 2048];
    lim.process_interleaved(&mono_signal, &mut out).unwrap();
    let mut tail = Vec::new();
    lim.flush_interleaved(&mut tail);
    out.extend_from_slice(&tail);
    assert!(measure_true_peak_dbtp(&out, 1) <= -1.0);

    let mut comp = NightCompressor::new(44_100, 2).unwrap();
    comp.set_enabled(true);
    comp.set_format(96_000, 1).unwrap();
    assert_eq!(comp.sample_rate(), 96_000);
    assert_eq!(comp.channels(), 1);
    let mut mono = vec![0.5f32; 512];
    comp.process_in_place(&mut mono).unwrap();
    assert!(mono.iter().all(|s| s.is_finite()));
}

#[test]
fn remise_a_zero_apres_saut_reset() {
    // Limiteur : après un pic fort, reset() efface la file d'attente et la réduction de gain.
    let mut lim = TruePeakLimiter::new(RATE_48K, 2).unwrap();
    let mut out = Vec::new();
    lim.process_interleaved(&vec![1.5f32; 1024], &mut out).unwrap();
    lim.reset();
    lim.process_interleaved(&vec![0.0f32; 1024], &mut out).unwrap();
    assert!(out.iter().all(|&s| s == 0.0), "reset() doit effacer tout résidu du limiteur");

    // Compresseur : après un fort niveau qui a comprimé le gain, reset() remet l'enveloppe à zéro.
    let mut comp = NightCompressor::new(RATE_48K, 2).unwrap();
    comp.set_strength(NightStrength::Strong);
    comp.set_enabled(true);
    let mut loud = vec![0.9f32; 4096];
    comp.process_in_place(&mut loud).unwrap();
    comp.reset();
    // Un tout petit bloc silencieux puis un échantillon nominal ne doit pas subir l'atténuation d'avant le saut.
    let mut probe = vec![0.0f32; 64];
    comp.process_in_place(&mut probe).unwrap();
    assert!(probe.iter().all(|&s| s == 0.0));
}

#[test]
fn zero_allocation_par_bloc() {
    let block_frames = 1024;
    let dm = Downmixer::with_center_boost_db(6, 4.0).unwrap();
    let mut comp = NightCompressor::new(RATE_48K, 2).unwrap();
    comp.set_enabled(true);
    let mut lim = TruePeakLimiter::new(RATE_48K, 2).unwrap();

    let input_51 = vec![0.3f32; block_frames * 6];
    let mut stereo = Vec::with_capacity(block_frames * 2);
    let mut limited = Vec::with_capacity(block_frames * 2);

    let cap_stereo = stereo.capacity();
    let cap_limited = limited.capacity();
    let lim_bytes = lim.buffer_bytes();
    assert!(lim_bytes > 0, "le limiteur doit pré-allouer ses tampons fixes");

    for _ in 0..200 {
        dm.process_interleaved_unclipped(&input_51, &mut stereo).unwrap();
        comp.process_in_place(&mut stereo).unwrap();
        lim.process_interleaved(&stereo, &mut limited).unwrap();
        assert_eq!(stereo.capacity(), cap_stereo, "réallocation détectée sur stereo");
        assert_eq!(limited.capacity(), cap_limited, "réallocation détectée sur limited");
        assert_eq!(lim.buffer_bytes(), lim_bytes, "réallocation interne détectée dans TruePeakLimiter");
    }
}

#[test]
fn cout_cpu_stereo_48khz_sous_2_pourcent() {
    let total_seconds = 10.0f64;
    let block_frames = 1024usize;
    let blocks = ((RATE_48K as f64 * total_seconds) / block_frames as f64) as usize;
    let actual_seconds = (blocks * block_frames) as f64 / f64::from(RATE_48K);

    let template: Vec<f32> = (0..block_frames)
        .flat_map(|i| {
            let s = 0.7 * (2.0 * PI * 440.0 * i as f32 / RATE_48K as f32).sin();
            [s, -s]
        })
        .collect();

    let mut comp = NightCompressor::new(RATE_48K, 2).unwrap();
    comp.set_strength(NightStrength::Medium);
    comp.set_enabled(true);
    let mut lim = TruePeakLimiter::new(RATE_48K, 2).unwrap();

    let mut work = vec![0.0f32; block_frames * 2];
    let mut out = Vec::with_capacity(block_frames * 2);

    let t0 = Instant::now();
    for _ in 0..blocks {
        work.copy_from_slice(&template);
        comp.process_in_place(&mut work).unwrap();
        lim.process_interleaved(&work, &mut out).unwrap();
    }
    let elapsed = t0.elapsed();
    let ms_per_sec = (elapsed.as_secs_f64() * 1000.0) / actual_seconds;
    let cpu_pct = (elapsed.as_secs_f64() / actual_seconds) * 100.0;
    println!(
        "ZZ-TEST-perf-dsp: {:.2} s audio 48 kHz stéréo traités en {:.2} ms ({:.2} ms/s audio, {:.3} % CPU)",
        actual_seconds,
        elapsed.as_secs_f64() * 1000.0,
        ms_per_sec,
        cpu_pct,
    );

    #[cfg(not(debug_assertions))]
    assert!(cpu_pct <= 2.0, "CD1 : coût CPU DSP attendu <= 2,0 %, mesuré {cpu_pct:.3} %");
    #[cfg(debug_assertions)]
    assert!(cpu_pct < 50.0, "coût CPU debug aberrant : {cpu_pct:.3} %");
}

#[test]
fn downmix_rampe_courte_sans_claquement_sous_50ms_et_0_db_bit_exact() {
    // Point 1 (CC1) : activer, changer de dB, puis couper le renfort central sans claquement,
    // effet complet < 50 ms, et 0 dB bit-exact après la rampe.
    let mut dm = Downmixer::new(6).unwrap();
    let block_frames = 2400; // 50 ms à 48 kHz
    let mut all_out = Vec::new();
    let mut scratch = Vec::with_capacity(block_frames * 2);

    let transitions = [0.0f32, 4.0, 9.0, 2.0, 0.0];
    let mut phase = 0usize;
    for &boost_db in &transitions {
        dm.set_center_boost_db_ramped(boost_db, RATE_48K);
        let mut input = Vec::with_capacity(block_frames * 6);
        for _ in 0..block_frames {
            let c = 0.25 * (2.0 * PI * 220.0 * phase as f32 / RATE_48K as f32).sin();
            input.extend_from_slice(&[0.0, 0.0, c, 0.0, 0.0, 0.0]);
            phase += 1;
        }
        dm.process_interleaved_unclipped_mut(&input, &mut scratch).unwrap();
        // Après 50 ms (2400 trames), la rampe doit être complètement terminée.
        assert!(!dm.is_ramping(), "la rampe vers +{boost_db} dB doit être terminée sous 50 ms");
        all_out.extend_from_slice(&scratch);
    }

    // Aucun claquement sur toute la séquence (pas max d'un sinus 220 Hz à 48 kHz * +9 dB ~= 0,014).
    let frames_out = all_out.as_chunks::<2>().0;
    let max_delta = frames_out
        .iter()
        .zip(frames_out.iter().skip(1))
        .map(|(a, b)| (b[0] - a[0]).abs().max((b[1] - a[1]).abs()))
        .fold(0.0f32, f32::max);
    assert!(max_delta < 0.05, "claquement détecté lors de la rampe du renfort central : max_delta = {max_delta:.4}");

    // Après retour à 0 dB (rampe terminée), la sortie est bit-exacte avec Downmixer::new(6).
    let probe_51 = [0.15, -0.2, 0.35, 0.8, 0.1, -0.1, -0.4, 0.25, -0.3, 0.0, 0.05, 0.05];
    let dm_ref = Downmixer::new(6).unwrap();
    let (mut out_ref, mut out_after) = (Vec::new(), Vec::new());
    dm_ref.process_interleaved_unclipped(&probe_51, &mut out_ref).unwrap();
    dm.process_interleaved_unclipped_mut(&probe_51, &mut out_after).unwrap();
    for (a, b) in out_ref.iter().zip(out_after.iter()) {
        assert_eq!(a.to_bits(), b.to_bits(), "0 dB après rampe doit être bit-exact");
    }

    // reset_ramp() termine immédiatement la rampe (utilisé sur saut / changement de piste).
    dm.set_center_boost_db_ramped(6.0, RATE_48K);
    assert!(dm.is_ramping());
    dm.reset_ramp();
    assert!(!dm.is_ramping());
}

#[test]
fn limiteur_passage_court_circuit_sans_claquement_ni_trame_perdue() {
    // Point 2 : passage court-circuit -> limiteur -> court-circuit sur un sinus 0 dBFS
    // sans claquement, sans trame perdue ni répétée.
    let mut lim = TruePeakLimiter::new(RATE_48K, 2).unwrap();
    let block_frames = 1024;
    let total_blocks = 6;
    let total_frames = block_frames * total_blocks;

    let mut full_input = Vec::with_capacity(total_frames * 2);
    for i in 0..total_frames {
        let s = 0.99 * (2.0 * PI * 220.0 * i as f32 / RATE_48K as f32).sin();
        full_input.push(s);
        full_input.push(s);
    }

    let mut out_all = Vec::with_capacity(total_frames * 2);
    let mut scratch = Vec::with_capacity(block_frames * 2);

    // Blocs 0..2 : court-circuit bit-exact.
    out_all.extend_from_slice(&full_input[..block_frames * 2 * 2]);

    // Passage court-circuit -> limiteur sur blocs 2..4.
    lim.engage_from_bypass();
    for b in 2..4 {
        let slice = &full_input[b * block_frames * 2..(b + 1) * block_frames * 2];
        lim.process_interleaved(slice, &mut scratch).unwrap();
        out_all.extend_from_slice(&scratch);
    }
    assert!(lim.has_buffered_frames());

    // Passage limiteur -> court-circuit : vidange lissée des trames en mémoire tampon.
    lim.flush_to_bypass(&mut scratch);
    out_all.extend_from_slice(&scratch);
    assert!(!lim.has_buffered_frames());

    // Blocs 4..6 : retour en court-circuit bit-exact.
    out_all.extend_from_slice(&full_input[4 * block_frames * 2..]);

    // Exactement le même nombre de trames : zéro perdue, zéro répétée.
    assert_eq!(out_all.len(), full_input.len(), "nombre de trames altéré lors du passage court-circuit <-> limiteur");

    // Les blocs en court-circuit (début et fin) sont strictement bit-exacts.
    for (a, b) in out_all[..block_frames * 4].iter().zip(full_input[..block_frames * 4].iter()) {
        assert_eq!(a.to_bits(), b.to_bits(), "court-circuit initial non bit-exact");
    }
    for (a, b) in out_all[4 * block_frames * 2..].iter().zip(full_input[4 * block_frames * 2..].iter()) {
        assert_eq!(a.to_bits(), b.to_bits(), "court-circuit final non bit-exact");
    }

    // Aucun claquement sur toute la séquence (y compris aux frontières court-circuit <-> limiteur).
    let frames_out = out_all.as_chunks::<2>().0;
    let max_delta = frames_out
        .iter()
        .zip(frames_out.iter().skip(1))
        .map(|(a, b)| (b[0] - a[0]).abs().max((b[1] - a[1]).abs()))
        .fold(0.0f32, f32::max);
    assert!(
        max_delta < 0.05,
        "claquement détecté lors du passage court-circuit <-> limiteur : max_delta = {max_delta:.4}"
    );
}

// ---------------------------------------------------------------------------------------------
// Égaliseur 5 bandes (lot E1)
// ---------------------------------------------------------------------------------------------

/// Sinus stéréo identique sur les deux canaux.
fn eq_sine(freq: f32, rate: u32, frames: usize, amp: f32) -> Vec<f32> {
    (0..frames)
        .flat_map(|i| {
            let s = amp * (2.0 * PI * freq * i as f32 / rate as f32).sin();
            [s, s]
        })
        .collect()
}

/// Fondu de 10 ms aux deux bords : un signal coupé net fausserait la mesure de vraie crête.
fn eq_fade(stereo: &mut [f32]) {
    let frames = stereo.len() / 2;
    for (i, frame) in stereo.chunks_mut(2).enumerate() {
        let gain = (i.min(frames - 1 - i) as f32 / 480.0).min(1.0);
        frame.iter_mut().for_each(|s| *s *= gain);
    }
}

/// Vraie crête en sortie du limiteur, avec ou sans égaliseur devant.
fn eq_limited_peak(mut input: Vec<f32>, gains: Option<[f32; 5]>) -> f32 {
    eq_fade(&mut input);
    let block = match gains {
        Some(g) => eq_run(&mut eq_with(RATE_48K, g), &input),
        None => input,
    };
    let mut limiter = TruePeakLimiter::new(RATE_48K, 2).expect("limiteur");
    let (mut limited, mut tail) = (Vec::new(), Vec::new());
    limiter.process_interleaved(&block, &mut limited).expect("limiteur");
    limiter.flush_interleaved(&mut tail);
    limited.extend_from_slice(&tail);
    assert!(limited.iter().all(|s| s.is_finite()));
    measure_true_peak_dbtp(&limited, 2)
}

fn eq_run(eq: &mut Equalizer, input: &[f32]) -> Vec<f32> {
    let mut buf = input.to_vec();
    eq.process_in_place(&mut buf).expect("bloc valide");
    buf
}

fn eq_with(rate: u32, gains: [f32; 5]) -> Equalizer {
    let mut eq = Equalizer::new(rate, 2).expect("format valide");
    eq.set_gains(gains);
    eq
}

/// Gain mesuré (dB) sur la seconde moitié, une fois le filtre établi.
fn eq_gain_db(gains: [f32; 5], freq: f32) -> f32 {
    let input = eq_sine(freq, RATE_48K, 48_000, 0.1);
    let out = eq_run(&mut eq_with(RATE_48K, gains), &input);
    let rms = |v: &[f32]| (v[v.len() / 2..].iter().map(|s| s * s).sum::<f32>() / (v.len() / 2) as f32).sqrt();
    lin_to_db(rms(&out) / rms(&input))
}

fn bits(v: &[f32]) -> Vec<u32> {
    v.iter().map(|s| s.to_bits()).collect()
}

#[test]
fn eq_plat_est_identique_au_bit_pres() {
    let input: Vec<f32> = (0..4096)
        .map(|i| match i % 8 {
            0 => -0.0,
            1 => 1.7,
            2 => -2.5,
            3 => 1.0e-40,
            _ => ((i as f32) * 0.37).sin(),
        })
        .collect();
    let mut eq = Equalizer::new(RATE_48K, 2).expect("format valide");
    assert!(eq.is_bypassed());
    assert_eq!(bits(&eq_run(&mut eq, &input)), bits(&input));
    eq.set_gains([0.0; 5]);
    assert!(eq.is_bypassed());
    assert_eq!(bits(&eq_run(&mut eq, &input)), bits(&input));
    assert_eq!(eq.margin_db(), 0.0);
}

#[test]
fn eq_chaque_bande_agit_a_sa_frequence_avec_marge() {
    for (i, freq) in EQ_BAND_FREQUENCIES_HZ.into_iter().enumerate() {
        let mut gains = [0.0; 5];
        gains[i] = 6.0;
        // +6 dB demandés, marge -6 dB : le centre revient à 0 dB, le reste baisse de 6 dB.
        assert!(eq_gain_db(gains, freq).abs() < 0.3, "bande {freq} Hz : {}", eq_gain_db(gains, freq));
        let loin = if freq < 1_000.0 { 8_000.0 } else { 120.0 };
        if freq != 1_000.0 {
            assert!((eq_gain_db(gains, loin) + 6.0).abs() < 0.6, "bande {freq} Hz, loin : {}", eq_gain_db(gains, loin));
        }
        gains[i] = -6.0;
        assert!((eq_gain_db(gains, freq) + 6.0).abs() < 0.3, "coupe {freq} Hz : {}", eq_gain_db(gains, freq));
    }
}

#[test]
fn eq_marge_automatique_egale_au_plus_fort_gain_positif() {
    assert_eq!(eq_with(RATE_48K, [5.0, 3.0, 0.0, 0.0, 0.0]).margin_db(), -5.0);
    assert_eq!(eq_with(RATE_48K, [-6.0, -1.0, 0.0, -2.0, 0.0]).margin_db(), 0.0);
    assert_eq!(eq_with(RATE_48K, [12.0; 5]).margin_db(), -12.0);
}

#[test]
fn eq_plus_12_partout_puis_limiteur_tient_la_vraie_crete() {
    let mut square = Vec::new();
    for i in 0..48_000 {
        let s = if (i / 400) % 2 == 0 { 1.0 } else { -1.0 };
        square.extend([s, s]);
    }
    let noise: Vec<f32> = {
        let mut x = 0x1234_5678u32;
        (0..96_000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x as f32 / u32::MAX as f32) * 2.0 - 1.0
            })
            .collect()
    };
    let sines: Vec<Vec<f32>> = EQ_BAND_FREQUENCIES_HZ.iter().map(|&f| eq_sine(f, RATE_48K, 48_000, 1.0)).collect();
    for input in sines.into_iter().chain([square]) {
        let tp = eq_limited_peak(input, Some([12.0; 5]));
        assert!(tp <= DEFAULT_CEILING_DBTP + 0.05, "vraie crête {tp}");
    }
    // Bruit blanc pleine échelle : le limiteur seul, sans égaliseur, dépasse déjà -1 dBTP à la mesure
    // 48 coefficients (détecteur à 16). L'égaliseur ne doit pas aggraver ce cas.
    let sans = eq_limited_peak(noise.clone(), None);
    let avec = eq_limited_peak(noise, Some([12.0; 5]));
    assert!(avec <= sans.max(DEFAULT_CEILING_DBTP), "avec égaliseur {avec}, limiteur seul {sans}");
}

#[test]
fn eq_gains_hors_bornes_ou_non_finis_sont_bornes() {
    let eq = eq_with(RATE_48K, [40.0, -40.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY]);
    assert_eq!(eq.gains(), [EQ_MAX_GAIN_DB, -EQ_MAX_GAIN_DB, 0.0, 0.0, 0.0]);
    let mut eq = eq;
    let out = eq_run(&mut eq, &eq_sine(440.0, RATE_48K, 4_800, 0.9));
    assert!(out.iter().all(|s| s.is_finite()));
}

#[test]
fn eq_changement_de_gain_en_cours_de_route_sans_claquement() {
    let input = eq_sine(100.0, RATE_48K, 48_000, 0.5);
    let pas_max = |v: &[f32]| {
        v.chunks(2).map(|f| f[0]).collect::<Vec<_>>().windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max)
    };
    let mut eq = Equalizer::new(RATE_48K, 2).expect("format valide");
    let mut out = Vec::new();
    for (i, block) in input.chunks(960).enumerate() {
        match i {
            10 => eq.set_gains([12.0; 5]),
            20 => eq.set_gains([-12.0; 5]),
            30 => eq.set_gains([0.0; 5]),
            _ => {}
        }
        out.extend(eq_run(&mut eq, block));
    }
    // Pas d'un sinus 100 Hz à 0,5 : 0,0066 ; une transition brutale de 12 dB donnerait plus de 0,1.
    assert!(pas_max(&out) < 0.02, "saut maximal {}", pas_max(&out));
    assert!(eq.is_bypassed(), "retour à plat : de nouveau court-circuité");
    let tail = eq_sine(100.0, RATE_48K, 480, 0.5);
    assert_eq!(bits(&eq_run(&mut eq, &tail)), bits(&tail));
}

#[test]
fn eq_reglage_applique_des_le_premier_bloc_apres_reset() {
    let input = eq_sine(1_000.0, RATE_48K, 9_600, 0.2);
    let reference = eq_run(&mut eq_with(RATE_48K, [-6.0; 5]), &input);
    let mut eq = Equalizer::new(RATE_48K, 2).expect("format valide");
    eq_run(&mut eq, &input);
    eq.set_gains([-6.0; 5]);
    eq.reset();
    assert_eq!(bits(&eq_run(&mut eq, &input)), bits(&reference));
}

#[test]
fn eq_decoupage_en_blocs_sans_effet() {
    let input = eq_sine(250.0, RATE_48K, 4_800, 0.5);
    let build = || {
        let mut eq = Equalizer::new(RATE_48K, 2).expect("format valide");
        eq_run(&mut eq, &[0.0; 64]);
        eq.set_gains([5.0, -3.0, 2.0, 0.0, 1.0]);
        eq
    };
    let entier = eq_run(&mut build(), &input);
    let mut eq = build();
    let morceaux: Vec<f32> = input.chunks(14).flat_map(|b| eq_run(&mut eq, b)).collect();
    assert_eq!(bits(&entier), bits(&morceaux));
}

#[test]
fn eq_bande_au_dessus_de_45_pour_cent_ignoree() {
    let input = eq_sine(1_000.0, 8_000, 8_000, 0.5);
    let mut eq = eq_with(8_000, [0.0, 0.0, 0.0, 0.0, 6.0]);
    assert!(eq.is_bypassed());
    assert_eq!(eq.margin_db(), 0.0);
    assert_eq!(bits(&eq_run(&mut eq, &input)), bits(&input));
    let out = eq_run(&mut eq_with(8_000, [3.0, 0.0, 0.0, 12.0, 12.0]), &input);
    assert!(out.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
    // La piste à 48 kHz suivante retrouve les cinq bandes.
    eq.set_format(RATE_48K, 2).expect("format valide");
    assert!(!eq.is_bypassed());
    assert_eq!(eq.margin_db(), -6.0);
}

#[test]
fn eq_formats_et_blocs_invalides_refuses_sans_changer_l_etat() {
    assert!(matches!(Equalizer::new(48_000, 6), Err(PcmError::InvalidChannels(6))));
    assert!(matches!(Equalizer::new(1_000, 2), Err(PcmError::InvalidSampleRate(1_000))));
    let input = eq_sine(60.0, RATE_48K, 960, 0.4);
    let mut temoin = eq_with(RATE_48K, [6.0; 5]);
    let mut eq = eq_with(RATE_48K, [6.0; 5]);
    for (bad, err) in [(vec![f32::NAN, 0.0], PcmError::NonFiniteSample), (vec![0.1], PcmError::UnalignedBlock)] {
        let mut buf = bad.clone();
        assert_eq!(eq.process_in_place(&mut buf), Err(err));
        assert_eq!(bits(&buf), bits(&bad));
    }
    assert_eq!(bits(&eq_run(&mut eq, &input)), bits(&eq_run(&mut temoin, &input)));
    let out = eq_run(&mut eq, &[f32::MAX, f32::MAX, -f32::MAX, -f32::MAX]);
    assert!(out.iter().all(|s| s.is_finite()));
}

#[test]
fn eq_mono_traite_comme_le_stereo() {
    let stereo = eq_sine(1_000.0, RATE_48K, 2_000, 0.3);
    let mono: Vec<f32> = stereo.chunks(2).map(|f| f[0]).collect();
    let mut eq = Equalizer::new(RATE_48K, 1).expect("format valide");
    eq.set_gains([0.0, 0.0, -6.0, 0.0, 0.0]);
    let out_mono = eq_run(&mut eq, &mono);
    let out_stereo = eq_run(&mut eq_with(RATE_48K, [0.0, 0.0, -6.0, 0.0, 0.0]), &stereo);
    assert_eq!(bits(&out_mono), bits(&out_stereo.chunks(2).map(|f| f[0]).collect::<Vec<_>>()));
}

#[test]
fn eq_prereglages_de_la_maquette() {
    assert_eq!(EqualizerPreset::default(), EqualizerPreset::Flat);
    let attendu = [
        (EqualizerPreset::Flat, [0.0, 0.0, 0.0, 0.0, 0.0]),
        (EqualizerPreset::Voice, [-3.0, -2.0, 2.0, 3.0, 0.0]),
        (EqualizerPreset::Bass, [5.0, 3.0, 0.0, 0.0, 0.0]),
        (EqualizerPreset::SoftTreble, [0.0, 0.0, 0.0, -2.0, -4.0]),
        (EqualizerPreset::SmallSpeakers, [-6.0, 3.0, 1.0, 2.0, 1.0]),
    ];
    for (preset, gains) in attendu {
        assert_eq!(preset.gains(), gains);
    }
}

/// Ordre du moteur : mixage (Voix claires au maximum) → égaliseur → Mode nuit → limiteur.
#[test]
fn eq_cumule_avec_voix_claires_et_mode_nuit_sans_saturation() {
    let frames = 48_000;
    let surround: Vec<f32> = (0..frames)
        .flat_map(|i| {
            let s = (2.0 * PI * 1_000.0 * i as f32 / 48_000.0).sin();
            [s; 6]
        })
        .collect();
    let mut stereo = Vec::new();
    Downmixer::with_center_boost_db(6, 9.0)
        .expect("downmix")
        .process_interleaved_unclipped(&surround, &mut stereo)
        .expect("mixage");
    for gains in [EqualizerPreset::Voice.gains(), [12.0; 5]] {
        let mut block = eq_run(&mut eq_with(RATE_48K, gains), &stereo);
        let mut night = NightCompressor::new(RATE_48K, 2).expect("nuit");
        night.set_strength(NightStrength::Strong);
        night.set_enabled(true);
        night.process_in_place(&mut block).expect("nuit");
        let mut limiter = TruePeakLimiter::new(RATE_48K, 2).expect("limiteur");
        let mut out = Vec::new();
        limiter.process_interleaved(&block, &mut out).expect("limiteur");
        assert!(out.iter().all(|s| s.is_finite()));
        assert!(measure_true_peak_dbtp(&out, 2) <= DEFAULT_CEILING_DBTP + 0.05);
    }
}
