//! Petites mesures de processus (CPU, poignees).
use windows::Win32::Foundation::{FILETIME, HANDLE};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount, GetProcessTimes};

pub fn handle_count() -> u32 {
    let mut n = 0;
    // SAFETY : `GetCurrentProcess` renvoie un pseudo-handle toujours valide ; `n` est local.
    unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n).ok() };
    n
}

/// Temps CPU (noyau + utilisateur) d'un processus, en secondes.
pub fn cpu_seconds(process: HANDLE) -> f64 {
    let z = FILETIME::default();
    let (mut k, mut u, mut c, mut e) = (z, z, z, z);
    // SAFETY : handle de processus valide fourni par l'appelant ; sorties locales.
    unsafe { GetProcessTimes(process, &mut c, &mut e, &mut k, &mut u).ok() };
    let t = |f: FILETIME| ((u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime)) as f64 / 1e7;
    t(k) + t(u)
}

/// Memoire privee validee (octets) d'un processus ; 0 si le processus est termine.
pub fn private_bytes(process: HANDLE) -> u64 {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    let mut c =
        PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY : handle de processus valide fourni par l'appelant ; `c` est local et sa taille est declaree.
    unsafe { GetProcessMemoryInfo(process, &mut c, c.cb).ok() };
    c.PagefileUsage as u64
}

/// Nombre de poignees ouvertes d'un processus (detection de fuite).
pub fn handle_count_of(process: HANDLE) -> u32 {
    let mut n = 0;
    // SAFETY : handle de processus valide fourni par l'appelant ; `n` est local.
    unsafe { GetProcessHandleCount(process, &mut n).ok() };
    n
}
