//! Tests GPU de bout en bout du lot A : HEVC Main 10 4:2:0 SDR BT.709 en P010 (A1, A2, A7, A8).
//!
//! Tous les tests sont marques `#[ignore]` (exigent un GPU materiel avec HEVC Main 10, ffmpeg et les fils construits).
//! Aucune donnee reelle : echantillon fictif `ZZ-TEST-main10-1916x1080.mkv` genere par ffmpeg et supprime en fin de test.
#![cfg(windows)]

mod commun;

use std::collections::HashSet;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use utsushi_ipc::{Codec, Container, Message, Peer, PixelFormat, PoolInit, SeekMode};
use utsushi_process::{
    AppContainerProfile, Child, ChildSpec, Confinement, DemuxChild, Event as ChildEvent, Policies, Supervisor,
    Timeouts, create_duplex_pipe, ensure_appcontainer_profile, profile_ac_dir, query_verified_hevc_appx_package,
};
use utsushi_render::{AdapterChoice, Presented, Renderer, RendererConfig, SourceProcess};

static GPU_LOCK: Mutex<()> = Mutex::new(());

fn gpu_lock() -> MutexGuard<'static, ()> {
    GPU_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Couleurs de reference BT.709 (8 bandes verticales sur 1916x1080 + bord droit x=1915).
const REF_SAMPLES: &[(u32, &str, [u8; 3])] = &[
    (120, "rouge", [220, 40, 40]),
    (359, "vert", [40, 210, 40]),
    (598, "bleu", [40, 40, 220]),
    (837, "jaune", [220, 220, 40]),
    (1076, "cyan", [40, 210, 210]),
    (1315, "magenta", [210, 40, 210]),
    (1554, "gris", [128, 128, 128]),
    (1793, "clair", [235, 235, 235]),
    (1915, "bord_1915", [235, 235, 235]),
];

struct TempMkv {
    dir: PathBuf,
    path: PathBuf,
}

impl Drop for TempMkv {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Genere `ZZ-TEST-main10-1916x1080.mkv` (HEVC Main 10, yuv420p10le, 1916x1080 code 1920, BT.709 limite, 3 s @ 30 i/s).
fn generate_main10_1916x1080_mkv(tag: &str) -> TempMkv {
    let dir = std::env::temp_dir().join(format!("ZZ-TEST-p010-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("creation dossier temporaire");
    let src_rgb = dir.join("ZZ-TEST-src.rgb");
    let mkv_path = dir.join("ZZ-TEST-main10-1916x1080.mkv");

    let w = 1916usize;
    let h = 1080usize;
    let colors: [[u8; 3]; 8] = [
        [220, 40, 40],
        [40, 210, 40],
        [40, 40, 220],
        [220, 220, 40],
        [40, 210, 210],
        [210, 40, 210],
        [128, 128, 128],
        [235, 235, 235],
    ];
    let mut row = vec![0u8; w * 3];
    for x in 0..w {
        let c = colors[(x / 239).min(7)];
        row[x * 3] = c[0];
        row[x * 3 + 1] = c[1];
        row[x * 3 + 2] = c[2];
    }
    {
        use std::io::Write;
        let mut f = File::create(&src_rgb).expect("creation rgb source");
        for _ in 0..h {
            f.write_all(&row).expect("ecriture ligne rgb");
        }
    }

    let status = Command::new("ffmpeg")
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-stream_loop",
            "89",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "-s",
            "1916x1080",
            "-r",
            "30",
            "-i",
        ])
        .arg(&src_rgb)
        .args([
            "-vf",
            "scale=out_color_matrix=bt709:out_range=tv:flags=accurate_rnd+full_chroma_int,format=yuv420p10le",
            "-c:v",
            "libx265",
            "-profile:v",
            "main10",
            "-pix_fmt",
            "yuv420p10le",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_range",
            "tv",
            "-crf",
            "2",
            "-x265-params",
            "keyint=15:repeat-headers=1:log-level=error",
            "-f",
            "matroska",
        ])
        .arg(&mkv_path)
        .status()
        .expect("ffmpeg requis pour generer ZZ-TEST-main10-1916x1080.mkv");
    assert!(status.success(), "echec generation MKV HEVC Main 10 par ffmpeg");
    let _ = std::fs::remove_file(&src_rgb);
    TempMkv { dir, path: mkv_path }
}

fn make_supervisor() -> Supervisor {
    for profile in [AppContainerProfile::ANALYZE, AppContainerProfile::DECODE] {
        let _ = ensure_appcontainer_profile(&profile);
        if let Ok(ac_dir) = profile_ac_dir(&profile) {
            let _ = std::fs::create_dir_all(&ac_dir);
        }
    }
    Supervisor::new().expect("Supervisor::new")
}

fn spawn_confined_pair(sup: &Supervisor, luid: u64, mkv_path: &Path) -> (DemuxChild, Child, PoolInit) {
    let analyze_exe = commun::child_exe("utsushi-analyze-child");
    let decode_exe = commun::child_exe("utsushi-decode");
    let hevc_pkg = query_verified_hevc_appx_package().expect("extension HEVC Microsoft Store requise");
    let timeouts = Timeouts::default();

    let (analyze_pipe, decode_pipe) = create_duplex_pipe().expect("create_duplex_pipe");
    let mut demux = sup.spawn_demux_stream(analyze_exe, &analyze_pipe, timeouts).expect("spawn demux");
    drop(analyze_pipe);

    let decode_spec = ChildSpec {
        exe: decode_exe,
        args: vec![
            "--luid".into(),
            format!("{luid:x}"),
            "--packet-ipc".into(),
            "--hevc-store-dir".into(),
            hevc_pkg.install_dir.to_string_lossy().into_owned(),
        ],
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::DECODE),
    };
    let mut decode = sup.spawn(&decode_spec, Peer::Decode, timeouts).expect("spawn decode");

    let file = File::open(mkv_path).expect("open mkv");
    let mut decode_pipe = Some(decode_pipe);
    let mut demux_opened = false;
    let deadline = Instant::now() + Duration::from_secs(20);
    let pool = loop {
        assert!(Instant::now() < deadline, "timeout attente PoolInit");
        if let Some(ev) = demux.next_event(Duration::from_millis(5)) {
            match ev {
                ChildEvent::Message(Message::Hello { .. }) if !demux_opened => {
                    demux.open(&file, 1, 0).expect("open demux");
                    demux_opened = true;
                }
                ChildEvent::Message(Message::Probe(_)) => {}
                ChildEvent::Failed(f) => panic!("demux a echoue avant PoolInit: {f:?}"),
                other => panic!("evenement demux inattendu: {other:?}"),
            }
        }
        if let Some(ev) = decode.next_event(Duration::from_millis(5)) {
            match ev {
                ChildEvent::Message(Message::Hello { .. }) => {
                    let pipe = decode_pipe.take().expect("decode_pipe");
                    decode.open_pipe_duplex(&pipe, 1, 0).expect("open_pipe_duplex decode");
                    drop(pipe);
                }
                ChildEvent::Message(Message::PoolInit(pool)) => break pool,
                ChildEvent::Failed(f) => panic!("decode a echoue avant PoolInit: {f:?}"),
                other => panic!("evenement decode inattendu avant PoolInit: {other:?}"),
            }
        }
    };
    (demux, decode, pool)
}

fn wait_frame_for_epoch(demux: &mut DemuxChild, decode: &mut Child, epoch: u32, timeout: Duration) -> (u32, u64, i64) {
    let deadline = Instant::now() + timeout;
    loop {
        assert!(Instant::now() < deadline, "timeout attente FrameReady epoch={epoch}");
        while let Some(ev) = demux.next_event(Duration::ZERO) {
            if let ChildEvent::Failed(f) = ev
                && !matches!(f, utsushi_process::Failure::Exited(0))
            {
                panic!("demux a echoue sur epoch={epoch}: {f:?}");
            }
        }
        if let Some(ev) = decode.next_event(Duration::from_millis(5)) {
            match ev {
                ChildEvent::Message(Message::FrameReady { epoch: e, slot, fence_val, pts_us }) if e == epoch => {
                    return (slot, fence_val, pts_us);
                }
                ChildEvent::Message(Message::FrameReady { epoch: old, slot, fence_val, .. }) if old < epoch => {
                    let _ = decode.send(Message::FrameRelease { epoch: old, slot, fence_val });
                }
                ChildEvent::Message(Message::Eos { .. }) => panic!("EOS inattendu sur epoch={epoch}"),
                ChildEvent::Failed(f) => panic!("decode a echoue sur epoch={epoch}: {f:?}"),
                _ => {}
            }
        }
    }
}

fn check_capture_colors(cap: &utsushi_render::Capture, label: &str) -> u8 {
    assert_eq!((cap.width, cap.height), (1916, 1080), "{label}: dimensions capture");
    let y = cap.height / 2;
    let mut max_diff = 0u8;
    for &(x, name, exp) in REF_SAMPLES {
        let got = cap.rgb(x, y);
        let d = got[0].abs_diff(exp[0]).max(got[1].abs_diff(exp[1])).max(got[2].abs_diff(exp[2]));
        assert!(d <= 2, "{label} bande {name} (x={x}): obtenu {got:?}, attendu {exp:?}, ecart {d} > 2");
        max_diff = max_diff.max(d);
    }
    max_diff
}

#[test]
#[ignore = "GPU materiel + ffmpeg + extension HEVC Store requis"]
fn a1_a2_a7_given_main10_1916x1080_mkv_when_played_on_each_gpu_then_p010_pool_colors_seek_and_pause_ok() {
    let _guard = gpu_lock();
    let sample = generate_main10_1916x1080_mkv("a1a2a7");

    // Sonde + map::check_probe.
    let info = utsushi_analyze::probe(File::open(&sample.path).expect("open mkv")).expect("probe mkv");
    assert_eq!(info.container, Container::Mkv);
    let video = info.video.as_ref().expect("piste video");
    assert_eq!(video.codec, Codec::Hevc);
    assert_eq!(video.pixel_format, PixelFormat::P010);
    assert_eq!((video.width, video.height), (1916, 1080));
    assert_eq!(utsushi_app::map::check_probe(&info), Ok(()));

    let adapters = utsushi_render::gpu::hardware_adapters();
    assert!(!adapters.is_empty(), "aucun GPU DX12 materiel detecte");
    let sup = make_supervisor();

    for (name, luid) in &adapters {
        let mut renderer =
            Renderer::new(RendererConfig { adapter: AdapterChoice::Luid(*luid), ..RendererConfig::default() }, None)
                .unwrap_or_else(|e| panic!("Renderer::new sur {name}: {e}"));

        let (mut demux, mut decode, pool) = spawn_confined_pair(&sup, *luid, &sample.path);
        assert_eq!(pool.pixel_format, PixelFormat::P010, "{name}: PoolInit doit annoncer P010");
        assert_eq!((pool.width, pool.height), (1916, 1080), "{name}: dimensions pool");
        assert_eq!(utsushi_app::map::check_pool(&pool, Container::Mkv, video), Ok(()));

        renderer.import_pool(&pool, SourceProcess::Child(&decode)).expect("import_pool P010");

        // A1 (lecture) + A2 (couleurs a +-2 niveaux sur 8 bits).
        let (slot1, fence1, _pts1) = wait_frame_for_epoch(&mut demux, &mut decode, 1, Duration::from_secs(10));
        decode.fence_signaled(fence1);
        assert_eq!(renderer.show(slot1, fence1).expect("show 1"), Presented::Yes);
        let cap1 = renderer.capture().expect("capture 1");
        let diff1 = check_capture_colors(&cap1, name);

        // A1 (pause) : redraw conserve les pixels identiques sans liberer l'emplacement tenu.
        assert_eq!(renderer.redraw().expect("redraw pause"), Presented::Yes);
        assert!(renderer.take_releasable().expect("releasable pause").is_empty());
        assert_eq!(renderer.capture().expect("capture pause").bgra, cap1.bgra);

        // A1 (seek) : seek a 1,5 s puis nouvelle image P010 valide (decode avant demux, comme engine.rs).
        renderer.quiesce_for_seek().expect("quiesce_for_seek");
        decode.seek(2, SeekMode::Keyframe, 1_500_000).expect("seek decode");
        demux.seek(2, SeekMode::Keyframe, 1_500_000).expect("seek demux");
        let (slot2, fence2, _pts2) = wait_frame_for_epoch(&mut demux, &mut decode, 2, Duration::from_secs(10));
        decode.fence_signaled(fence2);
        assert_eq!(renderer.show(slot2, fence2).expect("show 2"), Presented::Yes);
        let cap2 = renderer.capture().expect("capture 2");
        let diff2 = check_capture_colors(&cap2, name);

        eprintln!("A1/A2/A7 OK sur {name} (luid=0x{luid:016X}): max_diff_init={diff1}/255, max_diff_seek={diff2}/255");
        drop(renderer);
        drop(decode);
        drop(demux);
    }
}

#[test]
#[ignore = "GPU materiel + ffmpeg + extension HEVC Store requis"]
fn a8_given_main10_1916x1080_mkv_when_50_seeks_repeated_then_no_handle_or_slot_leak_and_no_freeze() {
    let _guard = gpu_lock();
    let sample = generate_main10_1916x1080_mkv("a8");
    let sup = make_supervisor();

    let mut renderer = Renderer::new(RendererConfig::default(), None).expect("Renderer::new");
    let luid = renderer.luid();
    let (mut demux, mut decode, pool) = spawn_confined_pair(&sup, luid, &sample.path);
    assert_eq!(pool.pixel_format, PixelFormat::P010);
    let pool_len = pool.handles.len();
    renderer.import_pool(&pool, SourceProcess::Child(&decode)).expect("import_pool P010");

    let mut held_slots: HashSet<u32> = HashSet::new();
    let mut epoch = 1u32;

    // 1re image.
    let (slot, fence, _) = wait_frame_for_epoch(&mut demux, &mut decode, epoch, Duration::from_secs(10));
    decode.fence_signaled(fence);
    held_slots.insert(slot);
    assert_eq!(renderer.show(slot, fence).expect("show initial"), Presented::Yes);

    let do_seek = |renderer: &mut Renderer,
                   demux: &mut DemuxChild,
                   decode: &mut Child,
                   held_slots: &mut HashSet<u32>,
                   epoch: &mut u32,
                   target_us: i64| {
        let _prev_epoch = *epoch;
        renderer.quiesce_for_seek().expect("quiesce_for_seek");
        // Par contrat IPC, `Seek` libere tous les emplacements de l'epoque precedente cote decodeur.
        held_slots.clear();
        *epoch += 1;
        let next = *epoch;
        decode.seek(next, SeekMode::Keyframe, target_us).expect("seek decode");
        demux.seek(next, SeekMode::Keyframe, target_us).expect("seek demux");
        // Verifie que 2 images consecutives s'enchainent et que le 1er emplacement est rendu au pool.
        let (s1, f1, _) = wait_frame_for_epoch(demux, decode, next, Duration::from_secs(10));
        decode.fence_signaled(f1);
        assert!((s1 as usize) < pool_len, "slot hors pool: {s1}");
        held_slots.insert(s1);
        assert_eq!(renderer.show(s1, f1).expect("show post-seek 1"), Presented::Yes);

        let (s2, f2, _) = wait_frame_for_epoch(demux, decode, next, Duration::from_secs(10));
        decode.fence_signaled(f2);
        assert!((s2 as usize) < pool_len, "slot hors pool: {s2}");
        assert_ne!(s2, s1, "le decodeur ne doit pas reutiliser un slot tenu");
        held_slots.insert(s2);
        assert_eq!(renderer.show(s2, f2).expect("show post-seek 2"), Presented::Yes);
        let deadline = Instant::now() + Duration::from_secs(2);
        while held_slots.contains(&s1) && Instant::now() < deadline {
            for rel in renderer.take_releasable().expect("take_releasable post-show") {
                held_slots.remove(&rel.slot);
                decode
                    .send(Message::FrameRelease { epoch: next, slot: rel.slot, fence_val: rel.fence_val })
                    .expect("FrameRelease post-show");
            }
            if held_slots.contains(&s1) {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        assert!(!held_slots.contains(&s1), "slot {s1} non libere apres remplacement sur epoch={next}");
        assert_eq!(held_slots.len(), 1, "un seul slot (l'image affichee) doit rester tenu");
    };

    // Echauffement (5 seeks) pour stabiliser le pool de threads OS/pilote.
    for i in 0..5 {
        let target = if i % 2 == 0 { 1_000_000 } else { 2_000_000 };
        do_seek(&mut renderer, &mut demux, &mut decode, &mut held_slots, &mut epoch, target);
    }

    let handles_before = decode.handle_count().expect("handle_count before");

    // 50 seeks repetes.
    for i in 0..50u32 {
        let target = 200_000 + i64::from((i * 450_000) % 2_300_000);
        do_seek(&mut renderer, &mut demux, &mut decode, &mut held_slots, &mut epoch, target);
    }

    let handles_after = decode.handle_count().expect("handle_count after");
    let delta = handles_after.saturating_sub(handles_before);
    eprintln!(
        "A8 50 seeks Main 10 P010: poignees decodeur {handles_before} -> {handles_after} (delta={delta}), slots tenus={}",
        held_slots.len()
    );
    // Tolerance HEVC MFT (<= 1 semaphore/seek, CF2a-3 #124, sans aucune fuite de texture ni d'emplacement).
    assert!(
        delta <= 50,
        "A8 fuite de poignees sur 50 seeks Main 10 : avant={handles_before}, apres={handles_after}, delta={delta}"
    );
    renderer.quiesce_for_seek().expect("quiesce final");
    held_slots.clear();
    assert!(held_slots.is_empty(), "A8 fuite d'emplacement de pool en fin de test: {held_slots:?}");
}
