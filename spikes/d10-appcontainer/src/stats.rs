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
/// Seuils de fuite en regime etabli (palier 100 -> 300 seeks, soit 200 seeks).
/// Une vraie fuite d'au moins 1 poignee tous les 50 seeks (>= 0,02/seek) ou > 0,02 Mo/seek echoue.
pub const MAX_EXTRA_HANDLES_PER_SEEK: f64 = 0.02;
pub const MAX_EXTRA_MEM_MB_PER_SEEK: f64 = 0.02;

#[derive(Debug, Clone, Copy)]
pub struct SeekLeakStats {
    pub established_seeks: usize,
    pub mem_delta_early_mb: f64,
    pub mem_delta_established_mb: f64,
    pub handles_delta_early: i64,
    pub handles_delta_established: i64,
}

impl SeekLeakStats {
    pub fn handles_per_seek(&self) -> f64 {
        if self.established_seeks == 0 {
            0.0
        } else {
            self.handles_delta_established as f64 / self.established_seeks as f64
        }
    }

    pub fn mem_mb_per_seek(&self) -> f64 {
        if self.established_seeks == 0 { 0.0 } else { self.mem_delta_established_mb / self.established_seeks as f64 }
    }
}

pub fn cpu_within_threshold(ref_pct: f64, ac_pct: f64) -> bool {
    let delta = ac_pct - ref_pct;
    delta <= MAX_CPU_ABS_DELTA_PT || (ref_pct > 0.0 && delta / ref_pct <= MAX_CPU_REL_DELTA_RATIO)
}

/// Verifie qu'AppContainer n'introduit pas de fuite lineaire de poignees ou de memoire
/// en regime etabli (100 -> 300 seeks) par rapport au temoin.
pub fn seek_leak_within_threshold(ref_leak: &SeekLeakStats, ac_leak: &SeekLeakStats) -> bool {
    let extra_handles_rate = ac_leak.handles_per_seek() - ref_leak.handles_per_seek().max(0.0);
    let extra_mem_rate = ac_leak.mem_mb_per_seek() - ref_leak.mem_mb_per_seek().max(0.0);
    extra_handles_rate <= MAX_EXTRA_HANDLES_PER_SEEK && extra_mem_rate <= MAX_EXTRA_MEM_MB_PER_SEEK
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn seek_leak_distinguishes_noise_from_linear_leak() {
        let base = SeekLeakStats {
            established_seeks: 200,
            mem_delta_early_mb: 1.5,
            mem_delta_established_mb: 0.4,
            handles_delta_early: 12,
            handles_delta_established: 1,
        };
        let noisy_ac = SeekLeakStats {
            established_seeks: 200,
            mem_delta_early_mb: 2.0,
            mem_delta_established_mb: 1.0,
            handles_delta_early: 15,
            handles_delta_established: 3,
        };
        assert!(seek_leak_within_threshold(&base, &noisy_ac));

        let handle_leak_ac = SeekLeakStats { handles_delta_established: 20, ..base };
        assert!(!seek_leak_within_threshold(&base, &handle_leak_ac));

        let mem_leak_ac = SeekLeakStats { mem_delta_established_mb: 10.0, ..base };
        assert!(!seek_leak_within_threshold(&base, &mem_leak_ac));
    }
}
