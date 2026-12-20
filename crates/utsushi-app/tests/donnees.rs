//! Sous-lot 1.9, de bout en bout : le vrai `utsushi.exe` lit une vidéo de synthèse avec `%LOCALAPPDATA%` redirigé vers un
//! dossier temporaire, puis sa fenêtre est fermée (message `WM_CLOSE` posté sur **sa** fenêtre, jamais d'entrée
//! globale). On regarde ensuite ce qui est écrit : C25 (reprise et récents), C26 (fonctions coupées, mode privé),
//! C27 (aucun chemin dans la reprise), C32 (fichier illisible conservé, rien d'enregistré).
//!
//! Tests `#[ignore]` : ils exigent un GPU et les fils construits (comme `moteur.rs`) ; `scripts/verify.ps1` les lance.
//! Le test de la liste « Documents récents » de Windows est dans `dialogue_recent.rs`.
#![cfg(windows)]
#![allow(unsafe_code)]

mod commun;

use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
};
use windows::core::BOOL;

const GPU: &str = "exige un GPU et les fils construits (scripts/verify.ps1)";
/// Nom fictif : aucun fichier de données ne doit le contenir en clair, sauf la liste des récents (par nature).
const MARKER: &str = "ZZ-TEST-e2e-secret";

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
        if owner == search.pid && title == "Utsushi" && unsafe { IsWindowVisible(hwnd) }.as_bool() {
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
    bin: PathBuf,
    local: PathBuf,
    video: PathBuf,
    /// `%LOCALAPPDATA%` absent : le dossier des données est introuvable.
    without_data_dir: bool,
}

impl Env {
    fn new(tag: &str) -> Env {
        let decode_src = commun::child_exe("utsushi-decode");
        let analyze_src = commun::child_exe("utsushi-analyze-child");
        let audio_src = commun::child_exe("utsushi-audio");
        let root = std::env::temp_dir().join(format!("utsushi-e2e-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        let local = root.join("local");
        std::fs::create_dir_all(&bin).expect("dossier bin");
        std::fs::create_dir_all(&local).expect("dossier");
        // Copie `utsushi.exe` et ses 3 fils dans un dossier temporaire portant l'ACL AppContainer `*S-1-15-2-1:(RX)` :
        // sur un clone neuf, un worktree ou une jonction `D:\cargo-target`, `target\debug` ne porte pas cette ACL,
        // ce qui faisait echouer le lancement des fils en `SandboxFolderUnreadable`.
        for (name, src) in [
            ("utsushi.exe", PathBuf::from(env!("CARGO_BIN_EXE_utsushi"))),
            ("utsushi-decode.exe", decode_src),
            ("utsushi-analyze-child.exe", analyze_src),
            ("utsushi-audio.exe", audio_src),
        ] {
            std::fs::copy(&src, bin.join(name)).unwrap_or_else(|e| panic!("copie {name}: {e}"));
        }
        let acl = Command::new("icacls")
            .arg(&bin)
            .args(["/grant", "*S-1-15-2-1:(OI)(CI)RX"])
            .output()
            .expect("icacls sur dossier bin temporaire");
        assert!(acl.status.success(), "icacls a echoue : {}", String::from_utf8_lossy(&acl.stderr));
        let video = root.join(format!("{MARKER}.mp4"));
        std::fs::copy(commun::video(commun::LONG), &video).expect("copie de la vidéo de synthèse");
        Env { root, bin, local, video, without_data_dir: false }
    }

    fn data(&self) -> PathBuf {
        self.local.join("Utsushi")
    }

    fn put_prefs(&self, text: &str) {
        std::fs::create_dir_all(self.data()).expect("dossier");
        std::fs::write(self.data().join("preferences.toml"), text).expect("préférences");
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.data())
            .map(|dir| dir.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        names.sort();
        names
    }

    fn read(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.data().join(name)).unwrap_or_else(|_| panic!("{name} absent : {:?}", self.names()))
    }

    /// Lance le lecteur sur la vidéo, la laisse jouer `secs` secondes, ferme sa fenêtre et attend sa sortie.
    fn session(&self, secs: u64) {
        let mut command = Command::new(self.bin.join("utsushi.exe"));
        command.arg(&self.video).current_dir(&self.root);
        // Canal d'instance unique à part (versions de développement seulement) : jamais celui du lecteur de l'utilisateur.
        command.env("UTSUSHI_TEST_PIPE_TAG", format!("donnees{}", std::process::id()));
        if self.without_data_dir {
            command.env_remove("LOCALAPPDATA");
        } else {
            command.env("LOCALAPPDATA", &self.local);
        }
        let mut child: Child = command.spawn().expect("lancement de utsushi.exe");
        let deadline = Instant::now() + Duration::from_secs(20);
        let hwnd = loop {
            if let Some(hwnd) = window_of(child.id()) {
                break hwnd;
            }
            assert!(Instant::now() < deadline, "fenêtre du lecteur introuvable");
            std::thread::sleep(Duration::from_millis(100));
        };
        std::thread::sleep(Duration::from_secs(secs));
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

fn contains(haystack: &[u8], needle: &str) -> bool {
    let lower: Vec<u8> = haystack.iter().map(u8::to_ascii_lowercase).collect();
    lower.windows(needle.len()).any(|w| w == needle.to_ascii_lowercase().as_bytes())
}

/// Position gardée (secondes) de la première entrée de `resume.dat`.
fn saved_seconds(env: &Env) -> u32 {
    let text = String::from_utf8(env.read("resume.dat")).expect("texte");
    let line = text.lines().nth(1).expect("une entrée");
    line.split(' ').nth(1).and_then(|s| s.parse().ok()).expect("position")
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_default_install_when_a_file_is_played_and_the_window_closed_then_resume_and_recent_are_kept_and_found_again()
{
    let _ = GPU;
    let env = Env::new("defaut");
    assert!(env.names().is_empty());
    env.session(7);
    assert_eq!(env.names(), ["recent.dat", "resume.dat", "resume.key"], "C25 : reprise et récent enregistrés");
    assert!(!contains(&env.read("resume.dat"), MARKER), "C27 : aucun nom dans la reprise");
    assert!(!contains(&env.read("resume.key"), MARKER));
    assert!(contains(&env.read("recent.dat"), MARKER), "le récent garde le chemin pour rouvrir le fichier");
    let first = saved_seconds(&env);
    assert!((5..=9).contains(&first), "position gardée {first} s après 7 s de lecture");
    // Même fichier rouvert : la lecture reprend là où elle s'était arrêtée, donc la position gardée à la deuxième
    // fermeture est plus loin que la première (sans reprise, elle vaudrait environ 3 s, soit rien : entrée oubliée).
    env.session(3);
    let second = saved_seconds(&env);
    assert!(second >= first, "reprise non appliquée : {first} s puis {second} s");
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_resume_and_recents_off_when_a_file_is_played_then_no_data_file_is_created_or_modified() {
    let env = Env::new("coupe");
    let prefs = "version = 1\nresume = false\nrecents = false\n";
    env.put_prefs(prefs);
    env.session(6);
    assert_eq!(env.names(), ["preferences.toml"], "C26 : ni reprise, ni récents, ni clé");
    // La fermeture retient la place de la fenêtre (2.6, D18) : le fichier passe en version 2, les réglages restent.
    let after = String::from_utf8(env.read("preferences.toml")).expect("texte");
    assert!(
        after.contains(
            "resume = false
"
        ) && after.contains(
            "recents = false
"
        ),
        "{after}"
    );
    assert!(!prefs.is_empty() && after.contains("window_x = "), "{after}");
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_the_private_mode_when_a_file_is_played_then_nothing_but_the_preferences_file_exists() {
    let env = Env::new("prive");
    let prefs = "version = 1\nprivate_mode = true\n";
    env.put_prefs(prefs);
    env.session(6);
    assert_eq!(env.names(), ["preferences.toml"], "C26, C31 : mode privé, rien n'est écrit");
    assert_eq!(env.read("preferences.toml"), prefs.as_bytes());
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_faulty_preferences_file_when_a_file_is_played_then_it_is_kept_and_nothing_is_recorded() {
    let env = Env::new("illisible");
    let prefs = "version = 99\n";
    env.put_prefs(prefs);
    env.session(6);
    assert_eq!(env.read("preferences.toml"), prefs.as_bytes(), "C32 : le fichier fautif n'est pas écrasé");
    let names = env.names();
    assert!(!names.iter().any(|n| n.starts_with("resume") || n == "recent.dat"), "rien n'est enregistré : {names:?}");
    let journal = env.read("utsushi.log");
    assert!(!contains(&journal, MARKER) && !contains(&journal, "e2e"), "C29 : le journal ne porte aucun chemin");
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_no_data_folder_when_a_file_is_played_then_the_player_starts_in_private_mode_and_writes_nothing() {
    let mut env = Env::new("sansdossier");
    env.without_data_dir = true;
    let before = std::fs::read_dir(&env.root).expect("dossier").count();
    // Le lecteur démarre quand même (`session` attend sa fenêtre), lit, et s'arrête à la fermeture de la fenêtre.
    env.session(6);
    assert!(env.names().is_empty(), "aucun dossier de données créé : {:?}", env.names());
    assert_eq!(std::fs::read_dir(&env.root).expect("dossier").count(), before, "rien d'écrit à côté non plus");
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_saved_volume_when_the_player_plays_and_closes_then_preferences_keep_it_without_muted() {
    let env = Env::new("volume");
    env.put_prefs("version = 2\nvolume = 40\n");
    env.session(4);
    let text = String::from_utf8(env.read("preferences.toml")).expect("texte");
    assert!(text.contains("volume = 40\n"), "volume mémorisé conservé : {text}");
    assert!(!text.contains("muted"), "aucun état muet écrit : {text}");
    env.session(3);
    let again = String::from_utf8(env.read("preferences.toml")).expect("texte");
    assert!(again.contains("volume = 40\n"), "toujours 40 après réouverture : {again}");
    assert!(!again.contains("muted"), "{again}");
}

// --- Sous-lot 2.7 : dossiers exclus (C92, C102) ---

impl Env {
    /// Range la vidéo dans un sous-dossier et le met dans la liste d'exclusion écrite à la main, comme le ferait une
    /// session précédente. Rend le contenu écrit.
    fn exclude_video_folder(&mut self) -> Vec<u8> {
        let folder = self.root.join("prive");
        std::fs::create_dir_all(&folder).expect("dossier");
        let moved = folder.join(self.video.file_name().expect("nom"));
        std::fs::rename(&self.video, &moved).expect("déplacement");
        self.video = moved;
        let real = std::fs::canonicalize(&folder).expect("forme canonique");
        let text = format!("utsushi-exclusions 1\n{}\n", real.to_string_lossy().trim_start_matches(r"\?\"));
        std::fs::create_dir_all(self.data()).expect("dossier");
        std::fs::write(self.data().join("exclusions.dat"), &text).expect("liste");
        text.into_bytes()
    }
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_an_excluded_folder_when_its_file_is_played_then_no_data_file_is_created_or_modified() {
    let mut env = Env::new("exclu");
    let list = env.exclude_video_folder();
    env.session(5);
    assert_eq!(env.names(), ["exclusions.dat"], "C92 : ni récent, ni reprise, ni clé, ni journal");
    assert_eq!(env.read("exclusions.dat"), list, "la liste n'a pas bougé");
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_an_unreadable_exclusion_file_when_a_file_is_played_then_it_is_kept_and_nothing_is_recorded() {
    let env = Env::new("exclusion-illisible");
    std::fs::create_dir_all(env.data()).expect("dossier");
    std::fs::write(env.data().join("exclusions.dat"), b"corrompu").expect("liste");
    env.session(5);
    assert_eq!(env.names(), ["exclusions.dat"], "C102 : rien n'est enregistré");
    assert_eq!(env.read("exclusions.dat"), b"corrompu", "jamais écrasé");
}
