//! Aides partagées des binaires de recette F.2d.4 (`recette_f2d4` et `recette_f2d4_erreurs`) :
//! remuxage synthétique MOV/MKV, inventaire des poignées noyau par identité, confinement AppContainer
//! et contrôle d'absence de sockets (C18).
#![cfg(windows)]
#![allow(dead_code, unsafe_code)]

use std::collections::BTreeSet;
use std::io::Cursor;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use utsushi_analyze::MovDemuxer;
use utsushi_ipc::Codec;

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

pub const GPU: &str = "exige un GPU et les fils construits (scripts/verify.ps1)";

/// Verrou statique partagé entre les tests d'un même binaire de recette lorsqu'ils tournent sans `--test-threads=1`.
pub static RECETTE_LOCK: Mutex<()> = Mutex::new(());

pub const STATUS_SUCCESS: i32 = 0;
pub const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
pub const STATUS_BUFFER_TOO_SMALL: i32 = 0xC000_0023_u32 as i32;
pub const MAX_HANDLE_QUERY_ATTEMPTS: usize = 8;

/// Identité d'une poignée noyau du processus courant : valeur de poignée et type d'objet
/// (avec module de démarrage pour les threads lorsque résolu de façon fiable).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct HandleIdentity {
    pub handle: usize,
    pub kind: String,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandleTableEntry {
    pub handle: usize,
    pub handle_count: usize,
    pub pointer_count: usize,
    pub granted_access: u32,
    pub object_type_index: u32,
    pub handle_attributes: u32,
    pub reserved: u32,
}

impl HandleTableEntry {
    pub fn to_ne_bytes(self) -> Vec<u8> {
        let mut out = Vec::with_capacity(size_of::<Self>());
        out.extend_from_slice(&self.handle.to_ne_bytes());
        out.extend_from_slice(&self.handle_count.to_ne_bytes());
        out.extend_from_slice(&self.pointer_count.to_ne_bytes());
        out.extend_from_slice(&self.granted_access.to_ne_bytes());
        out.extend_from_slice(&self.object_type_index.to_ne_bytes());
        out.extend_from_slice(&self.handle_attributes.to_ne_bytes());
        out.extend_from_slice(&self.reserved.to_ne_bytes());
        assert_eq!(out.len(), size_of::<Self>());
        out
    }
}

pub fn remux_mp4_to_mov(mp4: &[u8]) -> Vec<u8> {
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

pub fn remux_mp4_to_mkv(mp4: &[u8]) -> Vec<u8> {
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

pub fn current_handle_count() -> u32 {
    let mut count = 0u32;
    unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) }.expect("GetProcessHandleCount");
    count
}

/// Appelle une requête type `NtQueryInformationProcess(ProcessHandleInformation)` avec réallocation
/// bornée uniquement sur `STATUS_INFO_LENGTH_MISMATCH` ou `STATUS_BUFFER_TOO_SMALL`.
/// Toute autre erreur NTSTATUS échoue immédiatement sans nouvelle allocation.
pub fn query_handle_snapshot_buffer<F>(
    initial_cap: usize,
    max_attempts: usize,
    mut query: F,
) -> Result<(Vec<u8>, usize), String>
where
    F: FnMut(&mut [u8]) -> (i32, u32),
{
    let mut buf = vec![0u8; initial_cap.max(2 * size_of::<usize>())];
    for _ in 0..max_attempts {
        let (status, ret_len) = query(&mut buf);
        match status {
            STATUS_SUCCESS => {
                let valid_len = ret_len as usize;
                if valid_len > buf.len() {
                    return Err(format!(
                        "NtQueryInformationProcess a renvoyé une taille incohérente ({valid_len} > {})",
                        buf.len()
                    ));
                }
                return Ok((buf, valid_len));
            }
            STATUS_INFO_LENGTH_MISMATCH | STATUS_BUFFER_TOO_SMALL => {
                let next_len = (ret_len as usize).max(buf.len().saturating_mul(2));
                buf.resize(next_len, 0);
            }
            other => {
                return Err(format!("NtQueryInformationProcess a échoué avec NTSTATUS {other:#010x}"));
            }
        }
    }
    Err(format!("NtQueryInformationProcess n'a pas convergé après {max_attempts} tentatives"))
}

/// Parse `PROCESS_HANDLE_SNAPSHOT_INFORMATION` depuis un tampon quelconque sans hypothèse d'alignement
/// (`from_ne_bytes` / `read_unaligned`), en bornant strictement le nombre d'entrées à `returned_len`.
pub fn parse_handle_snapshot_entries(buf: &[u8], returned_len: usize) -> Result<Vec<HandleTableEntry>, String> {
    let header_size = 2 * size_of::<usize>();
    if returned_len > buf.len() || returned_len < header_size {
        return Err(format!(
            "tampon PROCESS_HANDLE_SNAPSHOT_INFORMATION invalide (returned_len={returned_len}, buf_len={})",
            buf.len()
        ));
    }
    let count_bytes: [u8; size_of::<usize>()] = buf[..size_of::<usize>()].try_into().expect("taille usize");
    let declared_count = usize::from_ne_bytes(count_bytes);
    let entry_size = size_of::<HandleTableEntry>();
    let max_entries = (returned_len - header_size) / entry_size;
    let count = declared_count.min(max_entries);

    let mut entries = Vec::with_capacity(count);
    for idx in 0..count {
        let offset = header_size + idx * entry_size;
        // SAFETY : `offset + entry_size <= returned_len <= buf.len()` et `read_unaligned` n'exige aucun alignement.
        let entry = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(offset).cast::<HandleTableEntry>()) };
        entries.push(entry);
    }
    Ok(entries)
}

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

fn parse_unicode_string_type_name(buf: &[u8], returned_len: usize) -> Option<String> {
    let valid_len = returned_len.min(buf.len());
    if valid_len < size_of::<UnicodeString>() {
        return None;
    }
    // SAFETY : `valid_len >= size_of::<UnicodeString>()` et `read_unaligned` n'exige aucun alignement.
    let us = unsafe { std::ptr::read_unaligned(buf.as_ptr().cast::<UnicodeString>()) };
    if us.buffer.is_null() || us.length == 0 {
        return None;
    }
    let base_addr = buf.as_ptr() as usize;
    let ptr_addr = us.buffer as usize;
    let byte_len = usize::from(us.length) & !1;
    let offset = ptr_addr.checked_sub(base_addr)?;
    let end = offset.checked_add(byte_len)?;
    if end > valid_len {
        return None;
    }
    let u16s: Vec<u16> = buf[offset..end].as_chunks::<2>().0.iter().map(|&c| u16::from_ne_bytes(c)).collect();
    Some(String::from_utf16_lossy(&u16s))
}

/// Inventorie l'ensemble des poignées noyau du processus courant par identité `(valeur, type d'objet)`,
/// avec attribution du module de démarrage pour les threads via `NtQueryInformationThread`.
pub fn snapshot_handles() -> Result<BTreeSet<HandleIdentity>, String> {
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

    let (buf, valid_len) = query_handle_snapshot_buffer(64 * 1024, MAX_HANDLE_QUERY_ATTEMPTS, |b| {
        let mut ret = 0u32;
        let status =
            unsafe { NtQueryInformationProcess(GetCurrentProcess(), 51, b.as_mut_ptr(), b.len() as u32, &mut ret) };
        (status, ret)
    })?;
    let entries = parse_handle_snapshot_entries(&buf, valid_len)?;

    let mut set = BTreeSet::new();
    let mut type_buf = [0usize; 64];
    for e in entries {
        let mut r = 0u32;
        let type_bytes =
            unsafe { std::slice::from_raw_parts_mut(type_buf.as_mut_ptr().cast::<u8>(), size_of_val(&type_buf)) };
        let st = unsafe {
            NtQueryObject(HANDLE(e.handle as *mut _), 2, type_bytes.as_mut_ptr(), type_bytes.len() as u32, &mut r)
        };
        let mut kind = if st == STATUS_SUCCESS {
            parse_unicode_string_type_name(type_bytes, r as usize)
                .unwrap_or_else(|| format!("type#{}", e.object_type_index))
        } else {
            format!("err({st:#x})")
        };
        if kind == "Thread" {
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
            if tst == STATUS_SUCCESS && start_addr != 0 {
                let mut hmod: usize = 0;
                // GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS (0x4) | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT (0x2).
                if unsafe { GetModuleHandleExW(6, start_addr as *const u8, &mut hmod) } != 0 {
                    let mut path = [0u16; 260];
                    let n = unsafe { GetModuleFileNameW(hmod, path.as_mut_ptr(), path.len() as u32) };
                    if n > 0 {
                        let s = String::from_utf16_lossy(&path[..n as usize]);
                        let base = s.rsplit('\\').next().unwrap_or(&s);
                        kind = format!("Thread({base})");
                    }
                }
            }
        }
        set.insert(HandleIdentity { handle: e.handle, kind });
    }
    Ok(set)
}

/// Vérifie l'absence de fuite de poignées entre deux instantanés par identité `(handle, kind)` :
/// toute poignée nouvelle fait échouer le test sans tolérance, sauf :
/// - `Thread(ntdll.dll)` : worker attribué de façon fiable au ThreadPool système Windows ;
/// - `ALPC Port` : suivi par compte sans tolérance (`after_count <= before_count`) au lieu de
///   l'identité, car le runtime RPC/COM Windows recycle sa connexion ALPC pendant les appels WinRT
///   de `query_verified_hevc_appx_package` (une poignée fermée et une autre ouverte, delta 0).
///   Une vraie fuite (ex. proxy COM jamais libéré) fait monter ce compte et reste détectée.
///   Preuve qu'Utsushi ne crée jamais d'ALPC Port directement :
///   `rg -n "NtAlpc|AlpcCreate|NtConnectPort|RpcBinding" .` -> 0 occurrence (code de sortie 1).
///
/// Tous les autres types de poignées restent suivis par identité, sans tolérance.
pub fn check_handle_leak_snapshot(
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

pub fn direct_children() -> Vec<(u32, String)> {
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

pub fn wait_for_zero_children(timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if direct_children().is_empty() {
            return true;
        }
        thread::sleep(Duration::from_millis(50));
    }
    direct_children().is_empty()
}

/// Lit `TOKEN_GROUPS.GroupCount` depuis un tampon brut retourné par `GetTokenInformation(TokenCapabilities)`
/// après contrôle de la taille, sans aucune hypothèse d'alignement (ni cast `*const TOKEN_GROUPS`).
pub fn parse_token_capabilities_group_count(buf: &[u8], returned_len: u32) -> Result<u32, String> {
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
pub fn assert_pid_is_appcontainer_zero_caps(pid: u32, label: &str) {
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
pub fn assert_zero_sockets_for_pids(pids: &[u32], context: &str) {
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
pub fn assert_packet_pair_confined_and_no_sockets(context: &str) {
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
