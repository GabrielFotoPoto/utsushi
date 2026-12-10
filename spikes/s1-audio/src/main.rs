//! Commandes du spike S1 : gen, render, report, bench, codecs, play.
use std::{
    path::{Path, PathBuf},
    time::Instant,
};
use utsushi_spike_s1_audio::{
    ac3::decode_ac3_file,
    chain::*,
    decode::{Decoded, decode_file},
    downmix::{Params, compressor_gains},
    limiter::Limiter,
    resample::resample_fft,
    synth::*,
};

const RATE: u32 = 48_000;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| args.get(i).map(String::as_str);
    let result = match arg(0) {
        Some("gen") => generate(Path::new(arg(1).unwrap_or("out")), arg(2).and_then(|s| s.parse().ok()).unwrap_or(30.0)),
        Some("render") => render_cmd(&args[1..]),
        Some("report") => Ok(report()),
        Some("bench") => Ok(bench(arg(1).map(PathBuf::from))),
        Some("codecs") => codecs(Path::new(arg(1).unwrap_or("out"))),
        Some("play") => utsushi_spike_s1_audio::play::probe(
            arg(1).and_then(|s| s.parse().ok()).unwrap_or(48_000),
            arg(2).and_then(|s| s.parse().ok()),
            4,
            args.iter().any(|a| a == "--audible"),
        ),
        _ => Err("usage : gen <dossier> [secondes] | render <entree> <sortie.wav> [--target LUFS] [--voices dB] [--compress] | report | bench [fichier.ac3] | codecs <dossier> | play [Hz] [tampon] [--audible]".into()),
    };
    match result {
        Ok(text) => println!("{text}"),
        Err(e) => {
            eprintln!("erreur : {e}");
            std::process::exit(1);
        }
    }
}

fn generate(dir: &Path, seconds: f32) -> Result<String, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let s = scenario(seconds, RATE);
    let path = dir.join("programme-51.wav");
    write_wav(&path, 6, RATE, &interleave51(&s, true, true)).map_err(|e| e.to_string())?;
    Ok(format!("ecrit {} ({seconds} s, 5.1, 48 kHz, flottant 32 bits)", path.display()))
}

fn load(path: &Path) -> Result<Decoded, String> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("ac3" | "eac3") => decode_ac3_file(path),
        _ => decode_file(path),
    }
}

fn render_cmd(args: &[String]) -> Result<String, String> {
    let flag = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .and_then(|v| v.parse::<f32>().ok())
    };
    let (input, output) = (args.first().ok_or("entree manquante")?, args.get(1).ok_or("sortie manquante")?);
    let d = load(Path::new(input))?;
    let mut cfg = Config::default_for(flag("--target").unwrap_or(-18.0) as f64);
    if args.iter().any(|a| a == "--compress") {
        cfg.compression = Some((6.0, 2.0));
    }
    let r = render(&d.samples, d.channels, d.rate, Params::voices(flag("--voices").unwrap_or(0.0)), cfg)?;
    write_wav(Path::new(output), 2, d.rate, r.out.as_flattened()).map_err(|e| e.to_string())?;
    let m = measure(&r.out, d.rate);
    Ok(format!(
        "{} -> {output} : {:.1} LUFS (avant gain {:.1}, gain {:+.1} dB), {:.2} dBTP, LRA {:.1} LU",
        d.codec, m.lufs, r.before.lufs, r.gain_db, m.true_peak_dbtp, m.lra
    ))
}

fn slice(x: &[[f32; 2]], from_s: f32, to_s: f32) -> &[[f32; 2]] {
    &x[(from_s * RATE as f32) as usize..(to_s * RATE as f32) as usize]
}

fn apply_gains(mut x: Vec<[f32; 2]>, gains: &Option<Vec<f32>>) -> Vec<[f32; 2]> {
    if let Some(g) = gains {
        x.iter_mut().zip(g).for_each(|(s, g)| s.iter_mut().for_each(|v| *v *= g));
    }
    x
}

/// Mesures sur le programme de synthese : rapport voix/effets, sonie par scene, estimation precoce, limiteur.
fn report() -> String {
    let s = scenario(60.0, RATE);
    let (all, voice_only, rest_only) = (
        interleave51(&s, true, true),
        interleave51(&s, true, false),
        interleave51(&s, false, true),
    );
    let mut out = String::from("== Rapport voix/effets pendant l'action (20 a 40 s), sonie integree EBU R128 des pistes separees ==\n");
    out += "reglage                         voix (LUFS)  effets (LUFS)  voix - effets (dB)\n";
    let ve = |label: &str, p: Params, comp: Option<(f32, f32)>| {
        let mix = downmix_all(&all, 6, RATE, p).unwrap();
        let (v, r) = (
            downmix_all(&voice_only, 6, RATE, p).unwrap(),
            downmix_all(&rest_only, 6, RATE, p).unwrap(),
        );
        let gains = comp.map(|(thr, ratio)| compressor_gains(&mix, RATE, measure(&mix, RATE).lufs as f32 + thr, ratio));
        let (lv, lr) = (
            measure(slice(&apply_gains(v, &gains), 20.0, 40.0), RATE).lufs,
            measure(slice(&apply_gains(r, &gains), 20.0, 40.0), RATE).lufs,
        );
        format!("{label:<32}{lv:>10.1}{lr:>15.1}{:>20.1}\n", lv - lr)
    };
    let lfe = Params {
        lfe_db: Some(-10.0),
        ..Params::neutral()
    };
    let lfe_brut = Params {
        lfe_db: Some(-10.0),
        lfe_highpass_hz: 10.0,
        ..Params::neutral()
    };
    for (label, p, c) in [
        ("BS.775 neutre", Params::neutral(), None),
        ("voix claires +3 dB", Params::voices(3.0), None),
        ("voix claires +6 dB", Params::voices(6.0), None),
        ("neutre + LFE -10 dB (HP 120 Hz)", lfe, None),
        ("neutre + LFE -10 dB (HP 10 Hz)", lfe_brut, None),
        ("+3 dB et compression 2:1 (+6)", Params::voices(3.0), Some((6.0, 2.0))),
        ("+3 dB et compression 3:1 (+3)", Params::voices(3.0), Some((3.0, 3.0))),
    ] {
        out += &ve(label, p, c);
    }

    out += "\n== Sonie par scene apres chaine complete (cible -18 LUFS integree) ==\nreglage                         dialogue 1  action  dialogue 2  ecart max  LRA   crete (dBTP)\n";
    let chains = [
        ("BS.775 neutre", Params::neutral(), None),
        ("voix claires +3 dB", Params::voices(3.0), None),
        ("+3 dB et compression 2:1 (+6)", Params::voices(3.0), Some((6.0, 2.0))),
        ("+3 dB et compression 3:1 (+3)", Params::voices(3.0), Some((3.0, 3.0))),
    ];
    for (label, p, comp) in chains {
        let mut cfg = Config::default_for(-18.0);
        cfg.compression = comp;
        let r = render(&all, 6, RATE, p, cfg).unwrap();
        let sc: Vec<f64> = [(0.0, 20.0), (22.0, 38.0), (42.0, 60.0)]
            .iter()
            .map(|(a, b)| measure(slice(&r.out, *a, *b), RATE).lufs)
            .collect();
        let m = measure(&r.out, RATE);
        let spread = sc.iter().cloned().fold(f64::MIN, f64::max) - sc.iter().cloned().fold(f64::MAX, f64::min);
        out += &format!(
            "{label:<32}{:>8.1}{:>8.1}{:>11.1}{spread:>10.1}{:>6.1}{:>10.2}\n",
            sc[0], sc[1], sc[2], m.lra, m.true_peak_dbtp
        );
    }

    out += "\n== Estimation precoce du gain (mesure sur les N premieres secondes, appliquee a tout le fichier) ==\nN (s)   sonie estimee   ecart de la sonie finale a la cible (LU)\n";
    let y = downmix_all(&all, 6, RATE, Params::neutral()).unwrap();
    let full = measure(&y, RATE).lufs;
    for n in [3.0, 10.0, 30.0, 60.0] {
        let est = measure(slice(&y, 0.0, n), RATE).lufs;
        out += &format!("{n:>5.0}{est:>14.1}{:>22.1}\n", full - est);
    }
    out += &format!("(sonie integree complete : {full:.1} LUFS ; ecart = sonie finale - cible)\n");

    out += "\n== Cibles de sonie (voix +3 dB) ==\ncible   mesuree   crete (dBTP)   gain applique (dB)\n";
    for t in [-23.0, -18.0, -16.0] {
        let r = render(&all, 6, RATE, Params::voices(3.0), Config::default_for(t)).unwrap();
        let m = measure(&r.out, RATE);
        out += &format!("{t:>5.0}{:>10.2}{:>14.2}{:>14.1}\n", m.lufs, m.true_peak_dbtp, r.gain_db);
    }

    let lim = Limiter::new(-1.1, 3.0, RATE);
    out += &format!(
        "\n== Latence ==\nlimiteur : {} echantillons = {:.2} ms (anticipation 3 ms)\n",
        lim.latency(),
        lim.latency() as f64 / RATE as f64 * 1e3
    );
    out
}

fn median_ms(mut f: impl FnMut(), reps: usize) -> f64 {
    let mut t: Vec<f64> = (0..reps)
        .map(|_| {
            let s = Instant::now();
            f();
            s.elapsed().as_secs_f64() * 1e3
        })
        .collect();
    t.sort_by(|a, b| a.total_cmp(b));
    t[t.len() / 2]
}

/// Cout CPU de chaque etage sur 60 s de programme 5.1 (un seul coeur, binaire release).
fn bench(ac3: Option<PathBuf>) -> String {
    let s = scenario(60.0, RATE);
    let all = interleave51(&s, true, true);
    let line = |name: &str, ms: f64| {
        format!(
            "{name:<46}{ms:>9.1} ms pour 60 s  -> {:>6.2} % d'un coeur, {:>6.0}x temps reel\n",
            ms / 600.0,
            60_000.0 / ms
        )
    };
    let mut out = String::from("== CPU, 60 s de 5.1 a 48 kHz, mediane de 5 passes ==\n");
    let y = downmix_all(&all, 6, RATE, Params::voices(3.0)).unwrap();
    out += &line(
        "downmix 5.1 -> stereo (+3 dB)",
        median_ms(
            || {
                downmix_all(&all, 6, RATE, Params::voices(3.0)).unwrap();
            },
            5,
        ),
    );
    out += &line(
        "compresseur (trajectoire de gain)",
        median_ms(
            || {
                compressor_gains(&y, RATE, -20.0, 2.0);
            },
            5,
        ),
    );
    out += &line(
        "mesure ebur128 (I + LRA + vraie crete)",
        median_ms(
            || {
                measure(&y, RATE);
            },
            5,
        ),
    );
    out += &line(
        "limiteur vraie crete x4 (blocs de 480)",
        median_ms(
            || {
                let (mut l, mut o) = (Limiter::new(-1.1, 3.0, RATE), Vec::with_capacity(y.len()));
                y.chunks(480).for_each(|c| {
                    l.process(c, &mut o);
                    o.clear();
                });
            },
            5,
        ),
    );
    out += &line(
        "chaine complete (mesure comprise)",
        median_ms(
            || {
                render(&all, 6, RATE, Params::voices(3.0), Config::default_for(-18.0)).unwrap();
            },
            3,
        ),
    );
    for from in [44_100u32, 96_000] {
        let x: Vec<[f32; 2]> = (0..from as usize * 60)
            .map(|i| {
                let v = (0.3 * (i as f64 * 0.05).sin()) as f32;
                [v, v]
            })
            .collect();
        out += &line(
            &format!("reechantillonnage {from} -> 48000 (rubato Fft)"),
            median_ms(
                || {
                    resample_fft(&x, from, RATE).unwrap();
                },
                3,
            ),
        );
    }
    let wav = std::env::temp_dir().join("utsushi-s1-bench.wav");
    write_wav(&wav, 6, RATE, &all).unwrap();
    out += &line(
        "decodage WAV 5.1 flottant (Symphonia)",
        median_ms(
            || {
                decode_file(&wav).unwrap();
            },
            3,
        ),
    );
    std::fs::remove_file(&wav).ok();
    if let Some(p) = ac3 {
        let d = decode_ac3_file(&p).unwrap();
        let secs = d.samples.len() as f64 / 6.0 / RATE as f64;
        let ms = median_ms(
            || {
                decode_ac3_file(&p).unwrap();
            },
            3,
        );
        out += &format!(
            "decodage {} ({secs:.1} s de 5.1) : {ms:.1} ms -> {:.0}x temps reel\n",
            p.display(),
            secs * 1e3 / ms
        );
    }
    out
}

/// Pour chaque fichier du dossier : decodage Utsushi contre la reference `dossier/ref/<nom>.wav`
/// produite par ffmpeg (decodage de reference, hors dependances du projet).
fn codecs(dir: &Path) -> Result<String, String> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    files.sort();
    let mut out = format!(
        "{:<20}{:<30}{:>4}{:>7}  {:>6}  SNR par canal (dB) FL FR FC LFE BL BR\n",
        "fichier", "decodeur", "ch", "Hz", "retard"
    );
    for f in files {
        let name = f.file_name().unwrap().to_string_lossy().to_string();
        let reference = dir.join("ref").join(format!("{name}.wav"));
        let started = Instant::now();
        let d = match load(&f) {
            Ok(d) => d,
            Err(e) => {
                out += &format!("{name:<20}ECHEC : {e}\n");
                continue;
            }
        };
        let ms = started.elapsed().as_secs_f64() * 1e3;
        let detail = match decode_file(&reference) {
            Ok(r) if r.channels == d.channels => compare(&d, &r),
            Ok(r) => format!("reference a {} canaux", r.channels),
            Err(e) => format!("reference absente : {e}"),
        };
        out += &format!(
            "{name:<20}{:<30}{:>4}{:>7}  {detail}  [{ms:.0} ms]\n",
            d.codec.chars().take(28).collect::<String>(),
            d.channels,
            d.rate
        );
    }
    Ok(out)
}

/// Aligne par correlation du canal central (+-2400 echantillons), puis SNR par canal sur la partie centrale.
fn compare(d: &Decoded, r: &Decoded) -> String {
    let ch = d.channels;
    let get = |x: &Decoded, c: usize, i: i64| {
        if i < 0 || (i as usize) >= x.samples.len() / ch {
            0.0
        } else {
            x.samples[i as usize * ch + c] as f64
        }
    };
    let n = (r.samples.len() / ch) as i64;
    let c = 2.min(ch - 1);
    let (mut best, mut best_lag) = (f64::MIN, 0i64);
    for lag in -2400i64..=2400 {
        let (dot, e): (f64, f64) = (0..4096).fold((0.0, 1e-9), |(s, e), i| {
            let a = get(d, c, n / 2 + i + lag);
            (s + a * get(r, c, n / 2 + i), e + a * a)
        });
        let corr = dot / e.sqrt();
        if corr > best {
            (best, best_lag) = (corr, lag);
        }
    }
    let snrs: Vec<String> = (0..ch)
        .map(|c| {
            let (mut sig, mut err) = (0.0, 0.0);
            for i in 4800..(n - 4800 - best_lag.abs()) {
                let (a, b) = (get(d, c, i + best_lag), get(r, c, i));
                sig += b * b;
                err += (a - b).powi(2);
            }
            if sig < 1e-9 {
                "silence".into()
            } else {
                format!("{:.0}", 10.0 * (sig / err.max(1e-30)).log10())
            }
        })
        .collect();
    format!("{best_lag:>6}  {}", snrs.join(" "))
}
