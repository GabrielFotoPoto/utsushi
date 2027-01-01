//! Spike Phase 1 (issue capture dossier fige) : compare A (Preferences), B (ecran de capture souris + Entree),
//! C (plein ecran + AlwaysOnTop) et D (open_dialog) sur le vrai `utsushi.exe`.
//!
//! Test `#[ignore]` lance uniquement par `.github/workflows/spike-capture-dossier.yml` (ou en secours local).
#![cfg(windows)]
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{IsWindowEnabled, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_HWNDNEXT, GW_OWNER, GWL_EXSTYLE, GetClassNameW, GetForegroundWindow, GetTopWindow, GetWindow,
    GetWindowLongW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW,
    SMTO_ABORTIFHUNG, SMTO_NORMAL, SendMessageTimeoutW, WM_CLOSE, WM_COMMAND, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_NULL, WS_EX_TOPMOST,
};
use windows::core::BOOL;

const IDCANCEL: usize = 2;

fn class_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..usize::try_from(len).unwrap_or(0)])
}

fn title_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..usize::try_from(len).unwrap_or(0)])
}

fn rect_of(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    let _ = unsafe { GetWindowRect(hwnd, &mut r) };
    r
}

fn is_topmost(hwnd: HWND) -> bool {
    let style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) };
    style as u32 & WS_EX_TOPMOST.0 != 0
}

fn all_windows_of(pid: u32) -> Vec<HWND> {
    struct Search {
        pid: u32,
        found: Vec<HWND>,
    }
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let s = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut p = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut p)) };
        if p == s.pid {
            s.found.push(hwnd);
        }
        BOOL(1)
    }
    let mut s = Search { pid, found: Vec::new() };
    let _ = unsafe { EnumWindows(Some(each), LPARAM(std::ptr::from_mut(&mut s) as isize)) };
    s.found
}

fn main_window_of(pid: u32) -> Option<HWND> {
    all_windows_of(pid).into_iter().find(|&h| unsafe { IsWindowVisible(h) }.as_bool() && title_of(h) == "Utsushi")
}

fn dialogs_of(pid: u32) -> Vec<HWND> {
    all_windows_of(pid).into_iter().filter(|&h| class_of(h) == "#32770").collect()
}

fn z_rank(target: HWND) -> Option<usize> {
    let mut cur = unsafe { GetTopWindow(None) }.ok()?;
    let mut rank = 0usize;
    while !cur.0.is_null() {
        if cur == target {
            return Some(rank);
        }
        rank += 1;
        cur = match unsafe { GetWindow(cur, GW_HWNDNEXT) } {
            Ok(next) if !next.0.is_null() => next,
            _ => break,
        };
    }
    None
}

fn responds_to_wm_null(hwnd: HWND, timeout_ms: u32) -> bool {
    let mut res = 0usize;
    let r = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG | SMTO_NORMAL,
            timeout_ms,
            Some(&mut res),
        )
    };
    r.0 != 0
}

fn post(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) {
    let _ = unsafe { PostMessageW(Some(hwnd), msg, WPARAM(wparam), LPARAM(lparam)) };
}

fn client_point(x: i32, y: i32) -> isize {
    ((y as isize) << 16) | (x as isize & 0xFFFF)
}

// --- Capture de la pile d'appels du fil d'interface via dbghelp.dll (x86_64) ---
#[cfg(target_arch = "x86_64")]
mod stack {
    use super::*;

    const PROCESS_ALL_ACCESS: u32 = 0x001F_0FFF;
    const THREAD_ALL_ACCESS: u32 = 0x001F_03FF;
    const CONTEXT_FULL_AMD64: u32 = 0x0010_001F;
    const IMAGE_FILE_MACHINE_AMD64: u32 = 0x8664;
    const SYMOPT_UNDNAME: u32 = 0x0000_0002;
    const SYMOPT_DEFERRED_LOADS: u32 = 0x0000_0004;
    const SYMOPT_LOAD_LINES: u32 = 0x0000_0010;

    #[repr(C, align(16))]
    struct ContextAmd64 {
        p_home: [u64; 6],
        context_flags: u32,
        mx_csr: u32,
        seg: [u16; 6],
        e_flags: u32,
        dr: [u64; 6],
        rax: u64,
        rcx: u64,
        rdx: u64,
        rbx: u64,
        rsp: u64,
        rbp: u64,
        rsi: u64,
        rdi: u64,
        r8_r15: [u64; 8],
        rip: u64,
        rest: [u8; 1232 - 256],
    }

    #[repr(C)]
    #[derive(Default)]
    struct Address64 {
        offset: u64,
        segment: u16,
        mode: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct KdHelp64 {
        thread: u64,
        th_callback_stack: u32,
        th_callback_bstore: u32,
        next_callback: u32,
        frame_pointer: u32,
        ki_call_user_mode: u64,
        ke_user_callback_dispatcher: u64,
        system_range_start: u64,
        ki_user_exception_dispatcher: u64,
        stack_base: u64,
        stack_limit: u64,
        build_version: u32,
        retpoline_stub_function_table_size: u32,
        retpoline_stub_function_table: u64,
        retpoline_stub_offset: u32,
        retpoline_stub_size: u32,
        reserved0: [u64; 2],
    }

    #[repr(C)]
    #[derive(Default)]
    struct StackFrame64 {
        addr_pc: Address64,
        addr_return: Address64,
        addr_frame: Address64,
        addr_stack: Address64,
        addr_bstore: Address64,
        func_table_entry: *mut c_void,
        params: [u64; 4],
        far: i32,
        virtual_: i32,
        reserved: [u64; 3],
        kd_help: KdHelp64,
    }

    #[repr(C)]
    struct SymbolInfoW {
        size_of_struct: u32,
        type_index: u32,
        reserved: [u64; 2],
        index: u32,
        size: u32,
        mod_base: u64,
        flags: u32,
        value: u64,
        address: u64,
        register: u32,
        scope: u32,
        tag: u32,
        name_len: u32,
        max_name_len: u32,
        name: [u16; 512],
    }

    #[repr(C)]
    struct ImagehlpLineW64 {
        size_of_struct: u32,
        key: *mut c_void,
        line_number: u32,
        file_name: *const u16,
        address: u64,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn OpenThread(access: u32, inherit: i32, tid: u32) -> *mut c_void;
        fn SuspendThread(thread: *mut c_void) -> u32;
        fn ResumeThread(thread: *mut c_void) -> u32;
        fn GetThreadContext(thread: *mut c_void, ctx: *mut ContextAmd64) -> i32;
        fn CloseHandle(h: *mut c_void) -> i32;
    }

    #[link(name = "dbghelp")]
    unsafe extern "system" {
        fn SymSetOptions(options: u32) -> u32;
        fn SymInitializeW(process: *mut c_void, user_search_path: *const u16, invade: i32) -> i32;
        fn SymCleanup(process: *mut c_void) -> i32;
        fn SymFunctionTableAccess64(process: *mut c_void, addr_base: u64) -> *mut c_void;
        fn SymGetModuleBase64(process: *mut c_void, addr: u64) -> u64;
        fn StackWalk64(
            machine: u32,
            process: *mut c_void,
            thread: *mut c_void,
            frame: *mut StackFrame64,
            context: *mut c_void,
            read_mem: Option<unsafe extern "system" fn()>,
            func_table: Option<unsafe extern "system" fn(*mut c_void, u64) -> *mut c_void>,
            get_mod_base: Option<unsafe extern "system" fn(*mut c_void, u64) -> u64>,
            translate: Option<unsafe extern "system" fn()>,
        ) -> i32;
        fn SymFromAddrW(process: *mut c_void, addr: u64, disp: *mut u64, sym: *mut SymbolInfoW) -> i32;
        fn SymGetLineFromAddrW64(process: *mut c_void, addr: u64, disp: *mut u32, line: *mut ImagehlpLineW64) -> i32;
    }

    pub fn dump_thread_stack(pid: u32, tid: u32) -> Vec<String> {
        let mut lines = Vec::new();
        unsafe {
            let hproc = OpenProcess(PROCESS_ALL_ACCESS, 0, pid);
            if hproc.is_null() {
                lines.push("<OpenProcess failed>".into());
                return lines;
            }
            let hthread = OpenThread(THREAD_ALL_ACCESS, 0, tid);
            if hthread.is_null() {
                CloseHandle(hproc);
                lines.push("<OpenThread failed>".into());
                return lines;
            }
            SymSetOptions(SYMOPT_UNDNAME | SYMOPT_DEFERRED_LOADS | SYMOPT_LOAD_LINES);
            let sym_ok = SymInitializeW(hproc, std::ptr::null(), 1) != 0;
            if SuspendThread(hthread) != u32::MAX {
                let mut ctx: ContextAmd64 = std::mem::zeroed();
                ctx.context_flags = CONTEXT_FULL_AMD64;
                if GetThreadContext(hthread, &mut ctx) != 0 {
                    let mut frame = StackFrame64::default();
                    frame.addr_pc.offset = ctx.rip;
                    frame.addr_pc.mode = 3; // AddrModeFlat
                    frame.addr_frame.offset = ctx.rbp;
                    frame.addr_frame.mode = 3;
                    frame.addr_stack.offset = ctx.rsp;
                    frame.addr_stack.mode = 3;

                    for idx in 0..48 {
                        let ok = StackWalk64(
                            IMAGE_FILE_MACHINE_AMD64,
                            hproc,
                            hthread,
                            &mut frame,
                            (&mut ctx as *mut ContextAmd64).cast(),
                            None,
                            Some(SymFunctionTableAccess64),
                            Some(SymGetModuleBase64),
                            None,
                        );
                        if ok == 0 || frame.addr_pc.offset == 0 {
                            break;
                        }
                        let pc = frame.addr_pc.offset;
                        let mut label = format!("#{idx:02} 0x{pc:016x}");
                        if sym_ok {
                            let mut sym: SymbolInfoW = std::mem::zeroed();
                            sym.size_of_struct = 88; // sizeof(SYMBOL_INFOW) sans le tableau Name[511] supplementaire
                            sym.max_name_len = 512;
                            let mut disp = 0u64;
                            if SymFromAddrW(hproc, pc, &mut disp, &mut sym) != 0 {
                                let n = (sym.name_len as usize).min(sym.name.len());
                                let name = String::from_utf16_lossy(&sym.name[..n]);
                                label.push_str(&format!(" {name}+0x{disp:x}"));
                            }
                            let mut line_info: ImagehlpLineW64 = std::mem::zeroed();
                            line_info.size_of_struct = std::mem::size_of::<ImagehlpLineW64>() as u32;
                            let mut line_disp = 0u32;
                            if SymGetLineFromAddrW64(hproc, pc, &mut line_disp, &mut line_info) != 0
                                && !line_info.file_name.is_null()
                            {
                                let mut len = 0usize;
                                while *line_info.file_name.add(len) != 0 && len < 512 {
                                    len += 1;
                                }
                                let file =
                                    String::from_utf16_lossy(std::slice::from_raw_parts(line_info.file_name, len));
                                label.push_str(&format!(" ({file}:{})", line_info.line_number));
                            }
                        }
                        lines.push(label);
                    }
                } else {
                    lines.push("<GetThreadContext failed>".into());
                }
                ResumeThread(hthread);
            } else {
                lines.push("<SuspendThread failed>".into());
            }
            if sym_ok {
                SymCleanup(hproc);
            }
            CloseHandle(hthread);
            CloseHandle(hproc);
        }
        lines
    }
}

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug)]
struct CaseReport {
    name: &'static str,
    dlg_exists: bool,
    dlg_owner_is_main: bool,
    main_enabled: bool,
    dlg_visible: bool,
    dlg_rect: String,
    main_rect: String,
    z_order: String,
    fg_match: String,
    main_wm_null: bool,
    dlg_wm_null: Option<bool>,
    closed_cleanly: bool,
    main_enabled_after_close: bool,
    main_wm_null_after_close: bool,
    stack: Vec<String>,
    stderr_lines: Vec<String>,
}

fn run_case(scenario: &'static str, use_enter: bool, always_on_top: bool) -> CaseReport {
    let scratch = Scratch(std::env::temp_dir().join(format!("utsushi-spike-{scenario}-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&scratch.0);
    let local = scratch.0.join("local");
    let data_dir = local.join("Utsushi");
    std::fs::create_dir_all(&data_dir).expect("data_dir");
    let prefs = format!(
        "version = 2\nresume = false\nrecents = false\nalways_on_top = {}\nwindow_x = 80\nwindow_y = 60\nwindow_w = 960\nwindow_h = 640\n",
        if always_on_top { "true" } else { "false" }
    );
    std::fs::write(data_dir.join("preferences.toml"), prefs).expect("prefs");

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_utsushi"));
    cmd.arg("--new-window")
        .env("LOCALAPPDATA", &local)
        .env("UTSUSHI_SPIKE_SCENARIO", scenario)
        .stderr(Stdio::piped())
        .stdout(Stdio::null());
    let mut child: Child = cmd.spawn().expect("spawn utsushi.exe");
    let pid = child.id();

    let stderr = child.stderr.take().expect("stderr");
    let collected = Arc::new(Mutex::new(Vec::<String>::new()));
    let target_xy = Arc::new(Mutex::new(None::<(i32, i32)>));
    {
        let collected = Arc::clone(&collected);
        let target_xy = Arc::clone(&target_xy);
        std::thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines().map_while(Result::ok) {
                if let Some(rest) = line.strip_prefix("SPIKE_READY=") {
                    let parts: Vec<&str> = rest.split_whitespace().collect();
                    if parts.len() == 3
                        && let (Ok(x), Ok(y)) = (parts[1].parse::<i32>(), parts[2].parse::<i32>())
                    {
                        *target_xy.lock().unwrap() = Some((x, y));
                    }
                }
                collected.lock().unwrap().push(line);
            }
        });
    }

    // 1. Attendre main_hwnd et SPIKE_READY
    let deadline = Instant::now() + Duration::from_secs(15);
    let main_hwnd = loop {
        if let Some(h) = main_window_of(pid) {
            break h;
        }
        assert!(Instant::now() < deadline, "{scenario}: fenetre principale introuvable");
        std::thread::sleep(Duration::from_millis(50));
    };
    let ui_tid = unsafe { GetWindowThreadProcessId(main_hwnd, None) };

    let xy = loop {
        if let Some(xy) = *target_xy.lock().unwrap() {
            // Pour A (Preferences), on attend le second probe apres scroll.
            let ready_count = collected.lock().unwrap().iter().filter(|l| l.starts_with("SPIKE_READY=")).count();
            if scenario != "A" || ready_count >= 2 {
                break xy;
            }
        }
        if Instant::now() >= deadline {
            break (100, 100);
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    std::thread::sleep(Duration::from_millis(150));

    // 2. Declencher l'action (souris ou Entree)
    if use_enter {
        post(main_hwnd, WM_KEYDOWN, usize::from(VK_RETURN.0), 0);
        std::thread::sleep(Duration::from_millis(30));
        post(main_hwnd, WM_KEYUP, usize::from(VK_RETURN.0), 0);
    } else {
        let lp = client_point(xy.0, xy.1);
        post(main_hwnd, WM_MOUSEMOVE, 0, lp);
        std::thread::sleep(Duration::from_millis(30));
        post(main_hwnd, WM_LBUTTONDOWN, 1, lp);
        std::thread::sleep(Duration::from_millis(30));
        post(main_hwnd, WM_LBUTTONUP, 0, lp);
    }

    // 3. Attendre jusqu'a 5 s l'apparition d'un dialogue #32770
    let probe_deadline = Instant::now() + Duration::from_secs(5);
    let mut dlg = None;
    while Instant::now() < probe_deadline {
        let dlgs = dialogs_of(pid);
        if let Some(&d) = dlgs.first() {
            dlg = Some(d);
            // Laisser 400 ms au dialogue pour finir son affichage initial.
            std::thread::sleep(Duration::from_millis(400));
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let main_enabled = unsafe { IsWindowEnabled(main_hwnd) }.as_bool();
    let main_rect = rect_of(main_hwnd);
    let main_wm_null = responds_to_wm_null(main_hwnd, 1000);
    let fg = unsafe { GetForegroundWindow() };

    let (dlg_exists, dlg_owner_is_main, dlg_visible, dlg_rect_str, z_order, fg_match, dlg_wm_null) = if let Some(d) =
        dlg
    {
        let owner = unsafe { GetWindow(d, GW_OWNER) }.ok();
        let vis = unsafe { IsWindowVisible(d) }.as_bool();
        let dr = rect_of(d);
        let zm = z_rank(main_hwnd);
        let zd = z_rank(d);
        let z_desc = match (zd, zm) {
            (Some(rd), Some(rm)) if rd < rm => {
                format!("DEVANT (dlg={rd} < main={rm}, top_dlg={}, top_main={})", is_topmost(d), is_topmost(main_hwnd))
            }
            (Some(rd), Some(rm)) => format!(
                "DERRIERE (dlg={rd} >= main={rm}, top_dlg={}, top_main={})",
                is_topmost(d),
                is_topmost(main_hwnd)
            ),
            _ => format!("INCONNU (dlg={zd:?}, main={zm:?})"),
        };
        let fg_s = if fg == d {
            "dlg".to_string()
        } else if fg == main_hwnd {
            "main".to_string()
        } else {
            format!("autre(0x{:x})", fg.0 as usize)
        };
        let d_null = responds_to_wm_null(d, 1000);
        (
            true,
            owner == Some(main_hwnd),
            vis,
            format!("({},{})-({},{})", dr.left, dr.top, dr.right, dr.bottom),
            z_desc,
            fg_s,
            Some(d_null),
        )
    } else {
        (
            false,
            false,
            false,
            "-".into(),
            format!("aucun dlg (top_main={})", is_topmost(main_hwnd)),
            if fg == main_hwnd { "main".into() } else { format!("autre(0x{:x})", fg.0 as usize) },
            None,
        )
    };

    // Capturer la pile d'appels du fil d'interface pendant cet etat (systematiquement pour comparer)
    let stack = {
        #[cfg(target_arch = "x86_64")]
        {
            stack::dump_thread_stack(pid, ui_tid)
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            vec!["<non x86_64>".into()]
        }
    };

    // 4. Tenter d'annuler le dialogue et verifier si main_hwnd se debloque
    if let Some(d) = dlg {
        post(d, WM_COMMAND, IDCANCEL, 0);
        post(d, WM_CLOSE, 0, 0);
        let close_deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < close_deadline && !dialogs_of(pid).is_empty() {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let closed_cleanly = dialogs_of(pid).is_empty();
    let main_enabled_after_close = unsafe { IsWindowEnabled(main_hwnd) }.as_bool();
    let main_wm_null_after_close = responds_to_wm_null(main_hwnd, 1000);

    // 5. Fermer proprement le processus fils
    post(main_hwnd, WM_CLOSE, 0, 0);
    let end = Instant::now() + Duration::from_secs(5);
    while child.try_wait().ok().flatten().is_none() {
        if Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let stderr_lines = collected.lock().unwrap().clone();
    CaseReport {
        name: scenario,
        dlg_exists,
        dlg_owner_is_main,
        main_enabled,
        dlg_visible,
        dlg_rect: dlg_rect_str,
        main_rect: format!("({},{})-({},{})", main_rect.left, main_rect.top, main_rect.right, main_rect.bottom),
        z_order,
        fg_match,
        main_wm_null,
        dlg_wm_null,
        closed_cleanly,
        main_enabled_after_close,
        main_wm_null_after_close,
        stack,
        stderr_lines,
    }
}

#[test]
#[ignore = "spike fenetre Windows : lance uniquement sur le runner GitHub Actions"]
fn spike_capture_dossier_matrice_a_d() {
    let cases = [
        run_case("A", false, false),
        run_case("B_MOUSE", false, false),
        run_case("B_ENTER", true, false),
        run_case("C_FULLSCREEN", false, false),
        run_case("C_TOPMOST", false, true),
        run_case("D", false, false),
    ];

    eprintln!("\n=== TABLEAU SPIKE CAPTURE DOSSIER (A a D) ===");
    eprintln!(
        "| Cas | #32770 | owner=main | main_enabled | visible | Z-order | fg | main_WM_NULL | dlg_WM_NULL | close_ok | after_enabled | after_WM_NULL |"
    );
    eprintln!("|---|---|---|---|---|---|---|---|---|---|---|---|");
    for c in &cases {
        eprintln!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {:?} | {} | {} | {} |",
            c.name,
            c.dlg_exists,
            c.dlg_owner_is_main,
            c.main_enabled,
            c.dlg_visible,
            c.z_order,
            c.fg_match,
            c.main_wm_null,
            c.dlg_wm_null,
            c.closed_cleanly,
            c.main_enabled_after_close,
            c.main_wm_null_after_close
        );
    }

    for c in &cases {
        eprintln!("\n--- DETAILS {} ---", c.name);
        eprintln!("main_rect={} dlg_rect={}", c.main_rect, c.dlg_rect);
        eprintln!("stderr:");
        for l in &c.stderr_lines {
            eprintln!("  {l}");
        }
        eprintln!("stack UI thread ({} frames):", c.stack.len());
        for f in &c.stack {
            eprintln!("  {f}");
        }
    }
}
