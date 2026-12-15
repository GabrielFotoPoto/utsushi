//! `utsushi-analyze-child` : le processus d'analyse livré, lancé par le principal (`utsushi-process`).
//!
//! Il parle `utsushi-ipc` sur son entrée et sa sortie standard (les deux tubes hérités, C35), reçoit la poignée
//! du fichier dans `Open`, sonde par cette poignée seulement, répond `Probe` ou `Error` puis s'arrête.
//! Aucun argument : un chemin de fichier n'arrive jamais par la ligne de commande (C14), et ce binaire ne sait
//! pas ouvrir un fichier par son nom. Le mode de développement par chemin est un autre binaire
//! (`utsushi-analyze`, fonctionnalité `dev-cli`), absent de la livraison.
//!
//! Codes de sortie : 0 analyse servie (sonde ou erreur typée envoyée), 2 arguments reçus, 3 faute de protocole
//! ou tube rompu, 4 recherche de DLL non restreinte. L'erreur standard est fermée par le principal : rien n'est
//! affiché, aucun chemin ni texte venu du fichier ne sort du processus.

#![forbid(unsafe_code)]

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use std::io;
    use std::process::ExitCode;

    use utsushi_process::child_side;

    // Première instruction utile : fermer la recherche de DLL avant tout chargement paresseux (C17).
    if child_side::restrict_dll_search().is_err() {
        return ExitCode::from(4);
    }
    let mut args = std::env::args_os().skip(1);
    let demux_stream = match (args.next(), args.next()) {
        (None, None) => false,
        (Some(flag), None) if flag == "--demux-stream" => true,
        _ => return ExitCode::from(2),
    };
    let served = if demux_stream {
        utsushi_analyze::serve_demux_stdio(
            io::stdin(),
            io::stdout().lock(),
            utsushi_analyze::DemuxStreamConfig::default(),
            child_side::take_handed_file,
        )
    } else {
        utsushi_analyze::serve(&mut io::stdin().lock(), &mut io::stdout().lock(), child_side::take_handed_file)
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
