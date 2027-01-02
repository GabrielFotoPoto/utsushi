//! Lot Z2 de bout en bout : le vrai `utsushi.exe` lit une vidéo de synthèse, reçoit Alt+1 à Alt+5 et la zone vidéo de sa
//! fenêtre est mesurée au pixel physique. `%LOCALAPPDATA%` est un dossier temporaire et l'instance est isolée
//! (`UTSUSHI_TEST_PIPE_TAG`). Les touches sont postées à la seule fenêtre du processus fils, les modificateurs étant posés
//! dans l'état clavier de son fil : aucune saisie globale.
//!
//! Tests `#[ignore]` : ils affichent de vraies fenêtres et exigent un GPU et les fils construits.
//! À lancer avec `--test-threads=1` (ils partagent l'écran). Données fictives seulement.
#![cfg(windows)]
#![allow(unsafe_code)]

mod commun;

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use utsushi_app::placement::{Monitor, monitors};
use utsushi_media::synth::{Spec, VideoCodec};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardState, SetKeyboardState, VK_APPS, VK_CONTROL, VK_F11, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_MENU,
    VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GW_OWNER, GetWindow, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible, IsZoomed, PostMessageW, SW_MAXIMIZE, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
    ShowWindow, WM_CLOSE, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};
use windows::core::BOOL;

const HD: Spec = Spec::new(VideoCodec::H264, 1280, 720, 10, 900);
/// Assez petite pour que 25 % soit refusé à toute échelle de Windows.
const SD: Spec = Spec::new(VideoCodec::H264, 640, 360, 10, 900);
const UHD: Spec = Spec::new(VideoCodec::H264, 3840, 2160, 5, 450);

/// Touches de la rangée des chiffres (code virtuel, code de balayage).
const DIGITS: [(u16, isize); 5] = [(0x31, 0x02), (0x32, 0x03), (0x33, 0x04), (0x34, 0x05), (0x35, 0x06)];
const KEY_P: (u16, isize) = (0x50, 0x19);
const KEY_V: (u16, isize) = (0x56, 0x2F);
const QUARTER: usize = 0;
const ORIGINAL: usize = 2;
const LARGER: usize = 3;
const DOUBLE: usize = 4;

/// Gauche, haut, largeur, hauteur.
type Area = (i32, i32, i32, i32);

fn area(hwnd: HWND) -> Area {
    let mut r = RECT::default();
    // SAFETY : fenêtre vivante de notre processus fils, `r` est locale.
    let _ = unsafe { GetWindowRect(hwnd, &mut r) };
    (r.left, r.top, r.right - r.left, r.bottom - r.top)
}

fn player_window(pid: u32) -> Option<HWND> {
    struct Search {
        pid: u32,
        found: Option<HWND>,
    }
    unsafe extern "system" fn each(hwnd: HWND, search: LPARAM) -> BOOL {
        // SAFETY : `search` pointe sur le `Search` de l'appelant, vivant pendant l'énumération.
        let search = unsafe { &mut *(search.0 as *mut Search) };
        let mut owner = 0u32;
        let mut title = [0u16; 128];
        // SAFETY : fenêtre énumérée par le système, tampon local.
        let len = unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut owner));
            GetWindowTextW(hwnd, &mut title)
        };
        let title = String::from_utf16_lossy(&title[..usize::try_from(len).unwrap_or(0)]);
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

fn window_titled(pid: u32, wanted: &'static str) -> Option<HWND> {
    struct Search {
        pid: u32,
        wanted: &'static str,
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
        if owner == search.pid && title == search.wanted && unsafe { IsWindowVisible(hwnd) }.as_bool() {
            search.found = Some(hwnd);
        }
        BOOL(1)
    }
    let mut search = Search { pid, wanted, found: None };
    // SAFETY : le rappel ne touche que `search`, qui survit à l'appel.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(std::ptr::from_mut(&mut search) as isize)) };
    search.found
}

/// La fenêtre fille de la vidéo (la seule fille du lecteur).
fn video_child(player: HWND) -> Option<HWND> {
    unsafe extern "system" fn each(hwnd: HWND, found: LPARAM) -> BOOL {
        // SAFETY : `found` pointe sur l'`Option` de l'appelant, vivante pendant l'énumération.
        let found = unsafe { &mut *(found.0 as *mut Option<HWND>) };
        found.get_or_insert(hwnd);
        BOOL(0)
    }
    let mut found: Option<HWND> = None;
    // SAFETY : le rappel ne touche que `found`, qui survit à l'appel.
    let _ = unsafe { EnumChildWindows(Some(player), Some(each), LPARAM(std::ptr::from_mut(&mut found) as isize)) };
    found
}

/// Vrai si une superposition (fenêtre visible possédée par le lecteur, avec une surface) est à l'écran.
fn overlay_shown(player: HWND) -> bool {
    struct Search {
        player: HWND,
        found: bool,
    }
    unsafe extern "system" fn each(hwnd: HWND, search: LPARAM) -> BOOL {
        // SAFETY : `search` pointe sur le `Search` de l'appelant, vivant pendant l'énumération.
        let search = unsafe { &mut *(search.0 as *mut Search) };
        // SAFETY : fenêtre énumérée par le système.
        let owned = unsafe { GetWindow(hwnd, GW_OWNER) }.is_ok_and(|owner| owner == search.player);
        let (_, _, width, height) = area(hwnd);
        // SAFETY : fenêtre énumérée par le système.
        search.found |= owned && width > 1 && height > 1 && unsafe { IsWindowVisible(hwnd) }.as_bool();
        BOOL(1)
    }
    let mut search = Search { player, found: false };
    // SAFETY : le rappel ne touche que `search`, qui survit à l'appel.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(std::ptr::from_mut(&mut search) as isize)) };
    search.found
}

fn menu_shown(pid: u32) -> bool {
    ["Menu contextuel", "Context menu"].iter().any(|title| window_titled(pid, title).is_some())
}

/// La touche à poster pour un modificateur tenu (les variantes gauches ne servent qu'à l'état clavier).
fn modifier(code: u16) -> Option<(u16, isize)> {
    [(VK_MENU.0, 0x38), (VK_CONTROL.0, 0x1D), (VK_SHIFT.0, 0x2A)].into_iter().find(|&(key, _)| key == code)
}

#[derive(Clone, Copy)]
struct Player {
    window: HWND,
    video: HWND,
}

impl Player {
    fn zone(self) -> (i32, i32) {
        let (_, _, width, height) = area(self.video);
        (width, height)
    }

    fn zoomed(self) -> bool {
        // SAFETY : fenêtre vivante de notre processus fils.
        unsafe { IsZoomed(self.window).as_bool() || IsIconic(self.window).as_bool() }
    }

    fn post(self, message: u32, key: (u16, isize), up: bool) {
        let lparam = 1 | (key.1 << 16) | if up { 3 << 30 } else { 0 };
        // SAFETY : message posté sur la fenêtre de notre propre processus fils.
        let _ = unsafe { PostMessageW(Some(self.window), message, WPARAM(usize::from(key.0)), LPARAM(lparam)) };
    }

    /// Tape `keys` à la suite, les modificateurs `held` étant tenus dans l'état clavier du fil du lecteur.
    fn chord(self, held: &[u16], keys: &[(u16, isize)]) {
        // SAFETY : attache temporaire à la file d'entrée du fil de notre processus fils, détachée avant de rendre.
        unsafe {
            let target = GetWindowThreadProcessId(self.window, None);
            let own = GetCurrentThreadId();
            assert!(AttachThreadInput(own, target, true).as_bool(), "attache au fil du lecteur");
            let mut before = [0u8; 256];
            GetKeyboardState(&mut before).expect("état clavier");
            let mut state = before;
            for &code in held {
                state[usize::from(code)] = 0x80;
            }
            SetKeyboardState(&state).expect("état clavier");
            let alt = held.contains(&VK_MENU.0) && !held.contains(&VK_CONTROL.0);
            let (down, up) = if alt { (WM_SYSKEYDOWN, WM_SYSKEYUP) } else { (WM_KEYDOWN, WM_KEYUP) };
            // Slint tient ses modificateurs à partir des appuis de ces touches, pas de l'état clavier.
            let modifiers: Vec<(u16, isize)> = held.iter().filter_map(|&code| modifier(code)).collect();
            for &key in &modifiers {
                self.post(down, key, false);
            }
            for &key in keys {
                self.post(down, key, false);
                self.post(up, key, true);
            }
            for &key in modifiers.iter().rev() {
                self.post(up, key, true);
            }
            // Laisse le lecteur lire ses messages avant de relâcher les modificateurs.
            std::thread::sleep(Duration::from_millis(400));
            let _ = SetKeyboardState(&before);
            let _ = AttachThreadInput(own, target, false);
        }
    }

    fn scale(self, sizes: &[usize]) {
        let keys: Vec<_> = sizes.iter().map(|&at| DIGITS[at]).collect();
        self.chord(&[VK_MENU.0, VK_LMENU.0], &keys);
    }

    fn ctrl_shift(self, key: (u16, isize)) {
        self.chord(&[VK_CONTROL.0, VK_LCONTROL.0, VK_SHIFT.0, VK_LSHIFT.0], &[key]);
        pause();
    }

    fn fullscreen(self) {
        self.post(WM_KEYDOWN, (VK_F11.0, 0x57), false);
        self.post(WM_KEYUP, (VK_F11.0, 0x57), true);
        pause();
    }

    fn maximize(self) {
        // SAFETY : fenêtre vivante de notre processus fils.
        let _ = unsafe { ShowWindow(self.window, SW_MAXIMIZE) };
        pause();
    }

    fn move_to(self, x: i32, y: i32, width: i32, height: i32) {
        // SAFETY : fenêtre vivante de notre processus fils.
        let _ = unsafe { SetWindowPos(self.window, None, x, y, width, height, SWP_NOZORDER | SWP_NOACTIVATE) };
        pause();
    }

    /// Envoie la demande puis relève les tailles successives de la fenêtre pendant deux secondes.
    fn sizes_while_scaling(self, size: usize) -> Vec<(i32, i32)> {
        let window = self.window.0 as isize;
        let watcher = std::thread::spawn(move || {
            let window = HWND(window as *mut _);
            let end = Instant::now() + Duration::from_secs(2);
            let mut seen: Vec<(i32, i32)> = Vec::new();
            while Instant::now() < end {
                let (_, _, width, height) = area(window);
                if seen.last() != Some(&(width, height)) {
                    seen.push((width, height));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            seen
        });
        self.scale(&[size]);
        watcher.join().expect("relevé")
    }

    #[track_caller]
    fn expect_zone(self, expected: (i32, i32), what: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.zone() != expected && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        // La mesure doit tenir : pas de retour à une autre taille ensuite.
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(self.zone(), expected, "{what} : zone vidéo, fenêtre {:?}", area(self.window));
        assert!(!self.zoomed(), "{what} : fenêtre normale");
    }
}

fn pause() {
    std::thread::sleep(Duration::from_millis(1500));
}

struct Env {
    root: PathBuf,
    video: PathBuf,
}

impl Env {
    fn new(tag: &str, spec: Spec) -> Env {
        // Les mesures sont en pixels physiques.
        // SAFETY : réglage du processus de test seulement ; un second appel échoue sans effet.
        let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let _ = (commun::child_exe("utsushi-decode"), commun::child_exe("utsushi-analyze-child"));
        let root = std::env::temp_dir().join(format!("utsushi-e2e-taille-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let folder = root.join("videos");
        std::fs::create_dir_all(&folder).expect("dossier");
        std::fs::create_dir_all(root.join("local").join("Utsushi")).expect("dossier");
        let video = folder.join("ZZ-TEST-taille.mp4");
        std::fs::copy(commun::video(spec), &video).expect("copie de la vidéo de synthèse");
        let env = Env { root, video };
        let primary = monitors().into_iter().find(|m| m.primary).expect("écran principal");
        std::fs::write(
            env.prefs_path(),
            format!(
                "version = 2\nresume = false\nrecents = false\nwindow_x = {}\nwindow_y = {}\nwindow_w = 1000\nwindow_h = 700\n",
                primary.work.0 + 100,
                primary.work.1 + 100
            ),
        )
        .expect("préférences");
        env
    }

    fn prefs_path(&self) -> PathBuf {
        self.root.join("local").join("Utsushi").join("preferences.toml")
    }

    fn prefs(&self) -> String {
        std::fs::read_to_string(self.prefs_path()).expect("préférences lisibles")
    }

    fn folder(&self) -> &Path {
        self.video.parent().expect("dossier")
    }

    /// Lance le lecteur sur `target`, attend la première image, appelle `act`, ferme la fenêtre et attend la sortie.
    fn session<T>(&self, target: &Path, act: impl FnOnce(Player) -> T) -> T {
        commun::assert_children_readable_by_appcontainer();
        let mut child: Child = Command::new(env!("CARGO_BIN_EXE_utsushi"))
            .arg(target)
            .current_dir(&self.root)
            .env("LOCALAPPDATA", self.root.join("local"))
            .env("UTSUSHI_TEST_PIPE_TAG", format!("taille{}", std::process::id()))
            .spawn()
            .expect("lancement de utsushi.exe");
        let pid = child.id();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let deadline = Instant::now() + Duration::from_secs(30);
            let player = loop {
                if let Some(window) = player_window(pid)
                    && let Some(video) = video_child(window)
                    // SAFETY : fenêtre fille de notre processus fils.
                    && unsafe { IsWindowVisible(video) }.as_bool()
                {
                    break Player { window, video };
                }
                assert!(Instant::now() < deadline, "vidéo du lecteur introuvable");
                std::thread::sleep(Duration::from_millis(100));
            };
            pause();
            let value = act(player);
            // SAFETY : message posté sur la fenêtre de notre propre processus fils.
            let _ = unsafe { PostMessageW(Some(player.window), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            value
        }));
        let end = Instant::now() + Duration::from_secs(15);
        while outcome.is_ok() && child.try_wait().expect("attente").is_none() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(100));
        }
        // Seul le lecteur lancé ci-dessus est arrêté.
        let _ = child.kill();
        let _ = child.wait();
        outcome.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn second_screen() -> Option<Monitor> {
    monitors().into_iter().find(|m| !m.primary)
}

/// Lot Z3 : une taille refusée ou adaptée est dite sur la vidéo pendant 3 s ; une taille qui tient ne dit rien.
#[test]
#[ignore = "affiche de vraies fenêtres ; exige un GPU et les fils construits"]
fn given_a_refused_or_oversized_size_when_asked_then_a_message_shows_on_the_video_for_three_seconds() {
    for (spec, size, said) in [(SD, QUARTER, true), (UHD, ORIGINAL, true), (HD, ORIGINAL, false)] {
        let env = Env::new(&format!("message{}{size}", u8::from(said)), spec);
        env.session(&env.video, |player| {
            assert!(!overlay_shown(player.window), "aucun message avant la demande");
            // `scale` rend la main 400 ms après l'envoi.
            player.scale(&[size]);
            std::thread::sleep(Duration::from_millis(500));
            assert_eq!(overlay_shown(player.window), said, "{said} : message à l'écran");
            std::thread::sleep(Duration::from_millis(1200));
            assert_eq!(overlay_shown(player.window), said, "toujours là après 2 s");
            std::thread::sleep(Duration::from_millis(2000));
            assert!(!overlay_shown(player.window), "parti après 3 s");
        });
    }
}

/// Lot Z3 : un menu ouvert se ferme quand la vidéo suivante démarre seule (un dossier ouvert enchaîne).
#[test]
#[ignore = "affiche de vraies fenêtres ; exige un GPU et les fils construits"]
fn given_an_open_menu_when_the_next_video_starts_by_itself_then_the_menu_closes() {
    let env = Env::new("suivant", Spec::new(VideoCodec::H264, 640, 360, 10, 100));
    std::fs::copy(&env.video, env.folder().join("ZZ-TEST-taille2.mp4")).expect("seconde vidéo");
    env.session(env.folder(), |player| {
        // SAFETY : fenêtre vivante de notre processus fils.
        let pid = unsafe {
            let mut pid = 0;
            GetWindowThreadProcessId(player.window, Some(&mut pid));
            pid
        };
        player.post(WM_KEYDOWN, (VK_APPS.0, 0x5D), false);
        std::thread::sleep(Duration::from_millis(1000));
        assert!(menu_shown(pid), "menu ouvert pendant la première vidéo");
        let deadline = Instant::now() + Duration::from_secs(20);
        while menu_shown(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(!menu_shown(pid), "menu fermé au démarrage de la suivante");
    });
}

#[test]
#[ignore = "affiche de vraies fenêtres ; exige un GPU et les fils construits"]
fn given_a_windowed_video_when_alt_3_then_the_video_zone_is_exact_also_with_the_playlist_and_the_minimal_view() {
    let env = Env::new("fenetre", HD);
    env.session(env.folder(), |player| {
        player.scale(&[ORIGINAL]);
        player.expect_zone((1280, 720), "fenêtre");

        let before = area(player.window);
        player.ctrl_shift(KEY_P);
        assert_ne!(player.zone(), (1280, 720), "la liste prend de la place ({before:?})");
        player.scale(&[ORIGINAL]);
        player.expect_zone((1280, 720), "liste de lecture ouverte");
        player.ctrl_shift(KEY_P);

        player.ctrl_shift(KEY_V);
        player.scale(&[LARGER]);
        player.expect_zone((1920, 1080), "vue minimale, 150 %");
        player.scale(&[ORIGINAL]);
        player.expect_zone((1280, 720), "vue minimale");
    });
}

#[test]
#[ignore = "affiche de vraies fenêtres ; exige un GPU et les fils construits"]
fn given_a_maximized_or_fullscreen_window_when_alt_3_then_it_is_a_normal_window_of_that_size() {
    let env = Env::new("etats", HD);
    env.session(&env.video, |player| {
        player.maximize();
        let maximized = area(player.window);
        let seen = player.sizes_while_scaling(ORIGINAL);
        player.expect_zone((1280, 720), "depuis la fenêtre agrandie");
        let end = area(player.window);
        println!("agrandie : {seen:?}");
        for size in &seen {
            assert!([(maximized.2, maximized.3), (end.2, end.3)].contains(size), "taille intermédiaire : {seen:?}");
        }

        player.fullscreen();
        let full = area(player.window);
        let seen = player.sizes_while_scaling(ORIGINAL);
        player.expect_zone((1280, 720), "depuis le plein écran");
        println!("plein écran {full:?} : {seen:?}");

        // Plein écran ouvert depuis une fenêtre agrandie.
        player.maximize();
        player.fullscreen();
        player.scale(&[LARGER]);
        player.expect_zone((1920, 1080), "plein écran d'une fenêtre agrandie");
    });
}

#[test]
#[ignore = "affiche de vraies fenêtres ; exige un GPU et les fils construits"]
fn given_a_scaled_window_when_closed_and_reopened_then_it_is_back_and_no_percent_is_kept() {
    let env = Env::new("retour", HD);
    let screen = second_screen().unwrap_or_else(|| {
        println!("pas de second écran : essai sur le principal");
        monitors().into_iter().next().expect("un écran")
    });
    let before = env.session(&env.video, |player| {
        player.move_to(screen.work.0 + 300, screen.work.1 + 200, 1100, 800);
        player.scale(&[ORIGINAL]);
        player.expect_zone((1280, 720), "second écran");
        area(player.window)
    });
    let (x, y, width, height) = screen.bounds;
    assert!(
        before.0 >= x - 16
            && before.1 >= y
            && before.0 + before.2 <= x + width as i32 + 16
            && before.1 + before.3 <= y + height as i32 + 16,
        "sur l'écran visé : {before:?} dans {screen:?}"
    );
    env.session(&env.video, |player| {
        assert_eq!(area(player.window), before, "même place, même taille");
        assert_eq!(player.zone(), (1280, 720));
    });
    let prefs = env.prefs();
    let mut keys: Vec<&str> =
        prefs.lines().filter_map(|line| line.split_once('=')).map(|(key, _)| key.trim()).collect();
    keys.retain(|key| key.contains("scale") || key.contains("zoom") || key.contains("percent"));
    assert!(keys.is_empty(), "aucun pourcentage gardé :\n{prefs}");
}

#[test]
#[ignore = "affiche de vraies fenêtres ; exige un GPU et les fils construits"]
fn given_two_quick_sizes_when_typed_then_the_last_one_wins() {
    let env = Env::new("rapide", UHD);
    env.session(&env.video, |player| {
        player.scale(&[DOUBLE, QUARTER]);
        player.expect_zone((960, 540), "Alt+5 puis Alt+1");
        player.fullscreen();
        player.scale(&[DOUBLE, QUARTER]);
        player.expect_zone((960, 540), "Alt+5 puis Alt+1 en plein écran");
        player.maximize();
        player.scale(&[DOUBLE, QUARTER]);
        player.expect_zone((960, 540), "Alt+5 puis Alt+1 agrandie");
    });
}

#[test]
#[ignore = "affiche de vraies fenêtres ; exige un GPU et les fils construits"]
fn given_a_refused_size_when_alt_1_then_the_window_does_not_move() {
    let env = Env::new("refus", SD);
    env.session(&env.video, |player| {
        for state in ["fenêtre", "agrandie", "plein écran"] {
            match state {
                "agrandie" => player.maximize(),
                "plein écran" => player.fullscreen(),
                _ => {}
            }
            let before = (area(player.window), player.zone());
            player.scale(&[QUARTER]);
            pause();
            assert_eq!((area(player.window), player.zone()), before, "{state}");
        }
    });
}

#[test]
#[ignore = "affiche de vraies fenêtres ; exige un GPU et les fils construits"]
fn given_a_video_larger_than_the_screen_when_alt_3_then_it_fits_the_work_area() {
    let env = Env::new("adapte", UHD);
    let work = monitors().into_iter().find(|m| m.primary).expect("écran principal").work;
    env.session(&env.video, |player| {
        let height = |zone: (i32, i32)| (area(player.window).3 - zone.1) as u32;
        let room = work.3 - height(player.zone());
        assert!(room < 2160, "écran trop grand pour cet essai : {work:?}");
        player.scale(&[ORIGINAL]);
        player.expect_zone(((u64::from(room) * 16 / 9) as i32, room as i32), "adaptée à l'écran");
        let (_, top, _, outer) = area(player.window);
        assert_eq!((top, outer as u32), (work.1, work.3), "toute la hauteur de la zone de travail");
        println!("adaptée : zone {:?}, fenêtre {:?}, travail {work:?}", player.zone(), area(player.window));
    });
}

#[test]
#[ignore = "affiche de vraies fenêtres ; exige un GPU et les fils construits"]
fn given_a_player_started_fullscreen_when_alt_3_then_the_video_zone_is_exact_with_the_playlist() {
    let env = Env::new("demarrage", HD);
    let mut prefs = env.prefs();
    prefs.push_str("start_fullscreen = true\n");
    std::fs::write(env.prefs_path(), prefs).expect("préférences");
    env.session(env.folder(), |player| {
        let full = area(player.window);
        assert!(full.2 > 1600, "plein écran au lancement : {full:?}");
        let seen = player.sizes_while_scaling(ORIGINAL);
        player.expect_zone((1280, 720), "lancé en plein écran");
        println!("lancé en plein écran {full:?} : {seen:?}");
    });
}
