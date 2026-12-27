//! Sous-titres externes (lot T.2b) : du fichier choisi aux cues revalidées, sans jamais lire ce fichier dans le principal.
//!
//! Le fichier est ouvert ici pour être **vérifié** (un fichier local ordinaire, d'au plus 8 Mio) puis sa poignée est
//! dupliquée **en lecture seule** dans le fils `utsushi-analyze-child --subtitles`, confiné (AppContainer
//! `utsushi.analyze`, politiques strictes). Le fils l'analyse (`utsushi-analyze`) et renvoie des lots de cues, que le
//! principal revalide (`utsushi_ipc::subtitle::revalidate_cues`). Aucun chemin ne passe dans le fils ni dans un
//! message ; aucune erreur ne porte de chemin ni de texte du fichier. Un fils tué, bloqué ou incompatible donne
//! [`SubtitleError::Failed`] : la lecture continue, un avis est affiché.

use std::fs::File;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use utsushi_ipc::limits::{MAX_SUBTITLE_BYTES, subtitle_scan_budget};
use utsushi_ipc::subtitle::revalidate_cues;
use utsushi_ipc::{Codec, ErrorCode, Message, Peer, SubtitleCue, is_image_subtitle_codec};
use utsushi_process::{AppContainerProfile, ChildSpec, Confinement, Event, Failure, Policies, Supervisor, Timeouts};
use utsushi_ui::subtitles::TimedText;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{FILE_NAME_OPENED, GetFinalPathNameByHandleW};

use crate::folder::{LocalPathError, check_local_path_allowed};

/// Pourquoi des sous-titres n'ont pas été chargés (jamais un chemin ni un texte du fichier).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtitleError {
    /// Fichier introuvable, dossier, illisible ou refusé par le système.
    Unreadable,
    /// Chemin réseau (UNC) : refusé, le partage réseau relève d'un lot ultérieur.
    Network,
    /// Fichier de plus de 8 Mio, ou analyseur qui dépasse une borne (cues, balises, lignes).
    TooLarge,
    /// Piste ASS intégrée de plus d'événements que le plafond (même avis que [`Self::TooLarge`], journal distinct).
    TooManyEvents,
    /// Piste ASS intégrée de plus de balises que le plafond (même avis, journal distinct).
    TooManyTags,
    /// Conteneur de plus d'éléments que le plafond du balayage (même avis, journal distinct).
    TooManyElements,
    /// La lecture n'a pas fini dans le temps accordé (disque lent) : on peut réessayer.
    TooSlow,
    /// Le contenu n'est pas du SRT.
    Invalid,
    /// Piste que cette version ne sait pas lire (codec, conteneur pas encore pris en charge) : un avis, la précédente reste.
    Unsupported,
    /// Le fils n'a pas pu démarrer, a été arrêté, bloqué, ou parle un autre protocole.
    Failed,
}

impl SubtitleError {
    /// Nom fixe du plafond atteint, pour le journal local ; `None` si l'échec n'est pas un plafond.
    pub fn limit_name(self) -> Option<&'static str> {
        match self {
            SubtitleError::TooManyEvents => Some("events"),
            SubtitleError::TooManyTags => Some("tags"),
            SubtitleError::TooManyElements => Some("elements"),
            SubtitleError::TooLarge => Some("size"),
            SubtitleError::TooSlow => Some("time"),
            _ => None,
        }
    }

    /// Identifiant stable de l'avis, traduit par `Texts` (`ui/texts.slint`).
    pub fn id(self) -> &'static str {
        match self {
            SubtitleError::Unreadable => "unreadable",
            SubtitleError::Network => "network",
            SubtitleError::TooLarge
            | SubtitleError::TooManyEvents
            | SubtitleError::TooManyTags
            | SubtitleError::TooManyElements => "too-large",
            SubtitleError::TooSlow => "too-slow",
            SubtitleError::Invalid => "invalid",
            SubtitleError::Unsupported => "unsupported",
            SubtitleError::Failed => "failed",
        }
    }
}

impl std::fmt::Display for SubtitleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            SubtitleError::Unreadable => "fichier de sous-titres illisible",
            SubtitleError::Network => "fichier de sous-titres sur le réseau refusé",
            SubtitleError::TooLarge => "fichier de sous-titres trop grand",
            SubtitleError::TooManyEvents => "piste de sous-titres avec trop d'événements",
            SubtitleError::TooManyTags => "piste de sous-titres avec trop de balises",
            SubtitleError::TooManyElements => "fichier avec trop d'éléments à parcourir",
            SubtitleError::TooSlow => "lecture des sous-titres trop lente",
            SubtitleError::Invalid => "fichier de sous-titres invalide",
            SubtitleError::Unsupported => "piste de sous-titres non prise en charge",
            SubtitleError::Failed => "analyse des sous-titres interrompue",
        })
    }
}

impl std::error::Error for SubtitleError {}

/// Les travaux de sous-titres en vol : un seul à la fois. Chaque nouveau travail (chargement, désactivation, changement de
/// fichier, fermeture) **annule** le précédent (le fils est tué) et le rend périmé : son résultat, s'il arrive tard, est jeté
/// (`is_current`). C'est ce qui garantit qu'une piste en cours de chargement ne se réactive jamais après une désactivation.
#[derive(Debug, Default)]
pub struct SubtitleJobs {
    serial: std::cell::Cell<u32>,
    cancel: std::cell::RefCell<std::sync::Arc<AtomicBool>>,
    /// Le dernier travail qui lit les pistes du fichier.
    reading: std::cell::Cell<Option<u32>>,
}

impl SubtitleJobs {
    /// Démarre un nouveau travail : annule le précédent et rend le numéro du nouveau.
    pub fn next(&self) -> u32 {
        let serial = self.serial.get().wrapping_add(1);
        self.serial.set(serial);
        let previous = self.cancel.replace(std::sync::Arc::default());
        previous.store(true, Ordering::Release);
        serial
    }

    /// Comme [`Self::next`], pour un travail qui lit les pistes du fichier.
    pub fn next_reading(&self) -> u32 {
        let serial = self.next();
        self.reading.set(Some(serial));
        serial
    }

    /// Numéro sous lequel afficher une piste déjà gardée : la lecture des pistes en cours continue ; tout autre travail
    /// en vol (fichier externe) est annulé.
    pub fn for_kept(&self) -> u32 {
        match self.reading.get() {
            Some(serial) if self.is_current(serial) => serial,
            _ => self.next(),
        }
    }

    /// Annule tout travail en vol sans en démarrer un autre (désactivation, fermeture).
    pub fn cancel_all(&self) {
        self.next();
    }

    /// Le résultat du travail `serial` est-il encore voulu ?
    pub fn is_current(&self, serial: u32) -> bool {
        self.serial.get() == serial
    }

    /// Le drapeau d'annulation du travail courant, à confier à son fil de travail.
    pub fn token(&self) -> std::sync::Arc<AtomicBool> {
        std::sync::Arc::clone(&self.cancel.borrow())
    }
}

/// Ce dont l'analyse a besoin : le fils livré et les délais de supervision (le délai de la sonde borne **toute** l'analyse).
#[derive(Debug, Clone)]
pub struct SubtitleConfig {
    pub analyze_exe: std::path::PathBuf,
    pub timeouts: Timeouts,
}

/// Ouvre le fichier choisi pour le transmettre au fils. Refuse un chemin réseau, un préfixe spécial hors liste
/// d'autorisés (`\\?\GLOBALROOT\...`, `\\.\...`), un dossier, un fichier spécial ou absent et tout fichier de plus de
/// 8 Mio (borne de l'analyseur, vérifiée ici avant de lancer quoi que ce soit).
pub fn open_subtitle_file(path: &Path) -> Result<File, SubtitleError> {
    if let Err(err) = check_local_path_allowed(path) {
        return Err(match err {
            LocalPathError::Network => SubtitleError::Network,
            LocalPathError::DisallowedPrefix => SubtitleError::Unreadable,
        });
    }
    let file = File::open(path).map_err(|_| SubtitleError::Unreadable)?;
    // Le chemin écrit peut être local alors que le fichier ouvert est sur le réseau (lien symbolique, jonction) : on
    // contrôle aussi le chemin **final** de la poignée ouverte. Un chemin final illisible est refusé.
    match final_path(&file) {
        Some(final_path) => {
            if let Err(err) = check_local_path_allowed(&final_path) {
                return Err(match err {
                    LocalPathError::Network => SubtitleError::Network,
                    LocalPathError::DisallowedPrefix => SubtitleError::Unreadable,
                });
            }
        }
        None => return Err(SubtitleError::Unreadable),
    }
    let meta = file.metadata().map_err(|_| SubtitleError::Unreadable)?;
    if !meta.is_file() {
        return Err(SubtitleError::Unreadable);
    }
    if meta.len() > MAX_SUBTITLE_BYTES as u64 {
        return Err(SubtitleError::TooLarge);
    }
    Ok(file)
}

/// Le chemin réel du fichier ouvert (liens suivis), tel que le système le donne pour la poignée ; `None` s'il est illisible
/// ou plus long que le tampon.
#[allow(unsafe_code)]
pub fn final_path(file: &File) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let mut buf = vec![0u16; 32_768];
    // SAFETY : `file` est une poignée de fichier valide pour la durée de l'appel ; `buf` est un tampon de sortie local.
    let len = unsafe { GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()), &mut buf, FILE_NAME_OPENED) } as usize;
    (len > 0 && len < buf.len()).then(|| PathBuf::from(std::ffi::OsString::from_wide(&buf[..len])))
}

/// Délais du fils pour une lecture : une piste intégrée parcourt tout le conteneur, son échéance suit la taille du fichier.
fn session_timeouts(base: Timeouts, file_len: u64, is_track: bool) -> Timeouts {
    if is_track { Timeouts { probe: subtitle_scan_budget(file_len).max(base.probe), ..base } } else { base }
}

const POLL: Duration = Duration::from_millis(50);

/// Analyse `file` dans le fils confiné et rend les cues revalidées. Bloque jusqu'à la fin, à une erreur ou à l'échéance du
/// chien de garde : à appeler sur un fil de travail, jamais sur celui de l'interface.
pub fn analyse_file(config: &SubtitleConfig, file: &File) -> Result<Vec<SubtitleCue>, SubtitleError> {
    analyse_track(config, file, None, &AtomicBool::new(false))
}

/// Comme [`analyse_file`], pour un fichier externe (`track` à `None` : l'ancien `Open`) ou pour une piste intégrée du
/// fichier vidéo `file` (`Some((track_id, format_hint))` : `OpenSubtitles`, lot ST.10). `cancel` à vrai arrête tout : le fils
/// est tué à la sortie (changement de fichier, fermeture, autre choix), aucune cue ne survit.
pub fn analyse_track(
    config: &SubtitleConfig,
    file: &File,
    track: Option<(u32, Codec)>,
    cancel: &AtomicBool,
) -> Result<Vec<SubtitleCue>, SubtitleError> {
    let mut primary = Vec::new();
    analyse_tracks(config, file, track, cancel, |id, cues| {
        if id.is_none() {
            primary = cues;
        }
    })?;
    Ok(primary)
}

/// Comme [`analyse_track`], avec les autres pistes texte lues par le fils au même passage (v10) : `deliver(None, cues)`
/// pour la piste demandée, dès qu'elle est là, puis `deliver(Some(track_id), cues)` pour chacune des autres. Un échec
/// **après** la piste demandée n'est pas une erreur : les pistes manquantes seront lues à la demande.
///
/// `deliver` tourne sur un fil à part : la file de réception du fils est courte et son débordement le tue, la boucle de
/// réception ne doit donc jamais attendre le traitement d'une piste. La mémoire en attente reste bornée par les plafonds
/// d'ensemble de la session.
pub fn analyse_tracks(
    config: &SubtitleConfig,
    file: &File,
    track: Option<(u32, Codec)>,
    cancel: &AtomicBool,
    mut deliver: impl FnMut(Option<u32>, Vec<SubtitleCue>) + Send,
) -> Result<(), SubtitleError> {
    let mut delivered = false;
    let outcome = std::thread::scope(|scope| {
        let (sender, tracks) = std::sync::mpsc::channel::<(Option<u32>, Vec<SubtitleCue>)>();
        scope.spawn(move || deliver_queued(tracks, cancel, |id, cues| deliver(id, revalidate_cues(cues))));
        run_session(config, file, track, cancel, |id, cues| {
            delivered = true;
            // Le récepteur vit aussi longtemps que l'émetteur : l'envoi ne peut échouer que si `deliver` a paniqué.
            let _ = sender.send((id, cues));
        })
    });
    settle(outcome, delivered && !cancel.load(Ordering::Acquire), |line| eprintln!("{line}"))
}

/// Un échec survenu après la piste demandée n'est pas rendu à l'interface : il est journalisé, par son type seulement.
fn settle(
    outcome: Result<(), SubtitleError>,
    is_primary_delivered: bool,
    log: impl FnOnce(&str),
) -> Result<(), SubtitleError> {
    match outcome {
        Err(error) if is_primary_delivered => {
            log(&format!("Utsushi : lecture des autres pistes de sous-titres interrompue ({})", error.id()));
            Ok(())
        }
        outcome => outcome,
    }
}

/// Traite les pistes en file tant que le travail n'est pas annulé : après une annulation, plus aucune n'est convertie.
fn deliver_queued(
    queue: impl IntoIterator<Item = (Option<u32>, Vec<SubtitleCue>)>,
    cancel: &AtomicBool,
    mut deliver: impl FnMut(Option<u32>, Vec<SubtitleCue>),
) {
    for (id, cues) in queue {
        if cancel.load(Ordering::Acquire) {
            break;
        }
        deliver(id, cues);
    }
}

fn run_session(
    config: &SubtitleConfig,
    file: &File,
    track: Option<(u32, Codec)>,
    cancel: &AtomicBool,
    mut deliver: impl FnMut(Option<u32>, Vec<SubtitleCue>),
) -> Result<(), SubtitleError> {
    if cancel.load(Ordering::Acquire) {
        return Err(SubtitleError::Failed);
    }
    // Une piste image (PGS, VobSub) se lit par fenêtres de temps et se dessine : le dessin est le lot ST.14. Tant qu'il
    // n'existe pas, la choisir est refusée tout de suite (avis, la précédente reste), sans lancer un fils qui attendrait en
    // vain les fenêtres.
    if track.is_some_and(|(_, hint)| is_image_subtitle_codec(hint)) {
        return Err(SubtitleError::Unsupported);
    }
    let supervisor = Supervisor::new().map_err(|_| SubtitleError::Failed)?;
    let spec = ChildSpec {
        exe: config.analyze_exe.clone(),
        args: vec!["--subtitles".into()],
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::ANALYZE),
    };
    // Taille illisible : l'échéance courte.
    let file_len = file.metadata().map_or(0, |meta| meta.len());
    let timeouts = session_timeouts(config.timeouts, file_len, track.is_some());
    let mut child = supervisor.spawn(&spec, Peer::Subtitles, timeouts).map_err(|_| SubtitleError::Failed)?;
    let mut cues: Vec<SubtitleCue> = Vec::new();
    // La piste en cours de réception : `None` pour la piste demandée.
    let mut current: Option<u32> = None;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(SubtitleError::Failed);
        }
        match child.next_event(POLL) {
            None if !child.is_running() => return Err(SubtitleError::Failed),
            None => {}
            // Poignée de main du fils : seulement alors le principal peut lui envoyer l'ouverture.
            Some(Event::Message(Message::Hello { .. })) => {
                let opened = match track {
                    None => child.open(file, 1, 0),
                    Some((track_id, hint)) => child.open_subtitles(file, 1, track_id, hint),
                };
                if opened.is_err() {
                    return Err(SubtitleError::Failed);
                }
            }
            Some(Event::Message(Message::SubtitleCues { last, cues: batch })) => {
                cues.extend(batch);
                // Pour une piste intégrée, la session continue jusqu'à `SubtitleTracksDone` (la suite est vérifiée par
                // l'automate) ; un fichier externe finit au dernier lot.
                if last {
                    deliver(current, std::mem::take(&mut cues));
                    if track.is_none() {
                        return Ok(());
                    }
                }
            }
            Some(Event::Message(Message::SubtitleNextTrack { track_id })) => current = Some(track_id),
            Some(Event::Message(Message::SubtitleTracksDone)) => return Ok(()),
            Some(Event::Message(_)) => return Err(SubtitleError::Failed),
            Some(Event::Failed(failure)) => return Err(error_of(&failure)),
        }
    }
}

/// Les cues revalidées en textes bruts datés, tels que la piste affichée les lit : les fragments d'une ligne sont joints, les
/// lignes séparées par un saut de ligne. Le style (gras, italique, souligné) n'est pas affiché dans ce lot (T.3).
pub fn timed_text(cues: &[SubtitleCue]) -> Vec<TimedText> {
    cues.iter()
        .map(|cue| TimedText {
            start_ms: cue.start_ms,
            end_ms: cue.end_ms,
            text: cue
                .lines
                .iter()
                .map(|line| line.spans.iter().map(|span| span.text.as_str()).collect::<String>())
                .collect::<Vec<_>>()
                .join(
                    "
",
                ),
        })
        .collect()
}

/// Le fils a dit pourquoi il échoue (un code) ou il s'est arrêté : un seul avis, sans détail.
fn error_of(failure: &Failure) -> SubtitleError {
    match failure {
        Failure::Reported(ErrorCode::OpenFailed) => SubtitleError::Unreadable,
        Failure::Reported(ErrorCode::LimitExceeded | ErrorCode::SubtitleTooLarge) => SubtitleError::TooLarge,
        Failure::Reported(ErrorCode::SubtitleEventLimit) => SubtitleError::TooManyEvents,
        Failure::Reported(ErrorCode::SubtitleTagLimit) => SubtitleError::TooManyTags,
        Failure::Reported(ErrorCode::SubtitleElementLimit) => SubtitleError::TooManyElements,
        Failure::ProbeTimeout => SubtitleError::TooSlow,
        Failure::Reported(ErrorCode::UnsupportedSubtitle) => SubtitleError::Unsupported,
        Failure::Reported(ErrorCode::CorruptMedia) => SubtitleError::Invalid,
        _ => SubtitleError::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_reading_under_way_when_a_kept_track_is_chosen_then_the_reading_goes_on() {
        let jobs = SubtitleJobs::default();
        let reading = jobs.next_reading();
        let token = jobs.token();
        let shown = jobs.for_kept();
        assert!(!token.load(Ordering::Acquire), "la lecture des autres pistes continue");
        assert!(jobs.is_current(shown) && jobs.is_current(reading));
        // Un autre travail (fichier externe) reste annulé par le choix d'une piste gardée.
        jobs.next();
        let external = jobs.token();
        let shown = jobs.for_kept();
        assert!(external.load(Ordering::Acquire) && jobs.is_current(shown));
        // Une nouvelle lecture annule la précédente.
        jobs.next_reading();
        let first = jobs.token();
        jobs.next_reading();
        assert!(first.load(Ordering::Acquire));
    }

    #[test]
    fn given_a_failure_after_the_chosen_track_when_settled_then_only_its_type_is_logged() {
        let mut lines = Vec::new();
        let settled = settle(Err(SubtitleError::TooLarge), true, |line| lines.push(line.to_owned()));
        assert_eq!(settled, Ok(()));
        assert_eq!(lines, ["Utsushi : lecture des autres pistes de sous-titres interrompue (too-large)"]);
        lines.clear();
        let settled = settle(Err(SubtitleError::Failed), false, |line| lines.push(line.to_owned()));
        assert_eq!(settled, Err(SubtitleError::Failed));
        assert_eq!(settle(Ok(()), true, |line| lines.push(line.to_owned())), Ok(()));
        assert!(lines.is_empty(), "{lines:?}");
    }

    /// Une annulation arrivée pendant le traitement d'une piste arrête la file avant la suivante.
    #[test]
    fn given_a_cancellation_between_two_queued_tracks_when_delivered_then_the_next_one_is_dropped() {
        let cancel = AtomicBool::new(false);
        let queue: Vec<(Option<u32>, Vec<SubtitleCue>)> = vec![(None, Vec::new()), (Some(2), Vec::new())];
        let mut seen = Vec::new();
        deliver_queued(queue, &cancel, |id, _| {
            seen.push(id);
            cancel.store(true, Ordering::Release);
        });
        assert_eq!(seen, [None]);
    }

    // GIVEN un gros fichier WHEN une piste intégrée est lue THEN l'échéance suit la taille, sous un maximum.
    #[test]
    fn given_a_large_file_when_an_embedded_track_is_read_then_the_deadline_follows_its_size_up_to_a_cap() {
        let base = Timeouts::default();
        let probe = |len, is_track| session_timeouts(base, len, is_track).probe;
        assert_eq!(probe(1_000, true), base.probe);
        assert_eq!(probe(3_000_000_000, true), Duration::from_secs(160));
        assert_eq!(probe(u64::MAX, true), Duration::from_secs(600), "fichier hostile ou démesuré : borné");
        assert_eq!(probe(u64::MAX, false), base.probe, "un fichier externe (8 Mio au plus) garde l'échéance courte");
    }

    #[test]
    fn given_every_child_failure_when_mapped_then_a_notice_without_detail_comes_out() {
        let cases = [
            (Failure::Reported(ErrorCode::OpenFailed), SubtitleError::Unreadable),
            (Failure::Reported(ErrorCode::LimitExceeded), SubtitleError::TooLarge),
            (Failure::Reported(ErrorCode::CorruptMedia), SubtitleError::Invalid),
            (Failure::Reported(ErrorCode::UnsupportedSubtitle), SubtitleError::Unsupported),
            (Failure::Reported(ErrorCode::SubtitleTooLarge), SubtitleError::TooLarge),
            (Failure::Reported(ErrorCode::Internal), SubtitleError::Failed),
            (Failure::ProbeTimeout, SubtitleError::TooSlow),
            (Failure::Reported(ErrorCode::SubtitleEventLimit), SubtitleError::TooManyEvents),
            (Failure::Reported(ErrorCode::SubtitleTagLimit), SubtitleError::TooManyTags),
            (Failure::Reported(ErrorCode::SubtitleElementLimit), SubtitleError::TooManyElements),
            (Failure::HandshakeTimeout, SubtitleError::Failed),
            (Failure::Lost, SubtitleError::Failed),
            (Failure::Exited(3), SubtitleError::Failed),
            (Failure::Overloaded, SubtitleError::Failed),
            (Failure::Ipc(utsushi_ipc::IpcError::UnsupportedVersion(5)), SubtitleError::Failed),
        ];
        for (failure, expected) in cases {
            assert_eq!(error_of(&failure), expected, "{failure:?}");
        }
    }

    #[test]
    fn given_a_local_file_when_its_final_path_is_read_then_it_is_a_local_verbatim_path() {
        let dir = std::env::temp_dir().join(format!("utsushi-final-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ZZ-TEST.srt");
        std::fs::write(&path, b"x").unwrap();
        let file = File::open(&path).unwrap();
        let resolved = final_path(&file).expect("chemin final");
        assert!(resolved.to_string_lossy().starts_with(r"\\?\"), "{resolved:?}");
        assert!(!crate::folder::is_unc_path(&resolved));
        // Le chemin final d'un partage réseau est `\\?\UNC\...` : reconnu comme réseau.
        assert!(crate::folder::is_unc_path(Path::new(r"\\?\UNC\serveur\partage\ZZ-TEST.srt")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn given_device_namespace_unc_subtitle_when_opened_then_network_error_without_open() {
        for unc in [
            r"\\.\UNC\serveur\partage\ZZ-TEST.srt",
            r"\\.\unc\serveur\partage\ZZ-TEST.srt",
            "//./UNC/serveur/partage/ZZ-TEST.srt",
        ] {
            assert_eq!(open_subtitle_file(Path::new(unc)).unwrap_err(), SubtitleError::Network, "{unc}");
        }
    }

    #[test]
    fn given_globalroot_or_device_prefix_subtitle_when_opened_then_refused_before_open() {
        for disallowed in [
            r"\\?\GLOBALROOT\Device\Mup\serveur\partage\ZZ-TEST.srt",
            r"\\.\GLOBALROOT\Device\Mup\serveur\partage\ZZ-TEST.srt",
            r"\\.\PhysicalDrive0",
            r"\\.\NUL",
        ] {
            assert_eq!(
                open_subtitle_file(Path::new(disallowed)).unwrap_err(),
                SubtitleError::Unreadable,
                "{disallowed}"
            );
        }
        // Un chemin local verbatim `\\?\C:\...` reste accepte.
        let dir = std::env::temp_dir().join(format!("ZZ-TEST-sub-verbatim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ZZ-TEST.srt");
        std::fs::write(&path, b"1\n00:00:01,000 --> 00:00:02,000\nBonjour\n").unwrap();
        let verbatim = PathBuf::from(format!(r"\\?\{}", path.display()));
        assert!(open_subtitle_file(&verbatim).is_ok(), "chemin verbatim local accepte : {verbatim:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Désactiver pendant un chargement : le travail est annulé, et son arrivée tardive est ignorée (jamais de réactivation).
    #[test]
    fn given_a_loading_track_when_disabled_then_the_job_is_cancelled_and_its_late_arrival_is_ignored() {
        let jobs = SubtitleJobs::default();
        let serial = jobs.next();
        let token = jobs.token();
        assert!(jobs.is_current(serial) && !token.load(Ordering::Acquire));
        jobs.cancel_all();
        assert!(token.load(Ordering::Acquire), "le travail en vol est annulé (son fils est tué)");
        assert!(!jobs.is_current(serial), "son résultat tardif est jeté");
        assert!(!jobs.token().load(Ordering::Acquire), "le travail suivant repart d'un drapeau neuf");
    }

    #[test]
    fn given_two_loads_in_a_row_when_the_second_starts_then_only_the_second_stays_current() {
        let jobs = SubtitleJobs::default();
        let (first, first_token) = (jobs.next(), jobs.token());
        let second = jobs.next();
        assert!(first_token.load(Ordering::Acquire));
        assert!(!jobs.is_current(first) && jobs.is_current(second));
    }

    #[test]
    fn given_the_bounds_of_the_ui_when_compared_with_the_contract_then_they_are_equal() {
        assert_eq!(utsushi_ui::subtitles::MAX_CUE_DURATION_MS, utsushi_ipc::limits::MAX_CUE_DURATION_MS);
        assert_eq!(utsushi_ui::subtitles::MAX_SIMULTANEOUS_CUES, utsushi_ipc::limits::MAX_SIMULTANEOUS_CUES);
    }

    #[test]
    fn given_the_error_ids_when_listed_then_they_are_distinct_lowercase_words() {
        let all = [
            SubtitleError::Unreadable,
            SubtitleError::Network,
            SubtitleError::TooLarge,
            SubtitleError::TooSlow,
            SubtitleError::Invalid,
            SubtitleError::Unsupported,
            SubtitleError::Failed,
        ];
        let ids: Vec<&str> = all.iter().map(|e| e.id()).collect();
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len());
        assert!(ids.iter().all(|id| id.chars().all(|c| c.is_ascii_lowercase() || c == '-')));
    }
}
