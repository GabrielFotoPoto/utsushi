//! `utsushi-analyze-child` : le processus d'analyse livré, lancé par le principal (`utsushi-process`).
//!
//! Deux modes sur ses tubes hérités (`stdin` / `stdout`, C35) :
//! - sans argument : reçoit la poignée du fichier dans `Open`, sonde par cette poignée seulement,
//!   répond `Probe` ou `Error` puis s'arrête ;
//! - `--demux-stream` : exige le confinement AppContainer `utsushi.analyze` et `Policies::STRICT`
//!   (vérifiés sur le jeton noyau Windows), sonde puis sert le démultiplexage continu v1 (`StreamInit`,
//!   `VideoPacket`, `Eos`, `Cancel`, `Credit`, `Seek`) jusqu'à fermeture du tube.
//!
//! Aucun chemin de fichier n'arrive jamais par la ligne de commande (C14), et ce binaire livré ne sait
//! pas ouvrir un fichier par son nom. Le mode de développement par chemin est un autre binaire
//! (`utsushi-analyze`, fonctionnalité `dev-cli`), absent de la livraison.
//!
//! Codes de sortie : 0 analyse servie (sonde ou erreur typée envoyée), 2 arguments invalides, 3 faute
//! de protocole ou tube rompu, 4 recherche de DLL non restreinte ou confinement `utsushi.analyze` /
//! `Policies::STRICT` absent en mode `--demux-stream`. L'erreur standard est fermée par le principal :
//! rien n'est affiché, aucun chemin ni texte venu du fichier ne sort du processus.

#![forbid(unsafe_code)]

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use std::io;
    use std::process::ExitCode;

    use utsushi_process::{AppContainerProfile, Policies, child_side};

    // Première instruction utile : fermer la recherche de DLL avant tout chargement paresseux (C17).
    if child_side::restrict_dll_search().is_err() {
        return ExitCode::from(4);
    }
    let mut args = std::env::args_os().skip(1);
    let mode = match (args.next(), args.next(), args.next(), args.next()) {
        (None, None, None, None) => None,
        (Some(flag), None, None, None) if flag == "--demux-stream" => Some(None),
        (Some(flag), Some(pipe_flag), Some(pipe_val), None)
            if flag == "--demux-stream" && pipe_flag == "--packet-pipe" =>
        {
            let Ok(val) = pipe_val.to_string_lossy().parse::<u64>() else {
                return ExitCode::from(2);
            };
            Some(Some(val))
        }
        _ => return ExitCode::from(2),
    };
    if mode.is_some()
        && (!matches!(child_side::is_confined_in_profile(&AppContainerProfile::ANALYZE), Ok(true))
            || !matches!(child_side::current_policies(), Ok(p) if p == Policies::STRICT))
    {
        // Confinement AppContainer obligatoire, politiques d'atténuation STRICT et vérification
        // du profil par le noyau Windows (`TokenAppContainerSid == utsushi.analyze`, zéro capacité,
        // Low IL 0x1000, Policies::STRICT ; jamais autodéclaré).
        return ExitCode::from(4);
    }
    let served = match mode {
        Some(Some(pipe_handle)) => match child_side::take_handed_pipe_duplex(pipe_handle) {
            Ok((pkt_in, pkt_out)) => utsushi_analyze::serve_demux_stream(
                io::stdin(),
                io::stdout(),
                pkt_in,
                pkt_out,
                utsushi_analyze::DemuxStreamConfig::default(),
                child_side::take_handed_file,
            ),
            Err(_) => return ExitCode::from(3),
        },
        Some(None) => utsushi_analyze::serve_demux_stdio(
            io::stdin(),
            io::stdout(),
            utsushi_analyze::DemuxStreamConfig::default(),
            child_side::take_handed_file,
        ),
        None => utsushi_analyze::serve(&mut io::stdin().lock(), &mut io::stdout().lock(), child_side::take_handed_file),
    };
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::from(3),
    }
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    // Le lot 1 vise Windows seul : le confinement des fils (job object, poignées dupliquées) n'existe pas ailleurs.
    std::process::ExitCode::from(1)
}
