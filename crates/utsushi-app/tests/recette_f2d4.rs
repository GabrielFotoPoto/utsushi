//! Tests de recette du sous-lot F.2d.4 : activation de MOV et MKV dans le registre de formats,
//! navigation « suivant / précédent », filtre d'ouverture, messages traduits FR/EN (C104, C29)
//! et recette bout en bout MP4 + MOV + MKV (H.264 et HEVC) sous confinement AppContainer D10.
#![cfg(windows)]
#![allow(unsafe_code)]

mod commun;

use std::ffi::OsStr;
use std::io::Cursor;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use commun::{Harness, Scratch, WAIT, failure_kind, is_failed, is_started, video};
use slint::ComponentHandle;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use utsushi_analyze::MovDemuxer;
use utsushi_app::engine::{Command, Event};
use utsushi_app::folder::{Direction, neighbor};
use utsushi_app::formats::{is_playable_name, playable_dialog_spec};
use utsushi_ipc::{Codec, ColorMatrix, Message, Peer, PixelFormat, PoolInit, Role, Rotation, SeekMode};
use utsushi_media::synth::{Spec, VideoCodec};
use utsushi_process::{
    AppContainerProfile, ChildSpec, Confinement, Event as ProcEvent, Policies, Supervisor, Timeouts,
    ensure_appcontainer_profile, profile_ac_dir, query_verified_hevc_appx_package,
};
use utsushi_render::{Renderer, RendererConfig, SourceProcess};
use utsushi_ui::{ErrorKind, Language, MainWindow, Texts};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, GetExtendedUdpTable, TCP_TABLE_OWNER_PID_ALL, UDP_TABLE_OWNER_PID,
};
use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows::Win32::Security::{
    GetTokenInformation, TOKEN_GROUPS, TOKEN_QUERY, TokenCapabilities, TokenIsAppContainer,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessHandleCount, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};

const GPU: &str = "exige un GPU et les fils construits (scripts/verify.ps1)";

/// Seuils de performance D10 (`docs/LOT-D10.md:88-91`) et plafonds absolus MP4/MOV/MKV confinés bout en bout :
/// 1re image <= 800 ms (règle C30, `docs/LOT-1.md:125`) et seek 5 s <= 100 ms (révision CF2d.4-1 du 2026-12-15,
/// validée par l'utilisateur : en dessous du seuil de délai perceptible pour l'utilisateur).
const FIRST_VIDEO_MAX_MS: u128 = 800;
const SEEK_ABSOLUTE_MAX_MS: u128 = 100;
const D10_SPAWN_OVERHEAD_MAX_MS: i128 = 15;
const D10_OPEN_OVERHEAD_MAX_MS: i128 = 20;
const D10_SEEK_OVERHEAD_MAX_MS: i128 = 5;
const PERF_ITERS: usize = 5;

/// Verrou statique partagé entre les tests de recette : ils mesurent les fils directs, les poignées du processus
/// courant, les performances GPU et basculent la langue Slint globale (`Language::apply`), ce qui interdit leur
/// entrelacement lorsque `cargo test` tourne sans `--test-threads=1`.
static RECETTE_LOCK: Mutex<()> = Mutex::new(());

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

fn headless_main_window() -> MainWindow {
    let _ = slint::platform::set_platform(Box::new(Headless));
    MainWindow::new().expect("MainWindow sans écran")
}

fn expected_en_error(kind: ErrorKind) -> (&'static str, &'static str) {
    match kind {
        ErrorKind::Corrupt => (
            "This file is damaged",
            "It is incomplete or corrupted, so Utsushi cannot play it. Try copying or downloading it again.",
        ),
        ErrorKind::Unsupported => (
            "Unsupported format",
            "This version plays MP4, MKV, and MOV files (H.264, HEVC). This file uses another format (for example WebM, AVI, or AV1).",
        ),
        ErrorKind::SystemExtensionMissing => (
            "System extension required",
            "This format requires a Windows video extension (for example HEVC, AV1 or VP9) that is not installed on this computer. Install it yourself from the Microsoft Store, then open the file again.",
        ),
        ErrorKind::UnsupportedProfile => (
            "Incompatible profile or hardware",
            "This computer's graphics card cannot decode this video profile in hardware. Utsushi does not fall back to software decoding.",
        ),
        ErrorKind::DecoderFailed => (
            "System decoder failed",
            "The system decoder (Media Foundation) could not process this stream. Open the file again or choose another one.",
        ),
        other => panic!("traduction EN non référencée dans CF2d.4-2 pour {other:?}"),
    }
}

/// Vérifie le titre et le détail effectivement affichés par `Texts` en FR puis en EN, sans fuite de chemin (C29).
fn assert_rendered_error_fr_en(main: &MainWindow, kind: ErrorKind) {
    let (expected_fr_title, expected_fr_detail) = kind.texts();
    let (expected_en_title, expected_en_detail) = expected_en_error(kind);
    let texts = main.global::<Texts>();

    Language::French.apply().expect("langue FR");
    let fr_title = texts.invoke_error_title(kind.id().into()).to_string();
    let fr_detail = texts.invoke_error_detail(kind.id().into()).to_string();
    assert_eq!(fr_title, expected_fr_title, "titre FR affiché pour {kind:?}");
    assert_eq!(fr_detail, expected_fr_detail, "détail FR affiché pour {kind:?}");

    Language::English.apply().expect("langue EN");
    let en_title = texts.invoke_error_title(kind.id().into()).to_string();
    let en_detail = texts.invoke_error_detail(kind.id().into()).to_string();
    assert_eq!(en_title, expected_en_title, "titre EN affiché pour {kind:?}");
    assert_eq!(en_detail, expected_en_detail, "détail EN affiché pour {kind:?}");

    Language::French.apply().expect("retour langue FR");

    for text in [&fr_title, &fr_detail, &en_title, &en_detail] {
        assert!(!text.is_empty(), "texte vide pour {kind:?}");
        for forbidden in ["C:\\", "ZZ-TEST", ".mkv", ".mov", ".mp4"] {
            assert!(!text.contains(forbidden), "C29 violé pour {kind:?} ({forbidden}) : {text}");
        }
    }
}

fn median_u128(values: &mut [u128]) -> u128 {
    assert!(!values.is_empty());
    values.sort_unstable();
    values[values.len() / 2]
}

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

    // Emplacement fixe de 64 octets en tête du Segment pour `SeekHead` (+ `Void`), afin que
    // `MkvDemuxer::open` charge directement `Cues` en O(1) lors du seek.
    const SEEKHEAD_SLOT: usize = 64;
    let info_pos = SEEKHEAD_SLOT as u64;
    let tracks_pos = info_pos + info_elem.len() as u64;
    let base_cluster_offset = tracks_pos + tracks_elem.len() as u64;

    let mut clusters_bytes = Vec::new();
    let mut cue_points: Vec<(u64, u64)> = Vec::new();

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

    let cues_pos = base_cluster_offset + clusters_bytes.len() as u64;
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

    let mut sh_body = Vec::new();
    for (id, pos) in [
        ([0x15u8, 0x49, 0xA9, 0x66], info_pos),
        ([0x16, 0x54, 0xAE, 0x6B], tracks_pos),
        ([0x1C, 0x53, 0xBB, 0x6B], cues_pos),
    ] {
        let mut entry = Vec::new();
        entry.extend_from_slice(&ebml_elem(&[0x53, 0xAB], &id));
        entry.extend_from_slice(&ebml_uint(&[0x53, 0xAC], pos));
        sh_body.extend_from_slice(&ebml_elem(&[0x4D, 0xBB], &entry));
    }
    let mut seek_head_slot = ebml_elem(&[0x11, 0x4D, 0x9B, 0x74], &sh_body);
    assert!(
        seek_head_slot.len() + 2 <= SEEKHEAD_SLOT,
        "SeekHead dépasse {SEEKHEAD_SLOT} octets ({})",
        seek_head_slot.len()
    );
    let pad = SEEKHEAD_SLOT - seek_head_slot.len() - 2;
    seek_head_slot.extend_from_slice(&ebml_elem(&[0xEC], &vec![0u8; pad]));
    assert_eq!(seek_head_slot.len(), SEEKHEAD_SLOT);

    let mut seg_body = Vec::with_capacity(
        SEEKHEAD_SLOT + info_elem.len() + tracks_elem.len() + clusters_bytes.len() + cues_elem.len(),
    );
    seg_body.extend_from_slice(&seek_head_slot);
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

/// Inventorie les poignées noyau du processus courant par type d'objet (et module de démarrage pour les threads)
/// afin de distinguer avec tolérance zéro toute fuite applicative (`File`, `Process`, `Job`, `Token`, `Section`,
/// `Mutant`, threads hors `ntdll.dll`) du bruit asynchrone du ThreadPool système Windows (`Thread(ntdll.dll)`
/// et `ALPC Port` RPC/COM qui s'ajustent vers ~30 s de vie du processus lors d'un enchaînement de tests).
fn snapshot_handle_counts() -> std::collections::BTreeMap<String, usize> {
    #[repr(C)]
    struct Entry {
        handle: usize,
        handle_count: usize,
        pointer_count: usize,
        granted_access: u32,
        object_type_index: u32,
        handle_attributes: u32,
        reserved: u32,
    }
    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *const u16,
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryInformationProcess(proc: HANDLE, class: u32, info: *mut u8, len: u32, ret_len: *mut u32) -> i32;
        fn NtQueryObject(handle: HANDLE, class: u32, info: *mut u8, len: u32, ret_len: *mut u32) -> i32;
        fn NtQueryInformationThread(thread: HANDLE, class: u32, info: *mut u8, len: u32, ret_len: *mut u32) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleExW(flags: u32, name: *const u8, module: *mut usize) -> i32;
        fn GetModuleFileNameW(module: usize, buf: *mut u16, size: u32) -> u32;
    }
    let mut buf = vec![0u8; 64 * 1024];
    let mut ret = 0u32;
    loop {
        let status =
            unsafe { NtQueryInformationProcess(GetCurrentProcess(), 51, buf.as_mut_ptr(), buf.len() as u32, &mut ret) };
        if status == 0 {
            break;
        }
        buf.resize((ret as usize).max(buf.len() * 2), 0);
    }
    let count = unsafe { *(buf.as_ptr() as *const usize) };
    let entries = unsafe { std::slice::from_raw_parts(buf.as_ptr().add(16) as *const Entry, count) };
    let mut map = std::collections::BTreeMap::new();
    let mut type_buf = vec![0u8; 512];
    for e in entries {
        let mut r = 0u32;
        let st = unsafe {
            NtQueryObject(HANDLE(e.handle as *mut _), 2, type_buf.as_mut_ptr(), type_buf.len() as u32, &mut r)
        };
        let mut name = if st == 0 {
            let us = unsafe { &*(type_buf.as_ptr() as *const UnicodeString) };
            if !us.buffer.is_null() && us.length > 0 {
                let slice = unsafe { std::slice::from_raw_parts(us.buffer, (us.length / 2) as usize) };
                String::from_utf16_lossy(slice)
            } else {
                format!("type#{}", e.object_type_index)
            }
        } else {
            format!("err({st:#x})")
        };
        if name == "Thread" {
            let mut start_addr: usize = 0;
            let mut tr = 0u32;
            let tst = unsafe {
                NtQueryInformationThread(
                    HANDLE(e.handle as *mut _),
                    9,
                    (&mut start_addr as *mut usize).cast(),
                    size_of::<usize>() as u32,
                    &mut tr,
                )
            };
            if tst == 0 && start_addr != 0 {
                let mut hmod: usize = 0;
                // GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS (0x4) | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT (0x2).
                if unsafe { GetModuleHandleExW(6, start_addr as *const u8, &mut hmod) } != 0 {
                    let mut path = [0u16; 260];
                    let n = unsafe { GetModuleFileNameW(hmod, path.as_mut_ptr(), path.len() as u32) };
                    if n > 0 {
                        let s = String::from_utf16_lossy(&path[..n as usize]);
                        let base = s.rsplit('\\').next().unwrap_or(&s);
                        name = format!("Thread({base})");
                    }
                }
            }
        }
        *map.entry(name).or_insert(0) += 1;
    }
    map
}

/// Vérifie l'absence de fuite de poignées entre deux instantanés :
/// - tolérance zéro (`after <= before`) sur tous les types applicatifs (`File`, `Process`, `Job`, `Token`,
///   `Section`, `Mutant`, threads hors `ntdll.dll`, etc.) ;
/// - tolérance strictement bornée au bruit connu du ThreadPool système Windows (`<= 2` workers `Thread(ntdll.dll)`
///   et au plus `6` primitives `Event`/`Semaphore`/`Timer` par worker `ntdll.dll` ajouté, plus au plus `1`
///   `ALPC Port` RPC/COM système).
fn check_handle_leak_snapshot(
    before: &std::collections::BTreeMap<String, usize>,
    after: &std::collections::BTreeMap<String, usize>,
) -> Result<(), String> {
    let keys: std::collections::BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    let mut ntdll_workers_added: usize = 0;
    let mut tp_sync_added: usize = 0;
    let mut leaks = Vec::new();

    for k in &keys {
        let b = *before.get(*k).unwrap_or(&0);
        let a = *after.get(*k).unwrap_or(&0);
        if a <= b {
            continue;
        }
        let inc = a - b;
        match k.as_str() {
            "Thread(ntdll.dll)" => {
                ntdll_workers_added += inc;
                if inc > 2 {
                    leaks.push(format!("{k}:{b}->{a} (+{inc})"));
                }
            }
            "Event" | "Semaphore" | "Timer" => {
                tp_sync_added += inc;
            }
            "ALPC Port" => {
                if inc > 1 {
                    leaks.push(format!("{k}:{b}->{a} (+{inc})"));
                }
            }
            _ => leaks.push(format!("{k}:{b}->{a} (+{inc})")),
        }
    }

    let max_tp_sync = ntdll_workers_added.saturating_mul(6);
    if tp_sync_added > max_tp_sync {
        for sync_key in ["Event", "Semaphore", "Timer"] {
            let b = *before.get(sync_key).unwrap_or(&0);
            let a = *after.get(sync_key).unwrap_or(&0);
            if a > b {
                leaks.push(format!("{sync_key}:{b}->{a} (+{})", a - b));
            }
        }
    }

    if leaks.is_empty() { Ok(()) } else { Err(leaks.join(", ")) }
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

/// Lit `TOKEN_GROUPS.GroupCount` depuis un tampon brut retourné par `GetTokenInformation(TokenCapabilities)`
/// après contrôle de la taille, sans aucune hypothèse d'alignement (ni cast `*const TOKEN_GROUPS`).
fn parse_token_capabilities_group_count(buf: &[u8], returned_len: u32) -> Result<u32, String> {
    const {
        assert!(std::mem::offset_of!(TOKEN_GROUPS, GroupCount) == 0);
    }
    let len = returned_len as usize;
    if len < size_of::<u32>() || buf.len() < size_of::<u32>() {
        return Err(format!(
            "tampon TokenCapabilities trop court (returned_len={returned_len}, buf_len={})",
            buf.len()
        ));
    }
    Ok(u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]))
}

/// Vérifie que le processus `pid` tourne dans un AppContainer sans aucune capacité (CD1, D10).
fn assert_pid_is_appcontainer_zero_caps(pid: u32, label: &str) {
    // SAFETY : lecture seule du jeton d'un processus fils direct ; poignées refermées avant retour.
    unsafe {
        let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
            .unwrap_or_else(|e| panic!("OpenProcess({label}, pid={pid}) : {e}"));
        let mut token = HANDLE::default();
        let res = OpenProcessToken(proc, TOKEN_QUERY, &mut token);
        let _ = CloseHandle(proc);
        res.unwrap_or_else(|e| panic!("OpenProcessToken({label}, pid={pid}) : {e}"));

        let mut is_ac: u32 = 0;
        let mut len: u32 = 0;
        let r_ac = GetTokenInformation(
            token,
            TokenIsAppContainer,
            Some((&mut is_ac as *mut u32).cast()),
            size_of::<u32>() as u32,
            &mut len,
        );
        let mut cap_len: u32 = 0;
        let _ = GetTokenInformation(token, TokenCapabilities, None, 0, &mut cap_len);
        let mut cap_buf = vec![0u8; cap_len.max(size_of::<TOKEN_GROUPS>() as u32) as usize];
        let r_cap = GetTokenInformation(
            token,
            TokenCapabilities,
            Some(cap_buf.as_mut_ptr().cast()),
            cap_buf.len() as u32,
            &mut cap_len,
        );
        let _ = CloseHandle(token);

        r_ac.unwrap_or_else(|e| panic!("GetTokenInformation(TokenIsAppContainer, {label}) : {e}"));
        r_cap.unwrap_or_else(|e| panic!("GetTokenInformation(TokenCapabilities, {label}) : {e}"));
        assert_eq!(is_ac, 1, "D10 : {label} (pid={pid}) doit tourner en AppContainer");
        let group_count = parse_token_capabilities_group_count(&cap_buf, cap_len)
            .unwrap_or_else(|e| panic!("D10 : {label} (pid={pid}) : {e}"));
        assert_eq!(group_count, 0, "D10 : {label} (pid={pid}) ne doit détenir aucune capacité AppContainer");
    }
}

fn read_socket_table(mut call: impl FnMut(Option<*mut core::ffi::c_void>, &mut u32) -> u32) -> Vec<u8> {
    let mut size = 0u32;
    for _ in 0..50 {
        let mut buffer = vec![0u8; size as usize];
        let pointer = (!buffer.is_empty()).then(|| buffer.as_mut_ptr().cast());
        match call(pointer, &mut size) {
            0 => return buffer,
            122 => thread::sleep(Duration::from_millis(2)),
            other => panic!("table de sockets illisible (code {other})"),
        }
    }
    panic!("table de sockets instable après 50 essais");
}

fn parse_socket_pids(buffer: &[u8], row_len: usize, pid_offset: usize, kind: &str) -> Vec<(u32, String)> {
    let u32_at = |at: usize| buffer.get(at..at + 4).map(|b| u32::from_ne_bytes([b[0], b[1], b[2], b[3]]));
    let count = u32_at(0).unwrap_or(0) as usize;
    (0..count)
        .filter_map(|n| {
            let pid = u32_at(4 + n * row_len + pid_offset)?;
            Some((pid, kind.to_string()))
        })
        .collect()
}

/// Vérifie qu'aucun des PIDs donnés ne détient de socket TCP/UDP IPv4 ou IPv6 (C18).
fn assert_zero_sockets_for_pids(pids: &[u32], context: &str) {
    let tcp = |family: u32| {
        read_socket_table(|buf, sz| unsafe { GetExtendedTcpTable(buf, sz, false, family, TCP_TABLE_OWNER_PID_ALL, 0) })
    };
    let udp = |family: u32| {
        read_socket_table(|buf, sz| unsafe { GetExtendedUdpTable(buf, sz, false, family, UDP_TABLE_OWNER_PID, 0) })
    };
    let (v4, v6) = (u32::from(AF_INET.0), u32::from(AF_INET6.0));
    let mut found = Vec::new();
    for (pid, kind) in parse_socket_pids(&tcp(v4), 24, 20, "TCP IPv4")
        .into_iter()
        .chain(parse_socket_pids(&tcp(v6), 56, 52, "TCP IPv6"))
        .chain(parse_socket_pids(&udp(v4), 12, 8, "UDP IPv4"))
        .chain(parse_socket_pids(&udp(v6), 28, 24, "UDP IPv6"))
    {
        if pids.contains(&pid) {
            found.push((pid, kind));
        }
    }
    assert!(found.is_empty(), "C18 ({context}) : sockets ouverts détectés : {found:?}");
}

/// Vérifie pendant la lecture MOV/MKV que la paire `utsushi-analyze-child.exe` + `utsushi-decode.exe`
/// tourne en AppContainer sans capacité et sans socket (C18).
/// Les refus actifs disque (CD2/CD3) et réseau TCP/UDP IPv4/IPv6 (CD4) pour ces deux profils exacts
/// (`AppContainerProfile::ANALYZE` et `AppContainerProfile::DECODE`) sont prouvés par :
/// - `crates/utsushi-process/tests/appcontainer.rs:230-297` (CD2/CD3 : lecture/écriture disque refusées),
/// - `crates/utsushi-process/tests/appcontainer.rs:333-493` (CD4 : TCP/UDP IPv4/IPv6 bloqués avec témoin non confiné),
/// - `crates/utsushi-analyze/tests/confinement.rs:51-99` et `crates/utsushi-media/tests/confinement.rs:253-325`
///   (vrais binaires `utsushi-analyze-child.exe` et `utsushi-decode.exe --packet-channel` dans leurs profils).
fn assert_packet_pair_confined_and_no_sockets(context: &str) {
    let children = direct_children();
    let analyze = children
        .iter()
        .find(|(_, name)| name.contains("utsushi-analyze"))
        .unwrap_or_else(|| panic!("{context} : fils utsushi-analyze-child absent ({children:?})"));
    let decode = children
        .iter()
        .find(|(_, name)| name.contains("utsushi-decode"))
        .unwrap_or_else(|| panic!("{context} : fils utsushi-decode absent ({children:?})"));

    assert_pid_is_appcontainer_zero_caps(analyze.0, &format!("{context}/analyze"));
    assert_pid_is_appcontainer_zero_caps(decode.0, &format!("{context}/decode"));
    assert_zero_sockets_for_pids(&[std::process::id(), analyze.0, decode.0], context);
}

struct PerfSample {
    open_median_ms: u128,
    seek_median_ms: u128,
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
        "CF2d.4-1 D10 MP4 historique [2b alterné] : spawn {c_spawn} vs {u_spawn} ms (delta={spawn_delta} ms), ouv {c_open} vs {u_open} ms (delta={open_delta} ms), seek 5s {c_seek} vs {u_seek} ms (delta={seek_delta} ms)"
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
) -> (u128, u128) {
    let label = path.file_name().unwrap().to_string_lossy().into_owned();
    let open_t0 = Instant::now();
    harness.open(path);
    let started_ev = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    let open_ms = open_t0.elapsed().as_millis();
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
    let seek_ms = seek_t0.elapsed().as_millis();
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

    (open_ms, seek_ms)
}

/// Mesure en alternance tous les formats de la recette (`MP4 H.264`, `MOV H.264`, `MKV H.264`, et HEVC si disponible)
/// à chaque itération (et non par blocs) afin d'éliminer toute dérive thermique ou de fréquence GPU entre formats.
fn measure_formats_alternated(harness: &mut Harness, targets: &[(&str, &Path, bool)]) -> Vec<PerfSample> {
    let target_us: i64 = 5_000_000;
    let mut open_all: Vec<Vec<u128>> = (0..targets.len()).map(|_| Vec::with_capacity(PERF_ITERS)).collect();
    let mut seek_all: Vec<Vec<u128>> = (0..targets.len()).map(|_| Vec::with_capacity(PERF_ITERS)).collect();

    for iter in 0..PERF_ITERS {
        for (idx, &(_, path, is_packet_pair)) in targets.iter().enumerate() {
            let (open_ms, seek_ms) =
                measure_confined_iter(harness, path, target_us, iter == 0 && is_packet_pair, iter == 0, iter);
            open_all[idx].push(open_ms);
            seek_all[idx].push(seek_ms);
        }
    }

    targets
        .iter()
        .enumerate()
        .map(|(idx, &(name, _, _))| {
            let open_median_ms = median_u128(&mut open_all[idx]);
            let seek_median_ms = median_u128(&mut seek_all[idx]);
            eprintln!(
                "CF2d.4-1 {name} [alterné] : ouverture médiane={open_median_ms} ms ({:?}), seek 5s médiane={seek_median_ms} ms ({:?})",
                open_all[idx], seek_all[idx]
            );
            PerfSample { open_median_ms, seek_median_ms }
        })
        .collect()
}

// --- Tests CI (sans GPU) : CF2d.4-1 (filtre et navigation) et CF2d.4-2 (messages d'erreur FR/EN sans chemin) ---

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
fn cf2d4_2_given_unaligned_or_short_token_capabilities_buffer_when_parsed_then_checked_without_alignment_ub() {
    let mut raw = [0u8; 9];
    // Décalage volontaire d'1 octet : pointeur non aligné sur u32 / TOKEN_GROUPS.
    raw[1..5].copy_from_slice(&0u32.to_ne_bytes());
    assert_eq!(parse_token_capabilities_group_count(&raw[1..5], 4), Ok(0));

    raw[1..5].copy_from_slice(&3u32.to_ne_bytes());
    assert_eq!(parse_token_capabilities_group_count(&raw[1..9], 8), Ok(3));

    assert!(parse_token_capabilities_group_count(&raw[1..4], 3).is_err(), "tampon de 3 octets doit être refusé");
    assert!(parse_token_capabilities_group_count(&raw[1..9], 2).is_err(), "returned_len < 4 doit être refusé");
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
fn cf2d4_2_given_format_error_kinds_when_formatted_then_messages_are_clear_and_leak_no_path() {
    let _guard = RECETTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let main = headless_main_window();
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
        assert_rendered_error_fr_en(&main, kind);
    }
}

#[test]
fn cf2d4_2_given_handle_snapshots_when_checking_leaks_then_app_handles_are_strict_and_ntdll_threadpool_noise_is_bounded()
 {
    use std::collections::BTreeMap;
    let map = |pairs: &[(&str, usize)]| -> BTreeMap<String, usize> {
        pairs.iter().map(|(k, v)| ((*k).to_string(), *v)).collect()
    };

    let base = map(&[("File", 12), ("Process", 0), ("Event", 109), ("Semaphore", 24), ("Timer", 10), ("ALPC Port", 7)]);
    assert_eq!(check_handle_leak_snapshot(&base, &base), Ok(()));

    // Bruit observé du ThreadPool Windows (`ntdll.dll`) : 1 worker + 5 primitives + ALPC Port.
    let tp_noise = map(&[
        ("File", 12),
        ("Process", 0),
        ("Event", 110),
        ("Semaphore", 26),
        ("Timer", 12),
        ("Thread(ntdll.dll)", 1),
        ("ALPC Port", 7),
    ]);
    assert_eq!(check_handle_leak_snapshot(&base, &tp_noise), Ok(()));

    // Toute fuite applicative (+1 File, +1 Process, +1 Thread hors ntdll.dll) est rejetée avec 0 tolérance.
    let file_leak =
        map(&[("File", 13), ("Process", 0), ("Event", 109), ("Semaphore", 24), ("Timer", 10), ("ALPC Port", 7)]);
    assert!(check_handle_leak_snapshot(&base, &file_leak).unwrap_err().contains("File:12->13"));

    let app_thread_leak = map(&[
        ("File", 12),
        ("Thread(recette_f2d4.exe)", 1),
        ("Event", 109),
        ("Semaphore", 24),
        ("Timer", 10),
        ("ALPC Port", 7),
    ]);
    assert!(check_handle_leak_snapshot(&base, &app_thread_leak).unwrap_err().contains("Thread(recette_f2d4.exe)"));

    // Une fuite d'Event/Semaphore sans nouveau worker `ntdll.dll` est également rejetée.
    let event_leak = map(&[("File", 12), ("Event", 110), ("Semaphore", 24), ("Timer", 10), ("ALPC Port", 7)]);
    assert!(check_handle_leak_snapshot(&base, &event_leak).unwrap_err().contains("Event:109->110"));
}

// --- Tests GPU bout en bout (D10, D2, C3, C18, C29) ---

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
    // Chauffe D3D11/D3D12, canal paquets et pré-vérification WinRT/AppX sur le thread moteur avant la mesure.
    for warm in [&f1_mp4, &f3_mkv, playlist.last().unwrap()] {
        harness.open(warm);
        let warmup = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
        assert!(warmup.last().is_some_and(is_started), "chauffe {} : {warmup:?}", warm.display());
        harness.engine.send(Command::Close);
        assert!(wait_for_zero_children(Duration::from_secs(5)), "fils non arrêtés après chauffe");
    }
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
    let baseline_snapshot = snapshot_handle_counts();

    // Option 2b :
    // 1) Comparaison avec et sans AppContainer sur MP4 H.264 par la voie historique (mesures alternées,
    //    seuils D10 de `docs/LOT-D10.md:88-91` : +15 ms spawn, +20 ms ouverture, +5 ms seek).
    assert_d10_mp4_alternated_overhead(&d10_sup, &mut d10_renderer, &d10_staged.exe, &f1_mp4);

    // 2) Recette bout en bout confinée sur MP4 (référence non-régression), MOV et MKV (H.264 et HEVC)
    //    mesurés en alternance (et non par blocs), avec seuils absolus sur ouverture et seek 5 s.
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
        assert!(
            sample.open_median_ms <= FIRST_VIDEO_MAX_MS,
            "CF2d.4-1 ouverture {name} : médiane {} ms > seuil absolu {} ms",
            sample.open_median_ms,
            FIRST_VIDEO_MAX_MS
        );
        assert!(
            sample.seek_median_ms <= SEEK_ABSOLUTE_MAX_MS,
            "CF2d.4-1 seek 5s {name} : médiane {} ms > seuil absolu {} ms",
            sample.seek_median_ms,
            SEEK_ABSOLUTE_MAX_MS
        );
    }

    thread::sleep(Duration::from_millis(150));
    let final_handles = current_handle_count();
    let final_snapshot = snapshot_handle_counts();
    let delta = i64::from(final_handles) - i64::from(baseline_handles);
    assert_eq!(
        check_handle_leak_snapshot(&baseline_snapshot, &final_snapshot),
        Ok(()),
        "CF2d.4-1 : fuite de poignées côté principal (avant={baseline_handles}, après={final_handles}, delta={delta})"
    );
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn cf2d4_2_given_corrupt_mkv_renamed_mp4_and_truncated_mov_when_opened_then_typed_error_no_leak_and_next_file_plays() {
    let _guard = RECETTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _ = GPU;
    let main = headless_main_window();
    let scratch = Scratch::new("ZZ-TEST-cf2d4-2-err");
    let spec = Spec::new(VideoCodec::H264, 640, 360, 30, 90);
    let mp4_src = video(spec);
    let mp4_bytes = std::fs::read(&mp4_src).expect("lecture MP4 synthétique");
    let valid_mkv = scratch.write("ZZ-TEST-valide.mkv", &remux_mp4_to_mkv(&mp4_bytes));
    let valid_mov = scratch.write("ZZ-TEST-valide.mov", &remux_mp4_to_mov(&mp4_bytes));

    // 1. MKV tronqué après l'en-tête EBML.
    let corrupt_mkv_bytes: &[u8] = &[0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x86, 0x81, 0x01, 0xFF, 0xFE, 0xFD];
    let corrupt_mkv = scratch.write("ZZ-TEST-corrompu.mkv", corrupt_mkv_bytes);
    // 2. Même MKV corrompu renommé en .mp4 (la sonde se fie à la signature EBML, pas à l'extension).
    let renamed_mp4 = scratch.write("ZZ-TEST-corrompu-renomme.mp4", corrupt_mkv_bytes);
    // 3. MOV tronqué (en-tête ftyp qt sans moov).
    let truncated_mov = scratch.write("ZZ-TEST-tronque.mov", b"\x00\x00\x00\x14ftypqt  \x00\x00\x00\x00qt  ");

    let mut harness = Harness::new();
    // Chauffe D3D11/D3D12 (chemin erreur et chemin nominal jusqu'à Eos), tables sockets et catalogues FR/EN
    // avant la mesure stricte de poignées.
    harness.open(&corrupt_mkv);
    let warm_err = harness.wait_for(WAIT, |e| is_failed(e) || is_started(e));
    assert_eq!(failure_kind(&warm_err), Some(ErrorKind::Corrupt), "chauffe erreur MKV : {warm_err:?}");
    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(5)), "fils non arrêtés après chauffe erreur");

    harness.open(&valid_mkv);
    let warmup = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(warmup.last().is_some_and(is_started), "chauffe MKV : {warmup:?}");
    let warm_end = harness.wait_for(WAIT, |e| matches!(e, Event::Ended) || is_failed(e));
    assert!(matches!(warm_end.last(), Some(Event::Ended)), "chauffe MKV Eos : {warm_end:?}");
    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(5)), "fils non arrêtés après chauffe");
    assert_rendered_error_fr_en(&main, ErrorKind::Corrupt);
    assert_zero_sockets_for_pids(&[std::process::id()], "chauffe CF2d.4-2");
    thread::sleep(Duration::from_millis(150));
    let baseline_handles = current_handle_count();
    let baseline_snapshot = snapshot_handle_counts();

    for (label, bad_path, expected_kind) in [
        ("MKV tronqué", &corrupt_mkv, ErrorKind::Corrupt),
        ("MKV renommé en .mp4", &renamed_mp4, ErrorKind::Corrupt),
        ("MOV tronqué", &truncated_mov, ErrorKind::Corrupt),
    ] {
        harness.open(bad_path);
        let events = harness.wait_for(WAIT, |e| is_failed(e) || is_started(e));
        let kind = failure_kind(&events)
            .unwrap_or_else(|| panic!("erreur typée attendue sur {label} ({}) : {events:?}", bad_path.display()));
        assert_eq!(kind, expected_kind, "ErrorKind exact attendu sur {label}");
        // Vérifie le message exact affiché par Slint (`Texts`) en FR et en EN, sans chemin (C29).
        assert_rendered_error_fr_en(&main, kind);
        harness.engine.send(Command::Close);
        assert!(wait_for_zero_children(Duration::from_secs(5)), "fils survivants après erreur sur {label}");
    }

    // Après les erreurs, le lecteur reste pleinement utilisable sur la paire MKV et MOV,
    // avec ses deux fils confinés en AppContainer sans capacité ni socket (C18 ; CD2/CD4
    // prouvés sur ces mêmes profils dans `crates/utsushi-process/tests/appcontainer.rs:230-297,333-493`).
    for (label, valid_path) in [("MKV valide", &valid_mkv), ("MOV valide", &valid_mov)] {
        harness.open(valid_path);
        let ok_ev = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
        assert!(ok_ev.last().is_some_and(is_started), "{label} doit démarrer : {ok_ev:?}");
        assert_packet_pair_confined_and_no_sockets(label);
        let end_ev = harness.wait_for(WAIT, |e| matches!(e, Event::Ended) || is_failed(e));
        assert!(matches!(end_ev.last(), Some(Event::Ended)), "{label} doit atteindre Eos : {end_ev:?}");
        harness.engine.send(Command::Close);
        assert!(wait_for_zero_children(Duration::from_secs(5)), "fils survivants après {label}");
    }

    thread::sleep(Duration::from_millis(150));
    let final_handles = current_handle_count();
    let final_snapshot = snapshot_handle_counts();
    let delta = i64::from(final_handles) - i64::from(baseline_handles);
    assert_eq!(
        check_handle_leak_snapshot(&baseline_snapshot, &final_snapshot),
        Ok(()),
        "CF2d.4-2 : fuite de poignées côté principal (avant={baseline_handles}, après={final_handles}, delta={delta})"
    );
}
