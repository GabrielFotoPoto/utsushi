//! Mesures du mode `C37_BENCH` : CPU et memoire du processus, images perdues, temps d'apparition de la barre.
//! Tout est lu dans le processus du spike (aucune touche, aucune souris) ; le script `tools/bench.ps1` en
//! lance plusieurs executions et prend la mediane.
#![allow(unsafe_code)]

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetPixel, ReleaseDC, SelectObject,
    ROP_CODE,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

/// Couleur du fond du bouton de la barre (`Theme.surface` de `ui/c37.slint`, #1c232b), au format COLORREF (0x00BBGGRR) :
/// le fond de la fenêtre (#101418) ressemble trop au gris sombre de la vidéo de synthèse.
const BAR_BACKGROUND: u32 = 0x002b_231c;

/// Tolerance de 8 par canal : le profil de couleur de l ecran decale un peu les couleurs.
pub fn is_bar_background(pixel: u32) -> bool {
    (0..3).all(|c| {
        let shift = 8 * c;
        ((pixel >> shift) & 0xff).abs_diff((BAR_BACKGROUND >> shift) & 0xff) <= 8
    })
}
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
pub fn report(label: &str, a: &Snap, stats: &Stats) {
    let secs = a.at.elapsed().as_secs_f64();
    let cpu_s = (process_cpu_100ns() - a.cpu_100ns) as f64 / 1e7;
    let (ws, private) = memory_mb();
    let shown = stats.shown.load(Relaxed) - a.shown;
    println!(
        "BENCH phase={label} secs={secs:.2} cpu_pct={:.1} ws_mb={ws:.1} priv_mb={private:.1} fps={:.1} dropped={} slow={} max_gap_ms={:.1}",
        100.0 * cpu_s / secs,
        f64::from(shown) / secs,
        stats.dropped.load(Relaxed) - a.dropped,
        stats.slow.load(Relaxed) - a.slow,
        stats.max_gap_us.load(Relaxed) as f64 / 1000.0,
    );
}

/// Lit un pixel de l'ecran tel que le compositeur l'affiche (fenetres en couches comprises).
pub fn screen_pixel(x: i32, y: i32) -> u32 {
    // SAFETY : objets GDI crees et liberes ici ; la lecture ne touche que le bitmap 1x1 local.
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, 1, 1);
        let old = SelectObject(mem, bmp.into());
        // SRCCOPY | CAPTUREBLT.
        let _ = BitBlt(mem, 0, 0, 1, 1, Some(screen), x, y, ROP_CODE(0x00CC_0020 | 0x4000_0000));
        let pixel = GetPixel(mem, 0, 0).0;
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        pixel
    }
}

/// Temps entre cet appel et le premier instant ou le pixel (x, y) de l'ecran a la couleur de fond de la barre :
/// la barre est vraiment affichee (et non « montree » seulement). `blanche` apres 3 s sans changement.
/// Le sondage se fait sur un fil a part, toutes les 2 ms, pour ne pas ralentir l'interface.
pub fn watch_appearance(label: &'static str, x: i32, y: i32) {
    let started = Instant::now();
    let before = screen_pixel(x, y);
    std::thread::spawn(move || {
        if is_bar_background(before) {
            println!("BENCH appear.{label}=deja_la pixel_avant={before:06x}");
            return;
        }
        // Trois lectures concordantes de suite : une couleur de la video ne passe pas pour la barre.
        let mut streak = 0;
        let mut first_match = Duration::ZERO;
        while started.elapsed() < Duration::from_secs(3) {
            if is_bar_background(screen_pixel(x, y)) {
                if streak == 0 {
                    first_match = started.elapsed();
                }
                streak += 1;
                if streak == 3 {
                    println!("BENCH appear.{label}_ms={}", first_match.as_millis());
                    return;
                }
            } else {
                streak = 0;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        println!("BENCH appear.{label}=blanche pixel_apres={:06x}", screen_pixel(x, y));
    });
}
