//! `utsushi-analyze-child` : le processus d'analyse livré, lancé par le principal (`utsushi-process`).
//!
//! Trois modes sur ses tubes hérités (`stdin` / `stdout`, C35) :
//! - sans argument : reçoit la poignée du fichier dans `Open`, sonde par cette poignée seulement,
//!   répond `Probe` ou `Error` puis s'arrête ;
//! - `--subtitles` : exige le même confinement (AppContainer `utsushi.analyze`, `Policies::STRICT`), reçoit la poignée
//!   d'un fichier de sous-titres dans `Open` (SRT, T.2b) ou `OpenSubtitles` (v8, ST.9), reconnaît le format par son
//!   contenu (SRT, WebVTT, ASS/SSA, PGS), répond des lots de cues (`SubtitleCues`) ou, pour du PGS, des images par
//!   fenêtres de temps (`SubtitleWindow`), ou un `Error` typé ;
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
//!
//! Sur macOS (sous-lot M.4 de `docs/LOT-MACOS.md`), tous les modes exigent le confinement (code 4 sinon), le fichier
//! arrive par le canal du principal, et `--demux-stream` reçoit d'abord par ce canal sa liaison avec le fils de décodage
//! (M.5b) : aucun numéro de tube en argument.

#![forbid(unsafe_code)]

/// Le mode demandé sur la ligne de commande (aucun : analyse de média sans confinement exigé).
#[cfg(windows)]
enum Mode {
    Subtitles,
    Demux(Option<u64>),
}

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
        (Some(flag), None, None, None) if flag == "--subtitles" => Some(Mode::Subtitles),
        (Some(flag), None, None, None) if flag == "--demux-stream" => Some(Mode::Demux(None)),
        (Some(flag), Some(pipe_flag), Some(pipe_val), None)
            if flag == "--demux-stream" && pipe_flag == "--packet-pipe" =>
        {
            let Ok(val) = pipe_val.to_string_lossy().parse::<u64>() else {
                return ExitCode::from(2);
            };
            Some(Mode::Demux(Some(val)))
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
        // Les pistes de conteneur (`track_id` non nul) n'ont pas encore de lecteur de blocs (ST.7 pour MKV, ST.8 pour MP4) :
        // le principal reçoit `UnsupportedSubtitle`.
        Some(Mode::Subtitles) => utsushi_analyze::serve_subtitles_session(
            io::stdin(),
            &mut io::stdout().lock(),
            child_side::take_handed_file,
            |_, _| Err(utsushi_ipc::ErrorCode::UnsupportedSubtitle),
        ),
        Some(Mode::Demux(Some(pipe_handle))) => match child_side::take_handed_pipe_duplex(pipe_handle) {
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
        Some(Mode::Demux(None)) => utsushi_analyze::serve_demux_stdio(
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

/// macOS : le fils se confine lui-même avant de lire quoi que ce soit, puis sert un des trois modes. Le
/// principal prouve ce confinement auprès du système avant de lui parler.
#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    use std::io;
    use std::process::ExitCode;

    use utsushi_process::{ChildRole, child_side};

    let mut args = std::env::args_os().skip(1);
    let (role, demux) = match (args.next(), args.next()) {
        (None, None) => (ChildRole::Analyze, false),
        (Some(flag), None) if flag == "--subtitles" => (ChildRole::Subtitles, false),
        (Some(flag), None) if flag == "--demux-stream" => (ChildRole::Analyze, true),
        _ => return ExitCode::from(2),
    };
    let Ok(channel) = child_side::confine(role) else {
        return ExitCode::from(child_side::EXIT_NOT_CONFINED);
    };
    // La liaison précède tout échange : le principal l'a remise dès la preuve du confinement.
    let Ok(packets) = demux.then(|| channel.take_packets()).transpose() else {
        return ExitCode::from(3);
    };
    let open = |file_handle| channel.take_announced_file(file_handle);
    let served = if role == ChildRole::Subtitles {
        // Pas encore de lecteur de pistes de conteneur, comme sous Windows.
        utsushi_analyze::serve_subtitles_session(io::stdin(), &mut io::stdout().lock(), open, |_, _| {
            Err(utsushi_ipc::ErrorCode::UnsupportedSubtitle)
        })
    } else if let Some((from_decoder, to_decoder)) = packets {
        let config = utsushi_analyze::DemuxStreamConfig::default();
        utsushi_analyze::serve_demux_stream(io::stdin(), io::stdout(), from_decoder, to_decoder, config, open)
    } else {
        utsushi_analyze::serve(&mut io::stdin().lock(), &mut io::stdout().lock(), open)
    };
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::from(3),
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn main() -> std::process::ExitCode {
    // Aucun confinement des fils n'existe ailleurs : rien n'est servi.
    std::process::ExitCode::from(1)
}
