//! Calculs statistiques (mediane, P95, moyenne) et controle des seuils D10 (docs/LOT-D10.md section 5).

#[derive(Debug, Clone, Copy)]
pub struct Summary {
    pub median_ms: f64,
    pub p95_ms: f64,
}

impl Summary {
    pub fn from_samples(samples: &[f64]) -> Self {
        if samples.is_empty() {
            return Self { median_ms: 0.0, p95_ms: 0.0 };
        }
        let mut sorted = samples.to_vec();
        sorted.sort_by(f64::total_cmp);
        let n = sorted.len();
        let median_ms = if n % 2 == 1 { sorted[n / 2] } else { (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0 };
        let p95_idx = ((n as f64 * 0.95).ceil() as usize).saturating_sub(1).min(n - 1);
        let p95_ms = sorted[p95_idx];
        Self { median_ms, p95_ms }
    }
}

/// Seuils valides de la section 5 de `docs/LOT-D10.md`.
pub const MAX_HOT_SPAWN_MEDIAN_DELTA_MS: f64 = 15.0;
pub const MAX_HOT_SPAWN_P95_DELTA_MS: f64 = 30.0;
pub const MAX_COLD_SPAWN_DELTA_MS: f64 = 100.0;
pub const MAX_FIRST_FRAME_MEDIAN_DELTA_MS: f64 = 20.0;
pub const MAX_SEEK_MEDIAN_DELTA_MS: f64 = 5.0;
pub const MAX_CPU_ABS_DELTA_PT: f64 = 1.0;
pub const MAX_CPU_REL_DELTA_RATIO: f64 = 0.05;
pub const MAX_MEM_DELTA_MB: f64 = 10.0;
/// Nombre minimal de tirs apparies (ordre alterne) pour l'evaluation des fuites.
pub const MIN_PAIRED_SEEK_RUNS: usize = 3;
/// Plancher de resolution sur la pente de seconde moitie (150 -> 300 seeks) :
/// evite un faux positif sur un bruit de quantification (<= 0,75 Mo ou <= 1,5 poignee sur 150 seeks)
/// lorsque les tirs `ref` sont strictement identiques (bruit inter-ref nul).
pub const MIN_MEM_NOISE_SLOPE_MB_PER_SEEK: f64 = 0.005;
pub const MIN_HANDLE_NOISE_SLOPE_PER_SEEK: f64 = 0.01;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlaybackStats {
    pub target_frames: usize,
    pub decoded_frames: usize,
    pub skipped_frames: usize,
    pub missed_deadlines: usize,
    pub fps: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeekSamplePoint {
    pub seek: usize,
    pub private_mb: f64,
    pub handles: i64,
}

#[derive(Debug, Clone)]
pub struct PairedSeekRun {
    pub ac_first: bool,
    pub ref_points: Vec<SeekSamplePoint>,
    pub ac_points: Vec<SeekSamplePoint>,
}

#[derive(Debug, Clone)]
pub struct MetricLeakAssessment {
    pub run_slopes: Vec<f64>,
    pub ref_noise_slope: f64,
    pub threshold_slope: f64,
    pub positive_runs: usize,
    pub total_runs: usize,
    pub ok: bool,
}

#[derive(Debug, Clone)]
pub struct SeekLeakAssessment {
    pub mem: MetricLeakAssessment,
    pub handles: MetricLeakAssessment,
    pub ok: bool,
}

fn ols_slope(xs: &[f64], ys: &[f64]) -> f64 {
    let n = xs.len().min(ys.len());
    if n < 2 {
        return 0.0;
    }
    let mean_x = xs[..n].iter().sum::<f64>() / n as f64;
    let mean_y = ys[..n].iter().sum::<f64>() / n as f64;
    let mut num = 0.0;
    let mut den = 0.0;
    for i in 0..n {
        let dx = xs[i] - mean_x;
        num += dx * (ys[i] - mean_y);
        den += dx * dx;
    }
    if den == 0.0 { 0.0 } else { num / den }
}

fn assess_metric(
    runs: &[PairedSeekRun],
    xs_half: &[f64],
    half_start: usize,
    extract: impl Fn(&SeekSamplePoint) -> f64,
    min_noise_slope: f64,
) -> MetricLeakAssessment {
    let mut ref_rel_series: Vec<Vec<f64>> = Vec::with_capacity(runs.len());
    let mut run_slopes: Vec<f64> = Vec::with_capacity(runs.len());

    for run in runs {
        let r0 = extract(&run.ref_points[0]);
        let a0 = extract(&run.ac_points[0]);
        let ref_rel: Vec<f64> = run.ref_points.iter().map(|p| extract(p) - r0).collect();
        let diff_half: Vec<f64> = run.ac_points[half_start..]
            .iter()
            .zip(&ref_rel[half_start..])
            .map(|(ap, &rr)| (extract(ap) - a0) - rr)
            .collect();
        run_slopes.push(ols_slope(xs_half, &diff_half));
        ref_rel_series.push(ref_rel);
    }

    let mut ref_noise_slope = 0.0f64;
    for a in 0..ref_rel_series.len() {
        for b in (a + 1)..ref_rel_series.len() {
            let pair_half: Vec<f64> = ref_rel_series[a][half_start..]
                .iter()
                .zip(&ref_rel_series[b][half_start..])
                .map(|(&va, &vb)| va - vb)
                .collect();
            ref_noise_slope = ref_noise_slope.max(ols_slope(xs_half, &pair_half).abs());
        }
    }

    let threshold_slope = ref_noise_slope.max(min_noise_slope);
    let positive_runs = run_slopes.iter().filter(|&&s| s > threshold_slope).count();
    let total_runs = runs.len();
    // Echec si une majorite stricte des tirs presente une tendance positive au-dela du bruit ref.
    let ok = total_runs >= MIN_PAIRED_SEEK_RUNS && positive_runs * 2 <= total_runs;
    MetricLeakAssessment { run_slopes, ref_noise_slope, threshold_slope, positive_runs, total_runs, ok }
}

pub fn cpu_within_threshold(ref_pct: f64, ac_pct: f64) -> bool {
    let delta = ac_pct - ref_pct;
    delta <= MAX_CPU_ABS_DELTA_PT || (ref_pct > 0.0 && delta / ref_pct <= MAX_CPU_REL_DELTA_RATIO)
}

/// Verifie le critere D2 / `docs/LOT-D10.md:92` en lecture cadencee a 60 i/s :
/// toutes les images attendues sont decodees (0 image sautee) et aucune echeance de presentation
/// a 60 i/s n'est manquee cote AppContainer (ni aucune image sautee ou echeance manquee
/// supplementaire par rapport au temoin).
pub fn playback_within_threshold(ref_play: &PlaybackStats, ac_play: &PlaybackStats) -> bool {
    ref_play.target_frames > 0
        && ac_play.target_frames == ref_play.target_frames
        && ac_play.decoded_frames == ac_play.target_frames
        && ac_play.skipped_frames == 0
        && ac_play.skipped_frames <= ref_play.skipped_frames
        && ac_play.missed_deadlines == 0
        && ac_play.missed_deadlines <= ref_play.missed_deadlines
}

/// Evalue la presence d'une fuite persistante ajoutee par AppContainer sur plusieurs tirs apparies
/// (au moins `MIN_PAIRED_SEEK_RUNS`) releves a intervalles reguliers (ex. tous les 25 seeks de 0 a 300).
/// Echoue si une tendance positive (pente OLS sur la seconde moitie) de la serie `ac - ref`
/// depasse le bruit mesure entre tirs `ref` (borne inferieure au plancher de resolution)
/// sur une majorite stricte des tirs.
pub fn evaluate_paired_seek_leaks(runs: &[PairedSeekRun]) -> SeekLeakAssessment {
    let invalid = || {
        let empty = MetricLeakAssessment {
            run_slopes: Vec::new(),
            ref_noise_slope: 0.0,
            threshold_slope: 0.0,
            positive_runs: 0,
            total_runs: runs.len(),
            ok: false,
        };
        SeekLeakAssessment { mem: empty.clone(), handles: empty, ok: false }
    };

    if runs.len() < MIN_PAIRED_SEEK_RUNS {
        return invalid();
    }
    let point_count = runs[0].ref_points.len();
    if point_count < 4 {
        return invalid();
    }
    let ref_seeks: Vec<usize> = runs[0].ref_points.iter().map(|p| p.seek).collect();
    if ref_seeks.windows(2).any(|w| w[1] <= w[0]) {
        return invalid();
    }
    for run in runs {
        if run.ref_points.len() != point_count || run.ac_points.len() != point_count {
            return invalid();
        }
        if run.ref_points.iter().zip(&ref_seeks).any(|(p, &s)| p.seek != s)
            || run.ac_points.iter().zip(&ref_seeks).any(|(p, &s)| p.seek != s)
        {
            return invalid();
        }
    }

    let half_start = point_count / 2;
    let xs_half: Vec<f64> = ref_seeks[half_start..].iter().map(|&s| s as f64).collect();
    let mem = assess_metric(runs, &xs_half, half_start, |p| p.private_mb, MIN_MEM_NOISE_SLOPE_MB_PER_SEEK);
    let handles = assess_metric(runs, &xs_half, half_start, |p| p.handles as f64, MIN_HANDLE_NOISE_SLOPE_PER_SEEK);
    let ok = mem.ok && handles.ok;
    SeekLeakAssessment { mem, handles, ok }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_series(mem_values: &[f64], handle_values: &[i64]) -> Vec<SeekSamplePoint> {
        assert_eq!(mem_values.len(), handle_values.len());
        mem_values
            .iter()
            .zip(handle_values.iter())
            .enumerate()
            .map(|(i, (&m, &h))| SeekSamplePoint { seek: i * 25, private_mb: m, handles: h })
            .collect()
    }

    #[test]
    fn summary_median_and_p95() {
        let samples: Vec<f64> = (1..=20).map(f64::from).collect();
        let s = Summary::from_samples(&samples);
        assert!((s.median_ms - 10.5).abs() < 1e-9);
        assert!((s.p95_ms - 19.0).abs() < 1e-9);
    }

    #[test]
    fn cpu_threshold_checks_abs_or_rel() {
        assert!(cpu_within_threshold(2.0, 2.9));
        assert!(!cpu_within_threshold(2.0, 3.5));
        assert!(cpu_within_threshold(30.0, 31.4));
        assert!(!cpu_within_threshold(30.0, 32.0));
    }

    #[test]
    fn paired_seek_leak_accepts_isolated_step_and_rejects_persistent_growth() {
        // 13 points : 0, 25, 50, ..., 300 seeks.
        let flat_mem = [100.0; 13];
        let flat_h = [500i64; 13];

        // Cas 1 : palier isole (+12 Mo sur 1 tir sur 3, ou en premiere moitie) -> OK.
        let step_second_half =
            [100.0, 100.0, 100.0, 100.0, 100.0, 100.0, 100.0, 100.0, 100.0, 112.0, 112.0, 112.0, 112.0];
        let step_first_half =
            [100.0, 100.0, 100.0, 108.0, 108.0, 108.0, 108.0, 108.0, 108.0, 108.0, 108.0, 108.0, 108.0];
        let isolated_runs = vec![
            PairedSeekRun {
                ac_first: false,
                ref_points: make_series(&flat_mem, &flat_h),
                ac_points: make_series(&step_first_half, &flat_h),
            },
            PairedSeekRun {
                ac_first: true,
                ref_points: make_series(&flat_mem, &flat_h),
                ac_points: make_series(&step_second_half, &flat_h),
            },
            PairedSeekRun {
                ac_first: false,
                ref_points: make_series(&flat_mem, &flat_h),
                ac_points: make_series(&flat_mem, &flat_h),
            },
        ];
        let res_iso = evaluate_paired_seek_leaks(&isolated_runs);
        assert!(res_iso.ok, "palier isole doit passer: {res_iso:?}");

        // Cas 2 : paliers Media Foundation aleatoires presents aussi dans `ref` -> OK.
        let ref_step_a = [100.0, 100.0, 100.0, 110.0, 110.0, 110.0, 110.0, 110.0, 110.0, 110.0, 110.0, 110.0, 110.0];
        let ref_step_b = [100.0, 100.0, 100.0, 100.0, 100.0, 100.0, 100.0, 100.0, 110.0, 110.0, 110.0, 110.0, 110.0];
        let mf_noise_runs = vec![
            PairedSeekRun {
                ac_first: false,
                ref_points: make_series(&ref_step_a, &flat_h),
                ac_points: make_series(&ref_step_b, &flat_h),
            },
            PairedSeekRun {
                ac_first: true,
                ref_points: make_series(&ref_step_b, &flat_h),
                ac_points: make_series(&ref_step_a, &flat_h),
            },
            PairedSeekRun {
                ac_first: false,
                ref_points: make_series(&ref_step_a, &flat_h),
                ac_points: make_series(&ref_step_b, &flat_h),
            },
        ];
        let res_mf = evaluate_paired_seek_leaks(&mf_noise_runs);
        assert!(res_mf.ok, "paliers symetriques MF dans le bruit ref doivent passer: {res_mf:?}");

        // Cas 3 : croissance memoire persistante ajoutee cote `ac` (+0,05 Mo/seek sur 3 tirs) -> ECHEC.
        let leaking_mem: Vec<f64> = (0..13).map(|i| 100.0 + (i * 25) as f64 * 0.05).collect();
        let mem_leak_runs: Vec<PairedSeekRun> = (0..3)
            .map(|t| PairedSeekRun {
                ac_first: t % 2 == 1,
                ref_points: make_series(&flat_mem, &flat_h),
                ac_points: make_series(&leaking_mem, &flat_h),
            })
            .collect();
        let res_mem_leak = evaluate_paired_seek_leaks(&mem_leak_runs);
        assert!(!res_mem_leak.ok && !res_mem_leak.mem.ok, "fuite memoire persistante doit echouer");

        // Cas 4 : croissance poignees persistante ajoutee cote `ac` (+0,08 poignee/seek) -> ECHEC.
        let leaking_h: Vec<i64> = (0..13).map(|i| 500 + (i as i64) * 2).collect();
        let handle_leak_runs: Vec<PairedSeekRun> = (0..3)
            .map(|t| PairedSeekRun {
                ac_first: t % 2 == 1,
                ref_points: make_series(&flat_mem, &flat_h),
                ac_points: make_series(&flat_mem, &leaking_h),
            })
            .collect();
        let res_h_leak = evaluate_paired_seek_leaks(&handle_leak_runs);
        assert!(!res_h_leak.ok && !res_h_leak.handles.ok, "fuite poignees persistante doit echouer");

        // Cas 5 : derive preexistante identique dans `ref` et `ac` (cas HEVC +1 poignee/seek) -> OK.
        let hevc_h: Vec<i64> = (0..13).map(|i| 500 + (i as i64) * 25).collect();
        let hevc_runs: Vec<PairedSeekRun> = (0..3)
            .map(|t| PairedSeekRun {
                ac_first: t % 2 == 1,
                ref_points: make_series(&flat_mem, &hevc_h),
                ac_points: make_series(&flat_mem, &hevc_h),
            })
            .collect();
        let res_hevc = evaluate_paired_seek_leaks(&hevc_runs);
        assert!(res_hevc.ok, "derive identique ref/ac doit passer: {res_hevc:?}");

        // Cas 6 : moins de 3 tirs -> refus par defaut.
        let too_few = evaluate_paired_seek_leaks(&isolated_runs[..2]);
        assert!(!too_few.ok, "moins de 3 tirs doit echouer");
    }

    #[test]
    fn playback_threshold_rejects_missed_deadlines_and_skipped_frames() {
        let ok = PlaybackStats {
            target_frames: 180,
            decoded_frames: 180,
            skipped_frames: 0,
            missed_deadlines: 0,
            fps: 60.0,
        };
        assert!(playback_within_threshold(&ok, &ok));

        // 58 i/s avec echeances manquees doit etre refuse meme si toutes les images sont decodees.
        let late_ac = PlaybackStats { missed_deadlines: 1, fps: 58.5, ..ok };
        assert!(!playback_within_threshold(&ok, &late_ac));
        // Meme si ref manque aussi une echeance, ac qui manque une echeance ne tient pas 60 i/s.
        assert!(!playback_within_threshold(&late_ac, &late_ac));

        // Image sautee cote ac (EOF premature) doit etre refusee.
        let skipped_ac = PlaybackStats { decoded_frames: 179, skipped_frames: 1, ..ok };
        assert!(!playback_within_threshold(&ok, &skipped_ac));
        assert!(!playback_within_threshold(&skipped_ac, &skipped_ac));
    }
}
