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
    MAX_COLD_SPAWN_DELTA_MS, MAX_FIRST_FRAME_MEDIAN_DELTA_MS, MAX_HOT_SPAWN_MEDIAN_DELTA_MS,
    MAX_HOT_SPAWN_P95_DELTA_MS, MAX_MEM_DELTA_MB, MAX_SEEK_MEDIAN_DELTA_MS, Summary, cpu_within_threshold,
};

const HOT_PROFILE: &str = "utsushi.spike.d10.hot";
const COLD_PROFILE: &str = "utsushi.spike.d10.cold";
const WARM_ITERS: usize = 30;
const SEEK_ITERS: usize = 30;
const PLAY_FRAMES: usize = 120;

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
            "PLAY" if parts.len() >= 2 => {
                let res: Result<String, String> = (|| {
                    let count: usize = parts[1].parse().map_err(|_| "count invalide")?;
                    let g = gpu.as_ref().ok_or("gpu non initialise")?;
                    let p = pool.as_ref().ok_or("pool non cree")?;
                    let r = reader.as_mut().ok_or("lecteur non ouvert")?;
                    let mut decoded = 0usize;
                    let mut last_slot = 0usize;
                    let mut last_fv = fence_val;
                    while decoded < count {
                        match r.next_sample()? {
                            Some((sample, _pts)) => {
                                fence_val += 1;
                                let cur_slot = slot;
                                slot = (slot + 1) % POOL_SLOTS;
                                g.copy_sample_to_pool(p, cur_slot, &sample, fence_val)?;
                                last_slot = cur_slot;
                                last_fv = fence_val;
                                decoded += 1;
                            }
                            None => break,
                        }
                    }
                    Ok(format!("PLAY_OK {decoded} {last_slot} {last_fv}"))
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
    ref_hash: u64,
    ac_hash: u64,
    ref_d3d11_aware: u32,
    ac_d3d11_aware: u32,
    ref_open: Summary,
    ac_open: Summary,
    ref_seek: Summary,
    ac_seek: Summary,
    ref_play_frames: usize,
    ac_play_frames: usize,
    ref_play_fps: f64,
    ac_play_fps: f64,
    ref_cpu_pct: f64,
    ac_cpu_pct: f64,
    ref_priv_mb: f64,
    ac_priv_mb: f64,
    ref_ws_mb: f64,
    ac_ws_mb: f64,
    ref_seek_mem_delta_mb: f64,
    ac_seek_mem_delta_mb: f64,
    ref_seek_handle_delta: i64,
    ac_seek_handle_delta: i64,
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

    // 3. Mesure demarrage a chaud (30 iterations ref vs ac).
    let mut ref_spawns = Vec::with_capacity(WARM_ITERS);
    let mut ac_spawns = Vec::with_capacity(WARM_ITERS);
    for _ in 0..WARM_ITERS {
        let (s_ref, ms_ref) = ChildSession::spawn(&job, &self_exe, &child_args, &neutral_wd, LaunchMode::Reference)?;
        ref_spawns.push(ms_ref);
        s_ref.close();

        let (s_ac, ms_ac) = ChildSession::spawn(
            &job,
            &hot_exe,
            &child_args,
            &neutral_wd,
            LaunchMode::AppContainer { sid: &hot_sid, ac_dir: &hot_ac_dir },
        )?;
        ac_spawns.push(ms_ac);
        s_ac.close();
    }
    let ref_spawn_sum = Summary::from_samples(&ref_spawns);
    let ac_spawn_sum = Summary::from_samples(&ac_spawns);
    let spawn_med_delta = ac_spawn_sum.median_ms - ref_spawn_sum.median_ms;
    let spawn_p95_delta = ac_spawn_sum.p95_ms - ref_spawn_sum.p95_ms;
    let cold_delta = cold_total_ms - ref_spawn_sum.median_ms;
    println!(
        "Spawn chaud ({WARM_ITERS} iters): ref med={:.2} ms P95={:.2} ms | ac med={:.2} ms P95={:.2} ms | delta med={:+.2} ms (seuil <=+{MAX_HOT_SPAWN_MEDIAN_DELTA_MS}) P95={:+.2} ms (seuil <=+{MAX_HOT_SPAWN_P95_DELTA_MS})",
        ref_spawn_sum.median_ms,
        ref_spawn_sum.p95_ms,
        ac_spawn_sum.median_ms,
        ac_spawn_sum.p95_ms,
        spawn_med_delta,
        spawn_p95_delta
    );
    println!("Spawn froid vs ref med: delta={:+.2} ms (seuil <=+{MAX_COLD_SPAWN_DELTA_MS})", cold_delta);

    // 4. Sonde securite (jeton cote principal + cote fils, env, disque, TCP/UDP local, DNS ponctuel).
    run_security_probe(&job, &self_exe, &hot_exe, &neutral_wd, &hot_sid, &hot_ac_dir, &child_args)?;

    // 5. Banc GPU sur les videos synthetiques.
    let required_videos = ["h264_1080p.mp4", "hevc_1080p.mp4", "hevc_4k.mp4"];
    let optional_videos = ["vp9_1080p.mp4", "av1_1080p.mp4"];
    let mut all_ok = spawn_med_delta <= MAX_HOT_SPAWN_MEDIAN_DELTA_MS
        && spawn_p95_delta <= MAX_HOT_SPAWN_P95_DELTA_MS
        && cold_delta <= MAX_COLD_SPAWN_DELTA_MS;

    let mut results = Vec::new();
    for &fname in &required_videos {
        let p = videos_dir.join(fname);
        if !p.exists() {
            let _ = std::fs::remove_file(&hot_exe);
            return Err(format!("video requise absente: {}", p.display()));
        }
        let r = bench_video(
            &mut d3d12,
            &job,
            &self_exe,
            &hot_exe,
            &neutral_wd,
            &hot_sid,
            &hot_ac_dir,
            &child_args,
            &p,
            WARM_ITERS,
        )?;
        print_video_result(&r);
        if !check_video_thresholds(&r) {
            all_ok = false;
        }
        results.push(r);
    }

    for &fname in &optional_videos {
        let p = videos_dir.join(fname);
        if p.exists() {
            match bench_video(
                &mut d3d12,
                &job,
                &self_exe,
                &hot_exe,
                &neutral_wd,
                &hot_sid,
                &hot_ac_dir,
                &child_args,
                &p,
                5,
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
    ref_exe: &Path,
    ac_exe: &Path,
    neutral_wd: &Path,
    hot_sid: &AppContainerSid,
    hot_ac_dir: &Path,
    child_args: &[String],
) -> Result<(), String> {
    let canary_path = std::env::temp_dir().join("ZZ-TEST-d10-canary.txt");
    std::fs::write(&canary_path, b"canary").map_err(|e| format!("write canary: {e}"))?;
    let tcp_listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("tcp bind: {e}"))?;
    let tcp_port = tcp_listener.local_addr().map_err(|e| format!("tcp addr: {e}"))?.port();
    let _ = tcp_listener.set_nonblocking(true);
    let udp_sock = UdpSocket::bind("127.0.0.1:0").map_err(|e| format!("udp bind: {e}"))?;
    let udp_port = udp_sock.local_addr().map_err(|e| format!("udp addr: {e}"))?.port();
    let _ = udp_sock.set_read_timeout(Some(Duration::from_millis(50)));

    let cmd = format!("PROBE_SEC {} {} {} example.com", canary_path.display(), tcp_port, udp_port);

    let (mut s_ref, _) = ChildSession::spawn(job, ref_exe, child_args, neutral_wd, LaunchMode::Reference)?;
    let ref_tok_parent = inspect_process_token(s_ref.launched.process_handle())?;
    let ref_out = s_ref.cmd(&cmd)?;
    s_ref.close();

    // Vider les connexions du temoin non confine.
    while tcp_listener.accept().is_ok() {}
    let mut drain = [0u8; 64];
    while udp_sock.recv(&mut drain).is_ok() {}

    let (mut s_ac, _) = ChildSession::spawn(
        job,
        ac_exe,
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

    println!("\n=== Sonde securite (temoin ref vs AppContainer) ===");
    println!(
        "Parent inspecte ref: ac={} caps={} il=0x{:x}",
        ref_tok_parent.is_appcontainer, ref_tok_parent.capability_count, ref_tok_parent.integrity_rid
    );
    println!("Fils ref: {ref_out}");
    println!(
        "Parent inspecte ac : ac={} caps={} il=0x{:x}",
        ac_tok_parent.is_appcontainer, ac_tok_parent.capability_count, ac_tok_parent.integrity_rid
    );
    println!("Fils ac : {ac_out}");
    println!("Serveur local recoit depuis ac : tcp={ac_tcp_received} udp={ac_udp_received}");
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn bench_video(
    d3d12: &mut D3D12Parent,
    job: &Job,
    ref_exe: &Path,
    ac_exe: &Path,
    neutral_wd: &Path,
    hot_sid: &AppContainerSid,
    hot_ac_dir: &Path,
    child_args: &[String],
    video_path: &Path,
    open_iters: usize,
) -> Result<VideoBenchResult, String> {
    let name = video_path.file_name().and_then(|n| n.to_str()).unwrap_or("video").to_string();
    let file = File::open(video_path).map_err(|e| format!("open {name}: {e}"))?;

    let ref_run =
        bench_one_mode(d3d12, job, ref_exe, neutral_wd, LaunchMode::Reference, child_args, &file, open_iters)?;
    let ac_run = bench_one_mode(
        d3d12,
        job,
        ac_exe,
        neutral_wd,
        LaunchMode::AppContainer { sid: hot_sid, ac_dir: hot_ac_dir },
        child_args,
        &file,
        open_iters,
    )?;

    Ok(VideoBenchResult {
        name,
        width: ac_run.width,
        height: ac_run.height,
        ref_hash: ref_run.first_frame_hash,
        ac_hash: ac_run.first_frame_hash,
        ref_d3d11_aware: ref_run.d3d11_aware,
        ac_d3d11_aware: ac_run.d3d11_aware,
        ref_open: ref_run.open_summary,
        ac_open: ac_run.open_summary,
        ref_seek: ref_run.seek_summary,
        ac_seek: ac_run.seek_summary,
        ref_play_frames: ref_run.play_frames,
        ac_play_frames: ac_run.play_frames,
        ref_play_fps: ref_run.play_fps,
        ac_play_fps: ac_run.play_fps,
        ref_cpu_pct: ref_run.cpu_pct,
        ac_cpu_pct: ac_run.cpu_pct,
        ref_priv_mb: ref_run.priv_mb,
        ac_priv_mb: ac_run.priv_mb,
        ref_ws_mb: ref_run.ws_mb,
        ac_ws_mb: ac_run.ws_mb,
        ref_seek_mem_delta_mb: ref_run.seek_mem_delta_mb,
        ac_seek_mem_delta_mb: ac_run.seek_mem_delta_mb,
        ref_seek_handle_delta: ref_run.seek_handle_delta,
        ac_seek_handle_delta: ac_run.seek_handle_delta,
    })
}

struct ModeRun {
    width: u32,
    height: u32,
    first_frame_hash: u64,
    d3d11_aware: u32,
    open_summary: Summary,
    seek_summary: Summary,
    play_frames: usize,
    play_fps: f64,
    cpu_pct: f64,
    priv_mb: f64,
    ws_mb: f64,
    seek_mem_delta_mb: f64,
    seek_handle_delta: i64,
}

#[allow(clippy::too_many_arguments)]
fn bench_one_mode(
    d3d12: &mut D3D12Parent,
    job: &Job,
    exe: &Path,
    neutral_wd: &Path,
    mode: LaunchMode<'_>,
    child_args: &[String],
    file: &File,
    open_iters: usize,
) -> Result<ModeRun, String> {
    // 1. Latence Open -> PoolInit + DuplicateHandle + OpenSharedHandle + 1er FrameReady + wait_fence.
    let mut open_samples = Vec::with_capacity(open_iters);
    let mut first_hash = 0u64;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut d3d11_aware = 0u32;

    for iter in 0..open_iters {
        let (mut sess, _) = ChildSession::spawn(job, exe, child_args, neutral_wd, mode)?;
        let dup_val = duplicate_file_read_only(file, &sess.launched.process)
            .map_err(|e| format!("duplicate_file_read_only: {e}"))?;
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
        open_samples.push(t0.elapsed().as_secs_f64() * 1_000.0);

        if iter == 0 {
            first_hash = d3d12.readback_y_hash(&pool, 0)?;
            width = open.w;
            height = open.h;
            d3d11_aware = open.aware;
        }
        sess.close();
    }

    // 2. Session persistante pour lecture continue (debit, CPU, RAM) + 30 seeks (latence + fuites).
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

    // Lecture continue de PLAY_FRAMES images + mesure CPU (parent + fils) et RAM.
    let m_play_start = read_proc_metrics(sess.launched.process_handle()).map_err(|e| format!("metrics: {e}"))?;
    let parent_cpu_start = current_process_cpu_100ns().map_err(|e| format!("parent cpu: {e}"))?;
    let t_play = Instant::now();
    let play_reply = sess.cmd(&format!("PLAY {PLAY_FRAMES}"))?;
    let (play_frames, _last_slot, last_fv) = parse_play_ok(&play_reply)?;
    d3d12.wait_fence(&pool.fence, last_fv, 5_000)?;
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
    let play_fps = if play_elapsed > 0.0 { play_frames as f64 / play_elapsed } else { 0.0 };
    let priv_mb = m_play_end.private_bytes as f64 / (1024.0 * 1024.0);
    let ws_mb = m_play_end.working_set_bytes as f64 / (1024.0 * 1024.0);

    // 3 seeks d'echauffement hors mesure, puis 30 seeks mesures + fuites memoire / poignees.
    let positions = [0i64, 15_000_000, 30_000_000]; // 0 s, 1.5 s, 3.0 s
    for k in 0..3 {
        let r = sess.cmd(&format!("SEEK {}", positions[k % positions.len()]))?;
        let (_, sfv) = parse_frame_ok(&r)?;
        d3d12.wait_fence(&pool.fence, sfv, 5_000)?;
    }
    let m_seek_before = read_proc_metrics(sess.launched.process_handle()).map_err(|e| format!("metrics: {e}"))?;
    let mut seek_samples = Vec::with_capacity(SEEK_ITERS);
    for k in 0..SEEK_ITERS {
        let pos = positions[k % positions.len()];
        let t0 = Instant::now();
        let r = sess.cmd(&format!("SEEK {pos}"))?;
        let (_, sfv) = parse_frame_ok(&r)?;
        d3d12.wait_fence(&pool.fence, sfv, 5_000)?;
        seek_samples.push(t0.elapsed().as_secs_f64() * 1_000.0);
    }
    let m_seek_after = read_proc_metrics(sess.launched.process_handle()).map_err(|e| format!("metrics: {e}"))?;
    let seek_mem_delta_mb =
        (m_seek_after.private_bytes as f64 - m_seek_before.private_bytes as f64) / (1024.0 * 1024.0);
    let seek_handle_delta = i64::from(m_seek_after.handles) - i64::from(m_seek_before.handles);

    sess.close();

    Ok(ModeRun {
        width,
        height,
        first_frame_hash: first_hash,
        d3d11_aware,
        open_summary: Summary::from_samples(&open_samples),
        seek_summary: Summary::from_samples(&seek_samples),
        play_frames,
        play_fps,
        cpu_pct,
        priv_mb,
        ws_mb,
        seek_mem_delta_mb,
        seek_handle_delta,
    })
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

fn parse_play_ok(line: &str) -> Result<(usize, usize, u64), String> {
    let p: Vec<&str> = line.split_whitespace().collect();
    if p.len() < 4 || p[0] != "PLAY_OK" {
        return Err(format!("PLAY_OK inattendu: {line}"));
    }
    Ok((p[1].parse().map_err(|_| "decoded")?, p[2].parse().map_err(|_| "slot")?, p[3].parse().map_err(|_| "fv")?))
}

fn print_video_result(r: &VideoBenchResult) {
    let open_delta = r.ac_open.median_ms - r.ref_open.median_ms;
    let seek_delta = r.ac_seek.median_ms - r.ref_seek.median_ms;
    let mem_delta = r.ac_priv_mb - r.ref_priv_mb;
    let cpu_delta = r.ac_cpu_pct - r.ref_cpu_pct;
    println!("\n=== Video: {} ({}x{}) ===", r.name, r.width, r.height);
    println!(
        "  Hash 1re image Y : ref=0x{:016x} ac=0x{:016x} (identique={})",
        r.ref_hash,
        r.ac_hash,
        r.ref_hash == r.ac_hash
    );
    println!("  MF_SA_D3D11_AWARE: ref={} ac={} (0 repli CPU prouve)", r.ref_d3d11_aware, r.ac_d3d11_aware);
    println!(
        "  Open->1re image  : ref med={:.2} ms P95={:.2} ms | ac med={:.2} ms P95={:.2} ms | delta med={:+.2} ms (seuil <=+{MAX_FIRST_FRAME_MEDIAN_DELTA_MS})",
        r.ref_open.median_ms, r.ref_open.p95_ms, r.ac_open.median_ms, r.ac_open.p95_ms, open_delta
    );
    println!(
        "  Seek ({SEEK_ITERS}x)       : ref med={:.2} ms P95={:.2} ms | ac med={:.2} ms P95={:.2} ms | delta med={:+.2} ms (seuil <=+{MAX_SEEK_MEDIAN_DELTA_MS})",
        r.ref_seek.median_ms, r.ref_seek.p95_ms, r.ac_seek.median_ms, r.ac_seek.p95_ms, seek_delta
    );
    println!(
        "  Debit lecture    : ref={} imgs ({:.1} fps) | ac={} imgs ({:.1} fps)",
        r.ref_play_frames, r.ref_play_fps, r.ac_play_frames, r.ac_play_fps
    );
    println!(
        "  CPU lecture      : ref={:.2}% | ac={:.2}% | delta={:+.2} pt (OK={})",
        r.ref_cpu_pct,
        r.ac_cpu_pct,
        cpu_delta,
        cpu_within_threshold(r.ref_cpu_pct, r.ac_cpu_pct)
    );
    println!(
        "  RAM fils         : ref priv={:.2} Mo (WS={:.2}) | ac priv={:.2} Mo (WS={:.2}) | delta priv={:+.2} Mo (seuil <=+{MAX_MEM_DELTA_MB})",
        r.ref_priv_mb, r.ref_ws_mb, r.ac_priv_mb, r.ac_ws_mb, mem_delta
    );
    println!(
        "  Fuites 30 seeks  : ref mem={:+.2} Mo handles={:+} | ac mem={:+.2} Mo handles={:+}",
        r.ref_seek_mem_delta_mb, r.ref_seek_handle_delta, r.ac_seek_mem_delta_mb, r.ac_seek_handle_delta
    );
}

fn check_video_thresholds(r: &VideoBenchResult) -> bool {
    let hash_ok = r.ref_hash == r.ac_hash;
    let open_ok = (r.ac_open.median_ms - r.ref_open.median_ms) <= MAX_FIRST_FRAME_MEDIAN_DELTA_MS;
    let seek_ok = (r.ac_seek.median_ms - r.ref_seek.median_ms) <= MAX_SEEK_MEDIAN_DELTA_MS;
    let fps_ok = r.ac_play_frames == r.ref_play_frames && r.ac_play_fps >= 60.0;
    let cpu_ok = cpu_within_threshold(r.ref_cpu_pct, r.ac_cpu_pct);
    let mem_ok = (r.ac_priv_mb - r.ref_priv_mb) <= MAX_MEM_DELTA_MB;
    hash_ok && open_ok && seek_ok && fps_ok && cpu_ok && mem_ok
}
