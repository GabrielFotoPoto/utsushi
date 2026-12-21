//! CM6 : le fils d'analyse lancé sans le lecteur. Seul dans son programme d'essai : `Command` laisserait fuir vers le
//! fils les descripteurs que d'autres essais ouvrent au même instant.

#![cfg(target_os = "macos")]

use std::process::{Command, Stdio};

use utsushi_process::child_side::EXIT_NOT_CONFINED;

/// Sans le canal du principal, le fils s'arrête sans rien écrire. Un chemin, un argument de trop ou un mode de
/// démultiplexage, qui n'existe pas encore sur macOS (M.5), sont refusés.
#[test]
fn le_fils_refuse_de_demarrer_hors_du_lecteur_ou_avec_un_argument_inconnu() {
    let not_confined = i32::from(EXIT_NOT_CONFINED);
    for (args, code) in [
        (&[][..], not_confined),
        (&["--subtitles"], not_confined),
        (&["/ZZ-TEST/film.mp4"], 2),
        (&["--subtitles", "--subtitles"], 2),
        (&["--demux-stream"], 2),
        (&["--demux-stream", "--packet-pipe", "7"], 2),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_utsushi-analyze-child"))
            .args(args)
            .stdin(Stdio::null())
            .output()
            .expect("lancement");
        assert_eq!(output.status.code(), Some(code), "{args:?}");
        assert!(output.stdout.is_empty() && output.stderr.is_empty(), "{args:?} : {output:?}");
    }
}
