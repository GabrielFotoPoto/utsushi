//! Hors Windows, lancé à la main, `utsushi-decode` refuse de démarrer sans attendre son entrée ni rien écrire : aucun
//! décodage hors confinement. Code 4 sur macOS (confinement absent), 3 ailleurs (pas de décodeur).
#![cfg(not(windows))]

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const REFUS: i32 = if cfg!(target_os = "macos") { 4 } else { 3 };
const DELAI: Duration = Duration::from_secs(10);

fn lance(args: &[&str]) -> (Option<i32>, Vec<u8>, Vec<u8>) {
    let mut fils = Command::new(env!("CARGO_BIN_EXE_utsushi-decode"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("lancement de utsushi-decode");
    // L'entrée reste ouverte et vide jusqu'à la sortie du fils : un binaire qui attendrait la moindre donnée sur
    // son entrée resterait bloqué et le test échouerait au délai. Garantie : sortie silencieuse sans rien attendre.
    let entree = fils.stdin.take().expect("entrée");
    let debut = Instant::now();
    while fils.try_wait().expect("attente").is_none() {
        if debut.elapsed() > DELAI {
            let _ = fils.kill();
            panic!("utsushi-decode ne s'est pas arrêté en {DELAI:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(entree);
    let sortie = fils.wait_with_output().expect("sortie");
    (sortie.status.code(), sortie.stdout, sortie.stderr)
}

#[test]
fn refuse_de_demarrer_sans_argument() {
    assert_eq!(lance(&[]), (Some(REFUS), Vec::new(), Vec::new()));
}

#[test]
fn refuse_de_demarrer_meme_avec_des_arguments_de_decodage() {
    assert_eq!(lance(&["--packet-channel"]), (Some(REFUS), Vec::new(), Vec::new()));
}
