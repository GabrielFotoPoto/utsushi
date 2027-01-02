//! D18, C86, C106 de bout en bout : le vrai `utsushi.exe`, à l'écran d'accueil, est placé sur le **second écran** (ou le
//! principal s'il n'y en a qu'un), fermé, relancé, et doit s'y retrouver. Messages et poses sur les seules fenêtres du
//! processus fils ; `%LOCALAPPDATA%` est un dossier temporaire et l'instance est isolée (`UTSUSHI_TEST_PIPE_TAG`).
//! Test `#[ignore]` : il affiche de vraies fenêtres (`scripts/verify.ps1`).
#![cfg(windows)]
#![allow(unsafe_code)]

use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use utsushi_app::placement::{Monitor, monitors};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_F11;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GetWindow, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    PostMessageW, SW_MAXIMIZE, SW_MINIMIZE, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, ShowWindow, WM_CLOSE,
    WM_KEYDOWN,
};
use windows::core::BOOL;

/// Gauche, haut, droite, bas.
type Edges = (i32, i32, i32, i32);

fn player_window(pid: u32) -> Option<HWND> {
    struct Search {
        pid: u32,
        found: Option<HWND>,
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
        // SAFETY : fenêtre énumérée par le système ; la barre du plein écran est possédée par la fenêtre principale.
        let unowned = unsafe { GetWindow(hwnd, GW_OWNER) }.is_err();
        if owner == search.pid
            && (title == "Utsushi" || title.starts_with("Utsushi - "))
            && unowned
            && unsafe { IsWindowVisible(hwnd) }.as_bool()
        {
            search.found = Some(hwnd);
        }
        BOOL(1)
    }
    let mut search = Search { pid, found: None };
    // SAFETY : le rappel ne touche que `search`, qui survit à l'appel.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(std::ptr::from_mut(&mut search) as isize)) };
    search.found
}

fn edges(hwnd: HWND) -> Edges {
    let mut r = RECT::default();
    // SAFETY : fenêtre vivante de notre processus fils, `r` est locale.
    let _ = unsafe { GetWindowRect(hwnd, &mut r) };
    (r.left, r.top, r.right, r.bottom)
}

struct Env(PathBuf);

impl Env {
    fn new(tag: &str, private: bool) -> Env {
        let root = std::env::temp_dir().join(format!("utsushi-e2e-position-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(root.join("local").join("Utsushi")).expect("dossier");
        let env = Env(root);
        std::fs::write(
            env.prefs_path(),
            format!("version = 2\nresume = false\nrecents = false\nprivate_mode = {private}\n"),
        )
        .expect("préférences");
        env
    }

    fn prefs_path(&self) -> PathBuf {
        self.0.join("local").join("Utsushi").join("preferences.toml")
    }

    fn prefs(&self) -> String {
        std::fs::read_to_string(self.prefs_path()).expect("préférences lisibles")
    }

    /// Copie la vidéo de synthèse à trois pistes, à ouvrir au lancement.
    fn video(&self) -> PathBuf {
        let video = self.0.join("ZZ-TEST-trois-pistes.mkv");
        std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ZZ-TEST-m1-trois-pistes.mkv"), &video)
            .expect("copie de la fixture");
        video
    }

    /// Lance le lecteur, appelle `act` sur sa fenêtre, la ferme et attend la sortie.
    fn session<T>(&self, act: impl FnOnce(HWND) -> T) -> T {
        self.session_on(None, act)
    }

    fn session_on<T>(&self, video: Option<&PathBuf>, act: impl FnOnce(HWND) -> T) -> T {
        let mut child: Child = Command::new(env!("CARGO_BIN_EXE_utsushi"))
            .args(video)
            .current_dir(&self.0)
            .env("LOCALAPPDATA", self.0.join("local"))
            .env("UTSUSHI_TEST_PIPE_TAG", format!("position{}", std::process::id()))
            .spawn()
            .expect("lancement de utsushi.exe");
        let deadline = Instant::now() + Duration::from_secs(20);
        let hwnd = loop {
            if let Some(hwnd) = player_window(child.id()) {
                break hwnd;
            }
            assert!(Instant::now() < deadline, "fenêtre du lecteur introuvable");
            std::thread::sleep(Duration::from_millis(100));
        };
        pause();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| act(hwnd)));
        // SAFETY : message posté sur la fenêtre de notre propre processus fils.
        let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        let end = Instant::now() + Duration::from_secs(15);
        while child.try_wait().expect("attente").is_none() {
            if Instant::now() > end {
                let _ = child.kill();
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        match outcome {
            Ok(value) => value,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn pause() {
    std::thread::sleep(Duration::from_millis(1500));
}

fn place(hwnd: HWND, x: i32, y: i32, width: i32, height: i32) {
    // SAFETY : fenêtre vivante de notre processus fils.
    let _ = unsafe { SetWindowPos(hwnd, None, x, y, width, height, SWP_NOZORDER | SWP_NOACTIVATE) };
    pause();
}

/// Le second écran s'il existe, sinon le principal.
fn target() -> Option<Monitor> {
    let all = monitors();
    all.iter().find(|m| !m.primary).or_else(|| all.first()).copied()
}

fn inside(window: Edges, screen: &Monitor, slack: i32) -> bool {
    let (x, y, w, h) = screen.bounds;
    window.0 >= x - slack
        && window.1 >= y - slack
        && window.2 <= x + w as i32 + slack
        && window.3 <= y + h as i32 + slack
}

#[test]
#[ignore = "affiche de vraies fenêtres (une minute) : scripts/verify.ps1"]
fn given_a_window_on_the_second_screen_when_closed_and_relaunched_then_it_is_back_there() {
    let Some(screen) = target() else { return };
    let (left, top) = (screen.work.0, screen.work.1);
    let mut failures = Vec::new();

    // Placée librement, collée au bord gauche (la bordure invisible dépasse, comme avec l'aimantation), en haut à droite.
    let right = left + screen.work.2 as i32;
    for (tag, x, y) in [("libre", left + 200, top + 150), ("gauche", left - 7, top), ("droite", right - 993, top)] {
        let env = Env::new(tag, false);
        let before = env.session(|hwnd| {
            place(hwnd, x, y, 1000, 700);
            edges(hwnd)
        });
        for turn in 0..2 {
            let after = env.session(edges);
            if after != before {
                failures.push(format!("{tag}, relance {turn} : {after:?} au lieu de {before:?}"));
            }
        }
    }

    // Fermée agrandie ou réduite sur cet écran : relancée sur cet écran, à la dernière taille normale.
    for (tag, show) in [("agrandie", SW_MAXIMIZE), ("reduite", SW_MINIMIZE)] {
        let env = Env::new(tag, false);
        let before = env.session(|hwnd| {
            place(hwnd, left + 200, top + 150, 1000, 700);
            let normal = edges(hwnd);
            // SAFETY : fenêtre vivante de notre processus fils.
            let _ = unsafe { ShowWindow(hwnd, show) };
            pause();
            normal
        });
        let after = env.session(edges);
        if after != before {
            failures.push(format!("{tag} : {after:?} au lieu de {before:?}"));
        }
    }

    // Placée et agrandie sur l'écran principal, puis déplacée agrandie sur le second : la relance suit l'écran.
    let env = Env::new("deplacee", false);
    let main_screen = monitors().into_iter().find(|m| m.primary).expect("écran principal");
    env.session(|hwnd| {
        place(hwnd, main_screen.work.0 + 200, main_screen.work.1 + 150, 1000, 700);
        // SAFETY : fenêtre vivante de notre processus fils.
        let _ = unsafe { ShowWindow(hwnd, SW_MAXIMIZE) };
        pause();
        place(hwnd, left, top, screen.work.2 as i32, screen.work.3 as i32);
    });
    let after = env.session(edges);
    if !inside(after, &screen, 8) {
        failures.push(format!("agrandie puis déplacée : {after:?} hors de {screen:?}"));
    }

    // Dépasse un peu au-dessus de l'écran : relancée sur le même écran, entièrement visible.
    let env = Env::new("dessus", false);
    env.session(|hwnd| place(hwnd, left + 200, top - 60, 1000, 700));
    let after = env.session(edges);
    if !inside(after, &screen, 8) {
        failures.push(format!("au-dessus du bord : {after:?} hors de {screen:?}"));
    }

    // Vidéo en plein écran (F11) sur le second écran, fermée ainsi : même place, même taille à la relance.
    let env = Env::new("plein-ecran", false);
    let video = env.video();
    let before = env.session_on(Some(&video), |hwnd| {
        pause();
        place(hwnd, left + 200, top + 150, 1000, 700);
        let normal = edges(hwnd);
        // SAFETY : message posté sur la fenêtre de notre propre processus fils.
        let _ = unsafe { PostMessageW(Some(hwnd), WM_KEYDOWN, WPARAM(usize::from(VK_F11.0)), LPARAM(0)) };
        pause();
        assert_ne!(edges(hwnd), normal, "plein écran obtenu");
        normal
    });
    let after = env.session(edges);
    if after != before {
        failures.push(format!("plein écran : {after:?} au lieu de {before:?}"));
    }

    // C87 : mode privé, rien n'est écrit.
    let env = Env::new("prive", true);
    let written = env.prefs();
    env.session(|hwnd| place(hwnd, left + 200, top + 150, 1000, 700));
    assert_eq!(env.prefs(), written, "mode privé : préférences intactes");

    assert!(failures.is_empty(), "{failures:#?}");
}
