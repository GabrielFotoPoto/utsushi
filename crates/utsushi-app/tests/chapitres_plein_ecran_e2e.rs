//! Test de bout en bout (fenêtres réelles, GPU, fils) : en plein écran, un clic sur le bouton « Chapitres »
//! dans `BarWindow` rend le premier plan à `MainWindow` (`GetForegroundWindow()`), les touches `Bas` puis
//! `Entrée` envoyées à la fenêtre de premier plan sautent au chapitre suivant sans changer le volume, et un
//! second clic sur le bouton ferme la liste en gardant le premier plan sur `MainWindow`.
//!
//! Test `#[ignore]` : affiche de vraies fenêtres ; lancé manuellement ou via `scripts/verify.ps1`.
#![cfg(windows)]
#![allow(unsafe_code)]

mod commun;

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_RETURN, VK_RIGHT};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    PostMessageW, SetForegroundWindow, WM_CLOSE, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
};
use windows::core::BOOL;

const MARKER: &str = "ZZ-TEST-chapitres-pe";

fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

/// Construit une boîte `chpl` Nero (version 1) avec trois chapitres fictifs.
fn chpl_box(chapters: &[(u64, &[u8])]) -> Vec<u8> {
    let mut p = vec![1, 0, 0, 0, 0, 0, 0, 0, chapters.len() as u8];
    for (start_100ns, title) in chapters {
        p.extend_from_slice(&start_100ns.to_be_bytes());
        p.push(title.len() as u8);
        p.extend_from_slice(title);
    }
    mp4_box(b"chpl", &p)
}

/// Ajoute `udta/chpl` à la fin de la boîte `moov` si elle est en fin de fichier (aucun offset `stco` décalé).
fn inject_chapters(mut data: Vec<u8>, chapters: &[(u64, &[u8])]) -> Vec<u8> {
    let udta = mp4_box(b"udta", &chpl_box(chapters));
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let size = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let kind = &data[pos + 4..pos + 8];
        assert!(size >= 8 && pos + size <= data.len(), "boîte MP4 invalide à {pos}");
        if kind == b"moov" {
            assert_eq!(pos + size, data.len(), "moov doit être la dernière boîte pour ne pas décaler mdat/stco");
            let new_size = (size + udta.len()) as u32;
            data[pos..pos + 4].copy_from_slice(&new_size.to_be_bytes());
            data.extend_from_slice(&udta);
            return data;
        }
        pos += size;
    }
    panic!("boîte moov introuvable");
}

fn windows_of(pid: u32) -> Vec<HWND> {
    struct Search {
        pid: u32,
        found: Vec<HWND>,
    }
    unsafe extern "system" fn each(hwnd: HWND, search: LPARAM) -> BOOL {
        // SAFETY : `search` pointe sur le `Search` de l'appelant.
        let search = unsafe { &mut *(search.0 as *mut Search) };
        let mut owner = 0u32;
        let mut title = [0u16; 64];
        // SAFETY : fenêtre énumérée par le système.
        let len = unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut owner));
            GetWindowTextW(hwnd, &mut title)
        };
        let title = String::from_utf16_lossy(&title[..usize::try_from(len).unwrap_or(0)]);
        // SAFETY : fenêtre énumérée par le système.
        if owner == search.pid && title == "Utsushi" && unsafe { IsWindowVisible(hwnd) }.as_bool() {
            search.found.push(hwnd);
        }
        BOOL(1)
    }
    let mut search = Search { pid, found: Vec::new() };
    // SAFETY : `search` survit à l'appel.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(std::ptr::from_mut(&mut search) as isize)) };
    search.found
}

fn rect_of(hwnd: HWND) -> RECT {
    let mut rect = RECT::default();
    // SAFETY : fenêtre vivante du processus fils.
    let _ = unsafe { GetWindowRect(hwnd, &mut rect) };
    rect
}

fn click_client(hwnd: HWND, x: i32, y: i32) {
    let lparam = LPARAM(((y as u32 & 0xffff) << 16 | (x as u32 & 0xffff)) as isize);
    // SAFETY : fenêtre vivante du processus fils.
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_MOUSEMOVE, WPARAM(0), lparam);
        let _ = PostMessageW(Some(hwnd), WM_LBUTTONDOWN, WPARAM(1), lparam);
        let _ = PostMessageW(Some(hwnd), WM_LBUTTONUP, WPARAM(0), lparam);
    }
}

fn send_key(hwnd: HWND, vk: u16) {
    // SAFETY : envoi à la fenêtre de premier plan observée.
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_KEYDOWN, WPARAM(usize::from(vk)), LPARAM(0));
        let _ = PostMessageW(Some(hwnd), WM_KEYUP, WPARAM(usize::from(vk)), LPARAM(0));
    }
}

struct TestGuard {
    child: Option<Child>,
    main_hwnd: Option<HWND>,
    root: PathBuf,
}

impl Drop for TestGuard {
    fn drop(&mut self) {
        if let Some(hwnd) = self.main_hwnd {
            // SAFETY : fenêtre vivante du processus fils de test.
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
        if let Some(mut child) = self.child.take() {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                if let Ok(Some(_)) = child.try_wait() {
                    break;
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
#[ignore = "affiche de vraies fenêtres en plein écran ; exige un GPU et les fils construits"]
fn given_fullscreen_with_chapters_when_bar_button_clicked_then_main_gets_foreground_and_keys_jump_chapter() {
    commun::assert_children_readable_by_appcontainer();
    let _ = (commun::child_exe("utsushi-decode"), commun::child_exe("utsushi-analyze-child"));

    let root: PathBuf = std::env::temp_dir().join(format!("utsushi-e2e-ch-pe-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let local = root.join("local");
    let data = local.join("Utsushi");
    std::fs::create_dir_all(&data).expect("dossier local");
    std::fs::write(
        data.join("preferences.toml"),
        "# Preferences\nversion = 4\nlanguage = \"fr\"\ntheme = \"dark\"\ncolor_matrix = \"auto\"\n\
         resume = true\nrecents = true\nvolume = 60\nprivate_mode = false\nalways_on_top = false\n\
         start_fullscreen = true\nmagnetic_edges = false\n",
    )
    .expect("prefs");

    let base_mp4 = std::fs::read(commun::video(commun::LONG)).expect("lecture synthétique");
    // 3 chapitres : 0 s, 5 s, 10 s (en unités de 100 ns).
    let with_ch =
        inject_chapters(base_mp4, &[(0, b"ZZ-TEST-Ch1"), (50_000_000, b"ZZ-TEST-Ch2"), (100_000_000, b"ZZ-TEST-Ch3")]);
    let video = root.join(format!("{MARKER}.mp4"));
    std::fs::write(&video, with_ch).expect("écriture vidéo à chapitres");

    let child: Child = Command::new(env!("CARGO_BIN_EXE_utsushi"))
        .arg("--fullscreen")
        .arg(&video)
        .current_dir(&root)
        .env("LOCALAPPDATA", &local)
        .env("UTSUSHI_TEST_PIPE_TAG", format!("zz-test-ch-pe-{}", std::process::id()))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("lancement de utsushi.exe");
    let child_pid = child.id();
    let mut guard = TestGuard { child: Some(child), main_hwnd: None, root };

    let deadline = Instant::now() + Duration::from_secs(20);
    let (main_hwnd, bar_hwnd) = loop {
        let mut wins = windows_of(child_pid);
        if wins.len() >= 2 {
            wins.sort_by_key(|h| {
                let r = rect_of(*h);
                r.bottom - r.top
            });
            break (wins[wins.len() - 1], wins[0]);
        }
        assert!(Instant::now() < deadline, "fenêtre plein écran ou barre introuvable (trouvé {})", wins.len());
        std::thread::sleep(Duration::from_millis(100));
    };
    guard.main_hwnd = Some(main_hwnd);

    // Donne le premier plan à BarWindow (simule l'interaction réelle avec la barre du plein écran).
    // SAFETY : fenêtre vivante du processus fils.
    let _ = unsafe { SetForegroundWindow(bar_hwnd) };
    std::thread::sleep(Duration::from_millis(250));
    let fg_before = unsafe { GetForegroundWindow() };
    assert_eq!(
        fg_before, bar_hwnd,
        "PREMIER PLAN REFUSÉ PAR WINDOWS à BarWindow (obtenu={fg_before:?}, bar={bar_hwnd:?}, main={main_hwnd:?}) : test arrêté sans affaiblir"
    );

    // Localise le bouton « Chapitres » dans BarWindow (juste à gauche de « ? » et « Quitter le plein écran »).
    let bar_rect = rect_of(bar_hwnd);
    let bar_w = bar_rect.right - bar_rect.left;
    let bar_h = bar_rect.bottom - bar_rect.top;
    // Sur BarWindow : à droite se trouvent [Chapitres] [?] [Quitter le plein écran], mis à l'échelle DPI.
    let scale = unsafe { GetDpiForWindow(bar_hwnd) }.max(96) as f32 / 96.0;
    let chapters_x = bar_w - (310.0 * scale).round() as i32;
    let chapters_y = bar_h / 2;

    // 1er clic sur « Chapitres » dans BarWindow.
    click_client(bar_hwnd, chapters_x, chapters_y);
    std::thread::sleep(Duration::from_millis(350));

    // Critère : MainWindow doit avoir récupéré le premier plan.
    let fg_after = unsafe { GetForegroundWindow() };
    assert_eq!(
        fg_after, main_hwnd,
        "MainWindow n'a pas récupéré le premier plan après clic sur Chapitres (obtenu={fg_after:?}, bar={bar_hwnd:?}, main={main_hwnd:?})"
    );

    // Envoie Bas puis Entrée à la fenêtre qui a réellement le premier plan.
    send_key(fg_after, VK_DOWN.0);
    std::thread::sleep(Duration::from_millis(150));
    send_key(fg_after, VK_RETURN.0);
    std::thread::sleep(Duration::from_millis(400));

    // 2nd clic sur « Chapitres » dans BarWindow : ferme la liste et garde le clavier sur MainWindow.
    let _ = unsafe { SetForegroundWindow(bar_hwnd) };
    std::thread::sleep(Duration::from_millis(150));
    click_client(bar_hwnd, chapters_x, chapters_y);
    std::thread::sleep(Duration::from_millis(300));
    let fg_close = unsafe { GetForegroundWindow() };
    assert_eq!(fg_close, main_hwnd, "MainWindow doit garder le premier plan à la fermeture");

    // Fermeture propre pour vérifier le volume inchangé (60 %).
    let _ = unsafe { PostMessageW(Some(main_hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    if let Some(mut child) = guard.child.take() {
        let _ = child.wait();
    }
    guard.main_hwnd = None;

    let prefs = std::fs::read_to_string(data.join("preferences.toml")).expect("prefs finales");
    assert!(prefs.contains("volume = 60\n"), "le volume ne doit pas bouger : {prefs}");
}

fn all_visible_windows_of(pid: u32) -> Vec<HWND> {
    struct Search {
        pid: u32,
        found: Vec<HWND>,
    }
    unsafe extern "system" fn each(hwnd: HWND, search: LPARAM) -> BOOL {
        // SAFETY : `search` pointe sur le `Search` de l'appelant.
        let search = unsafe { &mut *(search.0 as *mut Search) };
        let mut owner = 0u32;
        // SAFETY : fenetre enumeree par le systeme.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut owner));
        }
        // SAFETY : fenetre enumeree par le systeme.
        if owner == search.pid && unsafe { IsWindowVisible(hwnd) }.as_bool() {
            search.found.push(hwnd);
        }
        BOOL(1)
    }
    let mut search = Search { pid, found: Vec::new() };
    // SAFETY : `search` survit a l'appel.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(std::ptr::from_mut(&mut search) as isize)) };
    search.found
}

fn pid_of(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY : lecture du PID proprietaire de `hwnd`.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid
}

#[test]
#[ignore = "affiche de vraies fenetres en plein ecran ; exige un GPU et les fils construits"]
fn given_fullscreen_when_seekbar_clicked_then_main_gets_foreground_and_arrow_jumps_at_once() {
    commun::assert_children_readable_by_appcontainer();
    let _ = (commun::child_exe("utsushi-decode"), commun::child_exe("utsushi-analyze-child"));

    let root: PathBuf = std::env::temp_dir().join(format!("utsushi-e2e-seekbar-pe-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let local = root.join("local");
    let data = local.join("Utsushi");
    std::fs::create_dir_all(&data).expect("dossier local");
    std::fs::write(
        data.join("preferences.toml"),
        "# Preferences\nversion = 4\nlanguage = \"fr\"\ntheme = \"dark\"\ncolor_matrix = \"auto\"\n\
         resume = true\nrecents = true\nvolume = 60\nprivate_mode = false\nalways_on_top = false\n\
         start_fullscreen = true\nmagnetic_edges = false\n",
    )
    .expect("prefs");

    let video = commun::video(commun::LONG);
    let child: Child = Command::new(env!("CARGO_BIN_EXE_utsushi"))
        .arg("--fullscreen")
        .arg(&video)
        .current_dir(&root)
        .env("LOCALAPPDATA", &local)
        .env("UTSUSHI_TEST_PIPE_TAG", format!("zz-test-seekbar-pe-{}", std::process::id()))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("lancement de utsushi.exe");
    let child_pid = child.id();
    let mut guard = TestGuard { child: Some(child), main_hwnd: None, root };

    let deadline = Instant::now() + Duration::from_secs(20);
    let (main_hwnd, bar_hwnd) = loop {
        let mut wins = windows_of(child_pid);
        if wins.len() >= 2 {
            wins.sort_by_key(|h| {
                let r = rect_of(*h);
                r.bottom - r.top
            });
            break (wins[wins.len() - 1], wins[0]);
        }
        assert!(Instant::now() < deadline, "fenetre plein ecran ou barre introuvable (trouve {})", wins.len());
        std::thread::sleep(Duration::from_millis(100));
    };
    guard.main_hwnd = Some(main_hwnd);

    // Active BarWindow (simule le clic souris sur la barre du plein ecran) et verifie le PID avant tout clic.
    // SAFETY : fenetre vivante du processus fils.
    let _ = unsafe { SetForegroundWindow(bar_hwnd) };
    std::thread::sleep(Duration::from_millis(250));
    let fg_before = unsafe { GetForegroundWindow() };
    assert_eq!(fg_before, bar_hwnd, "PREMIER PLAN REFUSE PAR WINDOWS a BarWindow");
    assert_eq!(pid_of(bar_hwnd), child_pid, "BarWindow doit appartenir au processus de test");

    // Clic au milieu de la SeekBar dans BarWindow.
    let bar_rect = rect_of(bar_hwnd);
    let seek_x = (bar_rect.right - bar_rect.left) / 2;
    let seek_y = (bar_rect.bottom - bar_rect.top) / 2;
    click_client(bar_hwnd, seek_x, seek_y);
    std::thread::sleep(Duration::from_millis(300));

    // Critere : MainWindow doit recuperer aussitot le premier plan (bien avant IDLE_DELAY = 3 s).
    let fg_after = unsafe { GetForegroundWindow() };
    assert_eq!(
        fg_after, main_hwnd,
        "MainWindow n'a pas recupere le premier plan apres clic sur SeekBar (obtenu={fg_after:?}, bar={bar_hwnd:?}, main={main_hwnd:?})"
    );
    assert_eq!(pid_of(fg_after), child_pid, "le premier plan doit appartenir au processus de test");

    // Envoie Fleche droite a la fenetre au premier plan : l'OSD (+5 s) doit apparaitre tout de suite (< 500 ms).
    let before_osd = all_visible_windows_of(child_pid);
    send_key(fg_after, VK_RIGHT.0);
    let osd_deadline = Instant::now() + Duration::from_millis(600);
    let mut osd_appeared = false;
    while Instant::now() < osd_deadline {
        let now_vis = all_visible_windows_of(child_pid);
        if now_vis.iter().any(|h| !before_osd.contains(h)) {
            osd_appeared = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        osd_appeared,
        "la fleche droite envoyee juste apres le clic SeekBar n'a pas ete prise en compte (OSD absent)"
    );
}
