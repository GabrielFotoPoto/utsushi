//! `utsushi-decode` : le processus fils de décodage. Lancé par le principal (`utsushi-process`), il ne reçoit
//! ni chemin ni nom de fichier : seulement le LUID de l'adaptateur en argument, et la poignée du fichier par IPC.
//!
//! Codes de sortie : 0 (principal parti ou fermeture propre), 1 (faute annoncée par `Error`), 2 (arguments),
//! 3 (recherche de DLL ou Media Foundation impossibles). Aucune écriture sur la sortie d'erreur.
//!
//! Hors Windows, le décodeur n'existe pas encore (portage macOS : `docs/LOT-MACOS.md`) : le binaire se termine
//! aussitôt avec le code 3, sans lire ni décoder quoi que ce soit, et donc jamais hors confinement.

#![forbid(unsafe_code)]

#[cfg(windows)]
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

#[cfg(not(windows))]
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
