//! Recette du paquet `Utsushi.app` (CM23 à CM25 de `docs/LOT-MACOS.md`), à lancer après `sh scripts/paquet-macos.sh`. Ouvre
//! une vraie fenêtre pendant quelques secondes. Ignorée par défaut, lancée par `scripts/verify.sh`.

#![cfg(target_os = "macos")]

mod macos_commun;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use macos_commun::{Scratch, film};
use utsushi_app::macos::engine::{self, Engine, EngineConfig, Event};
use utsushi_process::Timeouts;
use utsushi_render::ColorSetting;
use utsushi_ui::ErrorKind;

const CHILDREN: [&str; 2] = ["utsushi-reaper", "utsushi-decode"];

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

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "paquet, écran et décodeur matériel exigés"]
fn le_vrai_paquet_lit_une_video_sans_aucun_socket_reseau() {
    let film = Scratch::new("paquet.mov", film());
    let mut command = Command::new(package().join("Contents/MacOS/utsushi"));
    let child = command.arg(&film.0).stderr(Stdio::inherit()).spawn().expect("lancement");
    let mut player = Running(child);
    let pid = player.0.id();
    let is_playing = || {
        let family = descendants(pid);
        CHILDREN.iter().all(|name| family.iter().any(|(_, command)| command.ends_with(name)))
    };
    let limit = Instant::now() + Duration::from_secs(15);
    while !is_playing() {
        assert!(Instant::now() < limit, "la lecture ne commence pas : {:?}", descendants(pid));
        std::thread::sleep(Duration::from_millis(50));
    }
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
    assert!(is_playing(), "la lecture s'est arrêtée : {:?}", descendants(pid));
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
