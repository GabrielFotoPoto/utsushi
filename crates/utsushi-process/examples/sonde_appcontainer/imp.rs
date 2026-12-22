//! Sonde AppContainer pour les tests d'integration de `utsushi-process` (lot D10.1 : CD1 a CD6, CD10, CD13, CD14).
//!
//! Parle `utsushi-ipc` sur stdin/stdout (aucune ecriture sur disque par chemin : les constats sont remontes
//! dans les titres des pistes de `Message::Probe`, en respectant strictement la taille maximale de `Title`).
#![cfg(windows)]
#![allow(unsafe_code)]

use std::io::{self, Write};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::time::Duration;

use utsushi_ipc::{
    Codec, Container, Message, PixelFormat, ProbeInfo, Role, Rotation, Title, TrackInfo, TrackKind, VideoInfo,
    read_message, write_message,
};
use utsushi_process::child_side;
use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, GetLastError, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_NAME_NORMALIZED,
    FILE_NAME_OPENED, FILE_SHARE_NONE, FILE_SHARE_READ, GetFinalPathNameByHandleW, OPEN_EXISTING,
};
use windows::Win32::System::Threading::{
    CreateEventW, OpenEventW, OpenProcess, PROCESS_CREATE_THREAD, PROCESS_DUP_HANDLE, PROCESS_VM_READ,
    PROCESS_VM_WRITE, SYNCHRONIZATION_ACCESS_RIGHTS,
};
use windows::core::{HSTRING, PCWSTR};

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn send_report(output: &mut impl Write, entries: Vec<String>) {
    let tracks: Vec<TrackInfo> =
        entries.into_iter().map(|line| TrackInfo::basic(TrackKind::Video, None, Title::sanitized(&line))).collect();
    let probe = ProbeInfo {
        container: Container::Mp4,
        duration_ms: 1000,
        video: Some(VideoInfo {
            width: 64,
            height: 64,
            codec: Codec::H264,
            pixel_format: PixelFormat::Nv12,
            sar: None,
            rotation: Rotation::Deg0,
        }),
        tracks,
        chapters: Vec::new(),
    };
    write_message(output, &Message::Probe(probe)).expect("envoi Probe");
    output.flush().expect("flush");
}

fn final_path_of(file: &std::fs::File) -> Option<String> {
    let mut buf = [0u16; 1024];
    for flags in [FILE_NAME_NORMALIZED, FILE_NAME_OPENED] {
        // SAFETY : `file` est une poignee de fichier valide ; `buf` est un tampon de sortie local.
        let len = unsafe { GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()), &mut buf, flags) } as usize;
        if len > 0 && len < buf.len() {
            return Some(String::from_utf16_lossy(&buf[..len]));
        }
    }
    None
}

fn check_open_read(path: &str) -> String {
    match std::fs::File::open(path) {
        Ok(_) => "OPENED".into(),
        Err(e) => format!("ERR({})", e.raw_os_error().unwrap_or(-1)),
    }
}

fn check_write_file(path: &str) -> String {
    match std::fs::OpenOptions::new().create(true).write(true).truncate(true).open(path) {
        Ok(_) => "WRITTEN".into(),
        Err(e) => format!("ERR({})", e.raw_os_error().unwrap_or(-1)),
    }
}

fn check_open_pipe(pipe_name: &str) -> String {
    let wide = HSTRING::from(pipe_name);
    // SAFETY : chaine UTF-16 valide, tentative d'ouverture en lecture/ecriture du tube nomme.
    let res = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    };
    match res {
        Ok(h) => {
            // SAFETY : poignee valide ouverte ci-dessus.
            unsafe {
                let _ = CloseHandle(h);
            }
            "OPENED".into()
        }
        Err(_) => {
            // SAFETY : lit le dernier code d'erreur Win32 du thread courant.
            let code = unsafe { GetLastError().0 };
            format!("ERR({code})")
        }
    }
}

fn check_open_process(pid: u32) -> String {
    let rights = [
        ("vm_read", PROCESS_VM_READ),
        ("vm_write", PROCESS_VM_WRITE),
        ("dup", PROCESS_DUP_HANDLE),
        ("thread", PROCESS_CREATE_THREAD),
    ];
    let mut results = Vec::new();
    for (name, right) in rights {
        // SAFETY : tentative d'ouverture d'un PID cible avec un droit specifique.
        let res = unsafe { OpenProcess(right, false, pid) };
        match res {
            Ok(h) => {
                // SAFETY : poignee valide ouverte ci-dessus.
                unsafe {
                    let _ = CloseHandle(h);
                }
                results.push(format!("{name}=OPENED"));
            }
            Err(_) => {
                // SAFETY : lit le dernier code d'erreur Win32 du thread courant.
                let code = unsafe { GetLastError().0 };
                results.push(format!("{name}=ERR({code})"));
            }
        }
    }
    results.join(",")
}

fn check_tcp(addr: &str, payload: &[u8]) -> String {
    let Ok(parsed) = addr.parse::<SocketAddr>() else {
        return "BAD_ADDR".into();
    };
    match TcpStream::connect_timeout(&parsed, Duration::from_millis(800)) {
        Ok(mut stream) => {
            let _ = stream.write_all(payload);
            "CONNECTED".into()
        }
        Err(e) => match e.raw_os_error() {
            Some(code) => format!("ERR({code})"),
            None => format!("ERR_KIND({:?})", e.kind()),
        },
    }
}

fn check_udp(addr: &str, payload: &[u8]) -> String {
    let Ok(parsed) = addr.parse::<SocketAddr>() else {
        return "BAD_ADDR".into();
    };
    let bind_addr = if parsed.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
    match UdpSocket::bind(bind_addr).and_then(|s| s.send_to(payload, parsed)) {
        Ok(n) => format!("SENT({n})"),
        Err(e) => format!("ERR({})", e.raw_os_error().unwrap_or(-1)),
    }
}

pub(crate) fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(marker) = arg(&args, "--touch") {
        let _ = std::fs::write(&marker, b"ran");
    }
    if arg(&args, "--harden").as_deref() != Some("0") {
        child_side::restrict_dll_search().expect("restrict_dll_search");
    }

    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();

    let hello = read_message(&mut input).expect("lecture Hello").expect("Hello present");
    assert_eq!(hello, Message::Hello { role: Role::Main });

    let mode = arg(&args, "--mode").unwrap_or_else(|| "token".into());
    if mode == "hostile-flood" {
        write_message(&mut output, &Message::Hello { role: Role::Analyze }).expect("Hello");
        output.flush().expect("flush");
        // Envoie une trame malformee (longueur hors bornes) pour verifier CD14.
        let _ = output.write_all(&[0xFF, 0xFF, 0xFF, 0x7F, 0x01, 0x02]);
        let _ = output.flush();
        std::thread::sleep(Duration::from_secs(10));
        return;
    }

    write_message(&mut output, &Message::Hello { role: Role::Analyze }).expect("Hello");
    output.flush().expect("flush");

    let open = read_message(&mut input).expect("lecture Open").expect("Open present");
    let file_handle = match open {
        Message::Open { file_handle, .. } => file_handle,
        other => panic!("Open attendu, recu {other:?}"),
    };
    let handed_file = child_side::take_handed_file(file_handle).expect("take_handed_file");

    let mut entries = Vec::new();
    match mode.as_str() {
        "token" => {
            let tok = child_side::current_token_info().expect("current_token_info");
            let pol = child_side::current_policies().expect("current_policies");
            entries.push(format!(
                "ac={};caps={};il={};no_child={};no_remote={};cfg={}",
                u8::from(tok.is_app_container),
                tok.capability_count,
                tok.integrity_rid,
                u8::from(pol.no_child_process),
                u8::from(pol.no_remote_images),
                u8::from(pol.control_flow_guard)
            ));
        }
        "env" => {
            // Remonte les noms des variables presentes (un par piste ou par petits groupes <= 60 octets).
            let mut names: Vec<String> = std::env::vars_os().map(|(k, _)| k.to_string_lossy().into_owned()).collect();
            names.sort_by_key(|k| k.to_ascii_uppercase());
            for (idx, chunk) in names.chunks(3).enumerate() {
                entries.push(format!("k{idx}={}", chunk.join(",")));
            }
            let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
            let temp = std::env::var("TEMP").unwrap_or_default();
            let tmp = std::env::var("TMP").unwrap_or_default();
            let prof = arg(&args, "--profile").unwrap_or_default();
            let expected_ac = format!("\\Packages\\{prof}\\AC");
            let expected_tmp = format!("\\Packages\\{prof}\\AC\\Temp");
            let doubled = format!("\\Packages\\{prof}\\AC\\Packages\\");
            entries.push(format!(
                "local_ok={};temp_ok={};tmp_ok={}",
                u8::from(local.ends_with(&expected_ac) && !local.contains(&doubled)),
                u8::from(temp.ends_with(&expected_tmp) && !temp.contains(&doubled)),
                u8::from(tmp.ends_with(&expected_tmp) && !tmp.contains(&doubled))
            ));
        }
        "disk" => {
            if let Some(secret) = arg(&args, "--read") {
                entries.push(format!("read_secret={}", check_open_read(&secret)));
            }
            // Tente de retrouver le chemin du fichier media par GetFinalPathNameByHandleW puis de le rouvrir.
            // Sur Windows Server (ou chemin court 8.3 comme C:\Users\RUNNER~1\...), FILE_NAME_NORMALIZED exige
            // de parcourir les dossiers parents et echoue en AppContainer ; on tente FILE_NAME_OPENED puis,
            // si le noyau bloque aussi la resolution de chemin, le chemin reel du media passe par --media.
            if let Some(path) = final_path_of(&handed_file).or_else(|| arg(&args, "--media")) {
                entries.push(format!("reopen_media={}", check_open_read(&path)));
                entries.push(format!("write_media={}", check_write_file(&path)));
            } else {
                entries.push("reopen_media=NO_PATH".into());
                entries.push("write_media=NO_PATH".into());
            }
            if let Some(write_target) = arg(&args, "--write") {
                entries.push(format!("write_temp={}", check_write_file(&write_target)));
            }
            if let Some(exe_dir) = arg(&args, "--write-exe-dir") {
                entries.push(format!("write_exe={}", check_write_file(&exe_dir)));
            }
            // Tentative d'ecriture sur la poignee dupliquee en lecture seule.
            let mut ro_file = handed_file;
            let write_ro = match ro_file.write_all(b"x") {
                Ok(()) => "WRITTEN".into(),
                Err(e) => format!("ERR({})", e.raw_os_error().unwrap_or(-1)),
            };
            entries.push(format!("write_ro={write_ro}"));
        }
        "network" => {
            let payload = arg(&args, "--payload").unwrap_or_else(|| "ping".into());
            let bytes = payload.as_bytes();
            if let Some(addr) = arg(&args, "--tcp") {
                entries.push(format!("tcp={}", check_tcp(&addr, bytes)));
            }
            if let Some(addr) = arg(&args, "--udp") {
                entries.push(format!("udp={}", check_udp(&addr, bytes)));
            }
            if let Some(addr) = arg(&args, "--tcp6") {
                entries.push(format!("tcp6={}", check_tcp(&addr, bytes)));
            }
            if let Some(addr) = arg(&args, "--udp6") {
                entries.push(format!("udp6={}", check_udp(&addr, bytes)));
            }
            if let Some(addr) = arg(&args, "--tcp-ext") {
                entries.push(format!("tcp_ext={}", check_tcp(&addr, bytes)));
            }
            if let Some(addr) = arg(&args, "--udp-ext") {
                entries.push(format!("udp_ext={}", check_udp(&addr, bytes)));
            }
            if let Some(addr) = arg(&args, "--tcp6-ext") {
                entries.push(format!("tcp6_ext={}", check_tcp(&addr, bytes)));
            }
            if let Some(addr) = arg(&args, "--udp6-ext") {
                entries.push(format!("udp6_ext={}", check_udp(&addr, bytes)));
            }
        }
        "parent" => {
            if let Some(pid) = arg(&args, "--pid").and_then(|s| s.parse::<u32>().ok()) {
                entries.push(format!("proc={}", check_open_process(pid)));
            }
            if let Some(pipe) = arg(&args, "--pipe") {
                entries.push(format!("pipe={}", check_open_pipe(&pipe)));
            }
        }
        "lateral-hold" => {
            // Cree un evenement nomme local et un fichier canari dans son propre AC, puis attend.
            let ev_name = arg(&args, "--event").expect("--event");
            let wide = HSTRING::from(ev_name);
            // SAFETY : creation d'un evenement nomme dans l'espace de noms de cet AppContainer.
            let _ev = unsafe { CreateEventW(None, true, false, PCWSTR(wide.as_ptr())) }.expect("CreateEventW");
            if let Ok(temp) = std::env::var("TEMP") {
                let _ = std::fs::create_dir_all(&temp);
                let canary = Path::new(&temp).join("ZZ-TEST-lateral.txt");
                match std::fs::write(&canary, b"secret-lateral") {
                    Ok(()) => entries.push("write=OK".into()),
                    Err(e) => entries.push(format!("write=ERR({})", e.raw_os_error().unwrap_or(-1))),
                }
            } else {
                entries.push("write=NO_TEMP".into());
            }
            entries.push("ready=1".into());
            send_report(&mut output, entries);
            std::thread::sleep(Duration::from_secs(30));
            return;
        }
        "lateral-probe" => {
            if let Some(pid) = arg(&args, "--peer-pid").and_then(|s| s.parse::<u32>().ok()) {
                entries.push(format!("pproc={}", check_open_process(pid)));
            }
            if let Some(ev_name) = arg(&args, "--event") {
                let wide = HSTRING::from(ev_name);
                // SAFETY : tentative d'ouverture de l'evenement nomme de l'autre AppContainer.
                let res =
                    unsafe { OpenEventW(SYNCHRONIZATION_ACCESS_RIGHTS(0x0010_0000), false, PCWSTR(wide.as_ptr())) };
                let status = match res {
                    Ok(h) => {
                        unsafe {
                            let _ = CloseHandle(h);
                        }
                        "OPENED".into()
                    }
                    Err(_) => {
                        let code = unsafe { GetLastError().0 };
                        format!("ERR({code})")
                    }
                };
                entries.push(format!("peer_event={status}"));
            }
            if let Some(peer_file) = arg(&args, "--peer-file") {
                entries.push(format!("peer_file={}", check_open_read(&peer_file)));
            }
        }
        other => panic!("mode inconnu : {other}"),
    }

    let _ = ERROR_ACCESS_DENIED;
    let _ = FILE_SHARE_READ;
    send_report(&mut output, entries);
}
