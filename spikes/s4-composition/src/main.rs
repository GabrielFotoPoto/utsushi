//! Spike S4 (jetable) : ou porter wgpu pour la video ? Deux compositions mesurees avec le meme decodeur (S2) et la meme
//! fenetre Slint (S3) :
//!   a : moteur wgpu de Slint, la video est une texture dans la scene Slint ;
//!   b : Slint en femtovg (OpenGL), la video sur une surface wgpu dediee dans une fenetre fille.
//! Le decodage (processus fils), le protocole et le shader viennent de `spikes/s2-gpu` par `#[path]`.
#[allow(dead_code)]
#[path = "../../s2-gpu/src/decode.rs"]
mod decode;
#[allow(dead_code)]
#[path = "../../s2-gpu/src/gen.rs"]
mod gen;
#[allow(dead_code)]
#[path = "../../s2-gpu/src/ipc.rs"]
mod ipc;
#[allow(dead_code)]
#[path = "../../s2-gpu/src/pattern.rs"]
mod pattern;
#[allow(dead_code)]
#[path = "../../s2-gpu/src/sys.rs"]
mod sys;

mod mode_a;
mod mode_b;
mod video;

slint::include_modules!();

pub type Res<T> = Result<T, Box<dyn std::error::Error>>;

pub fn opt<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
}

pub fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

/// Parametres communs de `play`.
pub struct Play {
    pub file: Option<String>,
    pub loops: u32,
    pub seconds: u64,
    pub start: std::time::Instant,
}

/// Memoire residente et privee (Mo) d'un processus.
pub fn mem_mb(process: windows::Win32::Foundation::HANDLE) -> (f64, f64) {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    let mut c =
        PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY : handle de processus valide fourni par l'appelant ; `c` est local et sa taille est declaree.
    unsafe { GetProcessMemoryInfo(process, &mut c, c.cb).ok() };
    (c.WorkingSetSize as f64 / 1048576.0, c.PagefileUsage as f64 / 1048576.0)
}

pub fn ms(from: std::time::Instant, to: Option<std::time::Instant>) -> f64 {
    to.map_or(-1.0, |t| t.duration_since(from).as_secs_f64() * 1000.0)
}

/// Une ligne `RESULT` lue par `measure.ps1`.
pub struct Report {
    pub mode: &'static str,
    pub start: std::time::Instant,
    pub window_first: Option<std::time::Instant>,
    pub stats: video::Stats,
    pub parent_mem: (f64, f64),
    pub child_mem: (f64, f64),
    pub idle_cpu_pct: Option<f64>,
}

impl Report {
    pub fn print(&self) {
        let s = &self.stats;
        let wall = match (s.first, s.last) {
            (Some(a), Some(b)) => b.duration_since(a).as_secs_f64().max(1e-9),
            _ => 1e-9,
        };
        let parent = self.idle_cpu_pct.unwrap_or(s.cpu_parent_pct);
        println!(
            "RESULT mode={} t_window_ms={:.0} t_video_ms={:.0} frames={} dropped={} fps={:.1} \
             cpu_parent_pct={:.1} cpu_child_pct={:.1} cpu_total_pct={:.1} parent_ws_mb={:.0} parent_priv_mb={:.0} \
             child_ws_mb={:.0} child_priv_mb={:.0} lost={}",
            self.mode,
            ms(self.start, self.window_first),
            ms(self.start, s.first),
            s.frames,
            s.dropped,
            s.frames as f64 / wall,
            parent,
            s.cpu_child_pct,
            parent + s.cpu_child_pct,
            self.parent_mem.0,
            self.parent_mem.1,
            self.child_mem.0,
            self.child_mem.1,
            s.lost
        );
    }
}

fn main() -> Res<()> {
    let start = std::time::Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("gen") => gen::run(&args[1..]),
        Some("decode") => decode::run(&args[1..]),
        Some("play") => {
            let a = &args[1..];
            let p = Play {
                file: opt(a, "--file").map(str::to_string),
                loops: opt(a, "--loops").unwrap_or("1").parse()?,
                seconds: opt(a, "--seconds").unwrap_or("20").parse()?,
                start,
            };
            match opt(a, "--mode") {
                Some("a") => mode_a::run(p),
                Some("b") => mode_b::run(p),
                _ => Err("--mode a|b".into()),
            }
        }
        _ => Err("usage : gen | play --mode a|b [--file F] [--loops K] [--seconds S] (voir README)".into()),
    }
}
