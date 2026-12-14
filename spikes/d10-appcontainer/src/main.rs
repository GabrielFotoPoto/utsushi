//! Micro-spike jetable D10.0 :
//! - Prouve la chaine GPU D3D11 (fils AppContainer sans capacite) -> DuplicateHandle -> D3D12 OpenSharedHandle (principal).
//! - Valide les 5 attributs CreateProcessW + bloc d'environnement minimal + SetDefaultDllDirectories(SYSTEM32).
//! - Mesure les performances ref (4 attributs) vs AppContainer (5 attributs) face aux seuils D10 (docs/LOT-D10.md).
//! - Execute la sonde securite (jeton, env, disque, TCP/UDP, DNS ponctuel).

mod d3d12_parent;
mod env_block;
mod gpu_child;
mod handle_stream;
mod launch;
mod sec_probe;
mod stats;

use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories};

use crate::d3d12_parent::D3D12Parent;
use crate::gpu_child::{GpuChild, POOL_SLOTS, Runtime};
use crate::handle_stream::{HandleStream, OwnedFile};
use crate::launch::{
    AppContainerSid, Job, LaunchMode, Launched, SHARED_FENCE_READ, SHARED_TEXTURE_READ, current_process_cpu_100ns,
    delete_profile, duplicate_file_read_only, import_child_handle, launch_child, profile_ac_dir, read_proc_metrics,
};
use crate::sec_probe::inspect_process_token;
use crate::stats::{
    MAX_COLD_SPAWN_DELTA_MS, MAX_EXTRA_HANDLES_PER_SEEK, MAX_EXTRA_MEM_MB_PER_SEEK, MAX_FIRST_FRAME_MEDIAN_DELTA_MS,
    MAX_HOT_SPAWN_MEDIAN_DELTA_MS, MAX_HOT_SPAWN_P95_DELTA_MS, MAX_MEM_DELTA_MB, MAX_SEEK_MEDIAN_DELTA_MS,
    PlaybackStats, SeekLeakStats, Summary, cpu_within_threshold, playback_within_threshold, seek_leak_within_threshold,
};

const HOT_PROFILE: &str = "utsushi.spike.d10.hot";
const COLD_PROFILE: &str = "utsushi.spike.d10.cold";
const WARM_ITERS: usize = 30;
const SEEK_WARMUP: usize = 10;
const SEEK_EARLY: usize = 100;
const SEEK_ESTABLISHED: usize = 200;
const SEEK_TOTAL: usize = SEEK_EARLY + SEEK_ESTABLISHED;
const PLAY_FRAMES: usize = 180;
const PLAY_TARGET_FPS: f64 = 60.0;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("child") {
        return run_child(&args[1..]);
    }
    match run_parent(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ERREUR: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_child(args: &[String]) -> ExitCode {
    // Premiere instruction du fils : restreindre la recherche de DLL a System32 (C17).
    // SAFETY : API Win32 sans precondition.
    if unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) }.is_err() {
        return ExitCode::from(3);
    }

    let mut luid: Option<u64> = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--luid" && i + 1 < args.len() {
            luid = u64::from_str_radix(&args[i + 1], 16).ok();
            i += 2;
        } else {
            i += 1;
        }
    }

    let stdin = io::stdin();
    let mut lines = stdin.lock().lines();
    let mut stdout = io::stdout().lock();

    // Signal immediat de demarrage (`Hello`).
    if writeln!(stdout, "HELLO").is_err() || stdout.flush().is_err() {
        return ExitCode::from(1);
    }

    let mut _runtime: Option<Runtime> = None;
    let mut gpu: Option<GpuChild> = None;
    let mut owned_file: Option<std::sync::Arc<OwnedFile>> = None;
    let mut pool = None;
    let mut reader = None;
    let mut fence_val = 0u64;
    let mut slot = 0usize;

    while let Some(Ok(line)) = lines.next() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.is_empty() {
            continue;
        }
        let reply = match parts[0] {
            "QUIT" => {
                let _ = writeln!(stdout, "BYE live_streams={}", HandleStream::live_count());
                let _ = stdout.flush();
                return ExitCode::SUCCESS;
            }
            "PROBE_SEC" if parts.len() >= 5 => {
                let canary = parts[1];
                let tcp_port: u16 = parts[2].parse().unwrap_or(0);
                let udp_port: u16 = parts[3].parse().unwrap_or(0);
                let dns_host = parts[4];
                format!("PROBE_OK {}", sec_probe::run_probe(canary, tcp_port, udp_port, dns_host))
            }
            "OPEN" if parts.len() >= 2 => {
                let res: Result<String, String> = (|| {
                    let raw_handle: u64 = parts[1].parse().map_err(|_| "handle invalide")?;
                    let target_luid = luid.ok_or("luid manquant")?;
                    if _runtime.is_none() {
                        _runtime = Some(Runtime::start()?);
                    }
                    if gpu.is_none() {
                        gpu = Some(GpuChild::new(target_luid)?);
                    }
                    let g = gpu.as_ref().ok_or("gpu non initialise")?;
                    let f = OwnedFile::new(HANDLE(raw_handle as usize as *mut std::ffi::c_void));
                    let mut r = g.open_reader(std::sync::Arc::clone(&f), None)?;
                    let p = g.create_pool(r.width, r.height)?;
                    let (sample, pts) = r.next_sample()?.ok_or("pas de 1re image")?;
                    fence_val += 1;
                    g.copy_sample_to_pool(&p, 0, &sample, fence_val)?;
                    let h0 = p.handles[0].0.0 as usize as u64;
                    let h1 = p.handles[1].0.0 as usize as u64;
                    let h2 = p.handles[2].0.0 as usize as u64;
                    let hf = p.fence_handle.0.0 as usize as u64;
                    let msg = format!(
                        "OPEN_OK {} {} {} {} {} {} {} {} {}",
                        p.width, p.height, h0, h1, h2, hf, fence_val, pts, r.d3d11_aware
                    );
                    owned_file = Some(f);
                    pool = Some(p);
                    reader = Some(r);
                    slot = 1 % POOL_SLOTS;
                    Ok(msg)
                })();
                res.unwrap_or_else(|e| format!("ERR {e}"))
            }
            "SEEK" if parts.len() >= 2 => {
                let res: Result<String, String> = (|| {
                    let pos_100ns: i64 = parts[1].parse().map_err(|_| "pos invalide")?;
                    let g = gpu.as_ref().ok_or("gpu non initialise")?;
                    let f = owned_file.as_ref().ok_or("fichier non ouvert")?;
                    let p = pool.as_ref().ok_or("pool non cree")?;
                    // Meme strategie que `utsushi-media` : reouverture du lecteur a chaque seek.
                    reader = None;
                    let mut r = g.open_reader(std::sync::Arc::clone(f), Some(pos_100ns))?;
                    let (sample, pts) = r.next_sample()?.ok_or("pas d image apres seek")?;
                    fence_val += 1;
                    let cur_slot = slot;
                    slot = (slot + 1) % POOL_SLOTS;
                    g.copy_sample_to_pool(p, cur_slot, &sample, fence_val)?;
                    reader = Some(r);
                    Ok(format!("FRAME_OK {cur_slot} {fence_val} {pts}"))
                })();
                res.unwrap_or_else(|e| format!("ERR {e}"))
            }
            "STEP" => {
                let res: Result<String, String> = (|| {
                    let g = gpu.as_ref().ok_or("gpu non initialise")?;
                    let p = pool.as_ref().ok_or("pool non cree")?;
                    let r = reader.as_mut().ok_or("lecteur non ouvert")?;
                    match r.next_sample()? {
                        Some((sample, pts)) => {
                            fence_val += 1;
                            let cur_slot = slot;
                            slot = (slot + 1) % POOL_SLOTS;
                            g.copy_sample_to_pool(p, cur_slot, &sample, fence_val)?;
                            Ok(format!("FRAME_OK {cur_slot} {fence_val} {pts}"))
                        }
                        None => Ok("EOF".to_string()),
                    }
                })();
                res.unwrap_or_else(|e| format!("ERR {e}"))
            }
            _ => "ERR commande inconnue".to_string(),
        };

        if writeln!(stdout, "{reply}").is_err() || stdout.flush().is_err() {
            return ExitCode::from(1);
        }
    }
    ExitCode::SUCCESS
}

struct ChildSession {
    launched: Launched,
    reader: BufReader<File>,
}

impl ChildSession {
    fn spawn(
        job: &Job,
        exe: &Path,
        args: &[String],
        work_dir: &Path,
        mode: LaunchMode<'_>,
    ) -> Result<(Self, f64), String> {
        let t0 = Instant::now();
        let launched = launch_child(job, exe, args, work_dir, mode).map_err(|e| format!("launch_child: {e}"))?;
        let from_clone = launched.from_child.try_clone().map_err(|e| format!("clone pipe: {e}"))?;
        let mut reader = BufReader::new(from_clone);
        let mut line = String::new();
        reader.read_line(&mut line).map_err(|e| format!("read HELLO: {e}"))?;
        if line.trim() != "HELLO" {
            let code = launched.wait_or_kill(1_000);
            return Err(format!("HELLO attendu, recu {:?} (exit={code})", line.trim()));
        }
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1_000.0;
        Ok((Self { launched, reader }, elapsed_ms))
    }

    fn cmd(&mut self, command: &str) -> Result<String, String> {
        writeln!(self.launched.to_child, "{command}").map_err(|e| format!("write {command}: {e}"))?;
        self.launched.to_child.flush().map_err(|e| format!("flush {command}: {e}"))?;
        let mut line = String::new();
        self.reader.read_line(&mut line).map_err(|e| format!("read reply to {command}: {e}"))?;
        let trimmed = line.trim().to_string();
        if trimmed.is_empty() {
            return Err(format!("EOF apres {command}"));
        }
        if trimmed.starts_with("ERR ") {
            return Err(trimmed);
        }
        Ok(trimmed)
    }

    fn close(mut self) {
        let _ = self.cmd("QUIT");
        let _ = self.launched.wait_or_kill(2_000);
    }
}

struct VideoBenchResult {
    name: String,
    width: u32,
    height: u32,
    open_iters: usize,
    ref_hash: u64,
    ac_hash: u64,
    ref_d3d11_aware: u32,
    ac_d3d11_aware: u32,
    ref_open_cold_ms: f64,
    ac_open_cold_ms: f64,
    ref_open: Summary,
    ac_open: Summary,
    ref_seek: Summary,
    ac_seek: Summary,
    ref_play: PlaybackStats,
    ac_play: PlaybackStats,
    ref_cpu_pct: f64,
    ac_cpu_pct: f64,
    ref_priv_mb: f64,
    ac_priv_mb: f64,
    ref_ws_mb: f64,
    ac_ws_mb: f64,
    ref_seek_leak: SeekLeakStats,
    ac_seek_leak: SeekLeakStats,
}

fn run_parent(args: &[String]) -> Result<(), String> {
    let mut videos_dir: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--bench" && i + 1 < args.len() {
            videos_dir = Some(PathBuf::from(&args[i + 1]));
            i += 2;
        } else {
            i += 1;
        }
    }
    let videos_dir = videos_dir.ok_or("usage: utsushi-spike-d10 --bench <dossier_videos>")?;

    let mut d3d12 = D3D12Parent::new()?;
    let luid_hex = format!("{:x}", d3d12.luid);
    println!("=== Micro-spike D10.0 ===");
    println!("GPU: {} (LUID=0x{})", d3d12.adapter_name, luid_hex);

    let self_exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let neutral_wd = PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string()));
    let job = Job::new().map_err(|e| format!("Job::new: {e}"))?;

    // 1. Profil chaud idempotent (sans aucune modification d'ACL : on copie le binaire dans %LOCALAPPDATA%\Packages\<profil>\AC).
    let (hot_sid, created_hot) = AppContainerSid::ensure(HOT_PROFILE).map_err(|e| format!("ensure hot: {e}"))?;
    let hot_ac_dir = profile_ac_dir(HOT_PROFILE).map_err(|e| format!("profile_ac_dir hot: {e}"))?;
    let hot_exe = hot_ac_dir.join("utsushi-spike-d10.exe");
    std::fs::copy(&self_exe, &hot_exe).map_err(|e| format!("copie binaire vers profil hot: {e}"))?;
    println!("Profil chaud: {HOT_PROFILE} (cree_maintenant={created_hot})");

    // 2. Mesure du demarrage a froid (creation du profil + 1er spawn -> Hello).
    delete_profile(COLD_PROFILE);
    let t_cold = Instant::now();
    let (cold_sid, created_cold) = AppContainerSid::ensure(COLD_PROFILE).map_err(|e| format!("ensure cold: {e}"))?;
    let cold_ac_dir = profile_ac_dir(COLD_PROFILE).map_err(|e| format!("profile_ac_dir cold: {e}"))?;
    let cold_exe = cold_ac_dir.join("utsushi-spike-d10.exe");
    let copy_start = Instant::now();
    std::fs::copy(&self_exe, &cold_exe).map_err(|e| format!("copie binaire vers profil cold: {e}"))?;
    let copy_ms = copy_start.elapsed().as_secs_f64() * 1_000.0;
    let child_args = vec!["child".to_string(), "--luid".to_string(), luid_hex.clone()];
    let (cold_sess, cold_spawn_only_ms) = ChildSession::spawn(
        &job,
        &cold_exe,
        &child_args,
        &neutral_wd,
        LaunchMode::AppContainer { sid: &cold_sid, ac_dir: &cold_ac_dir },
    )?;
    // Le temps de copie du binaire de test n'est pas un cout AppContainer (en prod le binaire est deja sur disque).
    let cold_total_ms = t_cold.elapsed().as_secs_f64() * 1_000.0 - copy_ms;
    cold_sess.close();
    let _ = std::fs::remove_file(&cold_exe);
    drop(cold_sid);
    delete_profile(COLD_PROFILE);
    println!(
        "Demarrage a froid (profil cree={created_cold}): total={cold_total_ms:.2} ms (dont spawn->Hello={cold_spawn_only_ms:.2} ms)"
    );

    // 3. Mesure demarrage a chaud (meme binaire, meme emplacement, meme environnement minimal,
    // 1 paire d'echauffement puis 30 paires alternees ref/ac et ac/ref).
    let ref_mode = LaunchMode::ReferenceComparable { ac_dir: &hot_ac_dir };
    let ac_mode = LaunchMode::AppContainer { sid: &hot_sid, ac_dir: &hot_ac_dir };
    let (w_ref, _) = ChildSession::spawn(&job, &hot_exe, &child_args, &neutral_wd, ref_mode)?;
    w_ref.close();
    let (w_ac, _) = ChildSession::spawn(&job, &hot_exe, &child_args, &neutral_wd, ac_mode)?;
    w_ac.close();

    let mut ref_spawns = Vec::with_capacity(WARM_ITERS);
    let mut ac_spawns = Vec::with_capacity(WARM_ITERS);
    for iter in 0..WARM_ITERS {
        if iter % 2 == 0 {
            let (s_ref, ms_ref) = ChildSession::spawn(&job, &hot_exe, &child_args, &neutral_wd, ref_mode)?;
            ref_spawns.push(ms_ref);
            s_ref.close();

            let (s_ac, ms_ac) = ChildSession::spawn(&job, &hot_exe, &child_args, &neutral_wd, ac_mode)?;
            ac_spawns.push(ms_ac);
            s_ac.close();
        } else {
            let (s_ac, ms_ac) = ChildSession::spawn(&job, &hot_exe, &child_args, &neutral_wd, ac_mode)?;
            ac_spawns.push(ms_ac);
            s_ac.close();

            let (s_ref, ms_ref) = ChildSession::spawn(&job, &hot_exe, &child_args, &neutral_wd, ref_mode)?;
            ref_spawns.push(ms_ref);
            s_ref.close();
        }
    }
    let ref_spawn_sum = Summary::from_samples(&ref_spawns);
    let ac_spawn_sum = Summary::from_samples(&ac_spawns);
    let spawn_med_delta = ac_spawn_sum.median_ms - ref_spawn_sum.median_ms;
    let spawn_p95_delta = ac_spawn_sum.p95_ms - ref_spawn_sum.p95_ms;
    let cold_delta = cold_total_ms - ref_spawn_sum.median_ms;
    println!(
        "Spawn chaud ({WARM_ITERS} paires alt, meme binaire/env): ref med={:.2} ms P95={:.2} ms | ac med={:.2} ms P95={:.2} ms | delta med={:+.2} ms (seuil <=+{MAX_HOT_SPAWN_MEDIAN_DELTA_MS}) P95={:+.2} ms (seuil <=+{MAX_HOT_SPAWN_P95_DELTA_MS})",
        ref_spawn_sum.median_ms,
        ref_spawn_sum.p95_ms,
        ac_spawn_sum.median_ms,
        ac_spawn_sum.p95_ms,
        spawn_med_delta,
        spawn_p95_delta
    );
    println!("Spawn froid vs ref med: delta={:+.2} ms (seuil <=+{MAX_COLD_SPAWN_DELTA_MS})", cold_delta);

    // 4. Sonde securite (jeton cote principal + cote fils, env, disque, TCP/UDP local, DNS ponctuel).
    let sec_ok = run_security_probe(&job, &hot_exe, &neutral_wd, &hot_sid, &hot_ac_dir, &child_args)?;

    // 5. Banc GPU sur les videos synthetiques.
    let required_videos = ["h264_1080p.mp4", "hevc_1080p.mp4", "hevc_4k.mp4"];
    let optional_videos = ["vp9_1080p.mp4", "av1_1080p.mp4"];
    let mut all_ok = sec_ok
        && spawn_med_delta <= MAX_HOT_SPAWN_MEDIAN_DELTA_MS
        && spawn_p95_delta <= MAX_HOT_SPAWN_P95_DELTA_MS
        && cold_delta <= MAX_COLD_SPAWN_DELTA_MS;

    let mut results = Vec::new();
    for (idx, &fname) in required_videos.iter().enumerate() {
        let p = videos_dir.join(fname);
        if !p.exists() {
            let _ = std::fs::remove_file(&hot_exe);
            return Err(format!("video requise absente: {}", p.display()));
        }
        let r = bench_video(
            &mut d3d12,
            &job,
            &hot_exe,
            &neutral_wd,
            &hot_sid,
            &hot_ac_dir,
            &child_args,
            &p,
            WARM_ITERS,
            idx % 2 == 1,
        )?;
        print_video_result(&r);
        if !check_video_thresholds(&r) {
            all_ok = false;
        }
        results.push(r);
    }

    for (idx, &fname) in optional_videos.iter().enumerate() {
        let p = videos_dir.join(fname);
        if p.exists() {
            match bench_video(
                &mut d3d12,
                &job,
                &hot_exe,
                &neutral_wd,
                &hot_sid,
                &hot_ac_dir,
                &child_args,
                &p,
                5,
                idx % 2 == 1,
            ) {
                Ok(r) => {
                    println!("--- Codec Store optionnel ({fname}) ---");
                    print_video_result(&r);
                }
                Err(e) => {
                    println!("--- Codec Store optionnel ({fname}) : NON SUPPORTE / ECHEC : {e} ---");
                }
            }
        }
    }

    // Nettoyage du binaire temporaire dans le profil chaud.
    let _ = std::fs::remove_file(&hot_exe);

    println!("\n=== VERDICT D10.0 : {} ===", if all_ok { "GO" } else { "NO-GO" });
    Ok(())
}

fn run_security_probe(
    job: &Job,
    exe: &Path,
    neutral_wd: &Path,
    hot_sid: &AppContainerSid,
    hot_ac_dir: &Path,
    child_args: &[String],
) -> Result<bool, String> {
    let canary_path = std::env::temp_dir().join("ZZ-TEST-d10-canary.txt");
    std::fs::write(&canary_path, b"canary").map_err(|e| format!("write canary: {e}"))?;
    let tcp_listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("tcp bind: {e}"))?;
    let tcp_port = tcp_listener.local_addr().map_err(|e| format!("tcp addr: {e}"))?.port();
    let _ = tcp_listener.set_nonblocking(true);
    let udp_sock = UdpSocket::bind("127.0.0.1:0").map_err(|e| format!("udp bind: {e}"))?;
    let udp_port = udp_sock.local_addr().map_err(|e| format!("udp addr: {e}"))?.port();
    let _ = udp_sock.set_read_timeout(Some(Duration::from_millis(100)));

    let cmd = format!("PROBE_SEC {} {} {} example.com", canary_path.display(), tcp_port, udp_port);

    // Temoin non confine avec environnement herite pour verifier positivement la reception serveur et les canaris.
    let (mut s_ref, _) = ChildSession::spawn(job, exe, child_args, neutral_wd, LaunchMode::ReferenceInherited)?;
    let ref_tok_parent = inspect_process_token(s_ref.launched.process_handle())?;
    let ref_out = s_ref.cmd(&cmd)?;
    s_ref.close();

    let mut ref_tcp_received = false;
    while tcp_listener.accept().is_ok() {
        ref_tcp_received = true;
    }
    let mut ref_udp_received = false;
    let mut drain = [0u8; 64];
    while let Ok(n) = udp_sock.recv(&mut drain) {
        if &drain[..n] == b"ping" {
            ref_udp_received = true;
        }
    }

    let (mut s_ac, _) = ChildSession::spawn(
        job,
        exe,
        child_args,
        neutral_wd,
        LaunchMode::AppContainer { sid: hot_sid, ac_dir: hot_ac_dir },
    )?;
    let ac_tok_parent = inspect_process_token(s_ac.launched.process_handle())?;
    let ac_out = s_ac.cmd(&cmd)?;
    s_ac.close();

    let ac_tcp_received = tcp_listener.accept().is_ok();
    let ac_udp_received = udp_sock.recv(&mut drain).is_ok();
    let _ = std::fs::remove_file(&canary_path);

    let sec_ok = ref_tcp_received
        && ref_udp_received
        && !ac_tcp_received
        && !ac_udp_received
        && ac_tok_parent.is_appcontainer == 1
        && ac_tok_parent.capability_count == 0
        && ac_tok_parent.integrity_rid == 0x1000;

    println!("\n=== Sonde securite (temoin ref vs AppContainer) ===");
    println!(
        "Parent inspecte ref: ac={} caps={} il=0x{:x}",
        ref_tok_parent.is_appcontainer, ref_tok_parent.capability_count, ref_tok_parent.integrity_rid
    );
    println!("Fils ref: {ref_out}");
    println!("Serveur local recoit depuis ref: tcp={ref_tcp_received} udp={ref_udp_received}");
    println!(
        "Parent inspecte ac : ac={} caps={} il=0x{:x}",
        ac_tok_parent.is_appcontainer, ac_tok_parent.capability_count, ac_tok_parent.integrity_rid
    );
    println!("Fils ac : {ac_out}");
    println!("Serveur local recoit depuis ac : tcp={ac_tcp_received} udp={ac_udp_received}");
    println!("Sonde securite OK={sec_ok}");
    Ok(sec_ok)
}

struct OpenMeasure {
    elapsed_ms: f64,
    width: u32,
    height: u32,
    d3d11_aware: u32,
    first_frame_hash: Option<u64>,
}

#[allow(clippy::too_many_arguments)]
fn measure_open_once(
    d3d12: &mut D3D12Parent,
    job: &Job,
    exe: &Path,
    neutral_wd: &Path,
    mode: LaunchMode<'_>,
    child_args: &[String],
    file: &File,
    compute_hash: bool,
) -> Result<OpenMeasure, String> {
    let (mut sess, _) = ChildSession::spawn(job, exe, child_args, neutral_wd, mode)?;
    let dup_val =
        duplicate_file_read_only(file, &sess.launched.process).map_err(|e| format!("duplicate_file_read_only: {e}"))?;
    let t0 = Instant::now();
    let reply = sess.cmd(&format!("OPEN {dup_val}"))?;
    let open = parse_open_ok(&reply)?;
    let th0 = import_child_handle(&sess.launched.process, open.h0, SHARED_TEXTURE_READ)
        .map_err(|e| format!("dup t0: {e}"))?;
    let th1 = import_child_handle(&sess.launched.process, open.h1, SHARED_TEXTURE_READ)
        .map_err(|e| format!("dup t1: {e}"))?;
    let th2 = import_child_handle(&sess.launched.process, open.h2, SHARED_TEXTURE_READ)
        .map_err(|e| format!("dup t2: {e}"))?;
    let fh = import_child_handle(&sess.launched.process, open.hf, SHARED_FENCE_READ)
        .map_err(|e| format!("dup fence: {e}"))?;
    let pool = d3d12.import_pool(&[th0, th1, th2], &fh, open.w, open.h)?;
    d3d12.wait_fence(&pool.fence, open.fv, 5_000)?;
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1_000.0;
    let first_frame_hash = if compute_hash { Some(d3d12.readback_y_hash(&pool, 0)?) } else { None };
    sess.close();
    Ok(OpenMeasure { elapsed_ms, width: open.w, height: open.h, d3d11_aware: open.aware, first_frame_hash })
}

#[allow(clippy::too_many_arguments)]
fn bench_video(
    d3d12: &mut D3D12Parent,
    job: &Job,
    exe: &Path,
    neutral_wd: &Path,
    hot_sid: &AppContainerSid,
    hot_ac_dir: &Path,
    child_args: &[String],
    video_path: &Path,
    open_iters: usize,
    ac_first_session: bool,
) -> Result<VideoBenchResult, String> {
    let name = video_path.file_name().and_then(|n| n.to_str()).unwrap_or("video").to_string();
    let file = File::open(video_path).map_err(|e| format!("open {name}: {e}"))?;
    let ref_mode = LaunchMode::ReferenceComparable { ac_dir: hot_ac_dir };
    let ac_mode = LaunchMode::AppContainer { sid: hot_sid, ac_dir: hot_ac_dir };

    // 1. Ouverture froide (1re paire isolee hors des paires chaudes) + empreinte 1re image Y.
    let (ref_cold, ac_cold) = if ac_first_session {
        let a = measure_open_once(d3d12, job, exe, neutral_wd, ac_mode, child_args, &file, true)?;
        let r = measure_open_once(d3d12, job, exe, neutral_wd, ref_mode, child_args, &file, true)?;
        (r, a)
    } else {
        let r = measure_open_once(d3d12, job, exe, neutral_wd, ref_mode, child_args, &file, true)?;
        let a = measure_open_once(d3d12, job, exe, neutral_wd, ac_mode, child_args, &file, true)?;
        (r, a)
    };

    // 2. Ouvertures chaudes en paires alternees (ref/ac puis ac/ref).
    let mut ref_open_samples = Vec::with_capacity(open_iters);
    let mut ac_open_samples = Vec::with_capacity(open_iters);
    for iter in 0..open_iters {
        if iter % 2 == 0 {
            let r = measure_open_once(d3d12, job, exe, neutral_wd, ref_mode, child_args, &file, false)?;
            let a = measure_open_once(d3d12, job, exe, neutral_wd, ac_mode, child_args, &file, false)?;
            ref_open_samples.push(r.elapsed_ms);
            ac_open_samples.push(a.elapsed_ms);
        } else {
            let a = measure_open_once(d3d12, job, exe, neutral_wd, ac_mode, child_args, &file, false)?;
            let r = measure_open_once(d3d12, job, exe, neutral_wd, ref_mode, child_args, &file, false)?;
            ac_open_samples.push(a.elapsed_ms);
            ref_open_samples.push(r.elapsed_ms);
        }
    }

    // 3. Sessions persistantes (lecture cadencee 60 i/s + 300 seeks + suivi de fuites), ordre alterne.
    let (ref_sess, ac_sess) = if ac_first_session {
        let a = bench_persistent_session(d3d12, job, exe, neutral_wd, ac_mode, child_args, &file)?;
        let r = bench_persistent_session(d3d12, job, exe, neutral_wd, ref_mode, child_args, &file)?;
        (r, a)
    } else {
        let r = bench_persistent_session(d3d12, job, exe, neutral_wd, ref_mode, child_args, &file)?;
        let a = bench_persistent_session(d3d12, job, exe, neutral_wd, ac_mode, child_args, &file)?;
        (r, a)
    };

    Ok(VideoBenchResult {
        name,
        width: ac_cold.width,
        height: ac_cold.height,
        open_iters,
        ref_hash: ref_cold.first_frame_hash.unwrap_or(0),
        ac_hash: ac_cold.first_frame_hash.unwrap_or(0),
        ref_d3d11_aware: ref_cold.d3d11_aware,
        ac_d3d11_aware: ac_cold.d3d11_aware,
        ref_open_cold_ms: ref_cold.elapsed_ms,
        ac_open_cold_ms: ac_cold.elapsed_ms,
        ref_open: Summary::from_samples(&ref_open_samples),
        ac_open: Summary::from_samples(&ac_open_samples),
        ref_seek: ref_sess.seek_summary,
        ac_seek: ac_sess.seek_summary,
        ref_play: ref_sess.play,
        ac_play: ac_sess.play,
        ref_cpu_pct: ref_sess.cpu_pct,
        ac_cpu_pct: ac_sess.cpu_pct,
        ref_priv_mb: ref_sess.priv_mb,
        ac_priv_mb: ac_sess.priv_mb,
        ref_ws_mb: ref_sess.ws_mb,
        ac_ws_mb: ac_sess.ws_mb,
        ref_seek_leak: ref_sess.seek_leak,
        ac_seek_leak: ac_sess.seek_leak,
    })
}

struct SessionRun {
    seek_summary: Summary,
    play: PlaybackStats,
    cpu_pct: f64,
    priv_mb: f64,
    ws_mb: f64,
    seek_leak: SeekLeakStats,
}

#[allow(clippy::too_many_arguments)]
fn bench_persistent_session(
    d3d12: &mut D3D12Parent,
    job: &Job,
    exe: &Path,
    neutral_wd: &Path,
    mode: LaunchMode<'_>,
    child_args: &[String],
    file: &File,
) -> Result<SessionRun, String> {
    let (mut sess, _) = ChildSession::spawn(job, exe, child_args, neutral_wd, mode)?;
    let dup_val =
        duplicate_file_read_only(file, &sess.launched.process).map_err(|e| format!("duplicate_file_read_only: {e}"))?;
    let reply = sess.cmd(&format!("OPEN {dup_val}"))?;
    let open = parse_open_ok(&reply)?;
    let th0 = import_child_handle(&sess.launched.process, open.h0, SHARED_TEXTURE_READ)
        .map_err(|e| format!("dup t0: {e}"))?;
    let th1 = import_child_handle(&sess.launched.process, open.h1, SHARED_TEXTURE_READ)
        .map_err(|e| format!("dup t1: {e}"))?;
    let th2 = import_child_handle(&sess.launched.process, open.h2, SHARED_TEXTURE_READ)
        .map_err(|e| format!("dup t2: {e}"))?;
    let fh = import_child_handle(&sess.launched.process, open.hf, SHARED_FENCE_READ)
        .map_err(|e| format!("dup fence: {e}"))?;
    let pool = d3d12.import_pool(&[th0, th1, th2], &fh, open.w, open.h)?;
    d3d12.wait_fence(&pool.fence, open.fv, 5_000)?;

    // Lecture cadencee a 60 i/s sur PLAY_FRAMES images (3 s) : mesure CPU (parent + fils) et RAM.
    let m_play_start = read_proc_metrics(sess.launched.process_handle()).map_err(|e| format!("metrics: {e}"))?;
    let parent_cpu_start = current_process_cpu_100ns().map_err(|e| format!("parent cpu: {e}"))?;
    let t_play = Instant::now();
    let mut play_frames = 0usize;
    let mut missed_deadlines = 0usize;
    for frame_idx in 0..PLAY_FRAMES {
        let step_reply = sess.cmd("STEP")?;
        if step_reply == "EOF" {
            break;
        }
        let (_, fv) = parse_frame_ok(&step_reply)?;
        d3d12.wait_fence(&pool.fence, fv, 5_000)?;
        play_frames += 1;

        let deadline = t_play + Duration::from_secs_f64((frame_idx + 1) as f64 / PLAY_TARGET_FPS);
        let ready_at = Instant::now();
        if ready_at > deadline {
            missed_deadlines += 1;
        } else if let Some(rem) = deadline.checked_duration_since(ready_at)
            && rem >= Duration::from_millis(1)
        {
            std::thread::sleep(rem);
        }
    }
    let play_elapsed = t_play.elapsed().as_secs_f64();
    let m_play_end = read_proc_metrics(sess.launched.process_handle()).map_err(|e| format!("metrics: {e}"))?;
    let parent_cpu_end = current_process_cpu_100ns().map_err(|e| format!("parent cpu: {e}"))?;

    let cpu_100ns_total =
        m_play_end.cpu_100ns.saturating_sub(m_play_start.cpu_100ns) + parent_cpu_end.saturating_sub(parent_cpu_start);
    let logical_cpus = std::thread::available_parallelism().map(usize::from).unwrap_or(1) as f64;
    let cpu_pct = if play_elapsed > 0.0 {
        ((cpu_100ns_total as f64 * 1e-7) / (play_elapsed * logical_cpus)) * 100.0
    } else {
        0.0
    };
    let play = PlaybackStats {
        target_frames: PLAY_FRAMES,
        decoded_frames: play_frames,
        skipped_frames: PLAY_FRAMES.saturating_sub(play_frames),
        missed_deadlines,
        fps: if play_elapsed > 0.0 { play_frames as f64 / play_elapsed } else { 0.0 },
    };
    let priv_mb = m_play_end.private_bytes as f64 / (1024.0 * 1024.0);
    let ws_mb = m_play_end.working_set_bytes as f64 / (1024.0 * 1024.0);

    // 10 seeks d'echauffement hors mesure, puis 300 seeks mesures avec releves a 0, 100 et 300.
    let positions = [0i64, 15_000_000, 30_000_000]; // 0 s, 1.5 s, 3.0 s
    for k in 0..SEEK_WARMUP {
        let r = sess.cmd(&format!("SEEK {}", positions[k % positions.len()]))?;
        let (_, sfv) = parse_frame_ok(&r)?;
        d3d12.wait_fence(&pool.fence, sfv, 5_000)?;
    }
    let m_seek_0 = read_proc_metrics(sess.launched.process_handle()).map_err(|e| format!("metrics: {e}"))?;
    let mut m_seek_100 = m_seek_0;
    let mut seek_samples = Vec::with_capacity(SEEK_TOTAL);
    for k in 0..SEEK_TOTAL {
        let pos = positions[k % positions.len()];
        let t0 = Instant::now();
        let r = sess.cmd(&format!("SEEK {pos}"))?;
        let (_, sfv) = parse_frame_ok(&r)?;
        d3d12.wait_fence(&pool.fence, sfv, 5_000)?;
        seek_samples.push(t0.elapsed().as_secs_f64() * 1_000.0);
        if k + 1 == SEEK_EARLY {
            m_seek_100 = read_proc_metrics(sess.launched.process_handle()).map_err(|e| format!("metrics: {e}"))?;
        }
    }
    let m_seek_300 = read_proc_metrics(sess.launched.process_handle()).map_err(|e| format!("metrics: {e}"))?;

    let seek_leak = SeekLeakStats {
        established_seeks: SEEK_ESTABLISHED,
        mem_delta_early_mb: (m_seek_100.private_bytes as f64 - m_seek_0.private_bytes as f64) / (1024.0 * 1024.0),
        mem_delta_established_mb: (m_seek_300.private_bytes as f64 - m_seek_100.private_bytes as f64)
            / (1024.0 * 1024.0),
        handles_delta_early: i64::from(m_seek_100.handles) - i64::from(m_seek_0.handles),
        handles_delta_established: i64::from(m_seek_300.handles) - i64::from(m_seek_100.handles),
    };

    sess.close();

    Ok(SessionRun { seek_summary: Summary::from_samples(&seek_samples), play, cpu_pct, priv_mb, ws_mb, seek_leak })
}

struct OpenOk {
    w: u32,
    h: u32,
    h0: u64,
    h1: u64,
    h2: u64,
    hf: u64,
    fv: u64,
    aware: u32,
}

fn parse_open_ok(line: &str) -> Result<OpenOk, String> {
    let p: Vec<&str> = line.split_whitespace().collect();
    if p.len() < 10 || p[0] != "OPEN_OK" {
        return Err(format!("OPEN_OK inattendu: {line}"));
    }
    Ok(OpenOk {
        w: p[1].parse().map_err(|_| "w")?,
        h: p[2].parse().map_err(|_| "h")?,
        h0: p[3].parse().map_err(|_| "h0")?,
        h1: p[4].parse().map_err(|_| "h1")?,
        h2: p[5].parse().map_err(|_| "h2")?,
        hf: p[6].parse().map_err(|_| "hf")?,
        fv: p[7].parse().map_err(|_| "fv")?,
        aware: p[9].parse().map_err(|_| "aware")?,
    })
}

fn parse_frame_ok(line: &str) -> Result<(usize, u64), String> {
    let p: Vec<&str> = line.split_whitespace().collect();
    if p.len() < 4 || p[0] != "FRAME_OK" {
        return Err(format!("FRAME_OK inattendu: {line}"));
    }
    Ok((p[1].parse().map_err(|_| "slot")?, p[2].parse().map_err(|_| "fv")?))
}

fn print_video_result(r: &VideoBenchResult) {
    let open_cold_delta = r.ac_open_cold_ms - r.ref_open_cold_ms;
    let open_delta = r.ac_open.median_ms - r.ref_open.median_ms;
    let seek_delta = r.ac_seek.median_ms - r.ref_seek.median_ms;
    let mem_delta = r.ac_priv_mb - r.ref_priv_mb;
    let cpu_delta = r.ac_cpu_pct - r.ref_cpu_pct;
    let play_ok = playback_within_threshold(&r.ref_play, &r.ac_play);
    let leak_ok = seek_leak_within_threshold(&r.ref_seek_leak, &r.ac_seek_leak);
    println!("\n=== Video: {} ({}x{}) ===", r.name, r.width, r.height);
    println!(
        "  Hash 1re image Y  : ref=0x{:016x} ac=0x{:016x} (identique={})",
        r.ref_hash,
        r.ac_hash,
        r.ref_hash == r.ac_hash
    );
    println!("  MF_SA_D3D11_AWARE : ref={} ac={} (0 repli CPU prouve)", r.ref_d3d11_aware, r.ac_d3d11_aware);
    println!(
        "  Open froid        : ref={:.2} ms | ac={:.2} ms | delta={:+.2} ms",
        r.ref_open_cold_ms, r.ac_open_cold_ms, open_cold_delta
    );
    println!(
        "  Open chaud ({}x)  : ref med={:.2} ms P95={:.2} ms | ac med={:.2} ms P95={:.2} ms | delta med={:+.2} ms (seuil <=+{MAX_FIRST_FRAME_MEDIAN_DELTA_MS})",
        r.open_iters, r.ref_open.median_ms, r.ref_open.p95_ms, r.ac_open.median_ms, r.ac_open.p95_ms, open_delta
    );
    println!(
        "  Seek ({SEEK_TOTAL}x)      : ref med={:.2} ms P95={:.2} ms | ac med={:.2} ms P95={:.2} ms | delta med={:+.2} ms (seuil <=+{MAX_SEEK_MEDIAN_DELTA_MS})",
        r.ref_seek.median_ms, r.ref_seek.p95_ms, r.ac_seek.median_ms, r.ac_seek.p95_ms, seek_delta
    );
    println!(
        "  Lecture 60 i/s    : ref={}/{} imgs ({:.1} fps, sautees={}, echeances_manquees={}) | ac={}/{} imgs ({:.1} fps, sautees={}, echeances_manquees={}) | OK={play_ok}",
        r.ref_play.decoded_frames,
        r.ref_play.target_frames,
        r.ref_play.fps,
        r.ref_play.skipped_frames,
        r.ref_play.missed_deadlines,
        r.ac_play.decoded_frames,
        r.ac_play.target_frames,
        r.ac_play.fps,
        r.ac_play.skipped_frames,
        r.ac_play.missed_deadlines,
    );
    println!(
        "  CPU lecture 60i/s : ref={:.2}% | ac={:.2}% | delta={:+.2} pt (OK={})",
        r.ref_cpu_pct,
        r.ac_cpu_pct,
        cpu_delta,
        cpu_within_threshold(r.ref_cpu_pct, r.ac_cpu_pct)
    );
    println!(
        "  RAM fils          : ref priv={:.2} Mo (WS={:.2}) | ac priv={:.2} Mo (WS={:.2}) | delta priv={:+.2} Mo (seuil <=+{MAX_MEM_DELTA_MB})",
        r.ref_priv_mb, r.ref_ws_mb, r.ac_priv_mb, r.ac_ws_mb, mem_delta
    );
    println!(
        "  Fuites 0->100     : ref mem={:+.2} Mo h={:+} | ac mem={:+.2} Mo h={:+}",
        r.ref_seek_leak.mem_delta_early_mb,
        r.ref_seek_leak.handles_delta_early,
        r.ac_seek_leak.mem_delta_early_mb,
        r.ac_seek_leak.handles_delta_early
    );
    println!(
        "  Fuites 100->300   : ref mem={:+.2} Mo ({:+.4} Mo/s) h={:+} ({:+.4}/s) | ac mem={:+.2} Mo ({:+.4} Mo/s) h={:+} ({:+.4}/s) | OK={leak_ok} (seuils <=+{MAX_EXTRA_MEM_MB_PER_SEEK} Mo/s, <=+{MAX_EXTRA_HANDLES_PER_SEEK} h/s)",
        r.ref_seek_leak.mem_delta_established_mb,
        r.ref_seek_leak.mem_mb_per_seek(),
        r.ref_seek_leak.handles_delta_established,
        r.ref_seek_leak.handles_per_seek(),
        r.ac_seek_leak.mem_delta_established_mb,
        r.ac_seek_leak.mem_mb_per_seek(),
        r.ac_seek_leak.handles_delta_established,
        r.ac_seek_leak.handles_per_seek()
    );
}

fn check_video_thresholds(r: &VideoBenchResult) -> bool {
    let hash_ok = r.ref_hash == r.ac_hash;
    let gpu_ok = r.ref_d3d11_aware == 1 && r.ac_d3d11_aware == 1;
    let open_ok = (r.ac_open.median_ms - r.ref_open.median_ms) <= MAX_FIRST_FRAME_MEDIAN_DELTA_MS;
    let seek_ok = (r.ac_seek.median_ms - r.ref_seek.median_ms) <= MAX_SEEK_MEDIAN_DELTA_MS;
    let play_ok = playback_within_threshold(&r.ref_play, &r.ac_play);
    let cpu_ok = cpu_within_threshold(r.ref_cpu_pct, r.ac_cpu_pct);
    let mem_ok = (r.ac_priv_mb - r.ref_priv_mb) <= MAX_MEM_DELTA_MB;
    let leak_ok = seek_leak_within_threshold(&r.ref_seek_leak, &r.ac_seek_leak);
    hash_ok && gpu_ok && open_ok && seek_ok && play_ok && cpu_ok && mem_ok && leak_ok
}
