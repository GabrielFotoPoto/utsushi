//! Sous-lot 2.2 de bout en bout, avec le vrai `utsushi.exe` (deux processus, deux fichiers) : C50 (le second lancement
//! sort en moins de 2 s avec le code 0 et l'instance ouvre le fichier), C51 (`--new-window` : instance indépendante),
//! C56 (fichier absent : même traitement qu'au clavier, l'instance reste utilisable), C29 (aucun chemin dans le journal).
//!
//! `#[ignore]` : fenêtres réelles, GPU et fils construits (`scripts/verify.ps1`). Le test affiche des fenêtres une dizaine
//! de secondes. `%LOCALAPPDATA%` est redirigé et le tube a une étiquette de test (versions de développement seulement) :
//! ni les données ni l'instance de l'utilisateur ne sont touchées.
#![cfg(windows)]
#![allow(unsafe_code)]

mod commun;

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GetWindow, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
};
use windows::core::BOOL;

const MARKER_A: &str = "ZZ-TEST-instance-a";
const MARKER_B: &str = "ZZ-TEST-instance-b";
const MARKER_N: &str = "ZZ-TEST-instance-n";
const MARKER_ABSENT: &str = "ZZ-TEST-instance-absent";

/// Fenêtre visible du lecteur d'un processus (même recherche que `donnees.rs`).
fn window_of(pid: u32) -> Option<HWND> {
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
        BOOL(i32::from(search.found.is_none()))
    }
    let mut search = Search { pid, found: None };
    // SAFETY : le rappel ne touche que `search`, qui survit à l'appel.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(std::ptr::from_mut(&mut search) as isize)) };
    search.found
}

struct Env {
    root: PathBuf,
    tag: String,
}

impl Env {
    fn new() -> Env {
        let _ = (commun::child_exe("utsushi-decode"), commun::child_exe("utsushi-analyze-child"));
        let root = std::env::temp_dir().join(format!("utsushi-e2e-instance-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("local")).expect("dossier");
        Env { root, tag: format!("e2e{}", std::process::id()) }
    }

    fn video(&self, marker: &str) -> PathBuf {
        let path = self.root.join(format!("{marker}.mp4"));
        std::fs::copy(commun::video(commun::LONG), &path).expect("copie de la vidéo de synthèse");
        path
    }

    fn launch(&self, files: &[&Path]) -> Child {
        self.launch_with(&[], files)
    }

    fn launch_with(&self, options: &[&str], files: &[&Path]) -> Child {
        self.launch_with_env(options, &[], files)
    }

    fn launch_with_env(&self, options: &[&str], variables: &[(&str, &str)], files: &[&Path]) -> Child {
        commun::assert_children_readable_by_appcontainer();
        let mut command = Command::new(env!("CARGO_BIN_EXE_utsushi"));
        command
            .args(options)
            .args(files)
            .current_dir(&self.root)
            .env("LOCALAPPDATA", self.root.join("local"))
            .env("UTSUSHI_TEST_PIPE_TAG", &self.tag)
            .envs(variables.iter().copied());
        command.spawn().expect("lancement de utsushi.exe")
    }

    fn data(&self, name: &str) -> Option<Vec<u8>> {
        std::fs::read(self.root.join("local").join("Utsushi").join(name)).ok()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn wait_window(child: &Child) -> HWND {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(hwnd) = window_of(child.id()) {
            return hwnd;
        }
        assert!(Instant::now() < deadline, "fenêtre du lecteur introuvable");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn wait_exit(child: &mut Child, within: Duration) -> Option<i32> {
    let end = Instant::now() + within;
    while Instant::now() < end {
        if let Some(status) = child.try_wait().expect("attente") {
            return status.code();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

fn close(child: &mut Child, hwnd: HWND) {
    // SAFETY : message posté sur la fenêtre d'un de nos processus fils.
    let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    if wait_exit(child, Duration::from_secs(15)).is_none() {
        let _ = child.kill();
        panic!("le lecteur ne s'est pas arrêté à la fermeture de sa fenêtre");
    }
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    let lower: Vec<u8> = haystack.iter().map(u8::to_ascii_lowercase).collect();
    lower.windows(needle.len()).any(|w| w == needle.to_ascii_lowercase().as_bytes())
}

#[test]
#[ignore = "fenêtres réelles, GPU et fils construits (scripts/verify.ps1)"]
fn given_a_running_player_when_launched_again_then_the_file_opens_in_it_and_the_second_process_leaves_at_once() {
    let env = Env::new();
    let (a, b, n) = (env.video(MARKER_A), env.video(MARKER_B), env.video(MARKER_N));
    let absent = env.root.join(format!("{MARKER_ABSENT}.mp4"));

    let mut first = env.launch(&[&a]);
    let first_window = wait_window(&first);
    std::thread::sleep(Duration::from_secs(2));

    // C50 : le second lancement sort avec 0 en moins de 2 s, sans fenêtre à lui.
    let started = Instant::now();
    let mut second = env.launch(&[&b]);
    assert_eq!(wait_exit(&mut second, Duration::from_secs(2)), Some(0), "C50 : code 0 en moins de 2 s");
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    assert!(first.try_wait().unwrap().is_none(), "l'instance reste ouverte");

    // C56 : un fichier absent est traité comme au clavier (erreur dans la fenêtre) ; l'instance reste utilisable.
    let mut missing = env.launch(&[&absent]);
    assert_eq!(wait_exit(&mut missing, Duration::from_secs(2)), Some(0), "C56 : l'instance a pris la commande");
    std::thread::sleep(Duration::from_secs(1));
    assert!(first.try_wait().unwrap().is_none(), "C56 : l'instance reste vivante après un chemin invalide");
    let mut again = env.launch(&[&b]);
    assert_eq!(wait_exit(&mut again, Duration::from_secs(2)), Some(0), "C56 : encore utilisable");
    std::thread::sleep(Duration::from_secs(2));

    // C51 : `--new-window` démarre une instance indépendante, avec sa propre fenêtre.
    let mut independent = env.launch_with(&["--new-window"], &[&n]);
    let independent_window = wait_window(&independent);
    assert!(independent.try_wait().unwrap().is_none());
    assert_ne!(independent.id(), first.id());
    close(&mut independent, independent_window);

    close(&mut first, first_window);

    // L'instance a bien ouvert le second fichier : il figure dans ses récents (par nature, avec son chemin).
    let recents = env.data("recent.dat").expect("récents de l'instance");
    assert!(contains(&recents, MARKER_A) && contains(&recents, MARKER_B), "C50 : l'instance a ouvert b");
    assert!(!contains(&recents, MARKER_ABSENT), "C56 : un fichier en échec n'entre pas dans les récents");
    // C29 : aucun chemin dans le journal.
    if let Some(journal) = env.data("utsushi.log") {
        for marker in [MARKER_A, MARKER_B, MARKER_N, MARKER_ABSENT, "ZZ-TEST"] {
            assert!(!contains(&journal, marker), "C29 : chemin dans le journal");
        }
    }
}

#[test]
#[ignore = "fenêtres réelles, GPU et fils construits (scripts/verify.ps1)"]
fn given_a_player_whose_open_lasts_longer_than_every_delay_when_launched_again_then_the_second_process_leaves_and_the_file_opens_once()
 {
    let env = Env::new();
    let (a, b) = (env.video(MARKER_A), env.video(MARKER_B));

    // Crochet de développement : l'exécution d'une commande d'instance dure 2,6 s (plus que les 2 s du second lancement et
    // que les 1,2 s + 0,6 s de l'ancienne conception), comme une sauvegarde disque synchrone lente.
    let mut first = env.launch_with_env(&[], &[("UTSUSHI_TEST_OPEN_DELAY_MS", "2600")], &[&a]);
    let first_window = wait_window(&first);
    std::thread::sleep(Duration::from_secs(2));

    let started = Instant::now();
    let mut second = env.launch(&[&b]);
    assert_eq!(
        wait_exit(&mut second, Duration::from_secs(2)),
        Some(0),
        "la commande prise est acquittée aussitôt : le second lancement sort sans ouvrir le fichier lui-même"
    );
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());

    // L'ouverture lente se termine dans l'instance, qui reste seule.
    std::thread::sleep(Duration::from_secs(4));
    assert!(first.try_wait().unwrap().is_none(), "l'instance reste ouverte");
    close(&mut first, first_window);
    let recents = env.data("recent.dat").expect("récents de l'instance");
    assert!(contains(&recents, MARKER_A) && contains(&recents, MARKER_B), "l'instance a ouvert b, après son délai");
}

#[test]
#[ignore = "fenêtres réelles, GPU et fils construits (scripts/verify.ps1)"]
fn given_a_player_whose_server_answers_after_2_s_when_launched_again_then_the_second_process_waits_and_the_file_opens_once()
 {
    let env = Env::new();
    let (a, b) = (env.video(MARKER_A), env.video(MARKER_B));

    // Crochet de développement : le fil du tube n'écrit sa réponse qu'à 2,6 s (plus que les 2 s d'autrefois). Le second
    // processus doit attendre cette décision au lieu de démarrer seul : s'il ouvrait lui-même, il garderait une fenêtre
    // et ne sortirait pas.
    let mut first = env.launch_with_env(&[], &[("UTSUSHI_TEST_DECISION_DELAY_MS", "2600")], &[&a]);
    let first_window = wait_window(&first);
    std::thread::sleep(Duration::from_secs(2));

    let started = Instant::now();
    let mut second = env.launch(&[&b]);
    let code = wait_exit(&mut second, Duration::from_secs(8));
    let waited = started.elapsed();
    if code.is_none() {
        // Il a démarré seul : sa fenêtre reste, on la ferme avant de conclure (aucun processus ne doit rester).
        let hwnd = wait_window(&second);
        close(&mut second, hwnd);
    }
    let first_alive = first.try_wait().unwrap().is_none();
    // La suite (ouvrir b) part de l'instance après l'écriture de la réponse : on lui laisse le temps de s'exécuter.
    std::thread::sleep(Duration::from_millis(1500));
    close(&mut first, first_window);
    let recents = env.data("recent.dat").expect("récents de l'instance");

    assert_eq!(code, Some(0), "le second lancement a attendu la décision « prise » puis est sorti sans ouvrir");
    assert!(waited >= Duration::from_millis(2500), "{waited:?}");
    assert!(first_alive, "l'instance reste ouverte");
    assert!(contains(&recents, MARKER_A) && contains(&recents, MARKER_B), "l'instance a ouvert b");
}

#[test]
#[ignore = "fenêtres réelles, GPU et fils construits (scripts/verify.ps1)"]
fn given_a_player_that_does_not_answer_when_launched_again_then_the_second_process_opens_nothing_and_exits_with_an_error()
 {
    let env = Env::new();
    let (a, b) = (env.video(MARKER_A), env.video(MARKER_B));

    // Crochet de développement : le fil du tube n'écrit sa réponse qu'à 3,5 s ; le second lancement a une garde de 1 s
    // (30 s dans la version livrée). Il ne doit ouvrir ni seul ni par l'instance : code non nul, aucune fenêtre, et à la
    // reprise du serveur la réponse n'arrive à personne, donc l'instance n'ouvre rien non plus.
    let mut first = env.launch_with_env(&[], &[("UTSUSHI_TEST_DECISION_DELAY_MS", "3500")], &[&a]);
    let first_window = wait_window(&first);
    std::thread::sleep(Duration::from_secs(2));

    let mut second = env.launch_with_env(&[], &[("UTSUSHI_TEST_DECISION_GUARD_MS", "1000")], &[&b]);
    let code = wait_exit(&mut second, Duration::from_secs(8));
    if code.is_none() {
        let hwnd = wait_window(&second);
        close(&mut second, hwnd);
    }
    std::thread::sleep(Duration::from_secs(3));
    let first_alive = first.try_wait().unwrap().is_none();
    close(&mut first, first_window);
    let recents = env.data("recent.dat").expect("récents de l'instance");

    assert_eq!(code, Some(3), "sans réponse : message et code non nul, sans ouvrir");
    assert!(first_alive, "l'instance reste ouverte");
    assert!(contains(&recents, MARKER_A), "l'instance garde son fichier");
    assert!(!contains(&recents, MARKER_B), "personne n'a ouvert b");
}
