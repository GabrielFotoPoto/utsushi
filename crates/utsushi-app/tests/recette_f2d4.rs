//! Tests de recette du sous-lot F.2d.4 : activation de MOV et MKV dans le registre de formats,
//! navigation « suivant / précédent », filtre d'ouverture, messages traduits FR/EN (C104, C29)
//! et recette bout en bout MP4 + MOV + MKV (H.264 et HEVC) sous confinement AppContainer D10.
#![cfg(windows)]
#![allow(unsafe_code)]

mod commun;

use std::ffi::OsStr;
use std::io::Cursor;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use commun::{Harness, Scratch, WAIT, failure_kind, is_failed, is_started, video};
use utsushi_analyze::MovDemuxer;
use utsushi_app::engine::{Command, Event};
use utsushi_app::folder::{Direction, neighbor};
use utsushi_app::formats::{is_playable_name, playable_dialog_spec};
use utsushi_ipc::Codec;
use utsushi_media::synth::{Spec, VideoCodec};
use utsushi_process::query_verified_hevc_appx_package;
use utsushi_ui::ErrorKind;

use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

const GPU: &str = "exige un GPU et les fils construits (scripts/verify.ps1)";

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

    let mut ebml_body = Vec::new();
    ebml_body.extend_from_slice(&ebml_elem(&[0x42, 0x82], b"matroska"));
    ebml_body.extend_from_slice(&ebml_uint(&[0x42, 0x87], 4));
    ebml_body.extend_from_slice(&ebml_uint(&[0x42, 0x85], 2));
    let ebml_header = ebml_elem(&[0x1A, 0x45, 0xDF, 0xA3], &ebml_body);

    let duration_ms = (info.duration_us.max(1) as f64) / 1000.0;
    let mut info_body = Vec::new();
    info_body.extend_from_slice(&ebml_uint(&[0x2A, 0xD7, 0xB1], 1_000_000));
    info_body.extend_from_slice(&ebml_elem(&[0x44, 0x89], &duration_ms.to_be_bytes()));
    let info_elem = ebml_elem(&[0x15, 0x49, 0xA9, 0x66], &info_body);

    let mut video_body = Vec::new();
    video_body.extend_from_slice(&ebml_uint(&[0xB0], u64::from(info.width)));
    video_body.extend_from_slice(&ebml_uint(&[0xBA], u64::from(info.height)));
    let video_elem = ebml_elem(&[0xE0], &video_body);

    let mut track_entry = Vec::new();
    track_entry.extend_from_slice(&ebml_uint(&[0xD7], 1));
    track_entry.extend_from_slice(&ebml_uint(&[0x73, 0xC5], 1));
    track_entry.extend_from_slice(&ebml_uint(&[0x83], 1));
    track_entry.extend_from_slice(&ebml_elem(&[0x86], codec_id));
    track_entry.extend_from_slice(&ebml_elem(&[0x63, 0xA2], &info.codec_private));
    track_entry.extend_from_slice(&video_elem);
    let tracks_elem = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &ebml_elem(&[0xAE], &track_entry));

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
            sb.push(0x81);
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

fn current_handle_count() -> u32 {
    let mut count = 0u32;
    unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) }.expect("GetProcessHandleCount");
    count
}

fn direct_children() -> Vec<(u32, String)> {
    let me = std::process::id();
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.expect("Toolhelp snapshot");
    let _guard = unsafe { OwnedHandle::from_raw_handle(snap.0) };
    let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let mut out = Vec::new();
    if unsafe { Process32FirstW(snap, &mut entry) }.is_ok() {
        loop {
            if entry.th32ParentProcessID == me {
                let end = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..end]).to_ascii_lowercase();
                out.push((entry.th32ProcessID, name));
            }
            if unsafe { Process32NextW(snap, &mut entry) }.is_err() {
                break;
            }
        }
    }
    out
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

// --- Tests CI (sans GPU) : CF2d.4-1 (filtre et navigation) et CF2d.4-2 (messages d'erreur sans chemin) ---

#[test]
fn cf2d4_1_given_folder_with_mp4_mov_mkv_when_navigating_and_filtering_then_all_three_are_playable_in_order() {
    assert_eq!(playable_dialog_spec(), "*.mp4;*.mov;*.mkv");
    for name in ["ZZ-TEST-01.mp4", "ZZ-TEST-02.mov", "ZZ-TEST-03.mkv"] {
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
fn cf2d4_2_given_format_error_kinds_when_formatted_then_messages_are_clear_and_leak_no_path() {
    let (_, unsupported_detail) = ErrorKind::Unsupported.texts();
    assert!(
        unsupported_detail.contains("MP4")
            && unsupported_detail.contains("MKV")
            && unsupported_detail.contains("MOV")
            && unsupported_detail.contains("HEVC"),
        "détail Unsupported inattendu : {unsupported_detail}"
    );
    assert!(!unsupported_detail.contains("par exemple MKV"));

    for kind in [
        ErrorKind::Corrupt,
        ErrorKind::Unsupported,
        ErrorKind::SystemExtensionMissing,
        ErrorKind::UnsupportedProfile,
        ErrorKind::DecoderFailed,
    ] {
        let (title, detail) = kind.texts();
        assert!(!title.is_empty() && !detail.is_empty(), "{kind:?}");
        for forbidden in ["C:\\", "ZZ-TEST", ".mkv", ".mov", ".mp4"] {
            assert!(!title.contains(forbidden) && !detail.contains(forbidden), "{kind:?} contient {forbidden}");
        }
    }
}

// --- Tests GPU bout en bout (D10, D2, C3, C29) ---

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn cf2d4_1_given_folder_mp4_mov_mkv_when_navigated_paused_seeked_5s_then_played_gpu_to_eos_without_mp4_regression() {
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
    let mut playlist: Vec<PathBuf> = vec![f1_mp4.clone(), f2_mov.clone(), f3_mkv.clone()];
    if has_hevc {
        let spec_hevc = Spec::new(VideoCodec::Hevc, 640, 360, 30, 180);
        let hevc_src = video(spec_hevc);
        let hevc_bytes = std::fs::read(&hevc_src).expect("lecture MP4 HEVC synthétique");
        let f4_mov_hevc = scratch.write("ZZ-TEST-04-hevc.mov", &remux_mp4_to_mov(&hevc_bytes));
        let f5_mkv_hevc = scratch.write("ZZ-TEST-05-hevc.mkv", &remux_mp4_to_mkv(&hevc_bytes));
        playlist.push(f4_mov_hevc);
        playlist.push(f5_mkv_hevc);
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
    // Chauffe D3D11/D3D12, canal paquets et pré-vérification WinRT/AppX sur le thread moteur avant la mesure.
    for warm in [&f1_mp4, playlist.last().unwrap()] {
        harness.open(warm);
        let warmup = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
        assert!(warmup.last().is_some_and(is_started), "chauffe {} : {warmup:?}", warm.display());
        harness.engine.send(Command::Close);
        assert!(wait_for_zero_children(Duration::from_secs(5)), "fils non arrêtés après chauffe");
    }
    thread::sleep(Duration::from_millis(100));
    let baseline_handles = current_handle_count();

    for path in &playlist {
        let open_t0 = Instant::now();
        harness.open(path);
        let started_ev = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
        let open_ms = open_t0.elapsed().as_millis();
        let started = match started_ev.last() {
            Some(Event::Started(s)) => *s,
            other => panic!("lecture {} non démarrée : {other:?}", path.display()),
        };
        assert_eq!((started.width, started.height), (640, 360));

        harness.engine.send(Command::Pause);
        let _ = harness.collect(Duration::from_millis(250));

        let seek_t0 = Instant::now();
        let target_us = 5_000_000;
        harness.seek(target_us);
        let seek_ev = harness.wait_for(WAIT, |e| {
            matches!(e, Event::Position { us, .. } if *us >= target_us) || is_failed(e) || matches!(e, Event::Ended)
        });
        let seek_ms = seek_t0.elapsed().as_millis();
        assert!(!seek_ev.iter().any(is_failed), "Seek 5 s en erreur sur {} : {seek_ev:?}", path.display());

        harness.engine.send(Command::Resume);
        let end_ev = harness.wait_for(WAIT, |e| matches!(e, Event::Ended) || is_failed(e));
        assert!(
            matches!(end_ev.last(), Some(Event::Ended)),
            "fin de flux attendue sur {} : {end_ev:?}",
            path.display()
        );
        eprintln!(
            "CF2d.4-1 {} : ouverture={} ms, seek 5s={} ms",
            path.file_name().unwrap().to_string_lossy(),
            open_ms,
            seek_ms
        );

        harness.engine.send(Command::Close);
        assert!(wait_for_zero_children(Duration::from_secs(5)), "fils survivants après Close");
    }

    thread::sleep(Duration::from_millis(150));
    let final_handles = current_handle_count();
    let delta = i64::from(final_handles) - i64::from(baseline_handles);
    assert_eq!(
        delta, 0,
        "CF2d.4-1 : fuite de poignées côté principal (avant={baseline_handles}, après={final_handles}, delta={delta})"
    );
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn cf2d4_2_given_corrupt_mkv_renamed_mp4_and_truncated_mov_when_opened_then_typed_error_no_leak_and_next_file_plays() {
    let _ = GPU;
    let scratch = Scratch::new("ZZ-TEST-cf2d4-2-err");
    let spec = Spec::new(VideoCodec::H264, 640, 360, 30, 90);
    let mp4_src = video(spec);
    let mp4_bytes = std::fs::read(&mp4_src).expect("lecture MP4 synthétique");
    let valid_mkv = scratch.write("ZZ-TEST-valide.mkv", &remux_mp4_to_mkv(&mp4_bytes));

    // 1. MKV tronqué après l'en-tête EBML.
    let corrupt_mkv_bytes: &[u8] = &[0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x86, 0x81, 0x01, 0xFF, 0xFE, 0xFD];
    let corrupt_mkv = scratch.write("ZZ-TEST-corrompu.mkv", corrupt_mkv_bytes);
    // 2. Même MKV corrompu renommé en .mp4 (la sonde se fie à la signature EBML, pas à l'extension).
    let renamed_mp4 = scratch.write("ZZ-TEST-corrompu-renomme.mp4", corrupt_mkv_bytes);
    // 3. MOV tronqué (en-tête ftyp qt sans moov).
    let truncated_mov = scratch.write("ZZ-TEST-tronque.mov", b"\x00\x00\x00\x14ftypqt  \x00\x00\x00\x00qt  ");

    let mut harness = Harness::new();
    // Chauffe D3D11/D3D12 avant la mesure de poignées.
    harness.open(&valid_mkv);
    let warmup = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(warmup.last().is_some_and(is_started), "chauffe MKV : {warmup:?}");
    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(5)), "fils non arrêtés après chauffe");
    thread::sleep(Duration::from_millis(100));
    let baseline_handles = current_handle_count();

    for bad_path in [&corrupt_mkv, &renamed_mp4, &truncated_mov] {
        harness.open(bad_path);
        let events = harness.wait_for(WAIT, |e| is_failed(e) || is_started(e));
        let kind = failure_kind(&events)
            .unwrap_or_else(|| panic!("erreur typée attendue sur {} : {events:?}", bad_path.display()));
        assert!(
            matches!(kind, ErrorKind::Corrupt | ErrorKind::Unsupported | ErrorKind::LimitExceeded),
            "erreur typée inattendue sur {} : {kind:?}",
            bad_path.display()
        );
        // C29 : aucun chemin ni nom de fichier dans le titre ou le détail affiché.
        let (title, detail) = kind.texts();
        assert!(!title.contains("ZZ-TEST") && !detail.contains("ZZ-TEST"), "C29 violé pour {kind:?}");
        harness.engine.send(Command::Close);
        assert!(wait_for_zero_children(Duration::from_secs(5)), "fils survivants après erreur");
    }

    // Après les erreurs, le lecteur reste pleinement utilisable pour le fichier valide suivant.
    harness.open(&valid_mkv);
    let ok_ev = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(ok_ev.last().is_some_and(is_started), "le fichier suivant doit démarrer : {ok_ev:?}");
    let end_ev = harness.wait_for(WAIT, |e| matches!(e, Event::Ended) || is_failed(e));
    assert!(matches!(end_ev.last(), Some(Event::Ended)), "le fichier suivant doit atteindre Eos : {end_ev:?}");
    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(5)), "fils survivants après lecture valide");

    thread::sleep(Duration::from_millis(150));
    let final_handles = current_handle_count();
    let delta = i64::from(final_handles) - i64::from(baseline_handles);
    assert_eq!(
        delta, 0,
        "CF2d.4-2 : fuite de poignées côté principal (avant={baseline_handles}, après={final_handles}, delta={delta})"
    );
}
