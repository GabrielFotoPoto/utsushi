//! Criteres du spike S1 (cadrage, piste 0) : chaque test est un critere GIVEN/WHEN/THEN.
use utsushi_spike_s1_audio::{chain::*, decode::decode_file, downmix::Params, dsp::*, limiter::*, resample::resample_fft, synth::*};

const RATE: u32 = 48_000;

fn frame51(c: [f32; 6]) -> Vec<f32> {
    c.repeat(4800)
}
fn mean(y: &[[f32; 2]], ch: usize) -> f32 {
    (y.iter().map(|s| s[ch] as f64).sum::<f64>() / y.len() as f64) as f32
}

/// GIVEN un signal continu dans un seul canal WHEN BS.775 neutre THEN les valeurs sont celles de la norme.
#[test]
fn bs775_valeurs_attendues() {
    let k = std::f32::consts::FRAC_1_SQRT_2;
    let cases: [([f32; 6], [f32; 2]); 5] = [
        ([0.5, 0.0, 0.0, 0.0, 0.0, 0.0], [0.5, 0.0]),
        ([0.0, 0.0, 0.5, 0.0, 0.0, 0.0], [0.5 * k, 0.5 * k]),
        ([0.0, 0.0, 0.0, 0.5, 0.0, 0.0], [0.0, 0.0]), // LFE ecarte
        ([0.0, 0.0, 0.0, 0.0, 0.5, 0.0], [0.5 * k, 0.0]),
        ([0.0, 0.0, 0.0, 0.0, 0.0, 0.5], [0.0, 0.5 * k]),
    ];
    for (input, expected) in cases {
        let y = downmix_all(&frame51(input), 6, RATE, Params::neutral()).unwrap();
        assert!(
            (mean(&y, 0) - expected[0]).abs() < 1e-6 && (mean(&y, 1) - expected[1]).abs() < 1e-6,
            "{input:?}"
        );
    }
}

/// GIVEN « voix claires » +6 dB WHEN le centre seul est mixe THEN il gagne exactement 6 dB.
#[test]
fn voix_claires_remonte_le_centre() {
    let neutral = downmix_all(&frame51([0., 0., 0.1, 0., 0., 0.]), 6, RATE, Params::neutral()).unwrap();
    let boosted = downmix_all(&frame51([0., 0., 0.1, 0., 0., 0.]), 6, RATE, Params::voices(6.0)).unwrap();
    assert!((lin_to_db(mean(&boosted, 0) / mean(&neutral, 0)) - 6.0).abs() < 0.01);
}

/// GIVEN une disposition a 3 canaux WHEN downmix THEN erreur explicite (jamais un silence).
#[test]
fn disposition_inconnue_est_une_erreur() {
    assert!(
        downmix_all(&[0.0; 30], 3, RATE, Params::neutral())
            .unwrap_err()
            .contains("3 canaux")
    );
}

/// GIVEN un LFE conserve WHEN il passe par le passe-haut a 120 Hz THEN 30 Hz est attenue de plus de 20 dB.
#[test]
fn lfe_passe_haut() {
    let p = Params {
        lfe_db: Some(0.0),
        ..Params::neutral()
    };
    let tone = |hz: f32| -> Vec<f32> {
        (0..RATE as usize)
            .flat_map(|i| [0., 0., 0., (2.0 * std::f32::consts::PI * hz * i as f32 / RATE as f32).sin(), 0., 0.])
            .collect()
    };
    let level = |hz| {
        rms(&downmix_all(&tone(hz), 6, RATE, p)
            .unwrap()
            .iter()
            .skip(9600)
            .map(|s| s[0])
            .collect::<Vec<_>>())
    };
    assert!(lin_to_db(level(30.0) / level(1000.0)) < -20.0);
}

/// GIVEN 7.1 avec deux bruits decorreles sur BL et SL WHEN downmix THEN meme puissance qu'un Ls 5.1.
#[test]
fn sept_un_conserve_la_puissance_des_surrounds() {
    let mut pink = (Pink::new(1), Pink::new(2));
    let (mut s51, mut s71) = (Vec::new(), Vec::new());
    for _ in 0..RATE {
        let (a, b) = (pink.0.sample(), pink.1.sample());
        s51.extend([0., 0., 0., 0., a, 0.]);
        s71.extend([0., 0., 0., 0., a, 0., b, 0.]);
    }
    let l = |x: &[[f32; 2]]| lin_to_db(rms(&x.iter().map(|s| s[0]).collect::<Vec<_>>()));
    let y51 = downmix_all(&s51, 6, RATE, Params::neutral()).unwrap();
    let y71 = downmix_all(&s71, 8, RATE, Params::neutral()).unwrap();
    assert!((l(&y71) - l(&y51)).abs() < 1.0, "{} vs {}", l(&y71), l(&y51));
}

/// GIVEN le programme de synthese WHEN la chaine tourne a -23, -18 et -16 LUFS THEN sonie a 0,3 LU pres et crete <= -1 dBTP.
#[test]
fn sonie_et_crete_sur_les_trois_cibles() {
    let s = scenario(60.0, RATE);
    let input = interleave51(&s, true, true);
    for target in [-23.0, -18.0, -16.0] {
        let r = render(&input, 6, RATE, Params::voices(3.0), Config::default_for(target)).unwrap();
        let m = measure(&r.out, RATE);
        assert!((m.lufs - target).abs() < 0.3, "cible {target} : mesure {:.2}", m.lufs);
        assert!(m.true_peak_dbtp <= -1.0, "cible {target} : {:.2} dBTP", m.true_peak_dbtp);
    }
}

/// GIVEN une vraie crete entre deux echantillons (sinus fs/4 a 45 degres, amplitude 1,3) WHEN limiteur -1 dBTP THEN <= -1 dBTP selon ebur128.
#[test]
fn limiteur_vraie_crete_inter_echantillons() {
    let x: Vec<[f32; 2]> = (0..RATE as usize * 2)
        .map(|i| {
            let v = 1.3 * (std::f32::consts::FRAC_PI_2 * (i % 4) as f32 + std::f32::consts::FRAC_PI_4).sin();
            [v, v]
        })
        .collect();
    assert!(
        x.iter().all(|s| s[0].abs() < 0.93),
        "la crete d'echantillon doit rester sous le plafond"
    );
    assert!(measure(&x, RATE).true_peak_dbtp > 2.0);
    let y = limit_all(&x, -1.1, 3.0, RATE);
    let tp = measure(&y, RATE).true_peak_dbtp;
    assert!(tp <= -1.0, "tp {tp:.2}");
}

/// GIVEN un signal sous le plafond WHEN limiteur THEN sortie identique ; par blocs de 480 = d'un seul bloc.
#[test]
fn limiteur_transparent_et_par_blocs() {
    let mut pink = Pink::new(3);
    let x: Vec<[f32; 2]> = (0..RATE as usize).map(|_| [pink.sample() * 0.3, pink.sample() * 0.3]).collect();
    let y = limit_all(&x, -1.0, 3.0, RATE);
    assert!(x.iter().zip(&y).all(|(a, b)| (a[0] - b[0]).abs() < 1e-6));
    let loud: Vec<[f32; 2]> = x.iter().map(|s| [s[0] * 8.0, s[1] * 8.0]).collect();
    let mut lim = Limiter::new(-1.0, 3.0, RATE);
    let mut chunked = Vec::new();
    loud.chunks(480).for_each(|c| lim.process(c, &mut chunked));
    lim.process(&vec![[0.0; 2]; lim.latency()], &mut chunked);
    assert_eq!(chunked, limit_all(&loud, -1.0, 3.0, RATE));
}

/// GIVEN un sinus 1 kHz a 44,1 kHz WHEN rubato le passe a 48 kHz THEN rapport signal/residu > 90 dB.
#[test]
fn reechantillonnage_44k1_vers_48k() {
    let x: Vec<[f32; 2]> = (0..44_100)
        .map(|i| {
            let v = (0.5 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 44_100.0).sin()) as f32;
            [v, v]
        })
        .collect();
    let y = resample_fft(&x, 44_100, 48_000).unwrap();
    assert!((y.len() as i64 - 48_000).abs() <= 2);
    let snr = sinus_snr_db(&y[4800..4800 + 38_400], 1000.0, 48_000.0);
    assert!(snr > 90.0, "snr {snr:.1}");
}

/// Rapport signal/residu apres ajustement par moindres carres d'un sinus de frequence connue.
fn sinus_snr_db(y: &[[f32; 2]], hz: f64, rate: f64) -> f64 {
    let (mut sc, mut ss, mut e) = (0.0, 0.0, 0.0);
    for (i, s) in y.iter().enumerate() {
        let w = 2.0 * std::f64::consts::PI * hz * i as f64 / rate;
        sc += s[0] as f64 * w.cos();
        ss += s[0] as f64 * w.sin();
        e += (s[0] as f64).powi(2);
    }
    let n = y.len() as f64;
    let (a, b) = (2.0 * sc / n, 2.0 * ss / n);
    let signal = (a * a + b * b) / 2.0;
    10.0 * (signal / (e / n - signal)).log10()
}

/// GIVEN le WAV 5.1 de synthese ecrit sur disque WHEN Symphonia le relit THEN 6 canaux, 48 kHz, echantillons identiques.
#[test]
fn wav_51_aller_retour_symphonia() {
    let s = scenario(2.0, RATE);
    let data = interleave51(&s, true, true);
    let path = std::env::temp_dir().join("utsushi-s1-test-51.wav");
    write_wav(&path, 6, RATE, &data).unwrap();
    let d = decode_file(&path).unwrap();
    std::fs::remove_file(&path).ok();
    assert_eq!((d.channels, d.rate), (6, RATE));
    assert_eq!(d.samples, data);
}

/// GIVEN un fichier qui n'est pas de l'audio WHEN decodage THEN erreur ; un WAV tronque ne donne pas du silence.
#[test]
fn fichiers_invalides_donnent_une_erreur() {
    let dir = std::env::temp_dir();
    let garbage = dir.join("utsushi-s1-garbage.bin");
    std::fs::write(&garbage, [0xABu8; 4096]).unwrap();
    assert!(decode_file(&garbage).is_err());
    let wav = dir.join("utsushi-s1-trunc.wav");
    write_wav(&wav, 6, RATE, &vec![0.25; 6 * 4800]).unwrap();
    let bytes = std::fs::read(&wav).unwrap();
    std::fs::write(&wav, &bytes[..bytes.len() / 2]).unwrap();
    if let Ok(d) = decode_file(&wav) {
        assert!(
            d.samples.iter().any(|v| *v != 0.0),
            "un decodage partiel ne doit pas etre du silence"
        );
    }
    std::fs::remove_file(&garbage).ok();
    std::fs::remove_file(&wav).ok();
}
