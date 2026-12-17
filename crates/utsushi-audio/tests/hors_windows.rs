//! Hors Windows, le fils audio n'a pas encore de confinement (portage macOS, sous-lot M.0) : `utsushi-audio` doit
//! refuser de démarrer, sans lire son entrée ni rien écrire, avec le code 4 (confinement absent). Aucun décodage
//! hors confinement.
#![cfg(not(windows))]

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const DELAI: Duration = Duration::from_secs(10);

fn lance(args: &[&str]) -> (Option<i32>, Vec<u8>, Vec<u8>) {
    let mut fils = Command::new(env!("CARGO_BIN_EXE_utsushi-audio"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("lancement de utsushi-audio");
    // Des octets quelconques, puis l'entrée reste ouverte jusqu'à la sortie du fils : un binaire qui lirait son
    // entrée (même en silence, jusqu'à la fin du flux) resterait bloqué et le test échouerait au délai.
    let mut entree = fils.stdin.take().expect("entrée");
    let _ = entree.write_all(b"ZZ-TEST octets quelconques");
    let debut = Instant::now();
    while fils.try_wait().expect("attente").is_none() {
        if debut.elapsed() > DELAI {
            let _ = fils.kill();
            panic!("utsushi-audio ne s'est pas arrêté en {DELAI:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(entree);
    let sortie = fils.wait_with_output().expect("sortie");
    (sortie.status.code(), sortie.stdout, sortie.stderr)
}

#[test]
fn refuse_de_demarrer_sans_argument() {
    assert_eq!(lance(&[]), (Some(4), Vec::new(), Vec::new()));
}

#[test]
fn refuse_de_demarrer_meme_avec_des_arguments() {
    assert_eq!(lance(&["--role", "audio"]), (Some(4), Vec::new(), Vec::new()));
}
