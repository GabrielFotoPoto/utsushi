//! Sous-lot 2.8 de bout en bout : le vrai `utsushi.exe` lit une vidéo de synthèse ; une touche Droite **postée sur sa
//! fenêtre** (jamais une entrée globale : le clavier de l'utilisateur n'est pas touché) fait apparaître la superposition
//! des retours à l'écran. On vérifie ce que le système en voit : fenêtre possédée par le lecteur, posée exactement sur
//! la vidéo, clic traversant, jamais au premier plan (C61, C64), disparue après 1,5 s (C63), remplacée sans doublon par
//! un second retour, et qui suit la fenêtre quand elle est déplacée (C61). Rien n'est lu ni écrit hors du dossier de
//! test (`%LOCALAPPDATA%` redirigé) ; le journal ne porte aucun événement d'échec de la superposition.
//!
//! Test `#[ignore]` : il exige un GPU et les fils construits, et il affiche le lecteur une quinzaine de secondes sur
//! l'écran de l'utilisateur ; `scripts/verify.ps1` le lance.
#![cfg(windows)]
#![allow(unsafe_code)]

mod commun;

use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GW_OWNER, GWL_EXSTYLE, GetForegroundWindow, GetWindow, GetWindowLongPtrW,
    GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, SWP_NOACTIVATE, SWP_NOSIZE,
    SWP_NOZORDER, SetWindowPos, WM_CLOSE, WM_KEYDOWN, WM_KEYUP, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};
use windows::core::BOOL;

const VK_RIGHT: usize = 0x27;
/// Durée d'un retour (1,5 s) et marge.
const OSD_GONE_AFTER: Duration = Duration::from_millis(2300);

fn text_of(hwnd: HWND) -> String {
    let mut title = [0u16; 64];
    // SAFETY : fenêtre énumérée par le système, tampon local.
    let len = unsafe { GetWindowTextW(hwnd, &mut title) };
    String::from_utf16_lossy(&title[..usize::try_from(len).unwrap_or(0)])
}

fn process_of(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY : fenêtre énumérée par le système.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// Les fenêtres de premier niveau de `pid` : `(poignée, propriétaire)`.
fn top_level_windows(pid: u32) -> Vec<(HWND, Option<HWND>)> {
    struct Search {
        pid: u32,
        found: Vec<(HWND, Option<HWND>)>,
    }
    unsafe extern "system" fn each(hwnd: HWND, search: LPARAM) -> BOOL {
        // SAFETY : `search` pointe sur le `Search` de l'appelant, vivant pendant l'énumération.
        let search = unsafe { &mut *(search.0 as *mut Search) };
        if process_of(hwnd) == search.pid {
            // SAFETY : fenêtre énumérée par le système.
            search.found.push((hwnd, unsafe { GetWindow(hwnd, GW_OWNER) }.ok()));
        }
        BOOL(1)
    }
    let mut search = Search { pid, found: Vec::new() };
    // SAFETY : le rappel ne touche que `search`, qui survit à l'appel.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(std::ptr::from_mut(&mut search) as isize)) };
    search.found
}

fn player_window(pid: u32) -> Option<HWND> {
    top_level_windows(pid)
        .into_iter()
        .find(|(hwnd, _)| {
            let title = text_of(*hwnd);
            // SAFETY : fenêtre énumérée par le système ; la barre du plein écran est possédée par la fenêtre principale.
            let unowned = unsafe { GetWindow(*hwnd, GW_OWNER) }.is_err();
            (title == "Utsushi" || title.starts_with("Utsushi - "))
                && unowned
                && unsafe { IsWindowVisible(*hwnd) }.as_bool()
        })
        .map(|(hwnd, _)| hwnd)
}

/// Les fenêtres de superposition : possédées par le lecteur, avec une surface (Windows en ajoute une, « Default IME »,
/// sans taille).
fn overlays(pid: u32, player: HWND) -> Vec<HWND> {
    top_level_windows(pid)
        .into_iter()
        .filter(|(hwnd, owner)| *owner == Some(player) && rect(*hwnd).2 > 0)
        .map(|(hwnd, _)| hwnd)
        .collect()
}

fn visible(hwnd: HWND) -> bool {
    // SAFETY : fenêtre énumérée par le système.
    unsafe { IsWindowVisible(hwnd) }.as_bool()
}

fn rect(hwnd: HWND) -> (i32, i32, i32, i32) {
    let mut r = RECT::default();
    // SAFETY : fenêtre de test, tampon local.
    let _ = unsafe { GetWindowRect(hwnd, &mut r) };
    (r.left, r.top, r.right - r.left, r.bottom - r.top)
}

/// La fenêtre fille de la vidéo (la seule fille du lecteur) : la superposition doit la couvrir exactement.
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

fn press_right(player: HWND) {
    // Code de balayage de la flèche droite (0x4D) avec le bit « touche étendue » : winit en déduit la touche physique.
    let scan_extended = 1isize | (0x4D << 16) | (1 << 24);
    // SAFETY : messages postés sur la fenêtre de notre propre processus fils.
    unsafe {
        let _ = PostMessageW(Some(player), WM_KEYDOWN, WPARAM(VK_RIGHT), LPARAM(scan_extended));
        let _ = PostMessageW(Some(player), WM_KEYUP, WPARAM(VK_RIGHT), LPARAM(scan_extended | (3 << 30)));
    }
}

fn wait_for<T>(what: &str, timeout: Duration, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(found) = probe() {
            return found;
        }
        assert!(Instant::now() < deadline, "délai dépassé : {what}");
        std::thread::sleep(Duration::from_millis(40));
    }
}

struct Session {
    child: Child,
    root: PathBuf,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
#[ignore = "exige un GPU et les fils construits, et affiche le lecteur une quinzaine de secondes (scripts/verify.ps1)"]
fn given_a_playing_video_when_forward_is_pressed_then_the_overlay_shows_on_the_video_and_goes_after_a_while() {
    let _ = (commun::child_exe("utsushi-decode"), commun::child_exe("utsushi-analyze-child"));
    let root = std::env::temp_dir().join(format!("utsushi-e2e-osd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let local = root.join("local");
    std::fs::create_dir_all(&local).expect("dossier");
    let video = root.join("ZZ-TEST-osd.mp4");
    std::fs::copy(commun::video(commun::LONG), &video).expect("copie de la vidéo de synthèse");
    commun::assert_children_readable_by_appcontainer();
    let child = Command::new(env!("CARGO_BIN_EXE_utsushi"))
        .arg(&video)
        .current_dir(&root)
        .env("LOCALAPPDATA", &local)
        .spawn()
        .expect("lancement de utsushi.exe");
    let pid = child.id();
    let session = Session { child, root: root.clone() };

    let player = wait_for("fenêtre du lecteur", Duration::from_secs(20), || player_window(pid));
    let video_window =
        wait_for("fenêtre de la vidéo, visible à la première image", Duration::from_secs(20), || {
            video_child(player).filter(|hwnd| visible(*hwnd))
        });
    let early = overlays(pid, player);
    assert!(
        early.is_empty(),
        "aucune superposition tant qu'aucun retour n'a été demandé : {:?}",
        early.iter().map(|h| (text_of(*h), visible(*h), rect(*h))).collect::<Vec<_>>()
    );

    // Droite : un retour « +5 s » apparaît, posé exactement sur la vidéo, sans jamais prendre le premier plan.
    press_right(player);
    let first = wait_for("la superposition du premier retour", Duration::from_secs(5), || {
        overlays(pid, player).into_iter().find(|hwnd| visible(*hwnd))
    });
    // Attente d'un état, pas d'une durée : Slint peut remettre la fenêtre à sa taille préférée juste après la pose.
    wait_for("C61 : la superposition couvre exactement la vidéo", Duration::from_secs(2), || {
        (rect(first) == rect(video_window)).then_some(())
    });
    // SAFETY : fenêtre énumérée par le système.
    let style = unsafe { GetWindowLongPtrW(first, GWL_EXSTYLE) } as u32;
    assert!(
        style & (WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0) == (WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0),
        "C64 : {style:#x}"
    );
    // SAFETY : simple lecture du premier plan.
    assert_ne!(unsafe { GetForegroundWindow() }, first, "C61 : jamais le premier plan");

    // Un second retour rapproché remplace le premier : toujours une seule fenêtre, et la durée repart (C63).
    std::thread::sleep(Duration::from_millis(1000));
    press_right(player);
    std::thread::sleep(Duration::from_millis(900));
    let all = overlays(pid, player);
    assert_eq!(all.len(), 1, "C63 : pas d'empilement, une seule fenêtre : {all:?}");
    assert!(visible(all[0]), "C63 : 1,9 s après le premier retour, le second (1,5 s) est encore là");

    // Elle suit la fenêtre du lecteur quand on la déplace (C61).
    let (x, y, _, _) = rect(player);
    let before = rect(video_window);
    // SAFETY : fenêtre de notre propre processus fils.
    let _ = unsafe { SetWindowPos(player, None, x + 60, y + 40, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) };
    wait_for("la superposition rejoint la vidéo déplacée", Duration::from_secs(2), || {
        (rect(all[0]) == rect(video_window) && rect(video_window).0 != before.0).then_some(())
    });

    // Elle disparaît après sa durée (C63) : cachée, la fenêtre n'est plus visible.
    wait_for("la superposition s'efface", OSD_GONE_AFTER + Duration::from_secs(1), || (!visible(all[0])).then_some(()));

    // Aucun échec de création : le journal n'a rien noté (il peut ne pas exister du tout).
    let log = std::fs::read(local.join("Utsushi").join("utsushi.log")).unwrap_or_default();
    assert!(!String::from_utf8_lossy(&log).contains("osd-window"), "C62 : aucun échec de superposition");

    // SAFETY : message posté sur la fenêtre de notre propre processus fils.
    let _ = unsafe { PostMessageW(Some(player), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    drop(session);
}
