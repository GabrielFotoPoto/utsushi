//! C42 sur le vrai exécutable : une ligne invalide affiche l'usage, sort avec le code 2, n'ouvre aucune fenêtre et
//! n'écrit jamais le chemin reçu. Aucun GPU ni fils nécessaires : le programme s'arrête avant d'en lancer.
#![cfg(windows)]

use std::process::{Command, Output};
use std::time::{Duration, Instant};

fn run(args: &[&str]) -> (Output, Duration) {
    let started = Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_utsushi")).args(args).output().expect("lancement de utsushi.exe");
    (output, started.elapsed())
}

fn text(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

#[test]
fn given_an_unknown_option_when_launched_then_usage_is_printed_and_the_exit_code_is_2() {
    let (output, took) = run(&["--inconnue"]);
    assert_eq!(output.status.code(), Some(2));
    let shown = text(&output);
    assert!(shown.contains("Usage") && shown.contains("--fullscreen") && shown.contains("--new-window"), "{shown}");
    assert!(took < Duration::from_secs(10), "le programme ne devait pas ouvrir de fenêtre ({took:?})");
}

#[test]
fn given_refused_command_lines_when_launched_then_the_path_is_never_printed() {
    let cases: [&[&str]; 4] = [
        &["ZZ-TEST-chemin-secret.mp4", "autre.mp4"],
        &["--fullscreen", "--fullscreen", "ZZ-TEST-chemin-secret.mp4"],
        &["-ZZ-TEST-chemin-secret.mp4"],
        &[""],
    ];
    for args in cases {
        let (output, _) = run(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let shown = text(&output);
        assert!(!shown.contains("secret") && !shown.contains("autre.mp4"), "chemin affiché : {shown}");
        assert!(shown.contains("Usage"), "{shown}");
    }
}
