//! Lot M.0 de bout en bout : le vrai `utsushi.exe`, à l'écran d'accueil, ouvre son menu contextuel au clic droit et à la
//! touche Menu, au bon endroit, avec la fenêtre possédée du spike, et le ferme à Échap sans rien ouvrir (M0.1, M0.4, M0.8).
//!
//! Tout part par des messages postés **sur les fenêtres du processus fils** (aucune entrée globale, aucune souris ni
//! touche réelle) ; `%LOCALAPPDATA%` est redirigé vers un dossier temporaire. Test `#[ignore]` : il affiche de vraies
//! fenêtres quelques secondes (`scripts/verify.ps1`). Non couvert ici : le premier plan réellement pris par le menu, que
//! Windows réserve au processus qui a l'interaction de l'utilisateur (voir le rapport du lot).
#![cfg(windows)]
#![allow(unsafe_code)]

use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_APPS, VK_DOWN, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GetWindow, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    PostMessageW, WM_CLOSE, WM_KEYDOWN, WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP,
};
use windows::core::BOOL;

/// Les fenêtres visibles de ce processus qui portent l'un de ces titres.
fn windows_titled(pid: u32, titles: &[&str]) -> Vec<HWND> {
    struct Search<'a> {
        pid: u32,
        titles: &'a [&'a str],
        found: Vec<HWND>,
    }
    unsafe extern "system" fn each(hwnd: HWND, search: LPARAM) -> BOOL {
        // SAFETY : `search` pointe sur le `Search` de l'appelant, vivant pendant l'énumération.
        let search = unsafe { &mut *(search.0 as *mut Search) };
        let mut owner = 0u32;
        let mut title = [0u16; 64];
        // SAFETY : fenêtre énumérée par le système, tampon local.
        let len = unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut owner));
            GetWindowTextW(hwnd, &mut title)
        };
        let title = String::from_utf16_lossy(&title[..usize::try_from(len).unwrap_or(0)]);
        // SAFETY : fenêtre énumérée par le système.
        if owner == search.pid && search.titles.contains(&title.as_str()) && unsafe { IsWindowVisible(hwnd) }.as_bool()
        {
            search.found.push(hwnd);
        }
        BOOL(1)
    }
    let mut search = Search { pid, titles, found: Vec::new() };
    // SAFETY : le rappel ne touche que `search`, qui survit à l'appel.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(std::ptr::from_mut(&mut search) as isize)) };
    search.found
}

fn wait_for<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(found) = probe() {
            return found;
        }
        assert!(Instant::now() < deadline, "{what} : introuvable");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn rect_of(hwnd: HWND) -> RECT {
    let mut rect = RECT::default();
    // SAFETY : fenêtre vivante de notre processus fils, `rect` est locale.
    let _ = unsafe { GetWindowRect(hwnd, &mut rect) };
    rect
}

fn post(hwnd: HWND, message: u32, wparam: usize, lparam: isize) {
    // SAFETY : message posté sur une fenêtre de notre propre processus fils.
    let _ = unsafe { PostMessageW(Some(hwnd), message, WPARAM(wparam), LPARAM(lparam)) };
}

fn client_point(x: i32, y: i32) -> isize {
    ((y as isize) << 16) | (x as isize & 0xFFFF)
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const PLAYER: &[&str] = &["Utsushi"];
const MENU: &[&str] = &["Menu contextuel", "Context menu"];

#[test]
#[ignore = "affiche une vraie fenêtre (quelques secondes) : scripts/verify.ps1"]
fn m0_given_the_home_screen_when_a_right_click_and_the_menu_key_arrive_then_the_menu_opens_at_the_right_place_and_escape_closes_it()
 {
    let scratch = Scratch(std::env::temp_dir().join(format!("utsushi-e2e-menu-{}", std::process::id())));
    let local = scratch.0.join("local");
    std::fs::create_dir_all(&local).expect("dossier");
    let mut child: Child = Command::new(env!("CARGO_BIN_EXE_utsushi"))
        .current_dir(&scratch.0)
        .env("LOCALAPPDATA", &local)
        .spawn()
        .expect("lancement de utsushi.exe");
    let pid = child.id();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let main = wait_for("fenêtre du lecteur", || windows_titled(pid, PLAYER).first().copied());
        std::thread::sleep(Duration::from_millis(1500));
        let mut origin = POINT { x: 0, y: 0 };
        // SAFETY : fenêtre vivante de notre processus fils, `origin` est locale.
        assert!(unsafe { ClientToScreen(main, &mut origin) }.as_bool());
        assert!(windows_titled(pid, MENU).is_empty(), "pas de menu avant le clic droit");

        // Clic droit à 200, 150 de la zone cliente, sur l'écran d'accueil : le menu s'ouvre, coin haut gauche au pointeur.
        let at = client_point(200, 150);
        post(main, WM_MOUSEMOVE, 0, at);
        post(main, WM_RBUTTONDOWN, 2, at);
        post(main, WM_RBUTTONUP, 0, at);
        let menu = wait_for("menu après clic droit", || windows_titled(pid, MENU).first().copied());
        let rect = rect_of(menu);
        assert_eq!((rect.left, rect.top), (origin.x + 200, origin.y + 150), "coin haut gauche au pointeur : {rect:?}");
        assert!(rect.right - rect.left >= 200 && rect.bottom - rect.top >= 120, "taille plausible : {rect:?}");
        // SAFETY : fenêtre vivante de notre processus fils.
        assert_eq!(unsafe { GetWindow(menu, GW_OWNER) }.ok(), Some(main), "possédé par le lecteur");

        // Bas puis Échap : la sélection bouge, Échap ferme sans rien ouvrir (aucune fenêtre de dialogue).
        post(menu, WM_KEYDOWN, usize::from(VK_DOWN.0), 0);
        post(menu, WM_KEYDOWN, usize::from(VK_ESCAPE.0), 0);
        wait_for("menu fermé par Échap", || windows_titled(pid, MENU).is_empty().then_some(()));
        assert!(windows_titled(pid, PLAYER).contains(&main), "le lecteur reste ouvert");

        // Touche Menu : le menu s'ouvre au centre de la zone cliente de l'accueil.
        post(main, WM_KEYDOWN, usize::from(VK_APPS.0), 0);
        let menu = wait_for("menu après la touche Menu", || windows_titled(pid, MENU).first().copied());
        let (rect, window) = (rect_of(menu), rect_of(main));
        let centre = ((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2);
        let (cx, cy) = ((window.left + window.right) / 2, (window.top + window.bottom) / 2);
        // Au centre de la zone de l'accueil : centré en largeur, dans la partie haute de la fenêtre (la barre est dessous).
        assert!((centre.0 - cx).abs() <= 40, "centré en largeur : menu {centre:?}, lecteur {:?}", (cx, cy));
        assert!(
            centre.1 > origin.y && centre.1 < window.bottom,
            "dans la zone cliente : menu {centre:?}, lecteur {window:?}"
        );
        post(menu, WM_KEYDOWN, usize::from(VK_ESCAPE.0), 0);
        wait_for("menu fermé par Échap (2)", || windows_titled(pid, MENU).is_empty().then_some(()));
        post(main, WM_CLOSE, 0, 0);
    }));
    let end = Instant::now() + Duration::from_secs(15);
    while child.try_wait().expect("attente").is_none() {
        if Instant::now() > end {
            let _ = child.kill();
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if let Err(panic) = outcome {
        let _ = child.kill();
        std::panic::resume_unwind(panic);
    }
}
