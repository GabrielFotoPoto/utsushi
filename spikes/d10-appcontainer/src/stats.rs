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
/// Borne absolue de bruit admissible sur `ref` (pente OLS sur 150..=300 seeks) :
/// au-dela de 0,02 Mo/seek (3,0 Mo sur 150 seeks, 4x le plancher) ou 0,02 poignee/seek
/// (3,0 poignees sur 150 seeks, 2x le plancher), la variance de `ref` masque une eventuelle
/// fuite ajoutee et le controle est classe `Non concluant` (jamais `OK`).
pub const MAX_REF_MEM_NOISE_SLOPE_MB_PER_SEEK: f64 = 0.02;
pub const MAX_REF_HANDLE_NOISE_SLOPE_PER_SEEK: f64 = 0.02;
/// Fenetre explicite de controle des fuites a 30 seeks (`docs/LOT-D10.md:95`).
pub const SEEK_30_TARGET: usize = 30;
/// Planchers de resolution et bornes absolues de bruit `ref` sur le cumul 0 -> 30 seeks.
pub const MIN_SEEK30_MEM_NOISE_MB: f64 = 1.0;
pub const MIN_SEEK30_HANDLE_NOISE: f64 = 2.0;
pub const MAX_REF_SEEK30_MEM_NOISE_MB: f64 = 3.0;
pub const MAX_REF_SEEK30_HANDLE_NOISE: f64 = 4.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeakStatus {
    Ok,
    Inconclusive,
    Fail,
}

impl LeakStatus {
    pub fn combine(self, other: Self) -> Self {
        match (self, other) {
            (Self::Fail, _) | (_, Self::Fail) => Self::Fail,
            (Self::Inconclusive, _) | (_, Self::Inconclusive) => Self::Inconclusive,
            (Self::Ok, Self::Ok) => Self::Ok,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::Inconclusive => "NON CONCLUANT",
            Self::Fail => "ECHEC",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoVerdict {
    Ok,
    /// Controle obligatoire (30 seeks) OK, mais controle supplementaire (300 seeks) non concluant.
    Extra300Inconclusive,
    /// Controle obligatoire (30 seeks) non concluant : interdit tout verdict GO / GO LIMITE.
    Required30Inconclusive,
    /// Echec d'un seuil ou d'un controle de fuites (30 ou 300 seeks).
    Fail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BenchVerdictKind {
    Go,
    GoLimited,
    Inconclusive,
    NoGo,
}

impl BenchVerdictKind {
    /// Code de sortie du banc `--bench` : 0 uniquement pour GO ou GO limite ;
    /// non nul pour NON CONCLUANT (controle obligatoire 30 seeks) ou NO-GO.
    pub fn exit_code(self) -> u8 {
        match self {
            Self::Go | Self::GoLimited => 0,
            Self::NoGo => 1,
            Self::Inconclusive => 2,
        }
    }
}

pub fn classify_video_verdict(thresholds_ok: bool, leak_30: LeakStatus, leak_300: LeakStatus) -> VideoVerdict {
    if !thresholds_ok || leak_30 == LeakStatus::Fail || leak_300 == LeakStatus::Fail {
        VideoVerdict::Fail
    } else if leak_30 == LeakStatus::Inconclusive {
        VideoVerdict::Required30Inconclusive
    } else if leak_300 == LeakStatus::Inconclusive {
        VideoVerdict::Extra300Inconclusive
    } else {
        VideoVerdict::Ok
    }
}

pub fn compute_bench_verdict(base_ok: bool, videos: &[(&str, VideoVerdict)]) -> (BenchVerdictKind, String) {
    let mut ok = Vec::new();
    let mut extra_300_inc = Vec::new();
    let mut req_30_inc = Vec::new();
    let mut failed = Vec::new();
    for &(name, verdict) in videos {
        match verdict {
            VideoVerdict::Ok => ok.push(name),
            VideoVerdict::Extra300Inconclusive => extra_300_inc.push(name),
            VideoVerdict::Required30Inconclusive => req_30_inc.push(name),
            VideoVerdict::Fail => failed.push(name),
        }
    }
    if !base_ok || videos.is_empty() || !failed.is_empty() {
        (BenchVerdictKind::NoGo, format!("NO-GO (echec: base_ok={base_ok}, videos={failed:?})"))
    } else if !req_30_inc.is_empty() {
        (
            BenchVerdictKind::Inconclusive,
            format!("NON CONCLUANT (30 seeks obligatoire non concluant: {})", req_30_inc.join(", ")),
        )
    } else if !extra_300_inc.is_empty() {
        (
            BenchVerdictKind::GoLimited,
            format!(
                "GO LIMITE (OK: {} ; 300 seeks supplementaire NON CONCLUANT: {})",
                ok.join(", "),
                extra_300_inc.join(", ")
            ),
        )
    } else {
        (BenchVerdictKind::Go, "GO".to_string())
    }
}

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
    pub ref_at_30: SeekSamplePoint,
    pub ac_at_30: SeekSamplePoint,
    pub ref_points: Vec<SeekSamplePoint>,
    pub ac_points: Vec<SeekSamplePoint>,
}

#[derive(Debug, Clone)]
pub struct MetricLeakAssessment {
    /// Pentes OLS (300 seeks) ou deltas `ac - ref` (30 seeks) pour chaque tir apparie.
    pub run_values: Vec<f64>,
    pub ref_noise: f64,
    pub max_ref_noise: f64,
    pub threshold: f64,
    pub positive_runs: usize,
    pub total_runs: usize,
    pub status: LeakStatus,
}

#[derive(Debug, Clone)]
pub struct SeekLeakAssessment {
    pub mem: MetricLeakAssessment,
    pub handles: MetricLeakAssessment,
    pub status: LeakStatus,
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

fn assess_values(
    ref_noise: f64,
    ac_minus_ref_values: Vec<f64>,
    min_noise: f64,
    max_ref_noise: f64,
) -> MetricLeakAssessment {
    let threshold = ref_noise.max(min_noise);
    let positive_runs = ac_minus_ref_values.iter().filter(|&&v| v > threshold).count();
    let total_runs = ac_minus_ref_values.len();
    // Echec si trop peu de tirs ou majorite stricte > seuil ; sinon non concluant si le bruit ref depasse la borne.
    let status = if total_runs < MIN_PAIRED_SEEK_RUNS || positive_runs * 2 > total_runs {
        LeakStatus::Fail
    } else if ref_noise > max_ref_noise {
        LeakStatus::Inconclusive
    } else {
        LeakStatus::Ok
    };
    MetricLeakAssessment {
        run_values: ac_minus_ref_values,
        ref_noise,
        max_ref_noise,
        threshold,
        positive_runs,
        total_runs,
        status,
    }
}

fn assess_metric(
    runs: &[PairedSeekRun],
    xs_half: &[f64],
    half_start: usize,
    extract: impl Fn(&SeekSamplePoint) -> f64,
    min_noise_slope: f64,
    max_ref_noise_slope: f64,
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

    assess_values(ref_noise_slope, run_slopes, min_noise_slope, max_ref_noise_slope)
}

fn invalid_leak_assessment(total_runs: usize, max_mem_noise: f64, max_handle_noise: f64) -> SeekLeakAssessment {
    let mem = MetricLeakAssessment {
        run_values: Vec::new(),
        ref_noise: 0.0,
        max_ref_noise: max_mem_noise,
        threshold: 0.0,
        positive_runs: 0,
        total_runs,
        status: LeakStatus::Fail,
    };
    let handles = MetricLeakAssessment { max_ref_noise: max_handle_noise, ..mem.clone() };
    SeekLeakAssessment { mem, handles, status: LeakStatus::Fail }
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

/// Controle explicite des fuites (memoire et poignees, `ac - ref`) sur les 30 premiers seeks
/// (`docs/LOT-D10.md:95`), evalue sur au moins `MIN_PAIRED_SEEK_RUNS` tirs apparies alternes.
pub fn evaluate_paired_seek_30_leaks(runs: &[PairedSeekRun]) -> SeekLeakAssessment {
    if runs.len() < MIN_PAIRED_SEEK_RUNS {
        return invalid_leak_assessment(runs.len(), MAX_REF_SEEK30_MEM_NOISE_MB, MAX_REF_SEEK30_HANDLE_NOISE);
    }
    for run in runs {
        let valid = run.ref_points.first().is_some_and(|p| p.seek == 0)
            && run.ac_points.first().is_some_and(|p| p.seek == 0)
            && run.ref_at_30.seek == SEEK_30_TARGET
            && run.ac_at_30.seek == SEEK_30_TARGET;
        if !valid {
            return invalid_leak_assessment(runs.len(), MAX_REF_SEEK30_MEM_NOISE_MB, MAX_REF_SEEK30_HANDLE_NOISE);
        }
    }

    let assess_delta = |extract: fn(&SeekSamplePoint) -> f64, min_noise: f64, max_ref_noise: f64| {
        let mut ref_deltas = Vec::with_capacity(runs.len());
        let mut diff_deltas = Vec::with_capacity(runs.len());
        for run in runs {
            let rd = extract(&run.ref_at_30) - extract(&run.ref_points[0]);
            let ad = extract(&run.ac_at_30) - extract(&run.ac_points[0]);
            ref_deltas.push(rd);
            diff_deltas.push(ad - rd);
        }
        let mut ref_noise = 0.0f64;
        for a in 0..ref_deltas.len() {
            for b in (a + 1)..ref_deltas.len() {
                ref_noise = ref_noise.max((ref_deltas[a] - ref_deltas[b]).abs());
            }
        }
        assess_values(ref_noise, diff_deltas, min_noise, max_ref_noise)
    };

    let mem = assess_delta(|p| p.private_mb, MIN_SEEK30_MEM_NOISE_MB, MAX_REF_SEEK30_MEM_NOISE_MB);
    let handles = assess_delta(|p| p.handles as f64, MIN_SEEK30_HANDLE_NOISE, MAX_REF_SEEK30_HANDLE_NOISE);
    let status = mem.status.combine(handles.status);
    SeekLeakAssessment { mem, handles, status }
}

/// Evalue la presence d'une fuite persistante ajoutee par AppContainer sur plusieurs tirs apparies
/// (au moins `MIN_PAIRED_SEEK_RUNS`) releves a intervalles reguliers (ex. tous les 25 seeks de 0 a 300).
/// Echoue si une tendance positive (pente OLS sur la seconde moitie) de la serie `ac - ref`
/// depasse le bruit mesure entre tirs `ref` (borne inferieure au plancher de resolution)
/// sur une majorite stricte des tirs ; passe en `Inconclusive` si le bruit `ref` depasse la borne admissible.
pub fn evaluate_paired_seek_leaks(runs: &[PairedSeekRun]) -> SeekLeakAssessment {
    let invalid = || {
        invalid_leak_assessment(runs.len(), MAX_REF_MEM_NOISE_SLOPE_MB_PER_SEEK, MAX_REF_HANDLE_NOISE_SLOPE_PER_SEEK)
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
    let mem = assess_metric(
        runs,
        &xs_half,
        half_start,
        |p| p.private_mb,
        MIN_MEM_NOISE_SLOPE_MB_PER_SEEK,
        MAX_REF_MEM_NOISE_SLOPE_MB_PER_SEEK,
    );
    let handles = assess_metric(
        runs,
        &xs_half,
        half_start,
        |p| p.handles as f64,
        MIN_HANDLE_NOISE_SLOPE_PER_SEEK,
        MAX_REF_HANDLE_NOISE_SLOPE_PER_SEEK,
    );
    let status = mem.status.combine(handles.status);
    SeekLeakAssessment { mem, handles, status }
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

    fn make_run(ac_first: bool, ref_mem: &[f64], ref_h: &[i64], ac_mem: &[f64], ac_h: &[i64]) -> PairedSeekRun {
        let ref_points = make_series(ref_mem, ref_h);
        let ac_points = make_series(ac_mem, ac_h);
        let ref_at_30 = SeekSamplePoint {
            seek: SEEK_30_TARGET,
            private_mb: ref_points[1].private_mb,
            handles: ref_points[1].handles,
        };
        let ac_at_30 = SeekSamplePoint {
            seek: SEEK_30_TARGET,
            private_mb: ac_points[1].private_mb,
            handles: ac_points[1].handles,
        };
        PairedSeekRun { ac_first, ref_at_30, ac_at_30, ref_points, ac_points }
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
            make_run(false, &flat_mem, &flat_h, &step_first_half, &flat_h),
            make_run(true, &flat_mem, &flat_h, &step_second_half, &flat_h),
            make_run(false, &flat_mem, &flat_h, &flat_mem, &flat_h),
        ];
        let res_iso = evaluate_paired_seek_leaks(&isolated_runs);
        assert_eq!(res_iso.status, LeakStatus::Ok, "palier isole doit passer: {res_iso:?}");

        // Cas 2 : paliers Media Foundation moderes dans `ref` (bruit_ref <= 0,02 Mo/seek) -> OK.
        let ref_step_a = [100.0, 100.0, 100.0, 101.0, 101.0, 101.0, 101.0, 101.0, 101.0, 101.0, 101.0, 101.0, 101.0];
        let ref_step_b = [100.0, 100.0, 100.0, 100.0, 100.0, 100.0, 100.0, 100.0, 101.5, 101.5, 101.5, 101.5, 101.5];
        let mf_noise_runs = vec![
            make_run(false, &ref_step_a, &flat_h, &ref_step_b, &flat_h),
            make_run(true, &ref_step_b, &flat_h, &ref_step_a, &flat_h),
            make_run(false, &ref_step_a, &flat_h, &ref_step_b, &flat_h),
        ];
        let res_mf = evaluate_paired_seek_leaks(&mf_noise_runs);
        assert_eq!(res_mf.status, LeakStatus::Ok, "bruit MF modere sous la borne doit passer: {res_mf:?}");

        // Cas 2b : bruit `ref` excessif (cas HEVC 4K : palier +180 Mo sur ref -> bruit_ref >> 0,02 Mo/seek) -> NON CONCLUANT (pas OK).
        let huge_ref_a = [100.0; 13];
        let huge_ref_b = [100.0, 100.0, 100.0, 100.0, 100.0, 100.0, 100.0, 100.0, 160.0, 220.0, 260.0, 280.0, 280.0];
        let noisy_4k_runs = vec![
            make_run(false, &huge_ref_a, &flat_h, &huge_ref_a, &flat_h),
            make_run(true, &huge_ref_b, &flat_h, &huge_ref_b, &flat_h),
            make_run(false, &huge_ref_a, &flat_h, &huge_ref_a, &flat_h),
        ];
        let res_noisy = evaluate_paired_seek_leaks(&noisy_4k_runs);
        assert_eq!(
            res_noisy.status,
            LeakStatus::Inconclusive,
            "bruit ref excessif doit etre non concluant: {res_noisy:?}"
        );
        assert_eq!(res_noisy.mem.status, LeakStatus::Inconclusive);

        // Cas 3 : croissance memoire persistante ajoutee cote `ac` (+0,05 Mo/seek sur 3 tirs) -> ECHEC.
        let leaking_mem: Vec<f64> = (0..13).map(|i| 100.0 + (i * 25) as f64 * 0.05).collect();
        let mem_leak_runs: Vec<PairedSeekRun> =
            (0..3).map(|t| make_run(t % 2 == 1, &flat_mem, &flat_h, &leaking_mem, &flat_h)).collect();
        let res_mem_leak = evaluate_paired_seek_leaks(&mem_leak_runs);
        assert_eq!(res_mem_leak.status, LeakStatus::Fail, "fuite memoire persistante doit echouer");
        assert_eq!(res_mem_leak.mem.status, LeakStatus::Fail);

        // Cas 4 : croissance poignees persistante ajoutee cote `ac` (+0,08 poignee/seek) -> ECHEC.
        let leaking_h: Vec<i64> = (0..13).map(|i| 500 + (i as i64) * 2).collect();
        let handle_leak_runs: Vec<PairedSeekRun> =
            (0..3).map(|t| make_run(t % 2 == 1, &flat_mem, &flat_h, &flat_mem, &leaking_h)).collect();
        let res_h_leak = evaluate_paired_seek_leaks(&handle_leak_runs);
        assert_eq!(res_h_leak.status, LeakStatus::Fail, "fuite poignees persistante doit echouer");
        assert_eq!(res_h_leak.handles.status, LeakStatus::Fail);

        // Cas 5 : derive preexistante identique dans `ref` et `ac` (cas HEVC +1 poignee/seek) -> OK.
        let hevc_h: Vec<i64> = (0..13).map(|i| 500 + (i as i64) * 25).collect();
        let hevc_runs: Vec<PairedSeekRun> =
            (0..3).map(|t| make_run(t % 2 == 1, &flat_mem, &hevc_h, &flat_mem, &hevc_h)).collect();
        let res_hevc = evaluate_paired_seek_leaks(&hevc_runs);
        assert_eq!(res_hevc.status, LeakStatus::Ok, "derive identique ref/ac doit passer: {res_hevc:?}");

        // Cas 6 : moins de 3 tirs -> refus par defaut.
        let too_few = evaluate_paired_seek_leaks(&isolated_runs[..2]);
        assert_eq!(too_few.status, LeakStatus::Fail, "moins de 3 tirs doit echouer");
    }

    #[test]
    fn paired_seek_30_leak_checks_mem_handles_and_ref_noise() {
        let mk = |r0_m: f64, r30_m: f64, a0_m: f64, a30_m: f64, r0_h: i64, r30_h: i64, a0_h: i64, a30_h: i64| {
            PairedSeekRun {
                ac_first: false,
                ref_at_30: SeekSamplePoint { seek: SEEK_30_TARGET, private_mb: r30_m, handles: r30_h },
                ac_at_30: SeekSamplePoint { seek: SEEK_30_TARGET, private_mb: a30_m, handles: a30_h },
                ref_points: vec![SeekSamplePoint { seek: 0, private_mb: r0_m, handles: r0_h }],
                ac_points: vec![SeekSamplePoint { seek: 0, private_mb: a0_m, handles: a0_h }],
            }
        };

        // Stable (meme derive HEVC +30 poignees dans ref et ac) -> OK.
        let ok_runs = vec![
            mk(100.0, 100.5, 100.0, 100.7, 500, 530, 500, 530),
            mk(100.0, 100.3, 100.0, 100.2, 500, 530, 500, 531),
            mk(100.0, 100.4, 100.0, 100.5, 500, 530, 500, 529),
        ];
        assert_eq!(evaluate_paired_seek_30_leaks(&ok_runs).status, LeakStatus::Ok);

        // Fuite memoire ajoutee (+2,5 Mo sur 2/3 tirs) -> ECHEC.
        let mem_fail = vec![
            mk(100.0, 100.5, 100.0, 103.0, 500, 500, 500, 500),
            mk(100.0, 100.5, 100.0, 103.2, 500, 500, 500, 500),
            mk(100.0, 100.5, 100.0, 100.6, 500, 500, 500, 500),
        ];
        assert_eq!(evaluate_paired_seek_30_leaks(&mem_fail).status, LeakStatus::Fail);

        // Fuite poignees ajoutee (+5 poignees sur 2/3 tirs) -> ECHEC.
        let h_fail = vec![
            mk(100.0, 100.0, 100.0, 100.0, 500, 500, 500, 505),
            mk(100.0, 100.0, 100.0, 100.0, 500, 500, 500, 506),
            mk(100.0, 100.0, 100.0, 100.0, 500, 500, 500, 500),
        ];
        assert_eq!(evaluate_paired_seek_30_leaks(&h_fail).status, LeakStatus::Fail);

        // Bruit ref excessif sur 30 seeks (> 3,0 Mo entre tirs ref) -> NON CONCLUANT.
        let noisy_30 = vec![
            mk(100.0, 100.0, 100.0, 100.0, 500, 500, 500, 500),
            mk(100.0, 108.0, 100.0, 108.0, 500, 500, 500, 500),
            mk(100.0, 101.0, 100.0, 101.0, 500, 500, 500, 500),
        ];
        assert_eq!(evaluate_paired_seek_30_leaks(&noisy_30).status, LeakStatus::Inconclusive);

        // Moins de 3 tirs -> ECHEC.
        assert_eq!(evaluate_paired_seek_30_leaks(&ok_runs[..2]).status, LeakStatus::Fail);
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

    #[test]
    fn video_verdict_separates_required_30_from_extra_300() {
        assert_eq!(classify_video_verdict(true, LeakStatus::Ok, LeakStatus::Ok), VideoVerdict::Ok);
        assert_eq!(
            classify_video_verdict(true, LeakStatus::Ok, LeakStatus::Inconclusive),
            VideoVerdict::Extra300Inconclusive
        );
        assert_eq!(
            classify_video_verdict(true, LeakStatus::Inconclusive, LeakStatus::Ok),
            VideoVerdict::Required30Inconclusive
        );
        assert_eq!(
            classify_video_verdict(true, LeakStatus::Inconclusive, LeakStatus::Inconclusive),
            VideoVerdict::Required30Inconclusive
        );
        assert_eq!(classify_video_verdict(true, LeakStatus::Fail, LeakStatus::Ok), VideoVerdict::Fail);
        assert_eq!(classify_video_verdict(true, LeakStatus::Ok, LeakStatus::Fail), VideoVerdict::Fail);
        assert_eq!(classify_video_verdict(true, LeakStatus::Inconclusive, LeakStatus::Fail), VideoVerdict::Fail);
        assert_eq!(classify_video_verdict(false, LeakStatus::Ok, LeakStatus::Ok), VideoVerdict::Fail);
    }

    #[test]
    fn bench_verdict_only_allows_go_limited_for_extra_300_inconclusive() {
        // Tous OK -> GO.
        let (kind, line) = compute_bench_verdict(
            true,
            &[
                ("h264_1080p.mp4", VideoVerdict::Ok),
                ("hevc_1080p.mp4", VideoVerdict::Ok),
                ("hevc_4k.mp4", VideoVerdict::Ok),
            ],
        );
        assert_eq!(kind, BenchVerdictKind::Go);
        assert_eq!(line, "GO");

        // Seul 300 seeks supplementaire non concluant -> GO LIMITE.
        let (kind, line) = compute_bench_verdict(
            true,
            &[
                ("h264_1080p.mp4", VideoVerdict::Ok),
                ("hevc_1080p.mp4", VideoVerdict::Ok),
                ("hevc_4k.mp4", VideoVerdict::Extra300Inconclusive),
            ],
        );
        assert_eq!(kind, BenchVerdictKind::GoLimited);
        assert!(line.starts_with("GO LIMITE"), "{line}");
        assert!(line.contains("hevc_4k.mp4"), "{line}");

        // Controle obligatoire 30 seeks non concluant -> NON CONCLUANT (pas de GO).
        let (kind, line) = compute_bench_verdict(
            true,
            &[
                ("h264_1080p.mp4", VideoVerdict::Ok),
                ("hevc_1080p.mp4", VideoVerdict::Required30Inconclusive),
                ("hevc_4k.mp4", VideoVerdict::Extra300Inconclusive),
            ],
        );
        assert_eq!(kind, BenchVerdictKind::Inconclusive);
        assert!(line.starts_with("NON CONCLUANT"), "{line}");
        assert!(!line.contains("GO"), "{line}");

        // Echec sur un profil obligatoire -> NO-GO (prime sur non concluant).
        let (kind, line) = compute_bench_verdict(
            true,
            &[("h264_1080p.mp4", VideoVerdict::Required30Inconclusive), ("hevc_1080p.mp4", VideoVerdict::Fail)],
        );
        assert_eq!(kind, BenchVerdictKind::NoGo);
        assert!(line.starts_with("NO-GO"), "{line}");

        // Echec socle (sonde securite ou spawn) ou aucun profil -> NO-GO.
        let (kind, _) = compute_bench_verdict(false, &[("h264_1080p.mp4", VideoVerdict::Ok)]);
        assert_eq!(kind, BenchVerdictKind::NoGo);
        let (kind, _) = compute_bench_verdict(true, &[]);
        assert_eq!(kind, BenchVerdictKind::NoGo);
    }

    #[test]
    fn bench_verdict_exit_code_is_zero_only_for_go_and_go_limited() {
        assert_eq!(BenchVerdictKind::Go.exit_code(), 0);
        assert_eq!(BenchVerdictKind::GoLimited.exit_code(), 0);
        assert_ne!(BenchVerdictKind::Inconclusive.exit_code(), 0);
        assert_ne!(BenchVerdictKind::NoGo.exit_code(), 0);

        // Endurance 300 seeks HEVC 4K non concluante -> GO limite -> code 0.
        let (kind, _) = compute_bench_verdict(
            true,
            &[
                ("h264_1080p.mp4", VideoVerdict::Ok),
                ("hevc_1080p.mp4", VideoVerdict::Ok),
                ("hevc_4k.mp4", VideoVerdict::Extra300Inconclusive),
            ],
        );
        assert_eq!(kind.exit_code(), 0);

        // Controle obligatoire 30 seeks non concluant -> code non nul.
        let (kind, _) = compute_bench_verdict(
            true,
            &[("h264_1080p.mp4", VideoVerdict::Ok), ("hevc_4k.mp4", VideoVerdict::Required30Inconclusive)],
        );
        assert_ne!(kind.exit_code(), 0);

        // NO-GO -> code non nul.
        let (kind, _) = compute_bench_verdict(true, &[("hevc_4k.mp4", VideoVerdict::Fail)]);
        assert_ne!(kind.exit_code(), 0);
    }
}
