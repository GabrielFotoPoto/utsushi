//! Mesures du mode `bench` : CPU et memoire du processus, images video perdues. Tout est lu dans le processus du
//! spike (aucune touche, aucune souris, aucune capture de l'ecran) ; `tools/bench.ps1` lance plusieurs executions.
#![allow(unsafe_code)]

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::Instant;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

/// Une image est « lente » quand deux images montrees successives sont separees de plus de 25 ms (cadence 60 i/s).
pub const SLOW_GAP_US: u64 = 25_000;

/// Compteurs du fil de rendu, lus par le fil de l'interface.
#[derive(Default)]
pub struct Stats {
    pub shown: AtomicU32,
    pub dropped: AtomicU32,
    pub slow: AtomicU32,
    pub max_gap_us: AtomicU64,
}

pub struct Snap {
    cpu_100ns: u64,
    at: Instant,
    shown: u32,
    dropped: u32,
    slow: u32,
}

fn filetime(ft: FILETIME) -> u64 {
    (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)
}

fn process_cpu_100ns() -> u64 {
    let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY : processus courant ; les quatre FILETIME sont locaux.
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u).ok() };
    filetime(k) + filetime(u)
}

/// Memoire residente (working set) et privee (engagee), en Mo.
fn memory_mb() -> (f64, f64) {
    let mut m = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY : processus courant ; `m` est locale et sa taille est declaree.
    unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut m, m.cb).ok() };
    (m.WorkingSetSize as f64 / 1_048_576.0, m.PagefileUsage as f64 / 1_048_576.0)
}

/// Debut d'une fenetre de mesure (remet a zero le plus grand ecart entre deux images).
pub fn snap(stats: &Stats) -> Snap {
    stats.max_gap_us.store(0, Relaxed);
    Snap {
        cpu_100ns: process_cpu_100ns(),
        at: Instant::now(),
        shown: stats.shown.load(Relaxed),
        dropped: stats.dropped.load(Relaxed),
        slow: stats.slow.load(Relaxed),
    }
}

/// Fin de la fenetre de mesure commencee par `snap` : une ligne `BENCH` sur la sortie standard.
pub fn report(label: &str, a: &Snap, stats: &Stats, extra: &str) {
    let secs = a.at.elapsed().as_secs_f64();
    let cpu_s = (process_cpu_100ns() - a.cpu_100ns) as f64 / 1e7;
    let (ws, private) = memory_mb();
    let shown = stats.shown.load(Relaxed) - a.shown;
    println!(
        "BENCH phase={label} secs={secs:.2} cpu_pct={:.1} ws_mb={ws:.1} priv_mb={private:.1} fps={:.1} dropped={} slow={} max_gap_ms={:.1} {extra}",
        100.0 * cpu_s / secs,
        f64::from(shown) / secs,
        stats.dropped.load(Relaxed) - a.dropped,
        stats.slow.load(Relaxed) - a.slow,
        stats.max_gap_us.load(Relaxed) as f64 / 1000.0,
    );
}
