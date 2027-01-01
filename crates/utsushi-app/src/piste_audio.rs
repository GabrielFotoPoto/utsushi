//! Choix de la piste audio à l'ouverture et bascule automatique (lot R4, `docs/LOT-PISTES-AUDIO.md`).
//!
//! Règle (sans langue préférée, qui reste P.4) : la piste marquée par défaut si elle est lisible, sinon la première
//! piste lisible, sinon pas de son. Le principal évalue la sonde avec la règle partagée d'`utsushi-ipc`
//! (`audio_readability`) et démarre le fils audio sur la piste choisie (`OpenAudio`). Si le fils la refuse à
//! l'ouverture (cas que la sonde ne voit pas : PCE, HE-AAC multicanal, flux abîmé), la suivante est essayée, quatre
//! essais au plus. Un seul avis dit qu'une autre piste que celle par défaut joue ; rien n'est écrit sur disque.
use std::collections::VecDeque;

use utsushi_ipc::{Codec, Readability, TrackInfo, TrackKind, Unreadable, audio_readability};
use utsushi_store::prefs::SubtitleLanguage;
use utsushi_ui::ErrorKind;
use utsushi_ui::menu::{AudioMenuEntry, AudioReason, display_label};

/// Nombre maximal d'essais d'ouverture (la première piste comprise) : borne le coût d'un fichier piégé.
pub const MAX_AUDIO_ATTEMPTS: usize = 4;

/// Une piste à essayer : son rang parmi les pistes de la sonde et son identifiant de conteneur (`None` : le fils
/// ouvre la piste par défaut, faute d'identifiant connu).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioCandidate {
    pub rank: usize,
    pub track_id: Option<u32>,
}

/// Résultat du choix : les pistes à essayer dans l'ordre, et ce qu'il faut dire à l'utilisateur.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioPlan {
    pub candidates: VecDeque<AudioCandidate>,
    /// La piste par défaut du fichier est illisible alors qu'une autre est jouée : un avis est dû.
    pub default_skipped: bool,
    /// Le fichier a des pistes audio mais aucune n'est lisible : pas de son, avis `UnsupportedAudio`.
    pub none_readable: bool,
}

/// Établit l'ordre d'essai des pistes audio de la sonde (non fiable : au plus 64 pistes), sans langue retenue.
pub fn plan_audio(tracks: &[TrackInfo]) -> AudioPlan {
    plan_audio_with_preferences(tracks, None, None)
}

/// Établit l'ordre d'essai des pistes audio de la sonde en plaçant en tête la langue audio retenue si une piste y
/// correspond (`fre`/`fra`, `ger`/`deu` normalisés comme pour les sous-titres).
pub fn plan_audio_with_language(tracks: &[TrackInfo], preferred: Option<SubtitleLanguage>) -> AudioPlan {
    plan_audio_with_preferences(tracks, None, preferred)
}

/// Établit l'ordre d'essai des pistes audio de la sonde selon la priorité :
/// 1. choix propre au fichier (`preferred_track_id`, piste sans langue retenue dans `resume.dat`),
/// 2. langue générale retenue (`preferred_language`),
/// 3. piste par défaut du conteneur, puis reste des pistes.
pub fn plan_audio_with_preferences(
    tracks: &[TrackInfo],
    preferred_track_id: Option<u32>,
    preferred_language: Option<SubtitleLanguage>,
) -> AudioPlan {
    let audio: Vec<(usize, &TrackInfo)> =
        tracks.iter().enumerate().filter(|(_, t)| t.kind == TrackKind::Audio).collect();
    let default_rank = audio.iter().find(|(_, t)| t.default).or(audio.first()).map(|(rank, _)| *rank);
    let track_language = |track: &TrackInfo| {
        track.language.and_then(|code| std::str::from_utf8(&code).ok().and_then(SubtitleLanguage::from_code))
    };
    let matches_track_id = |track: &TrackInfo| {
        preferred_track_id.is_some_and(|wanted| wanted != 0 && track.track_id == wanted)
            && track_language(track).is_none()
    };
    let matches_language =
        |track: &TrackInfo| preferred_language.is_some() && track_language(track) == preferred_language;
    let mut order: Vec<(usize, &TrackInfo)> = Vec::with_capacity(audio.len());
    order.extend(audio.iter().filter(|(_, t)| matches_track_id(t)));
    order.extend(audio.iter().filter(|(_, t)| !matches_track_id(t) && matches_language(t) && t.default));
    order.extend(audio.iter().filter(|(_, t)| !matches_track_id(t) && matches_language(t) && !t.default));
    order.extend(
        audio.iter().filter(|(rank, t)| Some(*rank) == default_rank && !matches_track_id(t) && !matches_language(t)),
    );
    order.extend(
        audio.iter().filter(|(rank, t)| Some(*rank) != default_rank && !matches_track_id(t) && !matches_language(t)),
    );
    let expected_rank = order.first().map(|(rank, _)| *rank);

    let mut candidates = VecDeque::new();
    for (rank, track) in order {
        if candidates.len() >= MAX_AUDIO_ATTEMPTS {
            break;
        }
        if matches!(audio_readability(track.codec, track.channels, track.sample_rate), Readability::Unreadable(_)) {
            continue;
        }
        // Sans identifiant, seule la piste par défaut peut être demandée (le fils ouvre sa propre piste par défaut).
        let track_id = (track.track_id != 0).then_some(track.track_id);
        if track_id.is_none() && Some(rank) != default_rank {
            continue;
        }
        candidates.push_back(AudioCandidate { rank, track_id });
    }
    let default_skipped = candidates.front().is_some_and(|c| Some(c.rank) != expected_rank);
    AudioPlan { none_readable: !audio.is_empty() && candidates.is_empty(), candidates, default_skipped }
}

/// Démarrage d'un fils audio : piste, position, pause et volume du moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioStart {
    pub track_id: Option<u32>,
    pub start_us: i64,
    pub paused: bool,
    pub volume: i32,
}

type Spawner<S> = Box<dyn FnMut(AudioStart) -> Result<S, ErrorKind>>;

/// État de la bascule automatique d'une ouverture : pistes restantes, avis dû, lanceur du fils audio.
pub struct AudioRetry<S> {
    remaining: VecDeque<AudioCandidate>,
    notice_due: bool,
    spawn: Spawner<S>,
    last_rank: Option<usize>,
}

impl<S> AudioRetry<S> {
    pub fn new(remaining: VecDeque<AudioCandidate>, notice_due: bool, spawn: Spawner<S>) -> Self {
        Self { remaining, notice_due, spawn, last_rank: None }
    }

    /// Essaie les pistes restantes dans l'ordre jusqu'à ce qu'un fils démarre ; l'avis devient dû. `None` : plus rien
    /// à essayer.
    pub fn next(&mut self, start_us: i64, paused: bool, volume: i32) -> Option<S> {
        while let Some(candidate) = self.remaining.pop_front() {
            if let Ok(audio) = (self.spawn)(AudioStart { track_id: candidate.track_id, start_us, paused, volume }) {
                self.notice_due = true;
                self.last_rank = Some(candidate.rank);
                return Some(audio);
            }
        }
        None
    }

    /// Relance un fils à la piste et à la position demandées, sans toucher aux pistes de repli.
    pub fn relaunch(&mut self, start: AudioStart) -> Result<S, ErrorKind> {
        (self.spawn)(start)
    }

    /// L'avis « une autre piste est lue » est dû et n'a pas encore été donné.
    pub fn notice_due(&self) -> bool {
        self.notice_due
    }

    /// L'avis a été donné : il ne le sera plus (un seul par ouverture).
    pub fn notice_given(&mut self) {
        self.notice_due = false;
    }

    /// Rang de sonde de la dernière piste lancée par la bascule.
    pub fn last_rank(&self) -> Option<usize> {
        self.last_rank
    }

    pub fn remaining(&self) -> usize {
        self.remaining.len()
    }
}

/// Relances d'un son au décodeur coincé, entre deux périodes de son normal : au-delà le son est abandonné.
pub const MAX_RELAUNCHES: u32 = 3;
/// Son normal après lequel le compte des relances repart de zéro.
const HEALTHY_SOUND_US: i64 = 60_000_000;
/// Un pas d'image plus grand est un saut, pas du temps de lecture.
const MAX_IMAGE_STEP_US: i64 = 500_000;
/// Un fils relancé part au moins aussi loin après le dernier son reçu (ou après le départ précédent, s'il n'a rien
/// donné) : sinon il retombe sur le même paquet.
pub const SKIP_PAST_STUCK_US: i64 = 2_000_000;

/// Un fils relancé qui n'a pas encore donné de son.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pending {
    /// Piste demandée pendant l'attente, à annoncer au premier son.
    pub announce: Option<usize>,
    /// Position demandée à ce fils, oubliée après un saut.
    pub start_us: Option<i64>,
}

/// Ce que le moteur retient des relances du son d'un fichier.
#[derive(Debug, Default)]
pub struct Relaunches {
    /// Le fichier a déjà donné du son.
    pub heard: bool,
    pub pending: Option<Pending>,
    used: u32,
    healthy_us: i64,
    image_us: Option<i64>,
}

impl Relaunches {
    /// `sounding` : le son joue normalement pendant que l'image est à `image_us`.
    pub fn tick(&mut self, sounding: bool, image_us: i64) {
        let step = self.image_us.replace(image_us).map_or(0, |last| image_us.saturating_sub(last));
        if sounding && (0..=MAX_IMAGE_STEP_US).contains(&step) {
            self.healthy_us = self.healthy_us.saturating_add(step);
            if self.healthy_us >= HEALTHY_SOUND_US {
                self.used = 0;
            }
        }
    }

    /// Prend une des relances permises ; faux s'il n'en reste pas.
    pub fn allow(&mut self) -> bool {
        if self.used >= MAX_RELAUNCHES {
            return false;
        }
        (self.used, self.healthy_us) = (self.used + 1, 0);
        true
    }
}

/// Une piste audio du fichier telle que le moteur la connaît pour la bascule (M.1).
#[derive(Clone, PartialEq, Eq)]
pub struct AudioTrackEntry {
    /// Rang parmi toutes les pistes de la sonde (les candidats de R4 le désignent).
    pub rank: usize,
    pub track_id: Option<u32>,
    /// Intitulé affichable : langue et titre assainis, texte brut, tronqué.
    pub label: String,
    /// Langue normalisée de la piste (`fre` vaut `fra`) ; `None` si le conteneur ne la dit pas.
    pub language: Option<SubtitleLanguage>,
    /// Lisible selon la règle partagée ; passe à faux si le fils la refuse à l'exécution.
    pub readable: bool,
    /// Pourquoi elle n'est pas lisible (menu M.2).
    pub reason: Option<AudioReason>,
    /// Nombre de canaux annoncé par la sonde (ex. 1, 2, 6, 8 ; 0 si inconnu).
    pub channels: u8,
    /// Nom du codec, pour la raison affichée.
    pub codec: &'static str,
}

impl std::fmt::Debug for AudioTrackEntry {
    /// Sans l'intitulé, venu du fichier (C29).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioTrackEntry")
            .field("rank", &self.rank)
            .field("track_id", &self.track_id)
            .field("label_bytes", &self.label.len())
            .field("readable", &self.readable)
            .field("reason", &self.reason)
            .finish()
    }
}

impl AudioTrackEntry {
    /// On ne peut choisir qu'une piste lisible et désignable (identifiant de conteneur connu).
    pub fn selectable(&self) -> bool {
        self.readable && self.track_id.is_some()
    }
}

/// Où va « piste suivante ».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextTrack {
    /// Aucune autre piste lisible : rien ne change.
    Single,
    /// La piste d'index `index` (dans la liste des pistes audio).
    To(usize),
}

/// Les pistes audio d'un fichier et celle qui joue.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AudioTracks {
    entries: Vec<AudioTrackEntry>,
    active: Option<usize>,
}

impl AudioTracks {
    pub fn from_probe(tracks: &[TrackInfo]) -> Self {
        let entries = tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| t.kind == TrackKind::Audio)
            .map(|(rank, t)| AudioTrackEntry {
                rank,
                track_id: (t.track_id != 0).then_some(t.track_id),
                label: audio_label(t),
                language: t
                    .language
                    .and_then(|code| std::str::from_utf8(&code).ok().and_then(SubtitleLanguage::from_code)),
                readable: !matches!(audio_readability(t.codec, t.channels, t.sample_rate), Readability::Unreadable(_)),
                reason: match audio_readability(t.codec, t.channels, t.sample_rate) {
                    Readability::Unreadable(Unreadable::Codec) => Some(AudioReason::Codec),
                    Readability::Unreadable(Unreadable::ChannelLayout) => Some(AudioReason::Layout),
                    Readability::Unreadable(Unreadable::SampleRate) => Some(AudioReason::Rate),
                    _ => None,
                },
                channels: t.channels,
                codec: codec_name(t.codec),
            })
            .collect();
        Self { entries, active: None }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> &[AudioTrackEntry] {
        &self.entries
    }

    pub fn active(&self) -> Option<usize> {
        self.active
    }

    /// Identifiant de conteneur de la piste active, si une piste est active et désignable.
    pub fn active_track_id(&self) -> Option<u32> {
        self.active.and_then(|i| self.entries.get(i)).and_then(|e| e.track_id)
    }

    /// Vrai si la piste active est multicanal (> 2 canaux, ex. 5.1 ou 7.1) : Voix claires y a un effet.
    pub fn active_is_multichannel(&self) -> bool {
        self.active.and_then(|i| self.entries.get(i)).is_some_and(|e| e.channels > 2)
    }

    /// La piste de rang de sonde `rank` joue.
    pub fn set_active_rank(&mut self, rank: usize) {
        self.active = self.entries.iter().position(|e| e.rank == rank);
    }

    /// La piste d'index `index` joue.
    pub fn set_active(&mut self, index: usize) {
        self.active = (index < self.entries.len()).then_some(index);
    }

    /// Aucune piste interne ne joue (ex. piste audio externe active).
    #[cfg(not(target_os = "macos"))]
    pub fn clear_active(&mut self) {
        self.active = None;
    }

    /// Première piste interne sélectionnable, si elle existe.
    #[cfg(not(target_os = "macos"))]
    pub fn first_selectable(&self) -> Option<usize> {
        self.entries.iter().position(AudioTrackEntry::selectable)
    }

    /// Le fils a refusé cette piste à l'exécution : elle ne sera plus proposée pour la suite du fichier (4.4).
    pub fn mark_unreadable(&mut self, index: usize) {
        if let Some(entry) = self.entries.get_mut(index) {
            entry.readable = false;
            entry.reason = Some(AudioReason::Refused);
        }
    }

    /// Les pistes telles que le menu les montre (M.2) : l'active cochée, les illisibles avec leur raison.
    pub fn menu_entries(&self) -> Vec<AudioMenuEntry> {
        self.entries
            .iter()
            .enumerate()
            .map(|(index, entry)| AudioMenuEntry {
                track_id: entry.track_id,
                label: entry.label.clone(),
                active: self.active == Some(index),
                reason: entry.reason,
                codec: entry.codec.to_owned(),
            })
            .collect()
    }

    /// La piste lisible suivante en cycle ; `Single` s'il n'y en a pas d'autre que celle qui joue.
    pub fn next(&self) -> NextTrack {
        let n = self.entries.len();
        let start = self.active.map_or(0, |a| a + 1);
        (0..n)
            .map(|offset| (start + offset) % n.max(1))
            .find(|&i| Some(i) != self.active && self.entries[i].selectable())
            .map_or(NextTrack::Single, NextTrack::To)
    }
}

/// Nom d'affichage du codec dans la raison d'une piste illisible (vide si inconnu).
fn codec_name(codec: Codec) -> &'static str {
    match codec {
        Codec::Aac => "AAC",
        Codec::Flac => "FLAC",
        Codec::Vorbis => "Vorbis",
        Codec::Opus => "Opus",
        Codec::Mp3 => "MP3",
        Codec::Pcm => "PCM",
        Codec::Alac => "ALAC",
        Codec::Ac3 => "AC-3",
        Codec::Eac3 => "E-AC-3",
        _ => "",
    }
}

/// Intitulé affichable : « langue - titre » (ou l'un des deux), sans caractère de contrôle ni de sens d'écriture,
/// tronqué avec « ... ». Le titre est déjà assaini par le producteur (C47) : ceci est une seconde barrière.
fn audio_label(track: &TrackInfo) -> String {
    let language = track.language.map(|code| String::from_utf8_lossy(&code).into_owned());
    let title = track.title.as_str().to_owned();
    let raw = match (language, title.is_empty()) {
        (Some(language), false) => format!("{language} - {title}"),
        (Some(language), true) => language,
        (None, false) => title,
        (None, true) => String::from("-"),
    };
    display_label(&raw)
}

/// Genre d'avis à donner quand le son démarre sur une autre piste que celle par défaut.
pub const SKIPPED_NOTICE: ErrorKind = ErrorKind::AudioTrackSkipped;

/// Vrai si un composant du chemin designe un peripherique DOS reserve Windows (`CON`, `PRN`, `AUX`, `NUL`,
/// `COM1`..`COM9`, `LPT1`..`LPT9`, avec ou sans extension ou flux ADS `NUL:flux`).
#[cfg(windows)]
fn has_reserved_windows_device_name(path: &std::path::Path) -> bool {
    path.components().any(|component| {
        let std::path::Component::Normal(part) = component else { return false };
        let text = part.to_string_lossy();
        let stem = text.split(['.', ':']).next().unwrap_or("").trim_end_matches(' ');
        is_reserved_dos_device_stem(stem)
    })
}

#[cfg(windows)]
fn is_reserved_dos_device_stem(stem: &str) -> bool {
    let bytes = stem.as_bytes();
    match bytes.len() {
        3 => {
            bytes.eq_ignore_ascii_case(b"CON")
                || bytes.eq_ignore_ascii_case(b"PRN")
                || bytes.eq_ignore_ascii_case(b"AUX")
                || bytes.eq_ignore_ascii_case(b"NUL")
        }
        4 => {
            (bytes[..3].eq_ignore_ascii_case(b"COM") || bytes[..3].eq_ignore_ascii_case(b"LPT"))
                && matches!(bytes[3], b'1'..=b'9')
        }
        _ => false,
    }
}

/// Vrai si la racine de lecteur de `path` (ou le lecteur du dossier courant si `path` est relatif) est un lecteur
/// reseau monte (`DRIVE_REMOTE = 4`), controle par `GetDriveTypeW` avant tout `File::open`.
#[cfg(windows)]
#[allow(unsafe_code)]
fn is_remote_drive(path: &std::path::Path) -> bool {
    use std::path::{Component, Prefix};
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::core::PCWSTR;

    // Constante Win32 `DRIVE_REMOTE` (evite d'ajouter la feature `Win32_System_WindowsProgramming`).
    const DRIVE_REMOTE: u32 = 4;

    match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
                // SAFETY : `root` est une chaine UTF-16 terminee par NUL valide pour la duree de l'appel.
                unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) == DRIVE_REMOTE }
            }
            _ => false,
        },
        _ => {
            // Chemin relatif ou racine sans lettre : `NULL` interroge le lecteur du repertoire courant.
            // SAFETY : `PCWSTR::null()` est explicitement documente par `GetDriveTypeW`.
            unsafe { GetDriveTypeW(PCWSTR::null()) == DRIVE_REMOTE }
        }
    }
}

/// Controles prealables a `File::open` pour un fichier audio externe : chemin valide, liste d'autorises partagee
/// (`check_local_path_allowed` : refuse UNC et tout prefixe special `\\?\GLOBALROOT\...`, `\\.\...`), lecteur reseau
/// monte (`GetDriveTypeW`) et noms DOS reserves (y compris flux ADS `NUL:flux`).
#[cfg(windows)]
fn validate_external_audio_path_before_open(path: &std::path::Path) -> Result<(), ErrorKind> {
    if utsushi_ui::cmdline::checked_path(path.as_os_str().to_os_string()).is_err() {
        return Err(ErrorKind::ExternalAudioUnreadable);
    }
    if let Err(err) = crate::folder::check_local_path_allowed(path) {
        return Err(match err {
            crate::folder::LocalPathError::Network => ErrorKind::ExternalAudioNetwork,
            crate::folder::LocalPathError::DisallowedPrefix => ErrorKind::ExternalAudioUnreadable,
        });
    }
    if is_remote_drive(path) {
        return Err(ErrorKind::ExternalAudioNetwork);
    }
    if has_reserved_windows_device_name(path) {
        return Err(ErrorKind::ExternalAudioUnreadable);
    }
    Ok(())
}

/// Ouvre un fichier audio externe en lecture seule après contrôle de sécurité (lot Son 0.5, CB2, CB3).
///
/// Contrôles AVANT `File::open` : `checked_path`, liste d'autorisés partagée (`check_local_path_allowed`),
/// `GetDriveTypeW` (lecteur réseau monté `Z:\` refusé avant ouverture) et noms DOS réservés (`CON`, `PRN`, `AUX`,
/// `NUL`, `COM1`..`COM9`, `LPT1`..`LPT9`, y compris flux ADS `NUL:flux`).
/// Contrôle APRÈS `File::open` : `final_path` (`GetFinalPathNameByHandleW`) via `check_local_path_allowed` pour
/// refuser un lien symbolique ou une jonction locale pointant vers un partage réseau (limite : ce cas nécessite
/// l'ouverture préalable de la poignée).
/// Ne renvoie jamais le chemin, uniquement la poignée RO et le nom de fichier assaini (`display_label`).
#[cfg(windows)]
pub fn open_external_audio_file(path: &std::path::Path) -> Result<(std::fs::File, String), ErrorKind> {
    validate_external_audio_path_before_open(path)?;
    let file = std::fs::File::open(path).map_err(|_| ErrorKind::ExternalAudioUnreadable)?;
    match crate::subtitles::final_path(&file) {
        Some(final_path) => {
            if let Err(err) = crate::folder::check_local_path_allowed(&final_path) {
                return Err(match err {
                    crate::folder::LocalPathError::Network => ErrorKind::ExternalAudioNetwork,
                    crate::folder::LocalPathError::DisallowedPrefix => ErrorKind::ExternalAudioUnreadable,
                });
            }
        }
        None => return Err(ErrorKind::ExternalAudioUnreadable),
    }
    let meta = file.metadata().map_err(|_| ErrorKind::ExternalAudioUnreadable)?;
    if !meta.is_file() {
        return Err(ErrorKind::ExternalAudioUnreadable);
    }
    let raw_name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let clean = display_label(&raw_name);
    let label = if clean.is_empty() { String::from("-") } else { clean };
    Ok((file, label))
}

#[cfg(test)]
mod tests {
    use utsushi_ipc::{Codec, Title};
    use utsushi_ui::menu::is_invisible_char;

    use super::*;

    fn audio(codec: Codec, channels: u8, default: bool, track_id: u32) -> TrackInfo {
        TrackInfo {
            kind: TrackKind::Audio,
            language: None,
            title: Title::default(),
            codec,
            channels,
            sample_rate: 48_000,
            default,
            track_id,
            forced: false,
            hearing_impaired: false,
        }
    }

    fn ranks(plan: &AudioPlan) -> Vec<usize> {
        plan.candidates.iter().map(|c| c.rank).collect()
    }

    /// 3.1 GIVEN une piste par défaut illisible (Opus) puis une AAC stéréo WHEN on planifie THEN la 2 joue, avis dû.
    #[test]
    fn given_an_unreadable_default_track_when_planning_then_the_first_readable_one_plays_and_a_notice_is_due() {
        let plan = plan_audio(&[audio(Codec::Opus, 2, true, 1), audio(Codec::Aac, 2, false, 2)]);
        assert_eq!(ranks(&plan), [1]);
        assert!(plan.default_skipped && !plan.none_readable);
    }

    /// 3.2 GIVEN une piste par défaut lisible WHEN on planifie THEN elle est première, pas d'avis ; les autres suivent.
    #[test]
    fn given_a_readable_default_track_when_planning_then_it_comes_first_without_notice() {
        let plan = plan_audio(&[
            audio(Codec::Flac, 2, false, 1),
            audio(Codec::Aac, 2, true, 2),
            audio(Codec::Mp3, 2, false, 3),
        ]);
        assert_eq!(ranks(&plan), [1, 0, 2]);
        assert!(!plan.default_skipped);
        assert_eq!(plan.candidates[0].track_id, Some(2));
    }

    /// 3.3 GIVEN aucune piste lisible WHEN on planifie THEN rien à jouer, `none_readable`.
    #[test]
    fn given_no_readable_track_when_planning_then_nothing_to_play() {
        let plan = plan_audio(&[audio(Codec::Opus, 2, true, 1), audio(Codec::Alac, 2, false, 2)]);
        assert!(plan.candidates.is_empty() && plan.none_readable);
        let none = plan_audio(&[]);
        assert!(none.candidates.is_empty() && !none.none_readable && !none.default_skipped);
    }

    /// GIVEN aucune piste marquée par défaut WHEN on planifie THEN la première piste audio tient lieu de défaut.
    #[test]
    fn given_no_default_flag_when_planning_then_the_first_audio_track_is_the_default() {
        let plan = plan_audio(&[audio(Codec::Opus, 2, false, 1), audio(Codec::Flac, 2, false, 2)]);
        assert_eq!(ranks(&plan), [1]);
        assert!(plan.default_skipped);
    }

    /// Un identifiant inconnu (0) n'est utilisable que pour la piste par défaut ; ailleurs la piste est écartée.
    #[test]
    fn given_unknown_track_ids_when_planning_then_only_the_default_may_go_without_an_id() {
        let plan = plan_audio(&[
            audio(Codec::Flac, 2, true, 0),
            audio(Codec::Mp3, 2, false, 0),
            audio(Codec::Mp3, 2, false, 5),
        ]);
        assert_eq!(plan.candidates.iter().map(|c| c.track_id).collect::<Vec<_>>(), [None, Some(5)]);
    }

    /// Canaux ou fréquence inconnus : on n'écarte pas à tort (la règle rend « inconnu »).
    #[test]
    fn given_unknown_channels_when_planning_then_the_track_is_still_tried() {
        let plan = plan_audio(&[audio(Codec::Flac, 0, true, 1)]);
        assert_eq!(ranks(&plan), [0]);
    }

    /// 3.5 Hostile : 64 pistes, toutes illisibles sauf des lisibles tardives, ou toutes lisibles : au plus 4 essais.
    #[test]
    fn given_64_tracks_when_planning_then_at_most_four_attempts() {
        let all_readable: Vec<TrackInfo> = (1..=64).map(|i| audio(Codec::Flac, 2, i == 1, i)).collect();
        assert_eq!(plan_audio(&all_readable).candidates.len(), MAX_AUDIO_ATTEMPTS);
        let all_unreadable: Vec<TrackInfo> = (1..=64).map(|i| audio(Codec::Opus, 2, i == 1, i)).collect();
        assert!(plan_audio(&all_unreadable).none_readable);
        // La seule piste lisible arrive après 63 illisibles : elle est trouvée (les illisibles ne comptent pas).
        let mut late: Vec<TrackInfo> = (1..=63).map(|i| audio(Codec::Opus, 2, i == 1, i)).collect();
        late.push(audio(Codec::Flac, 2, false, 64));
        assert_eq!(ranks(&plan_audio(&late)), [63]);
    }

    /// Les pistes vidéo ou de sous-titres ne sont jamais candidates.
    #[test]
    fn given_non_audio_tracks_when_planning_then_they_are_ignored() {
        let mut video = audio(Codec::Flac, 2, true, 1);
        video.kind = TrackKind::Video;
        let plan = plan_audio(&[video, audio(Codec::Mp3, 2, false, 2)]);
        assert_eq!(ranks(&plan), [1]);
        assert!(!plan.default_skipped, "la piste par défaut est la première piste AUDIO");
    }

    fn tracks3() -> Vec<TrackInfo> {
        vec![audio(Codec::Flac, 2, true, 2), audio(Codec::Opus, 2, false, 3), audio(Codec::Mp3, 2, false, 4)]
    }

    /// 4.1/4.2 GIVEN trois pistes dont la 2 est illisible WHEN piste suivante THEN 1 -> 3 -> 1, la 2 est sautée.
    #[test]
    fn given_an_unreadable_middle_track_when_cycling_then_it_is_skipped() {
        let mut tracks = AudioTracks::from_probe(&tracks3());
        tracks.set_active(0);
        assert_eq!(tracks.next(), NextTrack::To(2));
        tracks.set_active(2);
        assert_eq!(tracks.next(), NextTrack::To(0));
    }

    /// 4.3 GIVEN une seule piste lisible WHEN piste suivante THEN rien ne change.
    #[test]
    fn given_a_single_readable_track_when_cycling_then_single() {
        let mut tracks = AudioTracks::from_probe(&[audio(Codec::Flac, 2, true, 2), audio(Codec::Opus, 2, false, 3)]);
        tracks.set_active(0);
        assert_eq!(tracks.next(), NextTrack::Single);
        let mut alone = AudioTracks::from_probe(&[audio(Codec::Flac, 2, true, 2)]);
        alone.set_active(0);
        assert_eq!(alone.next(), NextTrack::Single);
        assert_eq!(AudioTracks::from_probe(&[]).next(), NextTrack::Single);
    }

    /// 4.4 GIVEN une piste refusée à l'exécution WHEN on la marque THEN elle n'est plus proposée.
    #[test]
    fn given_a_track_refused_at_runtime_when_marked_then_it_is_no_longer_offered() {
        let mut tracks = AudioTracks::from_probe(&tracks3());
        tracks.set_active(0);
        tracks.mark_unreadable(2);
        assert_eq!(tracks.next(), NextTrack::Single);
        tracks.mark_unreadable(99);
    }

    /// Une piste sans identifiant de conteneur n'est pas désignable : elle n'est jamais proposée.
    #[test]
    fn given_a_track_without_container_id_when_cycling_then_it_is_not_selectable() {
        let mut tracks = AudioTracks::from_probe(&[audio(Codec::Flac, 2, true, 2), audio(Codec::Mp3, 2, false, 0)]);
        tracks.set_active(0);
        assert_eq!(tracks.next(), NextTrack::Single);
    }

    /// 4.5 Hostile : titre avec U+202E et contrôles : texte brut sans caractère de contrôle ni de sens d'écriture,
    /// tronqué à 40 caractères avec « ... ».
    #[test]
    fn given_a_hostile_title_when_labelled_then_it_is_clean_and_truncated() {
        let mut track = audio(Codec::Flac, 2, true, 2);
        track.language = Some(*b"fra");
        let hostile = format!("\u{202E}{}\u{7}\u{200F}{}", "a".repeat(30), "b".repeat(30));
        track.title = Title::sanitized(&hostile);
        let label = AudioTracks::from_probe(&[track]).entries()[0].label.clone();
        assert!(label.chars().count() <= 40, "{label}");
        assert!(label.ends_with("..."), "{label}");
        assert!(!label.chars().any(|c| c.is_control() || is_invisible_char(c)), "{label:?}");
        assert!(label.starts_with("fra - "), "{label}");
        // Sans langue ni titre : un tiret.
        let mut bare = audio(Codec::Flac, 2, true, 2);
        bare.language = None;
        assert_eq!(AudioTracks::from_probe(&[bare]).entries()[0].label, "-");
    }

    /// Revue #236 : tous les caractères invisibles ou de sens d'écriture sont retirés de l'intitulé, et le `Debug` des
    /// pistes ne montre pas l'intitulé (C29).
    #[test]
    fn given_invisible_characters_when_labelled_then_they_are_removed_and_debug_hides_the_label() {
        let mut track = audio(Codec::Flac, 2, true, 2);
        track.language = None;
        let noisy = "a\u{061C}b\u{200B}c\u{200D}d\u{2028}e\u{2029}f\u{2060}g\u{2064}h\u{FEFF}i".to_owned();
        track.title = Title::sanitized(&noisy);
        let tracks = AudioTracks::from_probe(&[track]);
        let entry = &tracks.entries()[0];
        assert!(!entry.label.chars().any(is_invisible_char), "{:?}", entry.label);
        assert!(entry.label.starts_with('a') && entry.label.ends_with('i'));
        // Même un intitulé qui contiendrait ces caractères (hors `Title`) est nettoyé par la seconde barrière.
        let mut raw = audio(Codec::Flac, 2, true, 2);
        raw.language = None;
        raw.title = Title::sanitized("secret-DEMO");
        let debug = format!("{:?}", AudioTracks::from_probe(&[raw]).entries()[0]);
        assert!(!debug.contains("secret"), "{debug}");
    }

    /// M.2 GIVEN trois pistes dont une Opus WHEN le menu les liste THEN l'active est cochée, l'Opus porte sa raison et
    /// son codec, et une piste refusée à l'exécution passe en « refusée ».
    #[test]
    fn given_tracks_when_listed_for_the_menu_then_active_reason_and_codec_are_reported() {
        let mut tracks = AudioTracks::from_probe(&tracks3());
        tracks.set_active(0);
        let entries = tracks.menu_entries();
        assert_eq!(entries.iter().map(|e| e.active).collect::<Vec<_>>(), [true, false, false]);
        assert_eq!((entries[1].reason, entries[1].codec.as_str()), (Some(AudioReason::Codec), "Opus"));
        assert_eq!(entries[0].reason, None);
        tracks.mark_unreadable(2);
        assert_eq!(tracks.menu_entries()[2].reason, Some(AudioReason::Refused));
        assert_eq!(entries[2].track_id, Some(4));
    }

    /// Les pistes vidéo ne comptent pas, le rang de sonde est conservé.
    #[test]
    fn given_mixed_tracks_when_listed_then_only_audio_with_probe_ranks() {
        let mut video = audio(Codec::H264, 0, false, 1);
        video.kind = TrackKind::Video;
        let mut tracks =
            AudioTracks::from_probe(&[video, audio(Codec::Flac, 2, true, 2), audio(Codec::Mp3, 2, false, 3)]);
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks.entries().iter().map(|e| e.rank).collect::<Vec<_>>(), [1, 2]);
        tracks.set_active_rank(2);
        assert_eq!(tracks.active(), Some(1));
    }

    fn retry(candidates: &[(usize, u32)], fail_ids: &'static [u32]) -> AudioRetry<u32> {
        let remaining = candidates.iter().map(|&(rank, id)| AudioCandidate { rank, track_id: Some(id) }).collect();
        AudioRetry::new(
            remaining,
            false,
            Box::new(move |start: AudioStart| match start.track_id {
                Some(id) if fail_ids.contains(&id) => Err(ErrorKind::AudioStopped),
                Some(id) => Ok(id),
                None => Ok(0),
            }),
        )
    }

    /// 3.4 GIVEN une première piste refusée à l'ouverture WHEN on bascule THEN la suivante démarre, l'avis devient dû.
    #[test]
    fn given_a_refused_track_when_falling_back_then_the_next_one_starts_and_the_notice_is_due() {
        let mut r = retry(&[(1, 12), (2, 13)], &[]);
        assert!(!r.notice_due());
        assert_eq!(r.next(500_000, false, 80), Some(12));
        assert!(r.notice_due());
        r.notice_given();
        assert!(!r.notice_due(), "un seul avis");
        assert_eq!(r.remaining(), 1);
    }

    /// 3.5 GIVEN des pistes que le lanceur refuse toutes WHEN on bascule THEN on s'arrête sans boucle, sans avis dû.
    #[test]
    fn given_every_spawn_failing_when_falling_back_then_it_gives_up_without_looping() {
        let mut r = retry(&[(1, 1), (2, 2), (3, 3)], &[1, 2, 3]);
        assert_eq!(r.next(0, false, 100), None);
        assert_eq!(r.remaining(), 0);
        assert!(!r.notice_due());
        assert_eq!(r.next(0, false, 100), None, "rien à réessayer");
    }

    /// Le lanceur reçoit la position, la pause et le volume du moment.
    #[test]
    fn given_a_fallback_when_spawning_then_position_pause_and_volume_are_passed() {
        use std::cell::RefCell;
        use std::rc::Rc;
        let seen: Rc<RefCell<Vec<AudioStart>>> = Rc::default();
        let log = Rc::clone(&seen);
        let mut r = AudioRetry::new(
            VecDeque::from([AudioCandidate { rank: 1, track_id: Some(9) }]),
            false,
            Box::new(move |start| {
                log.borrow_mut().push(start);
                Ok(())
            }),
        );
        assert!(r.next(1_250_000, true, 35).is_some());
        assert_eq!(*seen.borrow(), [AudioStart { track_id: Some(9), start_us: 1_250_000, paused: true, volume: 35 }]);
    }

    fn audio_lang(codec: Codec, default: bool, track_id: u32, language: Option<&[u8; 3]>) -> TrackInfo {
        TrackInfo { language: language.copied(), ..audio(codec, 2, default, track_id) }
    }

    /// GIVEN une langue audio retenue `eng` et un fichier FR (defaut) + EN WHEN on planifie
    /// THEN la piste EN est choisie en premier, directement au demarrage, sans avis.
    #[test]
    fn given_a_remembered_audio_language_when_matching_track_exists_then_it_is_chosen_first_without_notice() {
        let tracks = [audio_lang(Codec::Aac, true, 2, Some(b"fra")), audio_lang(Codec::Aac, false, 3, Some(b"eng"))];
        let plan = plan_audio_with_language(&tracks, Some(utsushi_store::prefs::SubtitleLanguage::ENGLISH));
        assert_eq!(ranks(&plan), [1, 0]);
        assert_eq!(plan.candidates[0].track_id, Some(3));
        assert!(!plan.default_skipped && !plan.none_readable);
    }

    /// GIVEN une langue audio retenue `eng` et un fichier sans piste EN (FR par defaut)
    /// WHEN on planifie THEN la regle actuelle s'applique sans avis.
    #[test]
    fn given_a_remembered_audio_language_absent_from_file_when_planning_then_default_track_plays_without_notice() {
        let tracks = [audio_lang(Codec::Flac, false, 2, Some(b"jpn")), audio_lang(Codec::Aac, true, 3, Some(b"fra"))];
        let plan = plan_audio_with_language(&tracks, Some(utsushi_store::prefs::SubtitleLanguage::ENGLISH));
        assert_eq!(ranks(&plan), [1, 0]);
        assert!(!plan.default_skipped);
    }

    /// GIVEN fre/fra et ger/deu THEN equivalents comme pour les sous-titres.
    #[test]
    fn given_bibliographic_track_language_when_planning_then_it_matches_normalized_preference() {
        let tracks = [
            audio_lang(Codec::Aac, true, 2, Some(b"eng")),
            audio_lang(Codec::Aac, false, 3, Some(b"fre")),
            audio_lang(Codec::Aac, false, 4, Some(b"ger")),
        ];
        let plan_fr = plan_audio_with_language(&tracks, Some(utsushi_store::prefs::SubtitleLanguage::FRENCH));
        assert_eq!(ranks(&plan_fr), [1, 0, 2]);
        assert!(!plan_fr.default_skipped);
        let plan_de = plan_audio_with_language(&tracks, Some(utsushi_store::prefs::SubtitleLanguage::GERMAN));
        assert_eq!(ranks(&plan_de), [2, 0, 1]);
        assert!(!plan_de.default_skipped);
    }

    /// GIVEN une piste dans la langue retenue mais illisible (Opus) et FR par defaut lisible
    /// WHEN on planifie THEN FR est choisie et un avis est du.
    #[test]
    fn given_an_unreadable_preferred_language_track_when_planning_then_fallback_with_notice() {
        let tracks = [audio_lang(Codec::Aac, true, 2, Some(b"fra")), audio_lang(Codec::Opus, false, 3, Some(b"eng"))];
        let plan = plan_audio_with_language(&tracks, Some(utsushi_store::prefs::SubtitleLanguage::ENGLISH));
        assert_eq!(ranks(&plan), [0]);
        assert!(plan.default_skipped);
    }

    /// Critere 6 : priorite a la reouverture = choix propre au fichier, puis langue generale retenue, puis defaut.
    #[test]
    fn given_file_track_and_general_language_when_planning_then_file_track_wins_over_language_and_default() {
        let tracks = [
            audio_lang(Codec::Aac, true, 2, Some(b"fra")),
            audio_lang(Codec::Aac, false, 3, Some(b"eng")),
            audio_lang(Codec::Aac, false, 4, None),
        ];
        // Choix propre au fichier (track_id 4 sans langue) l'emporte sur la langue generale `eng` et sur `fra` defaut.
        let plan = plan_audio_with_preferences(&tracks, Some(4), Some(utsushi_store::prefs::SubtitleLanguage::ENGLISH));
        assert_eq!(ranks(&plan), [2, 1, 0]);
        assert_eq!(plan.candidates[0].track_id, Some(4));
        assert!(!plan.default_skipped);

        // Sans choix propre au fichier, la langue generale `eng` l'emporte sur `fra` defaut.
        let plan_lang =
            plan_audio_with_preferences(&tracks, None, Some(utsushi_store::prefs::SubtitleLanguage::ENGLISH));
        assert_eq!(ranks(&plan_lang), [1, 0, 2]);
        assert!(!plan_lang.default_skipped);
    }

    /// Critere 5 : GIVEN un fichier modifie ou la piste retenue n'existe plus THEN piste par defaut, sans erreur ni avis.
    #[test]
    fn given_missing_saved_track_id_when_planning_then_falls_back_to_default_without_notice() {
        let tracks = [audio_lang(Codec::Aac, true, 2, None), audio_lang(Codec::Aac, false, 3, None)];
        let plan = plan_audio_with_preferences(&tracks, Some(99), None);
        assert_eq!(ranks(&plan), [0, 1]);
        assert!(!plan.default_skipped && !plan.none_readable);
    }

    /// Point 3 : GIVEN un fichier remplace au meme chemin ou le track_id retenu porte maintenant une langue
    /// WHEN on planifie avec une langue retenue THEN le numero de piste est ignore et la langue retenue decide.
    #[test]
    fn given_replaced_file_where_saved_track_id_now_has_language_when_planning_then_preferred_language_wins() {
        let tracks = [
            audio_lang(Codec::Aac, true, 2, Some(b"fra")),
            audio_lang(Codec::Aac, false, 3, Some(b"jpn")),
            audio_lang(Codec::Aac, false, 4, Some(b"eng")),
        ];
        // track_id = 3 avait ete retenu sur un ancien fichier sans langue, mais porte maintenant `jpn`.
        let plan = plan_audio_with_preferences(&tracks, Some(3), Some(utsushi_store::prefs::SubtitleLanguage::ENGLISH));
        assert_eq!(ranks(&plan), [2, 0, 1]);
        assert_eq!(plan.candidates[0].track_id, Some(4));
        assert!(!plan.default_skipped);

        // Si le track_id retenu reste sans langue (`None` ou `und`), il est toujours accepte.
        let untagged = [audio_lang(Codec::Aac, true, 2, Some(b"eng")), audio_lang(Codec::Aac, false, 3, Some(b"und"))];
        let plan_und =
            plan_audio_with_preferences(&untagged, Some(3), Some(utsushi_store::prefs::SubtitleLanguage::ENGLISH));
        assert_eq!(ranks(&plan_und), [1, 0]);
        assert_eq!(plan_und.candidates[0].track_id, Some(3));
    }

    /// Point 4 : GIVEN plusieurs pistes dans la langue retenue WHEN on planifie
    /// THEN la piste marquee par defaut l'emporte, sinon la premiere.
    #[test]
    fn given_multiple_tracks_in_preferred_language_when_planning_then_default_track_wins_otherwise_first() {
        let with_default = [
            audio_lang(Codec::Aac, false, 2, Some(b"fra")),
            audio_lang(Codec::Aac, false, 3, Some(b"eng")),
            audio_lang(Codec::Aac, true, 4, Some(b"fra")),
        ];
        let plan = plan_audio_with_language(&with_default, Some(utsushi_store::prefs::SubtitleLanguage::FRENCH));
        assert_eq!(ranks(&plan), [2, 0, 1]);
        assert_eq!(plan.candidates[0].track_id, Some(4));
        assert!(!plan.default_skipped);

        let without_default = [
            audio_lang(Codec::Aac, false, 2, Some(b"fra")),
            audio_lang(Codec::Aac, true, 3, Some(b"eng")),
            audio_lang(Codec::Aac, false, 4, Some(b"fra")),
        ];
        let plan_first =
            plan_audio_with_language(&without_default, Some(utsushi_store::prefs::SubtitleLanguage::FRENCH));
        assert_eq!(ranks(&plan_first), [0, 2, 1]);
        assert_eq!(plan_first.candidates[0].track_id, Some(2));
        assert!(!plan_first.default_skipped);
    }

    #[cfg(windows)]
    #[test]
    fn given_network_or_invalid_external_audio_paths_when_opened_then_refused_without_path_leak() {
        use std::path::Path;
        for unc in [
            r"\\serveur\partage\ZZ-TEST-son.flac",
            r"\\?\UNC\serveur\partage\ZZ-TEST-son.flac",
            "//serveur/partage/ZZ-TEST-son.flac",
        ] {
            let err = open_external_audio_file(Path::new(unc)).unwrap_err();
            assert_eq!(err, ErrorKind::ExternalAudioNetwork, "{unc}");
            let (title, detail) = err.texts();
            assert!(!title.contains("serveur") && !detail.contains("serveur"));
        }
        assert_eq!(open_external_audio_file(Path::new("")).unwrap_err(), ErrorKind::ExternalAudioUnreadable);
        assert_eq!(
            open_external_audio_file(&std::env::temp_dir()).unwrap_err(),
            ErrorKind::ExternalAudioUnreadable,
            "un dossier est refuse"
        );
    }

    #[cfg(windows)]
    #[test]
    fn given_a_local_external_audio_file_when_opened_then_handle_is_read_only_and_label_is_sanitized() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("ZZ-TEST-ext-audio-open-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file_path = dir.join("ZZ-TEST-\u{202E}secret-vf.flac");
        std::fs::write(&file_path, b"fLaC").unwrap();

        let (mut file, label) = open_external_audio_file(&file_path).expect("fichier local valide");
        assert!(file.write_all(b"x").is_err(), "la poignee doit etre en lecture seule");
        assert!(!label.contains('\u{202E}'), "caractere BiDi retire : {label:?}");
        assert!(!label.contains('\\') && !label.contains('/'), "aucun chemin dans le libelle : {label}");
        assert!(label.starts_with("ZZ-TEST-") && label.ends_with(".flac"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn given_device_namespace_unc_or_device_paths_when_opening_external_audio_then_refused_before_open() {
        use std::path::Path;
        for unc in [
            r"\\.\UNC\serveur\partage\ZZ-TEST.flac",
            r"\\.\unc\serveur\partage\ZZ-TEST.flac",
            "//./UNC/serveur/partage/ZZ-TEST.flac",
        ] {
            assert_eq!(
                validate_external_audio_path_before_open(Path::new(unc)).unwrap_err(),
                ErrorKind::ExternalAudioNetwork,
                "refus avant File::open : {unc}"
            );
            assert_eq!(open_external_audio_file(Path::new(unc)).unwrap_err(), ErrorKind::ExternalAudioNetwork, "{unc}");
        }
        for device in [
            r"\\.\NUL",
            r"\\.\PhysicalDrive0",
            r"\\.\pipe\ZZ-TEST",
            "//./NUL",
            "CON",
            "con.flac",
            "PRN",
            "AUX",
            "NUL",
            "nul.wav",
            "COM1",
            "COM9.mp3",
            "LPT1",
            "LPT9.ogg",
            r"C:\ZZ-TEST\NUL.flac",
            r"C:\ZZ-TEST\CON   .wav",
        ] {
            assert_eq!(
                validate_external_audio_path_before_open(Path::new(device)).unwrap_err(),
                ErrorKind::ExternalAudioUnreadable,
                "refus avant File::open : {device}"
            );
            assert_eq!(
                open_external_audio_file(Path::new(device)).unwrap_err(),
                ErrorKind::ExternalAudioUnreadable,
                "{device}"
            );
        }
        // Un chemin local ordinaire passe le pre-controle (meme si absent sur disque).
        assert!(validate_external_audio_path_before_open(Path::new(r"C:\ZZ-TEST\normal.flac")).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn given_globalroot_and_ads_device_paths_when_opening_external_audio_then_refused_before_open() {
        use std::path::Path;
        for disallowed in [
            r"\\?\GLOBALROOT\Device\Mup\serveur\partage\ZZ-TEST.flac",
            r"\\.\GLOBALROOT\Device\Mup\serveur\partage\ZZ-TEST.flac",
            "NUL:flux",
            "nul:flux.flac",
            r"C:\ZZ-TEST\NUL:flux",
            "CON:stream",
            "COM1:data",
        ] {
            assert_eq!(
                validate_external_audio_path_before_open(Path::new(disallowed)).unwrap_err(),
                ErrorKind::ExternalAudioUnreadable,
                "refus avant File::open : {disallowed}"
            );
            assert_eq!(
                open_external_audio_file(Path::new(disallowed)).unwrap_err(),
                ErrorKind::ExternalAudioUnreadable,
                "{disallowed}"
            );
        }
        for allowed in [r"\\?\C:\ZZ-TEST\normal.flac", r"C:\ZZ-TEST\normal.flac", "console.flac"] {
            assert!(
                validate_external_audio_path_before_open(Path::new(allowed)).is_ok(),
                "chemin local autorise : {allowed}"
            );
        }
    }
}
