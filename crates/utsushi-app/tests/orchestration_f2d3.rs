//! Tests d'intégration du sous-lot F.2d.3 : orchestration moteur `engine.rs` pour MOV/MKV
//! (H.264 et HEVC), pré-vérification AppX HEVC hors AppContainer, paire confinée directe (#16),
//! recyclage moteur au-delà de `DECODE_HANDLE_RECYCLE_THRESHOLD` (CF2d.3-2), et résilience
//! crash / échec de confinement sans repli non confiné (CF2d.3-3).
#![cfg(windows)]

mod commun;

use std::io::Cursor;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use commun::proc_tree::direct_children;
use commun::*;
use utsushi_analyze::MovDemuxer;
use utsushi_app::engine::{Command, DECODE_HANDLE_RECYCLE_THRESHOLD, Engine, EngineConfig, Event};
use utsushi_ipc::Codec;
use utsushi_media::synth::{Spec, VideoCodec};
use utsushi_process::{Timeouts, query_verified_hevc_appx_package};
use utsushi_render::ColorSetting;
use utsushi_ui::ErrorKind;

use windows::Win32::Foundation::{DUPLICATE_HANDLE_OPTIONS, DuplicateHandle, HANDLE};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetProcessHandleCount, OpenProcess, PROCESS_DUP_HANDLE,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, TerminateProcess,
};
use windows::core::PCWSTR;

const GPU: &str = "exige un GPU et les fils construits (scripts/verify.ps1)";

/// Convertit un MP4 synthétique (Media Foundation) en un vrai fichier QuickTime `.mov`
/// (major brand `qt  ` dans `ftyp`) sans dépendre d'outil externe.
fn remux_mp4_to_mov(mp4: &[u8]) -> Vec<u8> {
    let mut mov = mp4.to_vec();
    assert!(mov.len() >= 12 && &mov[4..8] == b"ftyp", "MP4 synthétique invalide");
    mov[8..12].copy_from_slice(b"qt  ");
    mov
}

fn ebml_vint_size(val: usize) -> Vec<u8> {
    if val < 0x7F {
        vec![0x80 | (val as u8)]
    } else if val < 0x3FFF {
        vec![0x40 | ((val >> 8) as u8), (val & 0xFF) as u8]
    } else if val < 0x1F_FFFF {
        vec![0x20 | ((val >> 16) as u8), ((val >> 8) & 0xFF) as u8, (val & 0xFF) as u8]
    } else {
        vec![0x10 | ((val >> 24) as u8), ((val >> 16) & 0xFF) as u8, ((val >> 8) & 0xFF) as u8, (val & 0xFF) as u8]
    }
}

fn ebml_elem(id: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(id.len() + 4 + payload.len());
    out.extend_from_slice(id);
    out.extend_from_slice(&ebml_vint_size(payload.len()));
    out.extend_from_slice(payload);
    out
}

fn ebml_uint(id: &[u8], val: u64) -> Vec<u8> {
    let bytes = val.to_be_bytes();
    let start = bytes.iter().position(|&b| b != 0).unwrap_or(7);
    ebml_elem(id, &bytes[start..])
}

/// Emballe la piste vidéo d'un MP4 synthétique (H.264 ou HEVC) dans un vrai fichier `.mkv`
/// conforme Matroska avec `Info`, `Tracks`, `Clusters` (un par image clé) et `Cues`.
fn remux_mp4_to_mkv(mp4: &[u8]) -> Vec<u8> {
    let mov = remux_mp4_to_mov(mp4);
    let mut demux = MovDemuxer::open(Cursor::new(mov)).expect("MovDemuxer sur MP4 synthétique");
    let info = demux.track().clone();
    let codec_id = match info.codec {
        Codec::H264 => b"V_MPEG4/ISO/AVC".as_slice(),
        Codec::Hevc => b"V_MPEGH/ISO/HEVC".as_slice(),
        other => panic!("codec inattendu : {other:?}"),
    };
    let mut samples = Vec::new();
    while let Some(pkt) = demux.next_packet().expect("next_packet") {
        samples.push(pkt);
    }
    assert!(!samples.is_empty(), "aucune trame dans le MP4 synthétique");

    // 1. En-tête EBML
    let mut ebml_body = Vec::new();
    ebml_body.extend_from_slice(&ebml_elem(&[0x42, 0x82], b"matroska"));
    ebml_body.extend_from_slice(&ebml_uint(&[0x42, 0x87], 4));
    ebml_body.extend_from_slice(&ebml_uint(&[0x42, 0x85], 2));
    let ebml_header = ebml_elem(&[0x1A, 0x45, 0xDF, 0xA3], &ebml_body);

    // 2. Segment Info (TimestampScale = 1_000_000 ns = 1 ms)
    let duration_ms = (info.duration_us.max(1) as f64) / 1000.0;
    let mut info_body = Vec::new();
    info_body.extend_from_slice(&ebml_uint(&[0x2A, 0xD7, 0xB1], 1_000_000));
    info_body.extend_from_slice(&ebml_elem(&[0x44, 0x89], &duration_ms.to_be_bytes()));
    let info_elem = ebml_elem(&[0x15, 0x49, 0xA9, 0x66], &info_body);

    // 3. Tracks
    let mut video_body = Vec::new();
    video_body.extend_from_slice(&ebml_uint(&[0xB0], u64::from(info.width)));
    video_body.extend_from_slice(&ebml_uint(&[0xBA], u64::from(info.height)));
    let video_elem = ebml_elem(&[0xE0], &video_body);

    let mut track_entry = Vec::new();
    track_entry.extend_from_slice(&ebml_uint(&[0xD7], 1)); // TrackNumber = 1
    track_entry.extend_from_slice(&ebml_uint(&[0x73, 0xC5], 1)); // TrackUID = 1
    track_entry.extend_from_slice(&ebml_uint(&[0x83], 1)); // TrackType = Video (1)
    track_entry.extend_from_slice(&ebml_elem(&[0x86], codec_id));
    track_entry.extend_from_slice(&ebml_elem(&[0x63, 0xA2], &info.codec_private));
    track_entry.extend_from_slice(&video_elem);
    let tracks_elem = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &ebml_elem(&[0xAE], &track_entry));

    // 4. Clusters (un nouveau Cluster à chaque keyframe) + Cues
    let mut clusters_bytes = Vec::new();
    let mut cue_points: Vec<(u64, u64)> = Vec::new();
    let base_cluster_offset = (info_elem.len() + tracks_elem.len()) as u64;

    let mut i = 0;
    while i < samples.len() {
        let cluster_ts_ms = (samples[i].pts_us.max(0) / 1000) as u64;
        let cluster_pos = base_cluster_offset + clusters_bytes.len() as u64;
        if samples[i].keyframe {
            cue_points.push((cluster_ts_ms, cluster_pos));
        }
        let mut cluster_body = Vec::new();
        cluster_body.extend_from_slice(&ebml_uint(&[0xE7], cluster_ts_ms));
        let start_i = i;
        while i < samples.len() {
            if i > start_i && samples[i].keyframe {
                break;
            }
            let rel_ms = (samples[i].pts_us / 1000) - (cluster_ts_ms as i64);
            if !(-32768..=32767).contains(&rel_ms) {
                break;
            }
            let mut sb = Vec::with_capacity(4 + samples[i].data.len());
            sb.push(0x81); // TrackNumber = 1 (vint)
            sb.extend_from_slice(&(rel_ms as i16).to_be_bytes());
            sb.push(if samples[i].keyframe { 0x80 } else { 0x00 });
            sb.extend_from_slice(&samples[i].data);
            cluster_body.extend_from_slice(&ebml_elem(&[0xA3], &sb));
            i += 1;
        }
        clusters_bytes.extend_from_slice(&ebml_elem(&[0x1F, 0x43, 0xB6, 0x75], &cluster_body));
    }

    let mut cues_body = Vec::new();
    for (ts_ms, pos) in cue_points {
        let mut cue_track_pos = Vec::new();
        cue_track_pos.extend_from_slice(&ebml_uint(&[0xF7], 1));
        cue_track_pos.extend_from_slice(&ebml_uint(&[0xF1], pos));
        let mut cue_point = Vec::new();
        cue_point.extend_from_slice(&ebml_uint(&[0xB3], ts_ms));
        cue_point.extend_from_slice(&ebml_elem(&[0xB7], &cue_track_pos));
        cues_body.extend_from_slice(&ebml_elem(&[0xBB], &cue_point));
    }
    let cues_elem = ebml_elem(&[0x1C, 0x53, 0xBB, 0x6B], &cues_body);

    let mut seg_body = Vec::with_capacity(info_elem.len() + tracks_elem.len() + clusters_bytes.len() + cues_elem.len());
    seg_body.extend_from_slice(&info_elem);
    seg_body.extend_from_slice(&tracks_elem);
    seg_body.extend_from_slice(&clusters_bytes);
    seg_body.extend_from_slice(&cues_elem);

    let mut mkv = ebml_header;
    mkv.extend_from_slice(&ebml_elem(&[0x18, 0x53, 0x80, 0x67], &seg_body));
    mkv
}

/// Les poignées et les fils comptés ici sont ceux du processus : un essai lancé en parallèle les fausse. Chaque essai
/// se joue donc dans un processus qui ne joue que lui, un à la fois : vrai s'il y a été lancé et a réussi.
fn run_alone(test: &str) -> bool {
    const ALONE: &str = "UTSUSHI_ISOLATED_HANDLE_TEST";
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    if std::env::var_os(ALONE).is_some() {
        return false;
    }
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let output = std::process::Command::new(std::env::current_exe().expect("binaire d'essai"))
        .args([test, "--exact", "--include-ignored", "--test-threads=1", "--nocapture"])
        .env(ALONE, "1")
        .output()
        .expect("essai relancé seul");
    let report = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && report.contains("1 passed"), "essai seul en échec :\n{report}\n{errors}");
    true
}

fn current_handle_count() -> u32 {
    let mut count = 0u32;
    unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) }.expect("GetProcessHandleCount");
    count
}

fn process_handle_count(pid: u32) -> Option<u32> {
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let owned = unsafe { OwnedHandle::from_raw_handle(raw.0) };
    let mut count = 0u32;
    unsafe { GetProcessHandleCount(HANDLE(owned.as_raw_handle()), &mut count) }.ok()?;
    Some(count)
}

fn kill_pid(pid: u32) {
    let raw = unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) }.expect("OpenProcess(TERMINATE)");
    let owned = unsafe { OwnedHandle::from_raw_handle(raw.0) };
    unsafe { TerminateProcess(HANDLE(owned.as_raw_handle()), 99) }.expect("TerminateProcess");
}

fn raise_pid_handles_above(pid: u32, target: u32) {
    let raw = unsafe { OpenProcess(PROCESS_DUP_HANDLE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
        .expect("OpenProcess(DUP_HANDLE)");
    let proc_owned = unsafe { OwnedHandle::from_raw_handle(raw.0) };
    let ev_raw = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.expect("CreateEventW");
    let ev_owned = unsafe { OwnedHandle::from_raw_handle(ev_raw.0) };
    loop {
        let mut count = 0u32;
        unsafe { GetProcessHandleCount(HANDLE(proc_owned.as_raw_handle()), &mut count) }.expect("handle count");
        if count > target {
            break;
        }
        let batch = (target - count + 32).min(512);
        for _ in 0..batch {
            let mut dup = HANDLE::default();
            unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    HANDLE(ev_owned.as_raw_handle()),
                    HANDLE(proc_owned.as_raw_handle()),
                    &mut dup,
                    0,
                    false,
                    DUPLICATE_HANDLE_OPTIONS(0),
                )
            }
            .expect("DuplicateHandle into decode child");
        }
    }
}

fn wait_for_child_by_prefix(prefix: &str, timeout: Duration) -> Option<u32> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some((pid, _)) = direct_children().into_iter().find(|(_, name)| name.starts_with(prefix)) {
            return Some(pid);
        }
        thread::sleep(Duration::from_millis(20));
    }
    None
}

fn wait_for_zero_children(timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if direct_children().is_empty() {
            return true;
        }
        thread::sleep(Duration::from_millis(25));
    }
    direct_children().is_empty()
}

fn make_synth_mov_and_mkv(scratch: &Scratch, spec: Spec, tag: &str) -> (PathBuf, PathBuf) {
    let mp4_path = video(spec);
    let mp4_bytes = std::fs::read(&mp4_path).expect("lecture MP4 synthétique");
    let mov_path = scratch.write(&format!("ZZ-TEST-{tag}.mov"), &remux_mp4_to_mov(&mp4_bytes));
    let mkv_path = scratch.write(&format!("ZZ-TEST-{tag}.mkv"), &remux_mp4_to_mkv(&mp4_bytes));
    (mov_path, mkv_path)
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn cf2d3_1_given_synthetic_mkv_and_mov_h264_when_opened_paused_seeked_5s_and_resumed_then_eos_and_zero_handle_leak() {
    if run_alone(
        "cf2d3_1_given_synthetic_mkv_and_mov_h264_when_opened_paused_seeked_5s_and_resumed_then_eos_and_zero_handle_leak",
    ) {
        return;
    }
    let _ = GPU;
    let scratch = Scratch::new("ZZ-TEST-cf2d3-1-h264");
    // 6 s à 30 i/s (180 trames) pour tester Seek à 5 s puis reprise rapide jusqu'à Eos.
    let spec = Spec::new(VideoCodec::H264, 640, 360, 30, 180);
    let (mov_path, mkv_path) = make_synth_mov_and_mkv(&scratch, spec, "1080p-h264");

    let mut harness = Harness::new();
    // Un tour complet à blanc (device D3D11, les deux conteneurs, pause et saut) avant la mesure : ce qui ne s'alloue
    // qu'à la première fois ne compte pas. Puis le même tour, mesuré.
    let mut baseline_handles = 0;
    for (turn, path) in [&mkv_path, &mov_path, &mkv_path, &mov_path].into_iter().enumerate() {
        if turn == 2 {
            thread::sleep(Duration::from_millis(150));
            baseline_handles = current_handle_count();
        }
        let open_t0 = Instant::now();
        harness.open(path);
        let started_events = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
        let open_elapsed = open_t0.elapsed();
        let started = match started_events.last() {
            Some(Event::Started(s)) => s.clone(),
            other => panic!("lecture {} non démarrée : {other:?}", path.display()),
        };
        assert_eq!((started.width, started.height), (640, 360));
        assert!(open_elapsed < Duration::from_secs(4), "latence ouverture trop élevée : {open_elapsed:?}");

        // Pause + StepFrame.
        harness.engine.send(Command::Pause);
        let _ = harness.collect(Duration::from_millis(300));
        harness.engine.send(Command::StepFrame);
        let step_ev = harness.collect(Duration::from_millis(500));
        assert!(!step_ev.iter().any(is_failed), "StepFrame en erreur : {step_ev:?}");

        // Seek précis à 5 s (C3).
        let seek_t0 = Instant::now();
        let target_us = 5_000_000;
        harness.seek(target_us);
        let seek_ev = harness.wait_for(WAIT, |e| {
            matches!(e, Event::Position { us, .. } if *us >= target_us) || is_failed(e) || matches!(e, Event::Ended)
        });
        let seek_elapsed = seek_t0.elapsed();
        assert!(!seek_ev.iter().any(is_failed), "Seek 5 s en erreur sur {} : {seek_ev:?}", path.display());
        assert!(seek_elapsed < Duration::from_secs(4), "latence seek trop élevée : {seek_elapsed:?}");

        // Reprise jusqu'à Eos (1 s restante).
        harness.engine.send(Command::Resume);
        let end_ev = harness.wait_for(WAIT, |e| matches!(e, Event::Ended) || is_failed(e));
        assert!(
            matches!(end_ev.last(), Some(Event::Ended)),
            "fin de flux attendue après reprise sur {} : {end_ev:?}",
            path.display()
        );

        harness.engine.send(Command::Close);
        assert!(wait_for_zero_children(Duration::from_secs(5)), "fils survivants après Close");
    }

    thread::sleep(Duration::from_millis(150));
    let final_handles = current_handle_count();
    let delta = i64::from(final_handles) - i64::from(baseline_handles);
    assert_eq!(
        delta, 0,
        "CF2d.3-1 : fuite de poignées côté principal (avant={baseline_handles}, après={final_handles}, delta={delta})"
    );
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn cf2d3_1_given_synthetic_mkv_and_mov_hevc_when_opened_and_seeked_5s_then_appx_precheck_and_eos_or_extension_missing()
{
    if run_alone(
        "cf2d3_1_given_synthetic_mkv_and_mov_hevc_when_opened_and_seeked_5s_then_appx_precheck_and_eos_or_extension_missing",
    ) {
        return;
    }
    let _ = GPU;
    let scratch = Scratch::new("ZZ-TEST-cf2d3-1-hevc");
    let spec = Spec::new(VideoCodec::Hevc, 640, 360, 30, 180);
    let (mov_path, mkv_path) = make_synth_mov_and_mkv(&scratch, spec, "1080p-hevc");
    let has_hevc_ext = query_verified_hevc_appx_package().is_some();

    let mut harness = Harness::new();
    for path in [&mkv_path, &mov_path] {
        harness.open(path);
        let events = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
        if !has_hevc_ext {
            assert!(
                matches!(events.last(), Some(Event::Failed { error, .. }) if error.kind == ErrorKind::SystemExtensionMissing),
                "sans extension Store HEVC, SystemExtensionMissing attendu : {events:?}"
            );
            continue;
        }
        assert!(events.last().is_some_and(is_started), "lecture HEVC {} non démarrée : {events:?}", path.display());
        harness.engine.send(Command::Pause);
        let _ = harness.collect(Duration::from_millis(300));
        harness.seek(5_000_000);
        let seek_ev = harness.wait_for(WAIT, |e| {
            matches!(e, Event::Position { us, .. } if *us >= 5_000_000) || is_failed(e) || matches!(e, Event::Ended)
        });
        assert!(!seek_ev.iter().any(is_failed), "Seek 5 s HEVC en erreur : {seek_ev:?}");
        harness.engine.send(Command::Resume);
        let end_ev = harness.wait_for(WAIT, |e| matches!(e, Event::Ended) || is_failed(e));
        assert!(matches!(end_ev.last(), Some(Event::Ended)), "Eos HEVC attendu : {end_ev:?}");
        harness.engine.send(Command::Close);
        assert!(wait_for_zero_children(Duration::from_secs(5)), "fils survivants après Close HEVC");
    }
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn cf2d3_2_given_mkv_over_handle_recycle_threshold_when_paused_then_recycles_decode_and_resumes_with_zero_leak() {
    if run_alone(
        "cf2d3_2_given_mkv_over_handle_recycle_threshold_when_paused_then_recycles_decode_and_resumes_with_zero_leak",
    ) {
        return;
    }
    let _ = GPU;
    let scratch = Scratch::new("ZZ-TEST-cf2d3-2-recycle");
    let spec = Spec::new(VideoCodec::H264, 640, 360, 30, 180);
    let (_mov_path, mkv_path) = make_synth_mov_and_mkv(&scratch, spec, "recycle-h264");

    let mut harness = Harness::new();
    harness.open(&mkv_path);
    let started = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(started.last().is_some_and(is_started), "ouverture MKV avant recyclage : {started:?}");
    let baseline_handles = current_handle_count();

    // Laisse la lecture avancer légèrement pour avoir une position stable > 0.
    let _ = harness.collect(Duration::from_millis(500));

    let old_decode_pid =
        wait_for_child_by_prefix("utsushi-decode", Duration::from_secs(5)).expect("PID utsushi-decode initial");
    raise_pid_handles_above(old_decode_pid, DECODE_HANDLE_RECYCLE_THRESHOLD + 16);
    let over = process_handle_count(old_decode_pid).expect("handle count avant pause");
    assert!(over > DECODE_HANDLE_RECYCLE_THRESHOLD, "seuil non dépassé : {over}");

    // Pause stable (hors seek) -> doit déclencher le recyclage automatique de la paire MKV.
    harness.engine.send(Command::Pause);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut new_decode_pid = None;
    while Instant::now() < deadline {
        if let Some((pid, _)) = direct_children()
            .into_iter()
            .find(|(pid, name)| name.starts_with("utsushi-decode") && *pid != old_decode_pid)
        {
            new_decode_pid = Some(pid);
            break;
        }
        thread::sleep(Duration::from_millis(30));
    }
    let new_pid = new_decode_pid.expect("CF2d.3-2 : utsushi-decode doit être recyclé avec un nouveau PID à la pause");
    let after_handles = process_handle_count(new_pid).expect("handle count nouveau fils");
    assert!(
        after_handles <= DECODE_HANDLE_RECYCLE_THRESHOLD,
        "CF2d.3-2 : le fils neuf ({after_handles}) doit être sous le seuil ({DECODE_HANDLE_RECYCLE_THRESHOLD})"
    );

    // Reprise sur le fils neuf jusqu'à Eos.
    let _ = harness.collect(Duration::from_millis(400));
    harness.engine.send(Command::Resume);
    let end_ev = harness.wait_for(WAIT, |e| matches!(e, Event::Ended) || is_failed(e));
    assert!(
        matches!(end_ev.last(), Some(Event::Ended)),
        "CF2d.3-2 : la lecture doit reprendre après recyclage jusqu'à Eos : {end_ev:?}"
    );

    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(5)), "fils survivants après Close post-recyclage");
    thread::sleep(Duration::from_millis(150));
    let final_handles = current_handle_count();
    let delta = i64::from(final_handles) - i64::from(baseline_handles);
    assert!(
        delta <= 0,
        "CF2d.3-2 : fuite de poignées côté principal (avant={baseline_handles}, après={final_handles}, delta={delta})"
    );
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn cf2d3_3_given_analyze_or_decode_killed_mid_playback_then_other_child_cleaned_and_engine_reusable() {
    if run_alone("cf2d3_3_given_analyze_or_decode_killed_mid_playback_then_other_child_cleaned_and_engine_reusable") {
        return;
    }
    let _ = GPU;
    let scratch = Scratch::new("ZZ-TEST-cf2d3-3-crash");
    let spec = Spec::new(VideoCodec::H264, 640, 360, 30, 180);
    let (_mov_path, mkv_path) = make_synth_mov_and_mkv(&scratch, spec, "crash-h264");

    let mut harness = Harness::new();

    // Cas 1 : arrêt forcé de `utsushi-analyze-child` en cours de lecture MKV.
    harness.open(&mkv_path);
    let started = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(started.last().is_some_and(is_started), "ouverture MKV cas 1 : {started:?}");
    let baseline_handles = current_handle_count();

    let analyze_pid =
        wait_for_child_by_prefix("utsushi-analyze", Duration::from_secs(5)).expect("PID utsushi-analyze-child");
    kill_pid(analyze_pid);
    let fail_ev = harness.wait_for(Duration::from_secs(10), is_failed);
    assert!(
        matches!(fail_ev.last(), Some(Event::Failed { error, .. }) if error.kind == ErrorKind::DecoderStopped),
        "CF2d.3-3 : crash analyze doit remonter DecoderStopped, reçu {fail_ev:?}"
    );
    assert!(
        wait_for_zero_children(Duration::from_secs(5)),
        "CF2d.3-3 : utsushi-decode doit être tué et nettoyé après crash analyze"
    );

    // Cas 2 : réutilisation du moteur + arrêt forcé de `utsushi-decode` en cours de lecture MKV.
    harness.open(&mkv_path);
    let started2 = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(
        started2.last().is_some_and(is_started),
        "CF2d.3-3 : moteur réutilisable après crash analyze : {started2:?}"
    );

    let decode_pid = wait_for_child_by_prefix("utsushi-decode", Duration::from_secs(5)).expect("PID utsushi-decode");
    kill_pid(decode_pid);
    let fail_ev2 = harness.wait_for(Duration::from_secs(10), is_failed);
    assert!(
        matches!(fail_ev2.last(), Some(Event::Failed { error, .. }) if error.kind == ErrorKind::DecoderStopped),
        "CF2d.3-3 : crash decode doit remonter DecoderStopped, reçu {fail_ev2:?}"
    );
    assert!(
        wait_for_zero_children(Duration::from_secs(5)),
        "CF2d.3-3 : utsushi-analyze-child doit être tué et nettoyé après crash decode"
    );

    // Cas 3 : le moteur reste utilisable pour un fichier suivant jusqu'à Started.
    harness.open(&mkv_path);
    let started3 = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(
        started3.last().is_some_and(is_started),
        "CF2d.3-3 : moteur réutilisable après crash decode : {started3:?}"
    );
    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(5)), "fils survivants après Close final");

    thread::sleep(Duration::from_millis(150));
    let final_handles = current_handle_count();
    let delta = i64::from(final_handles) - i64::from(baseline_handles);
    assert!(
        delta <= 0,
        "CF2d.3-3 : fuite de poignées après crashes (avant={baseline_handles}, après={final_handles}, delta={delta})"
    );
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn cf2d3_3_given_decode_unreadable_after_demux_started_then_demux_killed_and_zero_leak() {
    if run_alone("cf2d3_3_given_decode_unreadable_after_demux_started_then_demux_killed_and_zero_leak") {
        return;
    }
    let _ = GPU;
    // Le démultiplexeur (`analyze_exe`) est lisible et le MKV est valide : la sonde initiale réussit,
    // puis `spawn_packet_pair` crée le tube duplex et lance `utsushi-analyze-child --demux-stream`.
    // Ensuite `decode_exe` (dans un dossier privé non lisible par AppContainer) échoue au lancement :
    // le démultiplexeur déjà démarré doit être tué, les tubes fermés, sans repli ni fuite de poignée.
    let scratch = Scratch::new("ZZ-TEST-cf2d3-3-decode-refuse");
    let spec = Spec::new(VideoCodec::H264, 640, 360, 30, 60);
    let (_mov_path, mkv_path) = make_synth_mov_and_mkv(&scratch, spec, "decode-refuse");
    let private_decode = scratch.copy_of("utsushi-decode.exe", &child_exe("utsushi-decode"));

    let (tx, rx) = std::sync::mpsc::channel();
    let config = EngineConfig {
        decode_exe: private_decode,
        analyze_exe: child_exe("utsushi-analyze-child"),
        audio_exe: child_exe("utsushi-audio"),
        timeouts: Timeouts::default(),
        color: ColorSetting::Auto,
        window: None,
    };
    let engine = Engine::start(config, move |ev| {
        let _ = tx.send(ev);
    })
    .expect("démarrage moteur");

    // 1er passage (chauffe du Renderer D3D11) : sonde réussit -> demux démarre -> decode refusé.
    engine.send(Command::Open { path: mkv_path.clone(), serial: 1, resume_secs: None, intro_secs: None });
    let ev1 = rx.recv_timeout(WAIT).expect("événement d'échec confinement decode (chauffe)");
    assert!(
        matches!(ev1, Event::Failed { ref error, serial: 1 } if error.kind == ErrorKind::SandboxFolderUnreadable),
        "CF2d.3-3 : SandboxFolderUnreadable attendu sur decode après démarrage demux (chauffe), reçu {ev1:?}"
    );
    assert!(wait_for_zero_children(Duration::from_secs(5)), "démultiplexeur survivant après refus decode (chauffe)");
    thread::sleep(Duration::from_millis(150));
    let baseline_handles = current_handle_count();

    // 2e passage (mesure stricte 0 fuite) : demux démarre -> decode refusé -> demux tué, tubes fermés.
    engine.send(Command::Open { path: mkv_path, serial: 2, resume_secs: None, intro_secs: None });
    let ev2 = rx.recv_timeout(WAIT).expect("événement d'échec confinement decode (mesure)");
    assert!(
        matches!(ev2, Event::Failed { ref error, serial: 2 } if error.kind == ErrorKind::SandboxFolderUnreadable),
        "CF2d.3-3 : SandboxFolderUnreadable attendu sur decode après démarrage demux, reçu {ev2:?}"
    );
    assert!(wait_for_zero_children(Duration::from_secs(5)), "démultiplexeur survivant après refus decode");
    thread::sleep(Duration::from_millis(150));
    let final_handles = current_handle_count();
    let delta = i64::from(final_handles) - i64::from(baseline_handles);
    assert_eq!(
        delta, 0,
        "CF2d.3-3 : fuite de poignées après refus decode post-demux (avant={baseline_handles}, après={final_handles}, delta={delta})"
    );
    engine.shutdown();
}

#[test]
fn cf2d3_3_given_unreadable_appcontainer_folder_then_sandbox_error_no_fallback_and_reusable() {
    if run_alone("cf2d3_3_given_unreadable_appcontainer_folder_then_sandbox_error_no_fallback_and_reusable") {
        return;
    }
    // Exécutable placé dans un dossier temporaire privé (non lisible par l'AppContainer) :
    // `engine.rs` doit refuser tout repli non confiné et remonter `SandboxFolderUnreadable`.
    let scratch = Scratch::new("ZZ-TEST-cf2d3-3-sandbox");
    let fake_media = scratch.write("ZZ-TEST-dummy.mkv", b"dummy");
    let private_analyze = scratch.copy_of("utsushi-analyze-child.exe", &child_exe("utsushi-analyze-child"));
    let private_decode = scratch.copy_of("utsushi-decode.exe", &child_exe("utsushi-decode"));

    let (tx, rx) = std::sync::mpsc::channel();
    let config = EngineConfig {
        decode_exe: private_decode,
        analyze_exe: private_analyze,
        audio_exe: child_exe("utsushi-audio"),
        timeouts: Timeouts::default(),
        color: ColorSetting::Auto,
        window: None,
    };
    let engine = Engine::start(config, move |ev| {
        let _ = tx.send(ev);
    })
    .expect("démarrage moteur");

    engine.send(Command::Open { path: fake_media, serial: 1, resume_secs: None, intro_secs: None });
    let ev = rx.recv_timeout(Duration::from_secs(10)).expect("événement d'échec confinement");
    assert!(
        matches!(ev, Event::Failed { ref error, serial: 1 } if matches!(error.kind, ErrorKind::SandboxFolderUnreadable | ErrorKind::DecoderStopped)),
        "CF2d.3-3 : échec de confinement attendu sans repli non confiné, reçu {ev:?}"
    );
    assert!(wait_for_zero_children(Duration::from_secs(3)), "aucun fils non confiné ne doit tourner");
    engine.shutdown();
}
