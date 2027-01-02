//! Nom du fichier dans la barre de titre (Windows), de bout en bout avec le vrai `utsushi.exe` :
//! « Utsushi » sans fichier, « Utsushi - <nom> » en lecture ou en pause, nom seul et assaini, remplacement,
//! effacement sur fermeture ou echec, fenetre etroite, mode prive et dossier exclu (dont la bascule a chaud),
//! et rien de plus dans les fichiers ecrits. UI Automation pilote les controles sans touche globale.
//!
//! `#[ignore]` : fenetres reelles, GPU et fils construits (`scripts/verify.ps1`). `%LOCALAPPDATA%` est redirige et le
//! tube a une etiquette de test ; donnees fictives seulement.
#![cfg(windows)]
#![allow(unsafe_code)]

mod commun;

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern, TreeScope_Subtree,
    UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId, UIA_InvokePatternId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardState, MAPVK_VK_TO_VSC, MapVirtualKeyW, SetKeyboardState, VK_CONTROL, VK_LCONTROL, VK_SPACE, VK_W,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GW_OWNER, GWL_STYLE, GetWindow, GetWindowLongW, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, SWP_NOACTIVATE, SWP_NOZORDER,
    SetWindowPos, WM_CLOSE, WM_KEYDOWN, WM_KEYUP, WS_CAPTION, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_SYSMENU,
};
use windows::core::BOOL;

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ZZ-TEST-m1-trois-pistes.mkv");
const PREFERENCES: &str = "version = 2\nlanguage = \"fr\"\nresume = false\nrecents = false\n";
const NAME: &str = "ZZ-TEST-Mes vacances.mkv";
const TITLE: &str = "Utsushi - ZZ-TEST-Mes vacances.mkv";
const WAIT: Duration = Duration::from_secs(15);

fn title_of(hwnd: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    let mut buffer = vec![0u16; usize::try_from(len.max(0)).unwrap_or(0) + 1];
    // SAFETY : fenetre vivante du processus fils, tampon local.
    let len = unsafe { GetWindowTextW(hwnd, &mut buffer) };
    String::from_utf16_lossy(&buffer[..usize::try_from(len).unwrap_or(0)])
}

fn main_window(pid: u32) -> Option<HWND> {
    struct Search {
        pid: u32,
        found: Option<HWND>,
    }
    unsafe extern "system" fn each(hwnd: HWND, search: LPARAM) -> BOOL {
        // SAFETY : `search` pointe sur le `Search` de l'appelant, vivant pendant l'enumeration.
        let search = unsafe { &mut *(search.0 as *mut Search) };
        let mut owner = 0u32;
        // SAFETY : fenetre enumeree par le systeme.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut owner)) };
        let title = title_of(hwnd);
        // SAFETY : fenetre enumeree par le systeme ; la barre du plein ecran est possedee par la fenetre principale.
        let unowned = unsafe { GetWindow(hwnd, GW_OWNER) }.is_err();
        // SAFETY : fenetre enumeree par le systeme.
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
    // SAFETY : le rappel ne touche que `search`, qui survit a l'appel.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(std::ptr::from_mut(&mut search) as isize)) };
    search.found
}

fn has_visible_child(parent: HWND) -> bool {
    unsafe extern "system" fn each(hwnd: HWND, found: LPARAM) -> BOOL {
        // SAFETY : `found` pointe sur le booleen de l'appelant, vivant pendant l'enumeration.
        let found = unsafe { &mut *(found.0 as *mut bool) };
        // SAFETY : fenetre enumeree par le systeme.
        let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
        let mut rect = RECT::default();
        // SAFETY : fenetre vivante du processus fils.
        let _ = unsafe { GetWindowRect(hwnd, &mut rect) };
        if visible && rect.right - rect.left > 1 && rect.bottom - rect.top > 1 {
            *found = true;
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut found = false;
    // SAFETY : le rappel ne touche que `found`, qui survit a l'appel.
    let _ = unsafe { EnumChildWindows(Some(parent), Some(each), LPARAM(std::ptr::from_mut(&mut found) as isize)) };
    found
}

fn wait_title(hwnd: HWND, expected: &str) {
    let deadline = Instant::now() + WAIT;
    loop {
        let title = title_of(hwnd);
        if title == expected {
            return;
        }
        assert!(Instant::now() < deadline, "titre {title:?} au lieu de {expected:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_playing(hwnd: HWND) {
    let deadline = Instant::now() + WAIT;
    loop {
        if has_visible_child(hwnd) {
            return;
        }
        assert!(Instant::now() < deadline, "la premiere image n'est jamais arrivee");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn uia_find(hwnd: HWND, name: &str, control_type: i32) -> Option<IUIAutomationElement> {
    // SAFETY : COM local au fil de test ; elements et conditions sont relaches en sortant.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let automation: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
        let root = automation.ElementFromHandle(hwnd).ok()?;
        let condition = automation.CreateTrueCondition().ok()?;
        let all = root.FindAll(TreeScope_Subtree, &condition).ok()?;
        let count = all.Length().ok()?;
        for index in 0..count {
            let element = all.GetElement(index).ok()?;
            let element_name = element.CurrentName().map(|s| s.to_string()).unwrap_or_default();
            let element_type = element.CurrentControlType().map(|t| t.0).unwrap_or(0);
            if element_name == name && element_type == control_type {
                return Some(element);
            }
        }
        None
    }
}

fn wait_uia(hwnd: HWND, name: &str, control_type: i32) {
    let deadline = Instant::now() + WAIT;
    while uia_find(hwnd, name, control_type).is_none() {
        assert!(Instant::now() < deadline, "element UIA introuvable : {name}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn uia_invoke(hwnd: HWND, name: &str, control_type: i32) {
    let element = uia_find(hwnd, name, control_type).unwrap_or_else(|| panic!("element UIA introuvable : {name}"));
    // SAFETY : element UIA de la fenetre du processus fils, relu a chaque appel.
    let pattern: IUIAutomationInvokePattern = unsafe { element.GetCurrentPatternAs(UIA_InvokePatternId) }
        .unwrap_or_else(|e| panic!("InvokePattern pour {name} : {e}"));
    // SAFETY : action par defaut de l'element, sans touche globale.
    unsafe { pattern.Invoke() }.unwrap_or_else(|e| panic!("invocation de {name} : {e}"));
}

fn post_key(hwnd: HWND, key: (u16, isize), up: bool) {
    let lparam = 1 | (key.1 << 16) | if up { 3 << 30 } else { 0 };
    // SAFETY : message poste sur la fenetre du processus fils seulement.
    let _ = unsafe {
        PostMessageW(Some(hwnd), if up { WM_KEYUP } else { WM_KEYDOWN }, WPARAM(usize::from(key.0)), LPARAM(lparam))
    };
}

fn chord(hwnd: HWND, held: &[u16], keys: &[(u16, isize)]) {
    // SAFETY : attache temporaire au fil du processus fils, detachee avant de rendre.
    unsafe {
        let target = GetWindowThreadProcessId(hwnd, None);
        let own = GetCurrentThreadId();
        assert!(AttachThreadInput(own, target, true).as_bool(), "attache au fil du lecteur");
        let mut before = [0u8; 256];
        GetKeyboardState(&mut before).expect("etat clavier");
        let mut state = before;
        for &code in held {
            state[usize::from(code)] = 0x80;
        }
        SetKeyboardState(&state).expect("etat clavier");
        let modifiers: Vec<(u16, isize)> = held
            .iter()
            .filter_map(|&code| match code {
                0x12 => Some((0x12, 0x38)),
                0x11 => Some((0x11, 0x1D)),
                0x10 => Some((0x10, 0x2A)),
                _ => None,
            })
            .collect();
        for &key in &modifiers {
            post_key(hwnd, key, false);
        }
        for &key in keys {
            post_key(hwnd, key, false);
            post_key(hwnd, key, true);
        }
        for &key in modifiers.iter().rev() {
            post_key(hwnd, key, true);
        }
        std::thread::sleep(Duration::from_millis(400));
        let _ = SetKeyboardState(&before);
        let _ = AttachThreadInput(own, target, false);
    }
}

struct Env {
    root: PathBuf,
    local: PathBuf,
    tag: String,
}

impl Env {
    fn new(tag: &str) -> Env {
        let _ = (commun::child_exe("utsushi-decode"), commun::child_exe("utsushi-analyze-child"));
        commun::assert_children_readable_by_appcontainer();
        let root = std::env::temp_dir().join(format!("utsushi-e2e-titre-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let local = root.join("local");
        std::fs::create_dir_all(root.join("videos")).expect("dossier videos");
        std::fs::create_dir_all(local.join("Utsushi")).expect("dossier local");
        Env { root, local, tag: format!("titre{tag}{}", std::process::id()) }
    }

    fn data(&self) -> PathBuf {
        self.local.join("Utsushi")
    }

    fn put_prefs(&self, text: &str) {
        std::fs::create_dir_all(self.data()).expect("dossier");
        std::fs::write(self.data().join("preferences.toml"), text).expect("preferences");
    }

    fn video(&self, name: &str) -> PathBuf {
        let path = self.root.join("videos").join(name);
        std::fs::copy(FIXTURE, &path).expect("copie de la video de synthese");
        path
    }

    fn spawn(&self, file: Option<&Path>) -> Child {
        let mut command = Command::new(env!("CARGO_BIN_EXE_utsushi"));
        if let Some(file) = file {
            command.arg(file);
        }
        command
            .current_dir(&self.root)
            .env("LOCALAPPDATA", &self.local)
            .env("UTSUSHI_TEST_PIPE_TAG", &self.tag)
            .spawn()
            .expect("lancement de utsushi.exe")
    }

    fn send_to_instance(&self, file: &Path) {
        let mut second = self.spawn(Some(file));
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(status) = second.try_wait().expect("attente du second lancement") {
                assert!(status.success(), "second lancement : {status}");
                return;
            }
            if Instant::now() >= deadline {
                let _ = second.kill();
                panic!("le second lancement n'a pas rendu la main");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

struct App {
    child: Option<Child>,
    hwnd: HWND,
}

impl App {
    fn launch(env: &Env, file: Option<&Path>) -> App {
        let child = env.spawn(file);
        let deadline = Instant::now() + WAIT;
        let hwnd = loop {
            if let Some(hwnd) = main_window(child.id()) {
                break hwnd;
            }
            assert!(Instant::now() < deadline, "fenetre principale introuvable");
            std::thread::sleep(Duration::from_millis(50));
        };
        App { child: Some(child), hwnd }
    }

    fn still_running(&mut self) -> bool {
        self.child.as_mut().expect("enfant present").try_wait().expect("attente").is_none()
    }

    fn close_impl(&mut self) {
        let Some(mut child) = self.child.take() else { return };
        // SAFETY : message poste sur la fenetre du processus fils.
        let _ = unsafe { PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        let deadline = Instant::now() + WAIT;
        while child.try_wait().expect("attente").is_none() {
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("le lecteur ne s'est pas arrete a la fermeture");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn close(mut self) {
        self.close_impl();
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[test]
#[ignore = "affiche de vraies fenetres ; exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_no_file_or_a_playing_file_when_title_is_read_then_utsushi_and_name_follow_changes() {
    let env = Env::new("cycle");
    env.put_prefs(PREFERENCES);
    let first = env.video(NAME);
    let second = env.video("ZZ-TEST-autre film.mp4");

    let home = App::launch(&env, None);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(title_of(home.hwnd), "Utsushi", "sans fichier");
    home.close();

    let mut app = App::launch(&env, Some(&first));
    wait_title(app.hwnd, TITLE);
    wait_playing(app.hwnd);
    post_key(app.hwnd, (VK_SPACE.0, 0x39), false);
    post_key(app.hwnd, (VK_SPACE.0, 0x39), true);
    wait_uia(app.hwnd, "Lecture", UIA_ButtonControlTypeId.0);
    assert_eq!(title_of(app.hwnd), TITLE, "en pause");
    post_key(app.hwnd, (VK_SPACE.0, 0x39), false);
    post_key(app.hwnd, (VK_SPACE.0, 0x39), true);
    wait_uia(app.hwnd, "Pause", UIA_ButtonControlTypeId.0);
    assert_eq!(title_of(app.hwnd), TITLE, "en lecture");

    env.send_to_instance(&second);
    wait_title(app.hwnd, "Utsushi - ZZ-TEST-autre film.mp4");

    env.send_to_instance(&env.root.join("ZZ-TEST-absent.mp4"));
    wait_title(app.hwnd, "Utsushi");
    assert!(app.still_running(), "l'echec d'ouverture ne ferme pas le lecteur");

    env.send_to_instance(&first);
    wait_title(app.hwnd, TITLE);
    // SAFETY : appel systeme sans pointeur ; code de balayage selon la disposition du clavier.
    let scan_w = unsafe { MapVirtualKeyW(u32::from(VK_W.0), MAPVK_VK_TO_VSC) } as isize;
    chord(app.hwnd, &[VK_CONTROL.0, VK_LCONTROL.0], &[(VK_W.0, scan_w)]);
    wait_title(app.hwnd, "Utsushi");
    assert!(app.still_running(), "la fermeture du fichier laisse le lecteur ouvert");
    app.close();
}

#[test]
#[ignore = "affiche de vraies fenetres ; exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_accents_emoji_or_bidi_in_name_when_playing_then_title_is_clean_and_extension_stays_last() {
    let env = Env::new("hostile");
    env.put_prefs(PREFERENCES);
    let video = env.video("ZZ-TEST-été 😀\u{202E}fkvm.mp4");
    let app = App::launch(&env, Some(&video));
    wait_title(app.hwnd, "Utsushi - ZZ-TEST-été 😀fkvm.mp4");
    let title = title_of(app.hwnd);
    assert!(title.ends_with(".mp4"), "extension en derniere position : {title}");
    assert!(!title.contains('\u{202E}'), "aucun caractere d'inversion : {title}");
    app.close();
}

#[test]
#[ignore = "affiche de vraies fenetres ; exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_long_name_and_a_narrow_window_then_the_title_is_kept_and_the_frame_has_its_buttons() {
    let env = Env::new("etroit");
    env.put_prefs(PREFERENCES);
    let name = format!("ZZ-TEST-{}fin.mkv", "tres-long-nom-de-fichier-".repeat(3));
    let video = env.video(&name);
    let app = App::launch(&env, Some(&video));
    let expected = format!("Utsushi - {name}");
    wait_title(app.hwnd, &expected);
    // SAFETY : fenetre vivante du processus fils.
    let _ = unsafe { SetWindowPos(app.hwnd, None, 80, 60, 640, 480, SWP_NOZORDER | SWP_NOACTIVATE) };
    std::thread::sleep(Duration::from_millis(600));
    let mut rect = RECT::default();
    // SAFETY : fenetre vivante du processus fils.
    let _ = unsafe { GetWindowRect(app.hwnd, &mut rect) };
    assert!(rect.right - rect.left >= 640, "largeur minimale tenue : {rect:?}");
    // SAFETY : fenetre vivante du processus fils.
    let style = unsafe { GetWindowLongW(app.hwnd, GWL_STYLE) as u32 };
    for (flag, say) in [
        (WS_CAPTION.0, "barre de titre"),
        (WS_SYSMENU.0, "menu systeme"),
        (WS_MINIMIZEBOX.0, "reduire"),
        (WS_MAXIMIZEBOX.0, "agrandir"),
    ] {
        assert!(style & flag == flag, "bouton ou cadre absent : {say} ({style:#x})");
    }
    assert_eq!(title_of(app.hwnd), expected, "le texte complet reste dans la barre");
    app.close();
}

#[test]
#[ignore = "affiche de vraies fenetres ; exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_private_mode_or_an_excluded_folder_when_playing_then_title_stays_utsushi() {
    let env = Env::new("prive");
    env.put_prefs(&format!("{PREFERENCES}private_mode = true\n"));
    let video = env.video(NAME);
    let app = App::launch(&env, Some(&video));
    wait_uia(app.hwnd, "Pause", UIA_ButtonControlTypeId.0);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(title_of(app.hwnd), "Utsushi", "mode prive");
    app.close();

    env.put_prefs(PREFERENCES);
    let real = std::fs::canonicalize(env.root.join("videos")).expect("forme canonique");
    let text = format!("utsushi-exclusions 1\n{}\n", real.to_string_lossy().trim_start_matches(r"\\?\"));
    std::fs::write(env.data().join("exclusions.dat"), text).expect("liste d'exclusions");
    let app = App::launch(&env, Some(&video));
    wait_uia(app.hwnd, "Pause", UIA_ButtonControlTypeId.0);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(title_of(app.hwnd), "Utsushi", "dossier exclu");
    app.close();
}

#[test]
#[ignore = "affiche de vraies fenetres ; exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_private_mode_toggled_while_playing_then_title_hides_and_shows_the_name_again() {
    let env = Env::new("bascule");
    env.put_prefs(PREFERENCES);
    let video = env.video(NAME);
    let app = App::launch(&env, Some(&video));
    wait_title(app.hwnd, TITLE);
    wait_playing(app.hwnd);
    wait_uia(app.hwnd, "Préférences", UIA_ButtonControlTypeId.0);
    uia_invoke(app.hwnd, "Préférences", UIA_ButtonControlTypeId.0);
    wait_uia(app.hwnd, "Mode privé", UIA_CheckBoxControlTypeId.0);
    assert_eq!(title_of(app.hwnd), TITLE, "ouvrir les preferences ne masque pas le nom");

    uia_invoke(app.hwnd, "Mode privé", UIA_CheckBoxControlTypeId.0);
    wait_title(app.hwnd, "Utsushi");
    uia_invoke(app.hwnd, "Mode privé", UIA_CheckBoxControlTypeId.0);
    wait_title(app.hwnd, TITLE);
    app.close();
}

#[test]
#[ignore = "affiche de vraies fenetres ; exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_titled_playback_when_closed_then_no_new_file_or_log_holds_the_name() {
    let env = Env::new("trace");
    env.put_prefs(PREFERENCES);
    let video = env.video(NAME);
    let app = App::launch(&env, Some(&video));
    wait_title(app.hwnd, TITLE);
    app.close();

    let mut names: Vec<String> = std::fs::read_dir(env.data())
        .expect("dossier de donnees")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["preferences.toml"], "le titre n'ajoute aucun fichier");
    let prefs = std::fs::read_to_string(env.data().join("preferences.toml")).expect("preferences");
    assert!(!prefs.contains("ZZ-TEST"), "le nom n'entre pas dans les preferences : {prefs}");
    let log = std::fs::read(env.data().join("utsushi.log")).unwrap_or_default();
    assert!(!String::from_utf8_lossy(&log).contains("ZZ-TEST"), "le nom n'entre pas dans le journal");
}
