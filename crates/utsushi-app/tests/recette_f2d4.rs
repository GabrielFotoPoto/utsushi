//! Tests de recette du sous-lot F.2d.4 (CF2d.4-1) : activation de MOV et MKV dans le registre de formats,
//! navigation « suivant / précédent », filtre d'ouverture et recette bout en bout MP4 + MOV + MKV
//! (H.264 et HEVC) sous confinement AppContainer D10 dans un processus de test dédié.
#![cfg(windows)]

mod commun;
mod f2d4_commun;

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use commun::{Harness, Scratch, WAIT, is_failed, is_started, video};
use f2d4_commun::{
    GPU, HandleIdentity, RECETTE_LOCK, assert_packet_pair_confined_and_no_sockets, assert_zero_sockets_for_pids,
    current_handle_count, remux_mp4_to_mkv, remux_mp4_to_mov, snapshot_handles, wait_for_zero_children,
};
use utsushi_app::engine::{Command, Event};
use utsushi_app::folder::{Direction, neighbor};
use utsushi_app::formats::{is_playable_name, playable_dialog_spec};
use utsushi_ipc::{ColorMatrix, Message, Peer, PixelFormat, PoolInit, Role, Rotation, SeekMode};
use utsushi_media::synth::{Spec, VideoCodec};
use utsushi_process::{
    AppContainerProfile, ChildSpec, Confinement, Event as ProcEvent, Policies, Supervisor, Timeouts,
    ensure_appcontainer_profile, profile_ac_dir, query_verified_hevc_appx_package,
};
use utsushi_render::{Renderer, RendererConfig, SourceProcess};

/// Seuils de performance D10 (`docs/LOT-D10.md:88-91`) et plafonds absolus MP4/MOV/MKV confinés bout en bout :
/// 1re image <= 800 ms (règle C30, `docs/LOT-1.md:125`) et seek 5 s <= 100 ms (révision CF2d.4-1 du 2026-12-15,
/// validée par l'utilisateur : en dessous du seuil de délai perceptible pour l'utilisateur).
const FIRST_VIDEO_MAX: Duration = Duration::from_millis(800);
const SEEK_ABSOLUTE_MAX: Duration = Duration::from_millis(100);
const D10_SPAWN_OVERHEAD_MAX_MS: i128 = 15;
const D10_OPEN_OVERHEAD_MAX_MS: i128 = 20;
const D10_SEEK_OVERHEAD_MAX_MS: i128 = 5;
const PERF_ITERS: usize = 5;

fn median_u128(values: &mut [u128]) -> u128 {
    assert!(!values.is_empty());
    values.sort_unstable();
    values[values.len() / 2]
}

fn median_duration(values: &mut [Duration]) -> Duration {
    assert!(!values.is_empty());
    values.sort_unstable();
    values[values.len() / 2]
}

struct PerfSample {
    open_samples: Vec<Duration>,
    seek_samples: Vec<Duration>,
}

/// Vérifie l'absence de fuite de poignées dans CF2d.4-1 uniquement :
/// - suivi strict par identité `(handle, kind)` pour tous les types sauf `Thread(ntdll.dll)` et `ALPC Port` ;
/// - critère de non-croissance sans tolérance (`alpc_after <= alpc_before`) pour `ALPC Port` uniquement dans
///   CF2d.4-1, car les appels WinRT `query_verified_hevc_appx_package()` sont exécutés en interne sur le thread
///   moteur (`crates/utsushi-app/src/engine.rs:594`) pendant l'ouverture HEVC et ne peuvent pas être isolés par
///   relevés avant/après dans le test sans modifier le code de production.
///   CF2d.4-2 (`recette_f2d4_erreurs.rs`) utilise `check_handle_leak_snapshot` (identité stricte y compris ALPC).
fn check_cf2d4_1_handle_leak_snapshot(
    before: &BTreeSet<HandleIdentity>,
    after: &BTreeSet<HandleIdentity>,
) -> Result<(), String> {
    let mut leaks = Vec::new();
    for h in after.difference(before) {
        if h.kind.eq_ignore_ascii_case("Thread(ntdll.dll)") || h.kind == "ALPC Port" {
            continue;
        }
        leaks.push(format!("{:#x}:{}", h.handle, h.kind));
    }
    let alpc_before = before.iter().filter(|h| h.kind == "ALPC Port").count();
    let alpc_after = after.iter().filter(|h| h.kind == "ALPC Port").count();
    if alpc_after > alpc_before {
        leaks.push(format!("ALPC Port(+{}, avant={alpc_before}, après={alpc_after})", alpc_after - alpc_before));
    }
    if leaks.is_empty() { Ok(()) } else { Err(leaks.join(", ")) }
}

/// Vérifie que chaque mesure individuelle d'ouverture (<= 800 ms) et de seek 5 s (<= 100 ms)
/// respecte son plafond absolu (comparaison directe sur `Duration`, sans troncature `as_millis`).
fn check_format_perf_limits(name: &str, sample: &PerfSample) -> Result<(), String> {
    if sample.open_samples.is_empty() || sample.seek_samples.is_empty() {
        return Err(format!("CF2d.4-1 {name} : aucune mesure enregistrée"));
    }
    for (iter, &d) in sample.open_samples.iter().enumerate() {
        if d > FIRST_VIDEO_MAX {
            return Err(format!(
                "CF2d.4-1 ouverture {name} (iter {iter}) : {d:?} > seuil absolu {FIRST_VIDEO_MAX:?} (mesures={:?})",
                sample.open_samples
            ));
        }
    }
    for (iter, &d) in sample.seek_samples.iter().enumerate() {
        if d > SEEK_ABSOLUTE_MAX {
            return Err(format!(
                "CF2d.4-1 seek 5s {name} (iter {iter}) : {d:?} > seuil absolu {SEEK_ABSOLUTE_MAX:?} (mesures={:?})",
                sample.seek_samples
            ));
        }
    }
    Ok(())
}

struct StagedDecodeExe {
    dir: PathBuf,
    exe: PathBuf,
}

impl StagedDecodeExe {
    fn new() -> Self {
        let src = commun::child_exe("utsushi-decode");
        ensure_appcontainer_profile(&AppContainerProfile::DECODE).expect("profil AppContainer DECODE");
        let dir = profile_ac_dir(&AppContainerProfile::DECODE)
            .expect("dossier AC DECODE")
            .join(format!("ZZ-TEST-cf2d4-d10-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("création dossier stage DECODE");
        let exe = dir.join("utsushi-decode.exe");
        std::fs::copy(&src, &exe).expect("copie utsushi-decode.exe dans AC");
        Self { dir, exe }
    }
}

impl Drop for StagedDecodeExe {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Attend `PoolInit` puis le premier `FrameReady` de l'époque 1 en exécutant dans la fenêtre chronométrée
/// l'import du pool GPU (`OpenSharedHandle`) et la présentation/attente fence de la première image
/// (`docs/LOT-D10.md:90`). Refuse tout `FrameReady` sans `PoolInit` préalable ou tout échec d'import.
fn await_d10_open_first_frame<Ctx, Gpu, FNext, FImport, FShow>(
    ctx: &mut Ctx,
    gpu: &mut Gpu,
    mut next_event: FNext,
    mut import_pool: FImport,
    mut show_frame: FShow,
) -> Result<(u32, u64), String>
where
    FNext: FnMut(&mut Ctx) -> Option<ProcEvent>,
    FImport: FnMut(&mut Gpu, &Ctx, &PoolInit) -> Result<(), String>,
    FShow: FnMut(&mut Gpu, u32, u64) -> Result<(), String>,
{
    let mut pool_imported = false;
    loop {
        match next_event(ctx) {
            Some(ProcEvent::Message(Message::PoolInit(pool))) => {
                if pool_imported {
                    return Err("PoolInit dupliqué avant la 1re image".into());
                }
                import_pool(gpu, ctx, &pool)?;
                pool_imported = true;
            }
            Some(ProcEvent::Message(Message::FrameReady { epoch: 1, slot, fence_val, .. })) => {
                if !pool_imported {
                    return Err("FrameReady reçu sans PoolInit / import GPU préalable".into());
                }
                show_frame(gpu, slot, fence_val)?;
                return Ok((slot, fence_val));
            }
            other => return Err(format!("événement inattendu pendant l'ouverture D10 : {other:?}")),
        }
    }
}

/// Mesure une itération MP4 H.264 sur la voie historique (`utsushi-decode --luid`, avec ou sans AppContainer)
/// en incluant `PoolInit`, l'import GPU par `OpenSharedHandle` et la synchronisation fence de la première image
/// (`docs/LOT-D10.md:90`) : renvoie `(spawn_hello_ms, open_first_frame_ms, seek_5s_ms)`.
fn measure_mp4_historical_iter(
    sup: &Supervisor,
    renderer: &mut Renderer,
    decode_exe: &Path,
    mp4_path: &Path,
    confinement: Confinement,
    target_us: i64,
) -> (u128, u128, u128) {
    let luid = renderer.luid();
    let spec = ChildSpec {
        exe: decode_exe.to_path_buf(),
        args: vec!["--luid".into(), format!("{luid:x}")],
        work_dir: None,
        confinement: confinement.clone(),
        policies: Policies::STRICT,
    };
    let spawn_t0 = Instant::now();
    let mut child = sup.spawn(&spec, Peer::Decode, Timeouts::default()).expect("spawn utsushi-decode");
    match child.next_event(WAIT) {
        Some(ProcEvent::Message(Message::Hello { role: Role::Decode })) => {}
        other => panic!("Hello(Decode) attendu sur voie historique ({confinement:?}) : {other:?}"),
    }
    let spawn_ms = spawn_t0.elapsed().as_millis();

    let file = std::fs::File::open(mp4_path).expect("ouverture MP4");
    let open_t0 = Instant::now();
    child.open(&file, 1, 0).expect("Open epoch 1");
    let (slot, fence_val) = await_d10_open_first_frame(
        &mut child,
        renderer,
        |c| c.next_event(WAIT),
        |r, c, pool| {
            r.import_pool(pool, SourceProcess::Child(c))
                .map(|_| ())
                .map_err(|e| format!("import_pool OpenSharedHandle ({confinement:?}) : {e}"))
        },
        |r, slot, fence_val| {
            r.show(slot, fence_val).map(|_| ()).map_err(|e| format!("show 1re image GPU ({confinement:?}) : {e}"))
        },
    )
    .expect("ouverture D10 (Open -> PoolInit + OpenSharedHandle + 1er FrameReady)");
    let open_ms = open_t0.elapsed().as_millis();
    renderer.quiesce_for_seek().expect("quiesce_for_seek après 1re image");
    child.send(Message::FrameRelease { epoch: 1, slot, fence_val }).expect("FrameRelease open");

    let seek_t0 = Instant::now();
    child.seek(2, SeekMode::Precise, target_us).expect("Seek epoch 2");
    let seek_ms = loop {
        match child.next_event(WAIT) {
            Some(ProcEvent::Message(Message::PoolInit(pool))) => {
                renderer.release_pool().expect("release_pool avant PoolInit seek");
                renderer.import_pool(&pool, SourceProcess::Child(&child)).expect("import_pool seek");
            }
            Some(ProcEvent::Message(Message::FrameReady { epoch, pts_us, slot, fence_val, .. })) => {
                if epoch == 2 && pts_us >= target_us {
                    renderer.show(slot, fence_val).expect("show seek GPU");
                    let elapsed = seek_t0.elapsed().as_millis();
                    renderer.quiesce_for_seek().expect("quiesce_for_seek fin seek");
                    child.send(Message::FrameRelease { epoch, slot, fence_val }).expect("FrameRelease seek");
                    break elapsed;
                }
                child.send(Message::FrameRelease { epoch, slot, fence_val }).expect("FrameRelease seek");
            }
            other => panic!("FrameReady seek >= {target_us} attendu ({confinement:?}) : {other:?}"),
        }
    };

    renderer.release_pool().expect("release_pool fin itération D10");
    child.stop();
    (spawn_ms, open_ms, seek_ms)
}

/// Option 2b : compare en alternance (`Unconfined`, `AppContainer(DECODE)`, ...) la même vidéo MP4 H.264
/// sur la voie historique et vérifie les seuils D10 (`docs/LOT-D10.md:88-91` : +15 ms spawn, +20 ms ouverture, +5 ms seek).
fn assert_d10_mp4_alternated_overhead(sup: &Supervisor, renderer: &mut Renderer, decode_exe: &Path, mp4_path: &Path) {
    let target_us: i64 = 5_000_000;

    let (mut unconf_spawn, mut unconf_open, mut unconf_seek) = (Vec::new(), Vec::new(), Vec::new());
    let (mut conf_spawn, mut conf_open, mut conf_seek) = (Vec::new(), Vec::new(), Vec::new());

    for _ in 0..PERF_ITERS {
        let (us, uo, uk) =
            measure_mp4_historical_iter(sup, renderer, decode_exe, mp4_path, Confinement::Unconfined, target_us);
        unconf_spawn.push(us);
        unconf_open.push(uo);
        unconf_seek.push(uk);

        let (cs, co, ck) = measure_mp4_historical_iter(
            sup,
            renderer,
            decode_exe,
            mp4_path,
            Confinement::AppContainer(AppContainerProfile::DECODE),
            target_us,
        );
        conf_spawn.push(cs);
        conf_open.push(co);
        conf_seek.push(ck);
    }

    let u_spawn = median_u128(&mut unconf_spawn);
    let u_open = median_u128(&mut unconf_open);
    let u_seek = median_u128(&mut unconf_seek);
    let c_spawn = median_u128(&mut conf_spawn);
    let c_open = median_u128(&mut conf_open);
    let c_seek = median_u128(&mut conf_seek);

    let spawn_delta = c_spawn as i128 - u_spawn as i128;
    let open_delta = c_open as i128 - u_open as i128;
    let seek_delta = c_seek as i128 - u_seek as i128;
    eprintln!(
        "D10 MP4 [alterné] spawn: AC={c_spawn} ms vs hors-AC={u_spawn} ms (delta={spawn_delta} ms) | \
         open: AC={c_open} ms vs hors-AC={u_open} ms (delta={open_delta} ms) | \
         seek 5s: AC={c_seek} ms vs hors-AC={u_seek} ms (delta={seek_delta} ms)"
    );

    assert!(
        spawn_delta <= D10_SPAWN_OVERHEAD_MAX_MS,
        "D10 démarrage MP4 : AppContainer {c_spawn} ms vs hors AppContainer {u_spawn} ms (delta={spawn_delta} ms > +{D10_SPAWN_OVERHEAD_MAX_MS} ms)"
    );
    assert!(
        open_delta <= D10_OPEN_OVERHEAD_MAX_MS,
        "D10 ouverture MP4 : AppContainer {c_open} ms vs hors AppContainer {u_open} ms (delta={open_delta} ms > +{D10_OPEN_OVERHEAD_MAX_MS} ms)"
    );
    assert!(
        seek_delta <= D10_SEEK_OVERHEAD_MAX_MS,
        "D10 seek 5s MP4 : AppContainer {c_seek} ms vs hors AppContainer {u_seek} ms (delta={seek_delta} ms > +{D10_SEEK_OVERHEAD_MAX_MS} ms)"
    );
}

/// Mesure une itération confinée AppContainer via `Harness` (ouverture -> pause -> seek précis 5 s -> fin de flux si `play_to_eos`).
fn measure_confined_iter(
    harness: &mut Harness,
    path: &Path,
    target_us: i64,
    check_confinement: bool,
    play_to_eos: bool,
    iter: usize,
) -> (Duration, Duration) {
    let label = path.file_name().unwrap().to_string_lossy().into_owned();
    let open_t0 = Instant::now();
    harness.open(path);
    let started_ev = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    let open_dur = open_t0.elapsed();
    let started = match started_ev.last() {
        Some(Event::Started(s)) => *s,
        other => panic!("lecture {label} (iter {iter}) non démarrée : {other:?}"),
    };
    assert_eq!((started.width, started.height), (640, 360));

    harness.engine.send(Command::Pause);
    let _ = harness.collect(Duration::from_millis(200));

    if check_confinement {
        assert_packet_pair_confined_and_no_sockets(&label);
    }

    let seek_t0 = Instant::now();
    harness.seek(target_us);
    let seek_serial = harness.serial();
    let seek_ev = harness.wait_for(WAIT, |e| {
        matches!(e, Event::Position { us, serial } if *serial == seek_serial && *us >= target_us)
            || is_failed(e)
            || matches!(e, Event::Ended)
    });
    let seek_dur = seek_t0.elapsed();
    assert!(!seek_ev.iter().any(is_failed), "Seek 5 s en erreur sur {label} (iter {iter}) : {seek_ev:?}");
    assert!(
        !seek_ev.iter().any(|e| matches!(e, Event::Ended)),
        "Seek 5 s terminé par Ended sans image décodée à pts >= 5 s sur {label} (iter {iter}) : {seek_ev:?}"
    );
    let reached_pts = seek_ev
        .iter()
        .rev()
        .find_map(|e| match e {
            Event::Position { us, serial } if *serial == seek_serial && *us >= target_us => Some(*us),
            _ => None,
        })
        .unwrap_or_else(|| {
            panic!("Seek 5 s sans Event::Position (pts >= {target_us}) sur {label} (iter {iter}) : {seek_ev:?}")
        });
    assert!(reached_pts >= target_us, "C3 : pts={reached_pts} < {target_us} sur {label}");

    if play_to_eos {
        harness.engine.send(Command::Resume);
        let end_ev = harness.wait_for(WAIT, |e| matches!(e, Event::Ended) || is_failed(e));
        assert!(matches!(end_ev.last(), Some(Event::Ended)), "fin de flux attendue sur {label} : {end_ev:?}");
    }

    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(5)), "fils survivants après Close sur {label}");

    (open_dur, seek_dur)
}

/// Mesure en alternance tous les formats de la recette (`MP4 H.264`, `MOV H.264`, `MKV H.264`, et HEVC si disponible)
/// à chaque itération (et non par blocs) afin d'éliminer toute dérive thermique ou de fréquence GPU entre formats.
fn measure_formats_alternated(harness: &mut Harness, targets: &[(&str, &Path, bool)]) -> Vec<PerfSample> {
    let target_us: i64 = 5_000_000;
    let mut open_all: Vec<Vec<Duration>> = (0..targets.len()).map(|_| Vec::with_capacity(PERF_ITERS)).collect();
    let mut seek_all: Vec<Vec<Duration>> = (0..targets.len()).map(|_| Vec::with_capacity(PERF_ITERS)).collect();

    for iter in 0..PERF_ITERS {
        for (idx, &(_, path, is_packet_pair)) in targets.iter().enumerate() {
            let (open_dur, seek_dur) =
                measure_confined_iter(harness, path, target_us, iter == 0 && is_packet_pair, iter == 0, iter);
            open_all[idx].push(open_dur);
            seek_all[idx].push(seek_dur);
        }
    }

    targets
        .iter()
        .enumerate()
        .map(|(idx, &(name, _, _))| {
            let open_samples = open_all[idx].clone();
            let seek_samples = seek_all[idx].clone();
            let open_median = median_duration(&mut open_all[idx]);
            let seek_median = median_duration(&mut seek_all[idx]);
            eprintln!(
                "CF2d.4-1 {name} [alterné] : ouverture médiane={open_median:?} ({open_samples:?}), seek 5s médiane={seek_median:?} ({seek_samples:?})"
            );
            PerfSample { open_samples, seek_samples }
        })
        .collect()
}

// --- Tests CI (sans GPU) : CF2d.4-1 ---

#[test]
fn cf2d4_1_given_folder_with_mp4_mov_mkv_when_navigating_and_filtering_then_all_three_are_playable_in_order() {
    assert_eq!(playable_dialog_spec(), "*.mp4;*.mov;*.mkv;*.ts;*.m2ts");
    for name in ["ZZ-TEST-01.mp4", "ZZ-TEST-02.mov", "ZZ-TEST-03.mkv", "ZZ-TEST-07.ts", "ZZ-TEST-08.m2ts"] {
        assert!(is_playable_name(OsStr::new(name)), "{name} doit être lisible");
    }
    for name in ["ZZ-TEST-04.webm", "ZZ-TEST-05.avi", "ZZ-TEST-06.flac"] {
        assert!(!is_playable_name(OsStr::new(name)), "{name} ne doit pas encore être lisible");
    }

    let scratch = Scratch::new("ZZ-TEST-cf2d4-nav");
    let mp4 = scratch.write("ZZ-TEST-01.mp4", b"fictif");
    let mov = scratch.write("ZZ-TEST-02.mov", b"fictif");
    let mkv = scratch.write("ZZ-TEST-03.mkv", b"fictif");
    let _ignored = scratch.write("ZZ-TEST-04.webm", b"fictif");

    assert_eq!(neighbor(&mp4, Direction::Previous), Ok(None));
    assert_eq!(neighbor(&mp4, Direction::Next), Ok(Some(mov.clone())));
    assert_eq!(neighbor(&mov, Direction::Next), Ok(Some(mkv.clone())));
    assert_eq!(neighbor(&mkv, Direction::Next), Ok(None));
    assert_eq!(neighbor(&mkv, Direction::Previous), Ok(Some(mov.clone())));
    assert_eq!(neighbor(&mov, Direction::Previous), Ok(Some(mp4)));
}

#[test]
fn cf2d4_1_given_d10_open_sequence_when_measuring_then_pool_init_and_gpu_import_are_required_and_ordered() {
    let sample_pool = || PoolInit {
        epoch: 1,
        luid: 0x1234,
        width: 640,
        height: 360,
        matrix: ColorMatrix::Bt709,
        full_range: false,
        pixel_format: PixelFormat::Nv12,
        sar: None,
        rotation: Rotation::Deg0,
        handles: vec![0x10, 0x20],
        fence: 0x30,
        decoder: "test".into(),
    };

    // 1. Cas nominal : PoolInit puis FrameReady -> import_pool puis show_frame dans cet ordre exact.
    let mut events = std::collections::VecDeque::from([
        Some(ProcEvent::Message(Message::PoolInit(sample_pool()))),
        Some(ProcEvent::Message(Message::FrameReady { epoch: 1, slot: 2, fence_val: 7, pts_us: 0 })),
    ]);
    let mut order = Vec::new();
    let res = await_d10_open_first_frame(
        &mut events,
        &mut order,
        |q| q.pop_front().flatten(),
        |log, _, pool| {
            log.push(format!("import:{}x{}", pool.width, pool.height));
            Ok(())
        },
        |log, slot, fence_val| {
            log.push(format!("show:{slot}:{fence_val}"));
            Ok(())
        },
    );
    assert_eq!(res, Ok((2, 7)));
    assert_eq!(order, vec!["import:640x360", "show:2:7"]);

    // 2. Cas d'erreur : FrameReady sans PoolInit préalable doit être refusé.
    let mut no_pool = std::collections::VecDeque::from([Some(ProcEvent::Message(Message::FrameReady {
        epoch: 1,
        slot: 0,
        fence_val: 1,
        pts_us: 0,
    }))]);
    assert!(
        await_d10_open_first_frame(
            &mut no_pool,
            &mut (),
            |q| q.pop_front().flatten(),
            |_, _, _| Ok(()),
            |_, _, _| Ok(()),
        )
        .is_err(),
        "FrameReady sans PoolInit préalable doit échouer"
    );

    // 3. Cas d'erreur : échec d'import_pool (OpenSharedHandle) propagé immédiatement.
    let mut import_fail = std::collections::VecDeque::from([
        Some(ProcEvent::Message(Message::PoolInit(sample_pool()))),
        Some(ProcEvent::Message(Message::FrameReady { epoch: 1, slot: 0, fence_val: 1, pts_us: 0 })),
    ]);
    let err = await_d10_open_first_frame(
        &mut import_fail,
        &mut (),
        |q| q.pop_front().flatten(),
        |_, _, _| Err("OpenSharedHandle refusé".into()),
        |_, _, _| Ok(()),
    )
    .unwrap_err();
    assert!(err.contains("OpenSharedHandle"), "erreur d'import attendue : {err}");

    // 4. Cas d'erreur : échec de show_frame (wait_fence) propagé.
    let mut show_fail = std::collections::VecDeque::from([
        Some(ProcEvent::Message(Message::PoolInit(sample_pool()))),
        Some(ProcEvent::Message(Message::FrameReady { epoch: 1, slot: 1, fence_val: 9, pts_us: 0 })),
    ]);
    let err = await_d10_open_first_frame(
        &mut show_fail,
        &mut (),
        |q| q.pop_front().flatten(),
        |_, _, _| Ok(()),
        |_, _, _| Err("wait_fence expiré".into()),
    )
    .unwrap_err();
    assert!(err.contains("wait_fence"), "erreur wait_fence attendue : {err}");

    // 5. Cas d'erreur : PoolInit dupliqué avant FrameReady refusé.
    let mut dup_pool = std::collections::VecDeque::from([
        Some(ProcEvent::Message(Message::PoolInit(sample_pool()))),
        Some(ProcEvent::Message(Message::PoolInit(sample_pool()))),
    ]);
    assert!(
        await_d10_open_first_frame(
            &mut dup_pool,
            &mut (),
            |q| q.pop_front().flatten(),
            |_, _, _| Ok(()),
            |_, _, _| Ok(()),
        )
        .is_err(),
        "PoolInit dupliqué avant la 1re image doit échouer"
    );
}

#[test]
fn cf2d4_1_given_format_samples_with_single_outlier_above_limit_when_checked_then_rejected_even_if_median_passes() {
    let ms = Duration::from_millis;
    let ok = PerfSample {
        open_samples: vec![ms(350), ms(380), ms(400), ms(420), ms(800)],
        seek_samples: vec![ms(40), ms(45), ms(50), ms(55), ms(100)],
    };
    assert_eq!(check_format_perf_limits("MP4 H.264", &ok), Ok(()));

    // Valeurs limites sous-milliseconde : 800,9 ms et 800 ms + 1 ns dépassent 800 ms (pas de troncature as_millis).
    for (label, over_open) in
        [("800,9 ms", Duration::from_micros(800_900)), ("800 ms + 1 ns", ms(800) + Duration::from_nanos(1))]
    {
        let open_outlier = PerfSample {
            open_samples: vec![ms(350), ms(380), ms(400), ms(420), over_open],
            seek_samples: vec![ms(40), ms(45), ms(50), ms(55), ms(60)],
        };
        let err = check_format_perf_limits("MKV H.264", &open_outlier)
            .expect_err(&format!("dépassement ouverture {label} attendu"));
        assert!(err.contains("ouverture MKV H.264"), "message inattendu pour {label} : {err}");
    }

    // Valeurs limites sous-milliseconde : 100,9 ms et 100 ms + 1 ns dépassent 100 ms.
    for (label, over_seek) in
        [("100,9 ms", Duration::from_micros(100_900)), ("100 ms + 1 ns", ms(100) + Duration::from_nanos(1))]
    {
        let seek_outlier = PerfSample {
            open_samples: vec![ms(350), ms(380), ms(400), ms(420), ms(450)],
            seek_samples: vec![ms(40), ms(45), ms(50), ms(55), over_seek],
        };
        let err = check_format_perf_limits("MOV H.264", &seek_outlier)
            .expect_err(&format!("dépassement seek {label} attendu"));
        assert!(err.contains("seek 5s MOV H.264"), "message inattendu pour {label} : {err}");
    }

    let empty = PerfSample { open_samples: vec![], seek_samples: vec![ms(50)] };
    assert!(check_format_perf_limits("MKV H.264", &empty).is_err());
}

#[test]
fn cf2d4_1_given_handle_identities_when_checking_leaks_then_alpc_uses_non_increasing_count_and_others_use_identity() {
    let set = |pairs: &[(usize, &str)]| -> BTreeSet<HandleIdentity> {
        pairs.iter().map(|(h, k)| HandleIdentity { handle: *h, kind: (*k).to_string() }).collect()
    };

    let base = set(&[(0x10, "File"), (0x20, "Section"), (0x40, "ALPC Port")]);
    assert_eq!(check_cf2d4_1_handle_leak_snapshot(&base, &base), Ok(()));

    // Rotation ALPC Port (1 -> 1) admise dans CF2d.4-1 seulement.
    let rotated_alpc = set(&[(0x10, "File"), (0x20, "Section"), (0x44, "ALPC Port")]);
    assert_eq!(check_cf2d4_1_handle_leak_snapshot(&base, &rotated_alpc), Ok(()));

    // Hausse ALPC Port (+1) rejetée.
    let grew_alpc = set(&[(0x10, "File"), (0x20, "Section"), (0x40, "ALPC Port"), (0x44, "ALPC Port")]);
    let err = check_cf2d4_1_handle_leak_snapshot(&base, &grew_alpc).unwrap_err();
    assert!(err.contains("ALPC Port(+1"), "hausse ALPC Port attendue : {err}");

    // Swap d'un autre type (Section) rejeté par identité.
    let swapped_section = set(&[(0x10, "File"), (0x24, "Section"), (0x40, "ALPC Port")]);
    let err = check_cf2d4_1_handle_leak_snapshot(&base, &swapped_section).unwrap_err();
    assert!(err.contains("0x24:Section"), "nouvelle Section non détectée : {err}");
}

// --- Test GPU bout en bout CF2d.4-1 (D10, D2, C3, C18) ---

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn cf2d4_1_given_folder_mp4_mov_mkv_when_navigated_paused_seeked_5s_then_played_gpu_to_eos_without_mp4_regression() {
    let _guard = RECETTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _ = GPU;
    let scratch = Scratch::new("ZZ-TEST-cf2d4-1-e2e");
    // 6 s à 30 i/s (180 trames) pour tester pause, Seek précis à 5 s (C3) et reprise jusqu'à Eos.
    let spec_h264 = Spec::new(VideoCodec::H264, 640, 360, 30, 180);
    let mp4_src = video(spec_h264);
    let mp4_bytes = std::fs::read(&mp4_src).expect("lecture MP4 H.264 synthétique");

    let f1_mp4 = scratch.write("ZZ-TEST-01.mp4", &mp4_bytes);
    let f2_mov = scratch.write("ZZ-TEST-02.mov", &remux_mp4_to_mov(&mp4_bytes));
    let f3_mkv = scratch.write("ZZ-TEST-03.mkv", &remux_mp4_to_mkv(&mp4_bytes));

    let has_hevc = query_verified_hevc_appx_package().is_some();
    let mut d10_renderer = Renderer::new(RendererConfig::default(), None).expect("Renderer D3D12 D10");
    let mut playlist: Vec<PathBuf> = vec![f1_mp4.clone(), f2_mov.clone(), f3_mkv.clone()];
    let mut hevc_paths: Option<(PathBuf, PathBuf)> = None;
    if has_hevc {
        let spec_hevc = Spec::new(VideoCodec::Hevc, 640, 360, 30, 180);
        let hevc_src = video(spec_hevc);
        let hevc_bytes = std::fs::read(&hevc_src).expect("lecture MP4 HEVC synthétique");
        let f4_mov_hevc = scratch.write("ZZ-TEST-04-hevc.mov", &remux_mp4_to_mov(&hevc_bytes));
        let f5_mkv_hevc = scratch.write("ZZ-TEST-05-hevc.mkv", &remux_mp4_to_mkv(&hevc_bytes));
        playlist.push(f4_mov_hevc.clone());
        playlist.push(f5_mkv_hevc.clone());
        hevc_paths = Some((f4_mov_hevc, f5_mkv_hevc));
    }

    // Navigation « suivant / précédent » sur le dossier réel de recette.
    let mut cur = f1_mp4.clone();
    let mut visited = vec![cur.clone()];
    while let Some(next_path) = neighbor(&cur, Direction::Next).expect("neighbor Next") {
        visited.push(next_path.clone());
        cur = next_path;
    }
    assert_eq!(visited, playlist, "la navigation Suivant doit parcourir MP4, MOV, MKV dans l'ordre");
    assert_eq!(
        neighbor(&cur, Direction::Previous).expect("neighbor Previous"),
        Some(playlist[playlist.len() - 2].clone())
    );

    let mut harness = Harness::new();
    // Chauffe D3D11/D3D12, canal paquets, contrôle AppContainer/sockets, Seek 5 s, Eos et WinRT/AppX
    // sur le thread moteur avant la référence de poignées.
    for warm in [&f1_mp4, &f3_mkv] {
        harness.open(warm);
        let warmup = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
        assert!(warmup.last().is_some_and(is_started), "chauffe {} : {warmup:?}", warm.display());
        harness.engine.send(Command::Close);
        assert!(wait_for_zero_children(Duration::from_secs(5)), "fils non arrêtés après chauffe");
    }
    let _ = measure_confined_iter(&mut harness, playlist.last().unwrap(), 5_000_000, true, true, 0);
    let d10_staged = StagedDecodeExe::new();
    let d10_sup = Supervisor::new().expect("Supervisor D10");
    // Chauffe D10 (`OpenSharedHandle` + `wait_fence` + événement interne du `Renderer`) avant la référence de poignées.
    let _ = measure_mp4_historical_iter(
        &d10_sup,
        &mut d10_renderer,
        &d10_staged.exe,
        &f1_mp4,
        Confinement::Unconfined,
        5_000_000,
    );
    let _ = measure_mp4_historical_iter(
        &d10_sup,
        &mut d10_renderer,
        &d10_staged.exe,
        &f1_mp4,
        Confinement::AppContainer(AppContainerProfile::DECODE),
        5_000_000,
    );
    // Chauffe la lecture des tables iphlpapi/NSI avant la référence de poignées.
    assert_zero_sockets_for_pids(&[std::process::id()], "chauffe CF2d.4-1");
    thread::sleep(Duration::from_millis(100));
    let baseline_handles = current_handle_count();
    let baseline_snapshot = snapshot_handles().expect("snapshot_handles avant CF2d.4-1");

    // Option 2b :
    // 1) Comparaison avec et sans AppContainer sur MP4 H.264 par la voie historique (mesures alternées,
    //    seuils D10 de `docs/LOT-D10.md:88-91` : +15 ms spawn, +20 ms ouverture, +5 ms seek).
    assert_d10_mp4_alternated_overhead(&d10_sup, &mut d10_renderer, &d10_staged.exe, &f1_mp4);

    // 2) Recette bout en bout confinée sur MP4 (référence non-régression), MOV et MKV (H.264 et HEVC)
    //    mesurés en alternance (et non par blocs), avec plafonds absolus sur chaque mesure.
    let mut targets: Vec<(&str, &Path, bool)> = vec![
        ("MP4 H.264", f1_mp4.as_path(), false),
        ("MOV H.264", f2_mov.as_path(), true),
        ("MKV H.264", f3_mkv.as_path(), true),
    ];
    if let Some((f4_mov_hevc, f5_mkv_hevc)) = &hevc_paths {
        targets.push(("MOV HEVC", f4_mov_hevc.as_path(), true));
        targets.push(("MKV HEVC", f5_mkv_hevc.as_path(), true));
    }
    let samples = measure_formats_alternated(&mut harness, &targets);
    for ((name, _, _), sample) in targets.iter().zip(samples.iter()) {
        if let Err(msg) = check_format_perf_limits(name, sample) {
            panic!("{msg}");
        }
    }

    thread::sleep(Duration::from_millis(150));
    let final_handles = current_handle_count();
    let final_snapshot = snapshot_handles().expect("snapshot_handles après CF2d.4-1");
    let delta = i64::from(final_handles) - i64::from(baseline_handles);
    assert_eq!(
        check_cf2d4_1_handle_leak_snapshot(&baseline_snapshot, &final_snapshot),
        Ok(()),
        "CF2d.4-1 : fuite de poignées côté principal (avant={baseline_handles}, après={final_handles}, delta={delta})"
    );
}
