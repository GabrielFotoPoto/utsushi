//! Sous-lot 2.6, de bout en bout : le vrai `utsushi.exe` ouvre sa fenêtre là où les préférences le disent (C86, C106),
//! la retient à la fermeture (D18), n'écrit rien en mode privé (C87), reste au-dessus des autres avec sa barre du plein
//! écran (C88) et s'ouvre en plein écran sur demande (C89). `%LOCALAPPDATA%` est redirigé vers un dossier temporaire ;
//! la fenêtre est fermée par un message `WM_CLOSE` posté sur **sa** fenêtre, jamais par une entrée globale.
//!
//! Tests `#[ignore]` : ils affichent de vraies fenêtres (quelques secondes chacun) et exigent un GPU et les fils
//! construits ; `scripts/verify.ps1` les lance. Données fictives seulement.
#![cfg(windows)]
#![allow(unsafe_code)]

mod commun;

use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use utsushi_app::placement::{self, MIN_SIZE};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetClientRect, GetWindowLongW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
    IsWindowVisible, PostMessageW, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, WM_CLOSE, WS_EX_TOPMOST,
};
use windows::core::BOOL;

/// Nom fictif de la vidéo : rien dans les données ne doit le contenir hors liste des récents.
const MARKER: &str = "ZZ-TEST-fenetre";

/// Les fenêtres visibles de ce processus qui portent « Utsushi » ou « Utsushi - <nom> » (la fenêtre du lecteur, puis
/// sa barre du plein écran quand elle est montrée, toujours titrée « Utsushi »).
fn windows_of(pid: u32) -> Vec<HWND> {
    struct Search {
        pid: u32,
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
        if owner == search.pid
            && (title == "Utsushi" || title.starts_with("Utsushi - "))
            && unsafe { IsWindowVisible(hwnd) }.as_bool()
        {
            search.found.push(hwnd);
        }
        BOOL(1)
    }
    let mut search = Search { pid, found: Vec::new() };
    // SAFETY : le rappel ne touche que `search`, qui survit à l'appel.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(std::ptr::from_mut(&mut search) as isize)) };
    search.found
}

fn outer(hwnd: HWND) -> RECT {
    let mut rect = RECT::default();
    // SAFETY : fenêtre vivante de notre processus fils, `rect` est locale.
    let _ = unsafe { GetWindowRect(hwnd, &mut rect) };
    rect
}

fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut rect = RECT::default();
    // SAFETY : comme ci-dessus.
    let _ = unsafe { GetClientRect(hwnd, &mut rect) };
    (rect.right - rect.left, rect.bottom - rect.top)
}

fn is_topmost(hwnd: HWND) -> bool {
    // SAFETY : fenêtre vivante de notre processus fils.
    let style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) };
    style as u32 & WS_EX_TOPMOST.0 != 0
}

struct Env {
    root: PathBuf,
    local: PathBuf,
    video: PathBuf,
}

impl Env {
    fn new(tag: &str) -> Env {
        let _ = (commun::child_exe("utsushi-decode"), commun::child_exe("utsushi-analyze-child"));
        let root = std::env::temp_dir().join(format!("utsushi-e2e-fenetre-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let local = root.join("local");
        std::fs::create_dir_all(&local).expect("dossier");
        let video = root.join(format!("{MARKER}.mp4"));
        std::fs::copy(commun::video(commun::LONG), &video).expect("copie de la vidéo de synthèse");
        Env { root, local, video }
    }

    fn data(&self) -> PathBuf {
        self.local.join("Utsushi")
    }

    fn put_prefs(&self, text: &str) {
        std::fs::create_dir_all(self.data()).expect("dossier");
        std::fs::write(self.data().join("preferences.toml"), text).expect("préférences");
    }

    fn prefs(&self) -> String {
        std::fs::read_to_string(self.data().join("preferences.toml")).expect("préférences lisibles")
    }

    /// Lance le lecteur sur la vidéo, attend sa fenêtre, appelle `inspect` (qui peut la déplacer), puis ferme la fenêtre
    /// et attend la sortie du processus.
    fn session(&self, extra: &[&str], inspect: impl FnOnce(u32, HWND)) {
        commun::assert_children_readable_by_appcontainer();
        let mut command = Command::new(env!("CARGO_BIN_EXE_utsushi"));
        command.args(extra).arg(&self.video).current_dir(&self.root).env("LOCALAPPDATA", &self.local);
        let mut child: Child = command.spawn().expect("lancement de utsushi.exe");
        let deadline = Instant::now() + Duration::from_secs(20);
        let hwnd = loop {
            if let Some(hwnd) = windows_of(child.id()).first().copied() {
                break hwnd;
            }
            assert!(Instant::now() < deadline, "fenêtre du lecteur introuvable");
            std::thread::sleep(Duration::from_millis(100));
        };
        // Laisse la fenêtre prendre sa place définitive (Slint la dimensionne au premier tour de la boucle).
        std::thread::sleep(Duration::from_millis(1500));
        // Une assertion qui échoue dans `inspect` ne doit pas laisser le lecteur ouvert sur l'écran de l'utilisateur.
        let id = child.id();
        if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| inspect(id, hwnd))) {
            let _ = child.kill();
            std::panic::resume_unwind(panic);
        }
        // SAFETY : message posté sur la fenêtre de notre propre processus fils.
        let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        let end = Instant::now() + Duration::from_secs(15);
        while child.try_wait().expect("attente").is_none() {
            if Instant::now() > end {
                let _ = child.kill();
                panic!("le lecteur ne s'est pas arrêté à la fermeture de sa fenêtre");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn value_of(prefs: &str, key: &str) -> i32 {
    prefs
        .lines()
        .find_map(|line| line.strip_prefix(key)?.trim_start().strip_prefix('='))
        .unwrap_or_else(|| panic!("{key} absent de :\n{prefs}"))
        .trim()
        .parse()
        .unwrap_or_else(|_| panic!("{key} illisible dans :\n{prefs}"))
}

fn primary_work() -> (i32, i32, u32, u32) {
    placement::monitors().into_iter().find(|monitor| monitor.primary).expect("un écran principal").work
}

fn prefs_with(extra: &str) -> String {
    format!("version = 2\nresume = false\nrecents = false\n{extra}")
}

#[test]
#[ignore = "affiche une vraie fenêtre ; exige un GPU et les fils construits (scripts/verify.ps1)"]
fn c106_given_a_valid_remembered_place_when_the_player_starts_then_the_window_opens_there_and_is_remembered_after_a_move()
 {
    let env = Env::new("place");
    let (left, top, _, _) = primary_work();
    let (x, y) = (left + 60, top + 50);
    env.put_prefs(&prefs_with(&format!(
        "always_on_top = true\nwindow_x = {x}\nwindow_y = {y}\nwindow_w = 800\nwindow_h = 500\n"
    )));
    env.session(&[], |_, hwnd| {
        let rect = outer(hwnd);
        assert_eq!((rect.left, rect.top), (x, y), "la fenêtre s'ouvre à la place retenue");
        assert_eq!(client_size(hwnd), (800, 500), "à la taille retenue");
        assert!(is_topmost(hwnd), "C88 : « toujours au-dessus » appliqué à l'ouverture");
        // L'utilisateur déplace et redimensionne la fenêtre.
        // SAFETY : fenêtre vivante de notre processus fils.
        let _ = unsafe { SetWindowPos(hwnd, None, x + 40, y + 30, 900, 650, SWP_NOZORDER | SWP_NOACTIVATE) };
        std::thread::sleep(Duration::from_millis(500));
    });
    let prefs = env.prefs();
    assert_eq!((value_of(&prefs, "window_x"), value_of(&prefs, "window_y")), (x + 40, y + 30), "{prefs}");
    let (width, height) = (value_of(&prefs, "window_w"), value_of(&prefs, "window_h"));
    assert!(width > 0 && width <= 900 && height > 0 && height <= 650, "zone intérieure retenue : {width}x{height}");
    assert!(!prefs.contains("zoom"), "C105 : aucun zoom retenu");
}

#[test]
#[ignore = "affiche une vraie fenêtre ; exige un GPU et les fils construits (scripts/verify.ps1)"]
fn c86_c106_given_a_place_outside_every_screen_when_the_player_starts_then_it_opens_fully_visible_on_the_main_screen() {
    let env = Env::new("hors-ecran");
    env.put_prefs(&prefs_with("window_x = 30000\nwindow_y = -20000\nwindow_w = 100\nwindow_h = 100\n"));
    let monitor = placement::monitors().into_iter().find(|m| m.primary).expect("écran principal");
    env.session(&[], |_, hwnd| {
        let rect = outer(hwnd);
        let (x, y, w, h) = monitor.bounds;
        assert!(
            rect.left >= x
                && rect.top >= y
                && i64::from(rect.right) <= i64::from(x) + i64::from(w)
                && i64::from(rect.bottom) <= i64::from(y) + i64::from(h),
            "fenêtre {rect:?} hors de l'écran principal {:?}",
            monitor.bounds
        );
        let (width, height) = client_size(hwnd);
        assert!(
            width >= i32::try_from(MIN_SIZE.0).unwrap_or(0) && height >= i32::try_from(MIN_SIZE.1).unwrap_or(0),
            "{width}x{height}"
        );
    });
    let prefs = env.prefs();
    let x = value_of(&prefs, "window_x");
    assert!(x != 30000, "la place hors écran n'est pas reprise : {prefs}");
}

#[test]
#[ignore = "affiche une vraie fenêtre ; exige un GPU et les fils construits (scripts/verify.ps1)"]
fn c87_given_the_private_mode_when_the_window_is_moved_then_closed_then_the_preferences_are_untouched() {
    let env = Env::new("prive");
    let (left, top, _, _) = primary_work();
    let prefs = prefs_with(&format!(
        "private_mode = true\nwindow_x = {}\nwindow_y = {}\nwindow_w = 800\nwindow_h = 500\n",
        left + 60,
        top + 50
    ));
    env.put_prefs(&prefs);
    env.session(&[], |_, hwnd| {
        // SAFETY : fenêtre vivante de notre processus fils.
        let _ = unsafe { SetWindowPos(hwnd, None, left + 120, top + 90, 700, 500, SWP_NOZORDER | SWP_NOACTIVATE) };
        std::thread::sleep(Duration::from_millis(500));
    });
    assert_eq!(env.prefs(), prefs, "mode privé : le fichier n'est pas réécrit");
    let names: Vec<String> = std::fs::read_dir(env.data())
        .expect("dossier")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["preferences.toml"], "et rien d'autre n'est créé");
}

#[test]
#[ignore = "affiche une vraie fenêtre ; exige un GPU et les fils construits (scripts/verify.ps1)"]
fn c88_c89_given_always_on_top_and_fullscreen_at_start_when_the_player_plays_then_the_window_and_its_bar_are_topmost() {
    let env = Env::new("plein-ecran");
    env.put_prefs(&prefs_with("always_on_top = true\nstart_fullscreen = true\n"));
    env.session(&[], |pid, hwnd| {
        // La barre du plein écran n'apparaît qu'avec la première image, puis se masque après 3 s sans mouvement.
        let deadline = Instant::now() + Duration::from_secs(6);
        let all = loop {
            let all = windows_of(pid);
            if all.len() >= 2 || Instant::now() > deadline {
                break all;
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        assert!(all.len() >= 2, "la barre du plein écran est montrée ({} fenêtre)", all.len());
        let screen = outer(hwnd);
        assert!(screen.right - screen.left >= 640 && screen.bottom - screen.top >= 420, "plein écran : {screen:?}");
        for window in all {
            assert!(is_topmost(window), "C88 : toute fenêtre du lecteur reste au-dessus, barre comprise");
        }
    });
}
