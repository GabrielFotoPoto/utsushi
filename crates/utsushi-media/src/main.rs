//! `utsushi-decode` : le processus fils de décodage. Lancé par le principal (`utsushi-process`), il ne reçoit
//! ni chemin ni nom de fichier : seulement le LUID de l'adaptateur en argument, et la poignée du fichier par IPC.
//!
//! Codes de sortie : 0 (principal parti ou fermeture propre), 1 (faute annoncée par `Error`), 2 (arguments),
//! 3 (recherche de DLL ou Media Foundation impossibles). Aucune écriture sur la sortie d'erreur.
//!
//! Sur macOS (`docs/LOT-MACOS.md`), aucun argument : 4 si le confinement n'est pas en place, avant toute lecture ; 0, 1
//! et 2 comme ci-dessus. Ailleurs, le décodeur n'existe pas : 3 aussitôt, sans rien lire.

#![forbid(unsafe_code)]

#[cfg(any(windows, target_os = "macos"))]
use std::io;
use std::process::ExitCode;

#[cfg(windows)]
use utsushi_media::decoder::{self, Config, Exit};
#[cfg(windows)]
use utsushi_media::packet_bridge::{self, BridgeConfig};
#[cfg(windows)]
use utsushi_media::{Runtime, packet_decoder, parse_args};
#[cfg(windows)]
use utsushi_process::{AppContainerProfile, Policies, child_side};

#[cfg(target_os = "macos")]
fn main() -> ExitCode {
    use utsushi_media::macos::player::{Exit, run};
    use utsushi_process::ChildRole;
    use utsushi_process::child_side::{EXIT_NOT_CONFINED, confine};

    let Ok(channel) = confine(ChildRole::Decode) else {
        return ExitCode::from(EXIT_NOT_CONFINED);
    };
    if std::env::args_os().len() > 1 {
        return ExitCode::from(2);
    }
    match run(channel, io::stdin(), io::stdout().lock()) {
        Exit::PeerGone => ExitCode::SUCCESS,
        Exit::Failed(_) => ExitCode::from(1),
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn main() -> ExitCode {
    ExitCode::from(3)
}

#[cfg(windows)]
fn main() -> ExitCode {
    // Première instruction : plus aucune DLL cherchée hors de System32 (C17).
    if child_side::restrict_dll_search().is_err() {
        return ExitCode::from(3);
    }
    let Ok(args) = parse_args(std::env::args().skip(1)) else {
        return ExitCode::from(2);
    };
    if args.packet_channel || args.packet_ipc {
        // Confinement AppContainer obligatoire, politiques d'atténuation STRICT et vérification
        // du profil/rôle par le noyau Windows (`TokenAppContainerSid == utsushi.decode`,
        // zéro capacité, Low IL 0x1000, Policies::STRICT ; jamais autodéclaré).
        if !matches!(child_side::is_confined_in_profile(&AppContainerProfile::DECODE), Ok(true))
            || !matches!(child_side::current_policies(), Ok(p) if p == Policies::STRICT)
        {
            return ExitCode::from(3);
        }
    }
    let Ok(_runtime) = Runtime::start() else {
        return ExitCode::from(3);
    };
    let mut output = io::stdout().lock();
    if args.packet_ipc {
        return match packet_bridge::run_bridge_stdio(
            BridgeConfig { luid: args.luid, hevc_store_dir: args.hevc_store_dir },
            args.diag.as_deref(),
            io::stdin(),
            &mut output,
        ) {
            Ok(()) | Err(Exit::PrincipalGone) => ExitCode::SUCCESS,
            Err(Exit::Failed(_)) => ExitCode::from(1),
        };
    }
    if args.packet_channel {
        return match packet_decoder::run_packet_channel_with_store_dir(
            args.luid,
            args.hevc_store_dir.as_deref(),
            io::stdin(),
            &mut output,
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::from(1),
        };
    }
    match decoder::run(Config { luid: args.luid }, args.diag.as_deref(), io::stdin(), &mut output) {
        Ok(()) | Err(Exit::PrincipalGone) => ExitCode::SUCCESS,
        Err(Exit::Failed(_)) => ExitCode::from(1),
    }
}
