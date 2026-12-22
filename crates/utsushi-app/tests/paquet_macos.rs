//! Recette du paquet `Utsushi.app` (CM23 à CM25 de `docs/LOT-MACOS.md`), à lancer après `sh scripts/paquet-macos.sh`. Ouvre
//! une vraie fenêtre pendant quelques secondes. Ignorée par défaut, lancée par `scripts/verify.sh`.

#![cfg(target_os = "macos")]

mod macos_commun;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};

use macos_commun::{Scratch, ScratchFolder, film, film_of, fixture};
use objc2_app_kit::NSRunningApplication;
use utsushi_app::macos::engine::{self, Engine, EngineConfig, Event};
use utsushi_process::Timeouts;
use utsushi_render::ColorSetting;
use utsushi_ui::ErrorKind;

const CHILDREN: [&str; 2] = ["utsushi-reaper", "utsushi-decode"];

/// Un essai à la fois : ils comptent les lecteurs ouverts.
fn alone() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

fn package() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).expect("racine");
    let package = root.join("target/macos/Utsushi.app");
    assert!(package.exists(), "paquet absent : lancer sh scripts/paquet-macos.sh");
    package
}

fn output(program: &str, arguments: &[&str]) -> String {
    let output = Command::new(program).args(arguments).output().expect(program);
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Les descendants de `root`, avec leur nom.
fn descendants(root: u32) -> Vec<(u32, String)> {
    let table = output("/bin/ps", &["-axo", "pid=,ppid=,comm="]);
    let rows: Vec<(u32, u32, String)> = table
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let (pid, parent) = (fields.next()?.parse().ok()?, fields.next()?.parse().ok()?);
            Some((pid, parent, fields.collect::<Vec<_>>().join(" ")))
        })
        .collect();
    let mut found = vec![(root, "utsushi".to_owned())];
    let mut next = 0;
    while next < found.len() {
        let parent = found[next].0;
        found.extend(rows.iter().filter(|row| row.1 == parent).map(|row| (row.0, row.2.clone())));
        next += 1;
    }
    found
}

/// Le lecteur lancé, arrêté quoi qu'il arrive.
struct Running(Child);

impl Running {
    /// `home` remplace le dossier personnel : l'essai ne touche pas aux données de l'utilisateur.
    fn open(film: &Path, home: &Path) -> Running {
        let mut command = Command::new(package().join("Contents/MacOS/utsushi"));
        let child = command
            .arg(film)
            .env("HOME", home)
            .env("TMPDIR", home)
            .stderr(Stdio::inherit())
            .spawn()
            .expect("lancement");
        Running(child)
    }

    fn wait_for_playback(&self) {
        let limit = Instant::now() + Duration::from_secs(15);
        while !self.is_playing() {
            assert!(Instant::now() < limit, "la lecture ne commence pas : {:?}", descendants(self.0.id()));
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn has_child(&self, name: &str) -> bool {
        descendants(self.0.id()).iter().any(|(_, command)| command.ends_with(name))
    }

    fn is_playing(&self) -> bool {
        let family = descendants(self.0.id());
        CHILDREN.iter().all(|name| family.iter().any(|(_, command)| command.ends_with(name)))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "paquet, écran et décodeur matériel exigés"]
fn le_vrai_paquet_lit_une_video_sans_aucun_socket_reseau() {
    let _alone = alone();
    let film = Scratch::new("paquet.mov", film());
    let home = ScratchFolder::new("maison-reseau");
    check_network(&film.0, &home.0, false);
    check_network(&fixture("ZZ-TEST-s3-h264-aac.mp4"), &home.0, true);
}

fn check_network(film: &Path, home: &Path, has_sound: bool) {
    let mut player = Running::open(film, home);
    let pid = player.0.id();
    player.wait_for_playback();
    let end = Instant::now() + Duration::from_secs(8);
    while Instant::now() < end {
        let family = descendants(pid);
        for (pid, name) in &family {
            let pid = pid.to_string();
            // Tous ses descripteurs, et non `-i` : une liste vide dirait autant « aucun socket » que « lsof a échoué ».
            let open = output("/usr/sbin/lsof", &["-nP", "-a", "-p", &pid, "-d", "0-65535"]);
            assert!(!open.contains("IPv4") && !open.contains("IPv6"), "{name} a ouvert un socket réseau : {open}");
            let is_gone = !output("/bin/ps", &["-p", &pid, "-o", "stat="]).trim().starts_with(['S', 'R', 'U', 'I']);
            assert!(open.lines().count() > 1 || is_gone, "{name} : lsof ne dit rien");
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    assert_eq!(player.has_child("utsushi-audio"), has_sound, "fils du son");
    assert!(player.is_playing(), "la lecture s'est arrêtée : {:?}", descendants(pid));
    assert_eq!(player.0.try_wait().expect("état"), None, "le lecteur s'est fermé");

    // Le lecteur tué, aucun fils ne survit.
    let family = descendants(pid);
    drop(player);
    std::thread::sleep(Duration::from_secs(1));
    for (pid, name) in family {
        let left = output("/bin/ps", &["-p", &pid.to_string(), "-o", "comm="]);
        assert!(!left.contains("utsushi"), "{name} survit au lecteur");
    }
}

/// « Quitter » du Dock ou l'extinction du Mac : macOS arrête l'application sans rendre la main à sa boucle d'événements.
#[test]
#[ignore = "paquet, écran et décodeur matériel exigés"]
fn quitter_par_le_systeme_garde_la_position() {
    let _alone = alone();
    let film = Scratch::new("quitter.mov", &film_of(500));
    let home = ScratchFolder::new("maison-quitter");
    let mut player = Running::open(&film.0, &home.0);
    player.wait_for_playback();
    // Le film dure 20 s ; sa position se garde de 5 à 15 s, même si la lecture tarde à partir sur une machine chargée.
    std::thread::sleep(Duration::from_secs(10));
    let pid = i32::try_from(player.0.id()).expect("pid");
    let application = NSRunningApplication::runningApplicationWithProcessIdentifier(pid).expect("application");
    assert!(application.terminate(), "demande refusée");
    let limit = Instant::now() + Duration::from_secs(10);
    while player.0.try_wait().expect("état").is_none() {
        assert!(Instant::now() < limit, "le lecteur ne quitte pas");
        std::thread::sleep(Duration::from_millis(50));
    }
    let data = home.0.join("Library/Application Support/Utsushi");
    let resume = std::fs::read_to_string(data.join("resume.dat")).expect("reprise gardée");
    assert_eq!(resume.lines().count(), 2, "{resume}");
}

/// Un lancement par le système, comme un double clic dans le Finder. Rend la main une fois le fichier remis.
fn open_with_system(film: &Path, home: &Path) {
    let status = Command::new("/usr/bin/open")
        .arg("-a")
        .arg(package())
        .args(["--env", &format!("HOME={}", home.display()), "--env", &format!("TMPDIR={}", home.display())])
        .arg(film)
        .status()
        .expect("open");
    assert!(status.success(), "open : {status}");
}

/// Les processus principaux du paquet, qu'aucun essai n'a lancés lui-même.
fn main_processes() -> Vec<u32> {
    let program = package().join("Contents/MacOS/utsushi");
    let table = output("/bin/ps", &["-axo", "pid=,comm="]);
    let rows = table.lines().filter_map(|line| line.trim().split_once(' '));
    rows.filter(|(_, command)| Path::new(command.trim()) == program).filter_map(|(pid, _)| pid.parse().ok()).collect()
}

/// Le lecteur lancé par le système : lui seul est arrêté à la fin.
struct Opened(u32);

impl Opened {
    fn has_children(&self, names: &[&str]) -> bool {
        let family = descendants(self.0);
        names.iter().all(|name| family.iter().any(|(_, command)| command.ends_with(name)))
    }

    fn wait_for(&self, names: &[&str]) {
        let limit = Instant::now() + Duration::from_secs(15);
        while !self.has_children(names) {
            assert!(Instant::now() < limit, "{names:?} attendus : {:?}", descendants(self.0));
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        let _ = Command::new("/bin/kill").arg(self.0.to_string()).status();
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// CM17 : le fichier du lancement est lu, puis un second, reconnu à son fil du son, dans le même processus.
#[test]
#[ignore = "paquet, écran et décodeur matériel exigés"]
fn le_finder_ouvre_ses_fichiers_dans_le_lecteur_deja_ouvert() {
    let _alone = alone();
    assert_eq!(main_processes(), Vec::<u32>::new(), "fermer Utsushi avant la recette");
    let silent = Scratch::new("finder.mov", &film_of(500));
    let home = ScratchFolder::new("maison-finder");
    open_with_system(&silent.0, &home.0);
    let mut opened: Vec<Opened> = main_processes().into_iter().map(Opened).collect();
    assert_eq!(opened.len(), 1, "un seul lecteur attendu");
    let player = opened.remove(0);
    let pid = player.0;
    player.wait_for(&CHILDREN);
    assert!(!player.has_children(&["utsushi-audio"]));

    open_with_system(&fixture("ZZ-TEST-s3-h264-aac.mp4"), &home.0);
    player.wait_for(&["utsushi-audio"]);
    assert_eq!(main_processes(), [pid], "aucun second lecteur");
}

#[test]
#[ignore = "paquet exigé"]
fn un_fils_modifie_apres_signature_est_refuse_avec_une_erreur_lisible() {
    let folder = std::env::temp_dir().join(format!("DEMO-utsushi-paquet-{}", std::process::id()));
    std::fs::create_dir(&folder).expect("dossier");
    for name in ["utsushi-reaper", "utsushi-analyze-child", "utsushi-decode"] {
        std::fs::copy(package().join("Contents/Helpers").join(name), folder.join(name)).expect("copie");
    }
    let analyze = folder.join("utsushi-analyze-child");
    let is_signed = || {
        let verify = Command::new("/usr/bin/codesign").args(["--verify", "--strict"]).arg(&analyze).output();
        verify.expect("codesign").status.success()
    };
    assert!(is_signed(), "la copie intacte reste signée");
    let mut bytes = std::fs::read(&analyze).expect("lecture");
    // Dans le code, loin des en-têtes : seule la signature peut le voir.
    let middle = bytes.len() / 3;
    bytes[middle] ^= 0xFF;
    std::fs::remove_file(&analyze).expect("remplacement");
    std::fs::write(&analyze, &bytes).expect("écriture");
    std::fs::set_permissions(&analyze, std::os::unix::fs::PermissionsExt::from_mode(0o755)).expect("droits");
    assert!(!is_signed(), "la signature voit la modification");

    let film = Scratch::new("modifie.mov", film());
    let (sender, events) = mpsc::channel();
    let config = EngineConfig {
        reaper_exe: folder.join("utsushi-reaper"),
        analyze_exe: analyze.clone(),
        decode_exe: folder.join("utsushi-decode"),
        timeouts: Timeouts::default(),
        color: ColorSetting::default(),
        audio_exe: folder.join("utsushi-audio"),
        volume: 0,
    };
    let engine = Engine::start(config, None, move |event| drop(sender.send(event))).expect("moteur");
    engine.send(engine::Command::Open { path: film.0.clone(), serial: 1 });
    let event = events.recv_timeout(Duration::from_secs(20));
    drop(engine);
    std::fs::remove_dir_all(&folder).expect("nettoyage");
    match event {
        Ok(Event::Failed { error, .. }) => assert_eq!(error.kind, ErrorKind::DecoderStopped),
        other => panic!("erreur attendue : {other:?}"),
    }
}
