//! Les pistes de sous-titres intégrées d'un fichier et le choix de l'utilisateur (lot ST.10, `docs/LOT-SOUS-TITRES.md`).
//!
//! La sonde dresse la liste ; une piste n'est activée d'office que si elle répond au choix retenu (lot S-b, voir
//! [`FileChoice`]) : les marques « Forcés » et « Défaut » du fichier n'activent rien. La règle « lisible » dit quelles pistes cette version sait lire : un codec de sous-titres connu et un
//! identifiant de conteneur pour la désigner. Une piste illisible porte sa raison et ne s'active pas ; la forcer (commande,
//! ligne de commande, menu futur) est refusé avec un avis, et la piste précédente reste active. Si le fils refuse une piste
//! à l'exécution (conteneur pas encore lu, flux abîmé), elle est marquée refusée et n'est plus proposée pour ce fichier.
//! Ce module n'écrit rien sur le disque.

use utsushi_ipc::{Codec, TrackInfo, TrackKind};
use utsushi_store::prefs::{SubtitleChoice, SubtitleKind, SubtitleLanguage};
use utsushi_ui::menu::{SubtitleMenuReason, SubtitleTrackMenuEntry, display_label};

use crate::data::{Change, Data, Saved, SubtitlePick};

/// Pourquoi une piste n'est pas activable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtitleReason {
    /// Codec inconnu ou qui n'est pas un format de sous-titres : « Format non pris en charge ».
    Codec,
    /// Piste sans identifiant de conteneur : on ne peut pas la désigner.
    Unidentified,
    /// Le fils l'a refusée à l'ouverture (format pas encore lu par cette version, flux abîmé).
    Refused,
}

/// Une piste de sous-titres de la sonde, telle que le choix la connaît. L'intitulé est un texte brut déjà assaini.
#[derive(Clone, PartialEq, Eq)]
pub struct SubtitleTrackEntry {
    /// Identifiant de piste du conteneur ; `None` : non désignable.
    pub track_id: Option<u32>,
    pub label: String,
    pub codec: Codec,
    /// Langue du conteneur (ISO 639-2, trois lettres minuscules) ; `None` si le fichier ne la dit pas.
    pub language: Option<String>,
    /// Marques du conteneur, de l'information : elles n'activent rien.
    pub default: bool,
    pub forced: bool,
    pub hearing_impaired: bool,
    /// `Some` : la piste n'est pas activable.
    pub reason: Option<SubtitleReason>,
}

impl std::fmt::Debug for SubtitleTrackEntry {
    /// Sans l'intitulé, venu du fichier (C29).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubtitleTrackEntry")
            .field("track_id", &self.track_id)
            .field("label_bytes", &self.label.len())
            .field("codec", &self.codec)
            .field("reason", &self.reason)
            .finish()
    }
}

impl SubtitleTrackEntry {
    /// La langue normalisée de la piste (`fre` vaut `fra`) ; `None` si le fichier ne la dit pas.
    fn known_language(&self) -> Option<SubtitleLanguage> {
        self.language.as_deref().and_then(SubtitleLanguage::from_code)
    }

    fn kind(&self) -> SubtitleKind {
        if self.forced || says_forced(&self.label) {
            SubtitleKind::Forced
        } else if self.hearing_impaired {
            SubtitleKind::Sdh
        } else {
            SubtitleKind::Full
        }
    }
}

/// L'intitulé dit « forcé » : bien des fichiers l'écrivent sans marquer la piste. « Non forcé » ou « not-forced » le
/// nient. Ne sert qu'au choix retenu ; le texte n'est ni gardé ni journalisé.
fn says_forced(label: &str) -> bool {
    let label = label.to_lowercase();
    let is_word_break = |c: char| !c.is_alphanumeric();
    let mut start = 0;
    label.split(is_word_break).any(|word| {
        let before = &label[..start];
        start += word.len() + label[start + word.len()..].chars().next().map_or(0, char::len_utf8);
        let is_negated = before
            .strip_suffix([' ', '-'])
            .is_some_and(|rest| matches!(rest.rsplit(is_word_break).next(), Some("non" | "not")));
        matches!(word, "forced" | "forcé" | "forcés" | "forcée" | "forcées") && !is_negated
    })
}

/// Pourquoi un choix de piste est refusé.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectRefusal {
    /// Aucune piste de ce fichier n'a cet identifiant.
    UnknownTrack,
    /// La piste existe mais n'est pas activable.
    Unreadable(SubtitleReason),
    /// Piste image (PGS, VobSub) : lisible par le fils mais pas encore affichable (le dessin est le lot ST.14). Refusée tout de
    /// suite, avant d'ouvrir le moindre fichier ou de lancer le moindre travail.
    ImageNotDisplayable,
}

/// Les pistes de sous-titres d'un fichier et celle qui s'affiche (aucune au départ, toujours).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubtitleTracks {
    entries: Vec<SubtitleTrackEntry>,
    active: Option<usize>,
}

/// Vrai si ce codec est un format de sous-titres que le contrat sait nommer.
fn is_known_subtitle_codec(codec: Codec) -> bool {
    matches!(codec, Codec::Srt | Codec::Ass | Codec::WebVtt | Codec::Tx3g | Codec::Pgs | Codec::VobSub)
}

fn reason_of(track: &TrackInfo) -> Option<SubtitleReason> {
    if !is_known_subtitle_codec(track.codec) {
        Some(SubtitleReason::Codec)
    } else if track.track_id == 0 {
        Some(SubtitleReason::Unidentified)
    } else {
        None
    }
}

impl SubtitleTracks {
    /// Les pistes de sous-titres de la sonde (non fiable : au plus 64 pistes). Aucune n'est active.
    pub fn from_probe(tracks: &[TrackInfo]) -> Self {
        let entries = tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Subtitle)
            .map(|t| SubtitleTrackEntry {
                track_id: (t.track_id != 0).then_some(t.track_id),
                label: label_of(t),
                codec: t.codec,
                language: t.language.map(|code| String::from_utf8_lossy(&code).into_owned()),
                default: t.default,
                forced: t.forced,
                hearing_impaired: t.hearing_impaired,
                reason: reason_of(t),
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

    pub fn entries(&self) -> &[SubtitleTrackEntry] {
        &self.entries
    }

    /// Le rang de la piste intégrée retenue, s'il y en a une (affichée ou non : voir `Shown`).
    pub fn active_index(&self) -> Option<usize> {
        self.active
    }

    /// L'identifiant de la piste qui s'affiche, s'il y en a une.
    pub fn active_track_id(&self) -> Option<u32> {
        self.active.and_then(|index| self.entries[index].track_id)
    }

    /// Vérifie qu'on peut activer la piste `track_id` : rend son rang et le codec à donner en indice au fils. Rien ne change :
    /// c'est à l'appelant de confirmer ([`Self::set_active`]) une fois la piste réellement chargée, pour que la précédente
    /// reste active en cas de refus ou d'échec.
    pub fn check(&self, track_id: u32) -> Result<(usize, Codec), SelectRefusal> {
        let index =
            self.entries.iter().position(|e| e.track_id == Some(track_id)).ok_or(SelectRefusal::UnknownTrack)?;
        let entry = &self.entries[index];
        match entry.reason {
            Some(reason) => Err(SelectRefusal::Unreadable(reason)),
            None if utsushi_ipc::is_image_subtitle_codec(entry.codec) => Err(SelectRefusal::ImageNotDisplayable),
            None => Ok((index, entry.codec)),
        }
    }

    /// Ce que l'interface doit savoir de la piste intégrée active : est-elle en image (PGS, VobSub : les réglages de style du
    /// texte ne s'y appliquent pas) et sa langue (vide si inconnue), pour le bouton « Utiliser X par défaut » (ST.12).
    pub fn active_info(&self, enabled: bool) -> (bool, String) {
        match self.active.filter(|_| enabled).map(|index| &self.entries[index]) {
            Some(entry) => {
                (utsushi_ipc::is_image_subtitle_codec(entry.codec), entry.language.clone().unwrap_or_default())
            }
            None => (false, String::new()),
        }
    }

    /// Ce que le menu montre (ST.11) : l'active cochée seulement si l'affichage est activé, les illisibles et les images avec
    /// leur raison, les pistes de la langue préférée marquées (elles ne sont jamais activées pour autant).
    pub fn menu_entries(&self, enabled: bool, preferred: Option<&str>) -> Vec<SubtitleTrackMenuEntry> {
        self.entries
            .iter()
            .enumerate()
            .map(|(index, entry)| SubtitleTrackMenuEntry {
                track_id: entry.track_id,
                label: entry.label.clone(),
                active: enabled && self.active == Some(index),
                reason: menu_reason(entry),
                codec: codec_name(entry.codec).to_owned(),
                default: entry.default,
                forced: entry.forced,
                hearing_impaired: entry.hearing_impaired,
                preferred: preferred
                    .and_then(SubtitleLanguage::from_code)
                    .is_some_and(|code| entry.known_language() == Some(code)),
            })
            .collect()
    }

    /// La suite du cycle « piste suivante » (ST.11) : Désactivés, puis chaque piste activable dans l'ordre du fichier, puis la
    /// piste externe chargée, puis Désactivés. Les pistes barrées (illisibles, refusées, en images) sont sautées. `None` quand
    /// il n'y a rien à proposer (le cycle ne ferait que rester sur « Désactivés »).
    pub fn next_choice(&self, shown: Shown, has_external: bool) -> Option<NextChoice> {
        let mut cycle = vec![(Shown::Off, NextChoice::Off)];
        cycle.extend(
            self.entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| selectable(entry))
                .filter_map(|(index, entry)| Some((Shown::Track(index), NextChoice::Track(entry.track_id?)))),
        );
        if has_external {
            cycle.push((Shown::External, NextChoice::External));
        }
        if cycle.len() == 1 {
            return None;
        }
        let current = cycle.iter().position(|(position, _)| *position == shown).unwrap_or(0);
        Some(cycle[(current + 1) % cycle.len()].1)
    }

    /// La piste à afficher pour la langue et le type retenus : la première du fichier qui convient. « Complète » et
    /// « SDH » se remplacent l'une l'autre ; « Forcés » ne remplace ni n'est remplacée.
    pub fn remembered_track(&self, language: SubtitleLanguage, kind: SubtitleKind) -> Option<u32> {
        let accepted: &[SubtitleKind] = match kind {
            SubtitleKind::Full => &[SubtitleKind::Full, SubtitleKind::Sdh],
            SubtitleKind::Sdh => &[SubtitleKind::Sdh, SubtitleKind::Full],
            SubtitleKind::Forced => &[SubtitleKind::Forced],
        };
        accepted.iter().find_map(|&wanted| {
            self.entries
                .iter()
                .find(|e| selectable(e) && e.known_language() == Some(language) && e.kind() == wanted)
                .and_then(|e| e.track_id)
        })
    }

    /// La piste de rang `index` s'affiche.
    pub fn set_active(&mut self, index: usize) {
        self.active = (index < self.entries.len()).then_some(index);
    }

    /// Plus aucune piste intégrée ne s'affiche (désactivation).
    pub fn clear_active(&mut self) {
        self.active = None;
    }

    /// Le fils a refusé cette piste à l'ouverture : elle ne sera plus proposée pour ce fichier. Si elle était active, elle
    /// ne l'est plus.
    pub fn mark_refused(&mut self, index: usize) {
        if let Some(entry) = self.entries.get_mut(index) {
            entry.reason = Some(SubtitleReason::Refused);
        }
        if self.active == Some(index) {
            self.active = None;
        }
    }
}

/// Ce qui s'affiche en ce moment, pour savoir où l'on en est dans le cycle de [`SubtitleTracks::next_choice`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    /// Rien.
    Off,
    /// La piste intégrée de ce rang.
    Track(usize),
    /// La piste externe chargée.
    External,
}

/// Le prochain choix du cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextChoice {
    Off,
    /// La piste intégrée d'identifiant de conteneur `track_id`.
    Track(u32),
    External,
}

/// Une piste qu'on peut proposer : lisible, désignable et affichable (les images attendent leur dessin, ST.14).
fn selectable(entry: &SubtitleTrackEntry) -> bool {
    entry.reason.is_none() && entry.track_id.is_some() && !utsushi_ipc::is_image_subtitle_codec(entry.codec)
}

fn menu_reason(entry: &SubtitleTrackEntry) -> Option<SubtitleMenuReason> {
    match entry.reason {
        Some(SubtitleReason::Codec) => Some(SubtitleMenuReason::Codec),
        Some(SubtitleReason::Unidentified) => Some(SubtitleMenuReason::Unknown),
        Some(SubtitleReason::Refused) => Some(SubtitleMenuReason::Refused),
        None if utsushi_ipc::is_image_subtitle_codec(entry.codec) => Some(SubtitleMenuReason::Image),
        None => None,
    }
}

/// Nom du format dans le menu (vide si inconnu).
fn codec_name(codec: Codec) -> &'static str {
    match codec {
        Codec::Srt => "SRT",
        Codec::Ass => "ASS",
        Codec::WebVtt => "WebVTT",
        Codec::Tx3g => "tx3g",
        Codec::Pgs => "PGS",
        Codec::VobSub => "VobSub",
        _ => "",
    }
}

/// Le choix de sous-titres du fichier ouvert : la piste retenue à activer une fois, et ce que l'utilisateur a choisi en
/// dernier, à retenir quand il quitte le fichier.
#[derive(Debug, Default)]
pub struct FileChoice {
    restore_due: bool,
    /// Dernier choix à retenir et « rien ne devait être écrit quand il a été fait ».
    pick: Option<(SubtitlePick, bool)>,
    /// Ce que `pick` valait avant les chargements en cours, pour le rendre si le dernier échoue.
    undo: Option<Option<(SubtitlePick, bool)>>,
}

impl FileChoice {
    fn new_file() -> Self {
        Self { restore_due: true, ..Self::default() }
    }

    /// Un autre fichier est ouvert. `true` : le choix du fichier quitté a été transmis aux données.
    pub fn next_file(&mut self, data: &mut Data, excluded: bool) -> bool {
        let left = self.leave(data, excluded);
        *self = Self::new_file();
        left
    }

    /// Le fichier est quitté : seul le dernier choix est retenu, une seule fois. `excluded` : le dossier est exclu à cet
    /// instant.
    pub fn leave(&mut self, data: &mut Data, excluded: bool) -> bool {
        let Some((pick, chosen_excluded)) = self.take() else { return false };
        data.remember_subtitles(pick, chosen_excluded || excluded);
        true
    }

    fn take(&mut self) -> Option<(SubtitlePick, bool)> {
        // Une piste encore en chargement n'a jamais été affichée : elle n'est pas retenue.
        self.load_failed();
        self.pick.take()
    }

    /// Un réglage du panneau.
    pub fn apply_setting(&mut self, data: &mut Data, change: Change) -> Saved {
        // Le panneau a le dernier mot sur la langue et la case : le choix pas encore écrit ne doit pas le recouvrir.
        if matches!(change, Change::SubtitleLanguage(_) | Change::SubtitleRemember(_)) {
            self.forget_pick();
        }
        data.apply(change)
    }

    /// « Réinitialiser les réglages ».
    pub fn reset_settings(&mut self, data: &mut Data, now: u64) -> bool {
        self.forget_pick();
        data.reset(now)
    }

    /// Vrai si demander la piste de rang `index` est un choix nouveau, et non la piste déjà demandée.
    pub fn is_new_choice(index: usize, shown: Shown, loading: Option<usize>) -> bool {
        loading.map_or(shown, Shown::Track) != Shown::Track(index)
    }

    fn forget_pick(&mut self) {
        (self.pick, self.undo) = (None, None);
    }

    /// La piste retenue à activer, une seule fois par fichier, dès que la liste est connue.
    pub fn restore(
        &mut self,
        tracks: &SubtitleTracks,
        remember: bool,
        language: Option<SubtitleLanguage>,
        choice: Option<SubtitleChoice>,
    ) -> Option<u32> {
        if !self.restore_due || tracks.is_empty() {
            return None;
        }
        self.restore_due = false;
        let choice = choice.filter(|choice| remember && choice.shown)?;
        tracks.remembered_track(language?, choice.kind)
    }

    /// L'utilisateur agit sur les sous-titres : plus rien ne s'active d'office pour ce fichier.
    pub fn keep_user_choice(&mut self) {
        self.restore_due = false;
    }

    /// L'utilisateur a choisi une piste intégrée ; sans langue, rien ne sera modifié.
    pub fn choose_track(&mut self, entry: &SubtitleTrackEntry, data: &Data, excluded: bool) {
        self.keep_user_choice();
        // Tant qu'aucun chargement n'a abouti, on revient au dernier choix affiché, pas à la demande précédente.
        self.undo.get_or_insert(self.pick);
        let off_disk = excluded || data.keeps_choice_off_disk();
        self.pick = entry.known_language().map(|language| (SubtitlePick::Track(language, entry.kind()), off_disk));
    }

    /// « Désactivés » ; `showing` : quelque chose s'affichait ou se chargeait (sinon la ligne était déjà cochée).
    pub fn choose_off(&mut self, showing: bool, data: &Data, excluded: bool) {
        self.keep_user_choice();
        if showing {
            let off_disk = excluded || data.keeps_choice_off_disk();
            (self.pick, self.undo) = (Some((SubtitlePick::Off, off_disk)), None);
        }
    }

    /// Un fichier de sous-titres externe s'affiche : rien ne sera modifié.
    pub fn choose_external(&mut self) {
        self.keep_user_choice();
        self.forget_pick();
    }

    pub fn loaded(&mut self) {
        self.undo = None;
    }

    pub fn load_failed(&mut self) {
        if let Some(previous) = self.undo.take() {
            self.pick = previous;
        }
    }
}

/// Rang (de 1 à 6) d'une langue dans la liste fermée des langues préférées ; 0 si le code est vide, inconnu ou hors liste.
/// Le panneau de style s'en sert pour proposer « Utiliser X par défaut ».
pub fn language_rank(code: &str) -> i32 {
    utsushi_store::prefs::SubtitleLanguage::from_code(code)
        .and_then(|language| utsushi_store::prefs::SubtitleLanguage::ALL.iter().position(|l| *l == language))
        .map_or(0, |index| i32::try_from(index + 1).unwrap_or(0))
}

/// Intitulé affichable : « langue - titre » (ou l'un des deux), sans caractère de contrôle ni de sens d'écriture, tronqué.
fn label_of(track: &TrackInfo) -> String {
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

#[cfg(test)]
mod tests {
    use utsushi_ipc::Title;
    use utsushi_store::Store;
    use utsushi_store::prefs::{SubtitleChoice, SubtitleKind, SubtitleLanguage};

    use super::*;
    use crate::data::tests::TempDir;

    fn track(codec: Codec, track_id: u32, default: bool, forced: bool) -> TrackInfo {
        TrackInfo {
            kind: TrackKind::Subtitle,
            language: Some(*b"fra"),
            title: Title::sanitized("ZZ-TEST"),
            codec,
            channels: 0,
            sample_rate: 0,
            default,
            track_id,
            forced,
            hearing_impaired: false,
        }
    }

    fn video() -> TrackInfo {
        TrackInfo { kind: TrackKind::Video, ..track(Codec::H264, 1, true, false) }
    }

    fn titled(track_id: u32, title: &str) -> TrackInfo {
        TrackInfo { title: Title::sanitized(title), ..track(Codec::Srt, track_id, false, false) }
    }

    /// Une piste non marquée dont le titre dit « Forced » n'est pas prise pour une piste complète.
    #[test]
    fn given_an_unmarked_track_titled_forced_when_full_is_remembered_then_the_full_one_is_chosen() {
        for title in ["Forced", "FORCÉ", "Français forcés", "Forcée", "forcées (ZZ-TEST)", "forced."] {
            let tracks = [titled(3, title), titled(4, "ZZ-TEST")];
            assert_eq!(pick(&tracks, SubtitleKind::Full), Some(4), "{title}");
            assert_eq!(pick(&tracks, SubtitleKind::Forced), Some(3), "{title}");
        }
    }

    #[test]
    fn given_a_title_that_denies_or_only_contains_the_word_then_the_track_stays_full() {
        for title in ["Non forcé", "Not forced", "non-forced", "NOT-FORCED", "reinforced", "forces", "Forcedly"] {
            let tracks = [titled(3, title), titled(4, "ZZ-TEST")];
            assert_eq!(pick(&tracks, SubtitleKind::Full), Some(3), "{title}");
            assert_eq!(pick(&tracks, SubtitleKind::Forced), None, "{title}");
        }
    }

    /// Le titre sert le temps du choix : il n'entre pas dans le fichier de préférences.
    #[test]
    fn given_a_track_chosen_by_its_title_when_the_choice_is_saved_then_the_title_is_not_written() {
        let tracks = SubtitleTracks::from_probe(&[titled(3, "ZZ-TITRE-PRIVE Forced")]);
        let entry = &tracks.entries()[0];
        let dir = TempDir::new();
        let mut data = dir.data(1_800_000_000);
        data.acknowledge_first_use();
        data.remember_subtitles(SubtitlePick::Track(entry.known_language().expect("langue"), entry.kind()), false);
        let written = String::from_utf8(dir.read("preferences.toml")).expect("texte").to_lowercase();
        let kind = dir.data(1_800_000_000).preferences().subtitle_choice.map(|choice| choice.kind);
        assert_eq!(kind, Some(SubtitleKind::Forced));
        assert!(!written.contains("zz-titre"), "le titre ne l'est pas");
    }

    /// 10.2 : une piste SRT forcée et par défaut est seulement listée, aucune n'est active à l'ouverture.
    #[test]
    fn given_a_forced_and_default_srt_track_when_the_file_opens_then_it_is_listed_and_nothing_is_active() {
        let tracks = SubtitleTracks::from_probe(&[
            video(),
            track(Codec::Srt, 3, true, true),
            track(Codec::Ass, 4, false, false),
        ]);
        assert_eq!(tracks.len(), 2, "seules les pistes de sous-titres");
        assert!(tracks.entries()[0].default && tracks.entries()[0].forced);
        assert_eq!(tracks.active_track_id(), None, "décision du 19/12 : jamais d'activation d'office");
    }

    /// 10.3 : codec inconnu ou piste sans identifiant : illisible, avec sa raison, non activable.
    #[test]
    fn given_an_unreadable_track_when_the_list_is_built_then_it_carries_its_reason_and_cannot_be_checked() {
        let tracks = SubtitleTracks::from_probe(&[
            track(Codec::Srt, 3, false, false),
            track(Codec::Unknown, 4, false, false),
            track(Codec::Aac, 5, false, false),
            track(Codec::Srt, 0, false, false),
        ]);
        let reasons: Vec<Option<SubtitleReason>> = tracks.entries().iter().map(|e| e.reason).collect();
        assert_eq!(
            reasons,
            [None, Some(SubtitleReason::Codec), Some(SubtitleReason::Codec), Some(SubtitleReason::Unidentified)]
        );
        assert_eq!(tracks.check(3), Ok((0, Codec::Srt)));
        assert_eq!(tracks.check(4), Err(SelectRefusal::Unreadable(SubtitleReason::Codec)));
        assert_eq!(tracks.check(5), Err(SelectRefusal::Unreadable(SubtitleReason::Codec)));
    }

    /// 10.3 : forcer une piste (inconnue ou illisible) est refusé ; la piste précédente reste active.
    #[test]
    fn given_an_active_track_when_a_refused_one_is_forced_then_the_previous_stays_active() {
        let mut tracks =
            SubtitleTracks::from_probe(&[track(Codec::Srt, 3, false, false), track(Codec::Unknown, 4, false, false)]);
        let (index, _) = tracks.check(3).expect("lisible");
        tracks.set_active(index);
        assert_eq!(tracks.check(4), Err(SelectRefusal::Unreadable(SubtitleReason::Codec)));
        assert_eq!(tracks.check(99), Err(SelectRefusal::UnknownTrack));
        assert_eq!(tracks.active_track_id(), Some(3), "check ne change rien");
    }

    /// Le fils refuse une piste à l'ouverture : elle est marquée refusée, n'est plus proposée, et ne reste pas active.
    #[test]
    fn given_the_child_refusing_a_track_when_marked_then_it_is_no_longer_offered_and_not_active() {
        let mut tracks = SubtitleTracks::from_probe(&[track(Codec::Ass, 7, false, false)]);
        let (index, hint) = tracks.check(7).expect("lisible par la sonde");
        assert_eq!(hint, Codec::Ass);
        tracks.set_active(index);
        tracks.mark_refused(index);
        assert_eq!(tracks.active_track_id(), None);
        assert_eq!(tracks.check(7), Err(SelectRefusal::Unreadable(SubtitleReason::Refused)));
    }

    /// Les pistes image sont refusées tout de suite par `check` (dessin : ST.14), avant tout fichier ou travail.
    #[test]
    fn given_an_image_track_when_checked_then_it_is_refused_synchronously_and_nothing_changes() {
        let mut tracks = SubtitleTracks::from_probe(&[
            track(Codec::Srt, 3, false, false),
            track(Codec::Pgs, 4, false, false),
            track(Codec::VobSub, 5, false, false),
        ]);
        tracks.set_active(0);
        assert_eq!(tracks.check(4), Err(SelectRefusal::ImageNotDisplayable));
        assert_eq!(tracks.check(5), Err(SelectRefusal::ImageNotDisplayable));
        assert_eq!(tracks.active_track_id(), Some(3), "la piste précédente reste active");
        assert_eq!(tracks.entries()[1].reason, None, "la piste image reste listée et lisible pour la sonde");
    }

    fn track_in(language: &[u8; 3], codec: Codec, track_id: u32) -> TrackInfo {
        TrackInfo { language: Some(*language), ..track(codec, track_id, false, false) }
    }

    fn three_tracks() -> SubtitleTracks {
        SubtitleTracks::from_probe(&[
            track_in(b"fra", Codec::Srt, 3),
            track_in(b"eng", Codec::Ass, 4),
            track_in(b"fra", Codec::Pgs, 5),
        ])
    }

    /// 11.1 : le menu montre les pistes avec leurs marques ; la piste image porte sa raison ; rien n'est coché d'office.
    #[test]
    fn given_the_probed_tracks_when_the_menu_entries_are_built_then_marks_reasons_and_no_active_track_appear() {
        let tracks = SubtitleTracks::from_probe(&[
            track(Codec::Srt, 3, true, false),
            track(Codec::Ass, 4, false, true),
            track(Codec::Pgs, 5, false, false),
            track(Codec::Unknown, 6, false, false),
        ]);
        let entries = tracks.menu_entries(true, None);
        assert!(entries.iter().all(|entry| !entry.active), "aucune piste n'est cochée d'office");
        assert_eq!((entries[0].codec.as_str(), entries[0].default), ("SRT", true));
        assert_eq!((entries[1].codec.as_str(), entries[1].forced), ("ASS", true));
        assert_eq!(entries[2].reason, Some(SubtitleMenuReason::Image), "image : barrée, raison « en images »");
        assert_eq!(entries[3].reason, Some(SubtitleMenuReason::Codec));
        assert_eq!(entries[0].reason, None);
    }

    /// La piste active n'est cochée que si l'affichage est activé (désactiver ne change pas la piste retenue, la décoche).
    #[test]
    fn given_an_active_track_when_the_display_is_disabled_then_the_menu_does_not_check_it() {
        let mut tracks = three_tracks();
        tracks.set_active(0);
        assert!(tracks.menu_entries(true, None)[0].active);
        assert!(!tracks.menu_entries(false, None)[0].active);
    }

    /// 11.4 : la langue préférée marque les pistes de cette langue, sans en activer aucune ; une langue absente ne marque rien.
    #[test]
    fn given_a_preferred_language_when_the_menu_entries_are_built_then_matching_tracks_are_marked_but_none_is_active() {
        let tracks = three_tracks();
        let entries = tracks.menu_entries(true, Some("fra"));
        assert_eq!(entries.iter().map(|entry| entry.preferred).collect::<Vec<_>>(), [true, false, true]);
        assert!(entries.iter().all(|entry| !entry.active));
        assert!(tracks.menu_entries(true, Some("jpn")).iter().all(|entry| !entry.preferred));
        assert!(tracks.menu_entries(true, None).iter().all(|entry| !entry.preferred));
    }

    /// S9 : un MKV note souvent le français `fre` et l'allemand `ger` ; ce sont les langues `fra` et `deu`.
    #[test]
    fn given_the_bibliographic_codes_when_the_menu_is_built_then_they_match_the_preferred_language() {
        let tracks = SubtitleTracks::from_probe(&[track_in(b"fre", Codec::Srt, 3), track_in(b"ger", Codec::Srt, 4)]);
        assert!(tracks.menu_entries(true, Some("fra"))[0].preferred, "fre est le français");
        assert!(tracks.menu_entries(true, Some("deu"))[1].preferred, "ger est l'allemand");
    }

    fn marked(language: &[u8; 3], track_id: u32, forced: bool, sdh: bool) -> TrackInfo {
        TrackInfo { forced, hearing_impaired: sdh, ..track_in(language, Codec::Srt, track_id) }
    }

    fn pick(tracks: &[TrackInfo], kind: SubtitleKind) -> Option<u32> {
        let french = SubtitleLanguage::from_code("fra").expect("fra");
        SubtitleTracks::from_probe(tracks).remembered_track(french, kind)
    }

    /// S5, S6 : le type retenu décide ; une piste « Forcés » ne remplace jamais des sous-titres, ni l'inverse.
    #[test]
    fn given_several_french_tracks_when_one_is_remembered_then_the_kind_decides() {
        use SubtitleKind::{Forced, Full, Sdh};
        let all = [marked(b"fra", 1, true, false), marked(b"fra", 2, false, true), marked(b"fra", 3, false, false)];
        assert_eq!((pick(&all, Full), pick(&all, Forced), pick(&all, Sdh)), (Some(3), Some(1), Some(2)));
        assert_eq!(pick(&all[..2], Full), Some(2), "complète absente : SDH");
        assert_eq!(pick(&all[2..], Sdh), Some(3), "SDH absent : complète");
        assert_eq!((pick(&all[..1], Full), pick(&all[..1], Sdh)), (None, None), "forcés seuls");
        assert_eq!(pick(&all[1..], Forced), None, "pas de sous-titres complets sur une version doublée");
        let twins = [marked(b"fra", 7, false, false), marked(b"fra", 8, false, false)];
        assert_eq!(pick(&twins, Full), Some(7), "à égalité, la première du fichier");
    }

    /// S4, S7, S9 : langue absente, pistes en images, illisibles ou sans langue : rien ; `fre` est reconnu.
    #[test]
    fn given_unusable_tracks_when_one_is_remembered_then_none_is_activated() {
        let unusable = [
            track_in(b"eng", Codec::Srt, 1),
            track_in(b"fra", Codec::Pgs, 2),
            track_in(b"fra", Codec::Unknown, 3),
            track_in(b"fra", Codec::Srt, 0),
            TrackInfo { language: None, ..track(Codec::Srt, 5, true, false) },
        ];
        assert_eq!(pick(&unusable, SubtitleKind::Full), None);
        assert_eq!(pick(&[track_in(b"fre", Codec::Srt, 4)], SubtitleKind::Full), Some(4));
    }

    fn shown_full() -> Option<SubtitleChoice> {
        Some(SubtitleChoice { kind: SubtitleKind::Full, shown: true })
    }

    fn french() -> Option<SubtitleLanguage> {
        SubtitleLanguage::from_code("fra")
    }

    /// Des réglages par défaut, pour les essais qui n'écrivent rien.
    fn data() -> Data {
        Data::new(Store::open(std::env::temp_dir().join("ZZ-TEST-utsushi-choix-absent"), 0))
    }

    const NOW: u64 = 1_800_000_000;

    fn chosen_in(code: &[u8; 3], data: &Data) -> FileChoice {
        let tracks = SubtitleTracks::from_probe(&[track_in(code, Codec::Srt, 3)]);
        let mut file = FileChoice::new_file();
        file.choose_track(&tracks.entries()[0], data, false);
        file.loaded();
        file
    }

    fn written_language(dir: &TempDir) -> Option<SubtitleLanguage> {
        dir.data(NOW).preferences().subtitle_language
    }

    /// S1, S2 : ouvrir un autre fichier retient le choix fait sur celui qu'on quitte.
    #[test]
    fn given_a_choice_when_another_file_is_opened_then_it_is_written() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.acknowledge_first_use();
        let mut file = chosen_in(b"fra", &data);
        assert!(file.next_file(&mut data, false), "le choix est transmis");
        assert_eq!(written_language(&dir), SubtitleLanguage::from_code("fra"));
        assert!(!file.next_file(&mut data, false), "une seule fois");
    }

    /// Piste gardée choisie pendant qu'une autre se charge : elle est rendue aussitôt, c'est elle qui est retenue, et la
    /// réponse tardive de l'autre ne la défait pas.
    #[test]
    fn given_a_kept_track_chosen_while_another_loads_when_the_file_is_left_then_the_kept_one_is_written() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.acknowledge_first_use();
        let tracks = SubtitleTracks::from_probe(&[track_in(b"fra", Codec::Srt, 3), track_in(b"jpn", Codec::Srt, 4)]);
        let mut file = FileChoice::new_file();
        file.choose_track(&tracks.entries()[0], &data, false);
        file.keep_user_choice();
        file.choose_track(&tracks.entries()[1], &data, false);
        file.loaded();
        file.load_failed();
        file.leave(&mut data, false);
        assert_eq!(written_language(&dir), SubtitleLanguage::from_code("jpn"));
    }

    /// S10 : un choix fait en mode privé n'est jamais écrit, même si le mode privé est coupé avant de quitter.
    #[test]
    fn given_a_choice_made_in_private_mode_when_private_is_turned_off_before_leaving_then_it_is_never_written() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.apply(Change::Private(true));
        let mut file = chosen_in(b"fra", &data);
        data.apply(Change::Private(false));
        file.leave(&mut data, false);
        assert_eq!(written_language(&dir), None);
        data.apply(Change::Private(true));
        let mut off = FileChoice::new_file();
        off.choose_off(true, &data, false);
        data.apply(Change::Private(false));
        off.leave(&mut data, false);
        assert_eq!(dir.data(NOW).preferences().subtitle_choice, None, "« Désactivés » non plus");
    }

    /// S10 : de même pour des préférences refusées puis remplacées.
    #[test]
    fn given_a_choice_made_with_refused_preferences_when_they_are_replaced_then_it_is_never_written() {
        let dir = TempDir::new();
        dir.put("preferences.toml", b"ZZ-TEST illisible");
        let mut data = dir.data(NOW);
        assert!(data.fault().is_some());
        let mut file = chosen_in(b"fra", &data);
        data.replace_faulty_file(NOW);
        assert!(data.fault().is_none());
        file.leave(&mut data, false);
        assert_eq!(written_language(&dir), None);
    }

    /// C102 : un choix fait quand la liste d'exclusion est illisible n'est jamais écrit, même si elle est réparée avant qu'on
    /// quitte le fichier ; un choix fait après la réparation l'est.
    #[test]
    fn given_an_unreadable_exclusion_list_when_the_file_is_left_then_the_choice_is_not_written() {
        let dir = TempDir::new();
        dir.put("exclusions.dat", b"corrompu");
        let mut data = dir.data(NOW);
        data.acknowledge_first_use();
        let acknowledged = dir.read("preferences.toml");
        assert!(data.exclusions_unreadable());
        let mut file = chosen_in(b"fra", &data);
        dir.put("exclusions.dat", b"utsushi-exclusions 1\n");
        data.reload_exclusions();
        assert!(!data.exclusions_unreadable(), "réparée");
        file.leave(&mut data, false);
        assert_eq!(written_language(&dir), None);
        assert_eq!(dir.read("preferences.toml"), acknowledged, "le fichier n'a pas bougé");
        chosen_in(b"eng", &data).leave(&mut data, false);
        assert_eq!(written_language(&dir), SubtitleLanguage::from_code("eng"));
    }

    /// S16 : « Réinitialiser les réglages » efface aussi le choix pas encore écrit.
    #[test]
    fn given_a_pending_choice_when_settings_are_reset_then_it_is_not_written_afterwards() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        let mut file = chosen_in(b"fra", &data);
        assert!(file.reset_settings(&mut data, NOW));
        file.leave(&mut data, false);
        assert_eq!(written_language(&dir), None);
    }

    /// Le réglage fait dans le panneau après le choix du menu est le dernier : il n'est pas écrasé en quittant.
    #[test]
    fn given_a_pending_choice_when_the_panel_changes_the_language_or_the_box_then_the_panel_wins() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        let french = SubtitleLanguage::from_code("fra");
        let mut file = chosen_in(b"eng", &data);
        file.apply_setting(&mut data, Change::SubtitleLanguage(french));
        file.leave(&mut data, false);
        assert_eq!(written_language(&dir), french);
        let mut file = chosen_in(b"eng", &data);
        file.apply_setting(&mut data, Change::SubtitleRemember(false));
        file.apply_setting(&mut data, Change::SubtitleRemember(true));
        file.leave(&mut data, false);
        assert_eq!(written_language(&dir), french);
    }

    /// B demandée puis C, dont le chargement échoue : B n'a jamais été affichée, elle n'est pas retenue.
    #[test]
    fn given_two_pending_loads_when_the_last_fails_then_the_choice_returns_to_the_last_shown_track() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.acknowledge_first_use();
        let tracks = SubtitleTracks::from_probe(&[
            track_in(b"fra", Codec::Srt, 3),
            track_in(b"eng", Codec::Srt, 4),
            track_in(b"spa", Codec::Srt, 5),
        ]);
        let mut file = chosen_in(b"fra", &data);
        file.choose_track(&tracks.entries()[1], &data, false);
        file.choose_track(&tracks.entries()[2], &data, false);
        file.load_failed();
        file.leave(&mut data, false);
        assert_eq!(written_language(&dir), SubtitleLanguage::from_code("fra"));
    }

    /// Quitter le fichier pendant que B charge : B n'a jamais été affichée, le choix reste celui de la piste montrée.
    #[test]
    fn given_a_load_in_flight_when_the_file_is_left_then_the_track_never_shown_is_not_written() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.acknowledge_first_use();
        let tracks = three_tracks();
        let mut first = FileChoice::new_file();
        first.choose_track(&tracks.entries()[1], &data, false);
        assert!(!first.next_file(&mut data, false), "rien n'a été affiché");
        assert_eq!(written_language(&dir), None);
        let mut file = chosen_in(b"fra", &data);
        file.choose_track(&tracks.entries()[1], &data, false);
        file.next_file(&mut data, false);
        assert_eq!(written_language(&dir), SubtitleLanguage::from_code("fra"));
    }

    /// Un fichier externe chargé pendant que B charge annule B : que l'externe échoue ou s'affiche, B n'est pas retenue.
    #[test]
    fn given_a_load_in_flight_when_an_external_load_cancels_it_then_the_cancelled_track_is_not_written() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.acknowledge_first_use();
        let tracks = three_tracks();
        let cancelled = |data: &Data| {
            let mut file = chosen_in(b"fra", data);
            file.choose_track(&tracks.entries()[1], data, false);
            file.keep_user_choice();
            file.load_failed();
            file
        };
        cancelled(&data).leave(&mut data, false);
        assert_eq!(written_language(&dir), SubtitleLanguage::from_code("fra"), "externe en échec : la piste montrée");
        let mut shown = cancelled(&data);
        shown.choose_external();
        assert!(!shown.leave(&mut data, false), "externe affiché : rien à écrire");
    }

    /// Revenir à la piste affichée pendant qu'une autre se charge est un choix ; redemander la même ne l'est pas.
    #[test]
    fn given_a_load_in_flight_when_the_shown_track_is_chosen_again_then_it_is_a_new_choice() {
        assert!(FileChoice::is_new_choice(0, Shown::Track(0), Some(1)), "retour à la piste affichée");
        assert!(!FileChoice::is_new_choice(1, Shown::Track(0), Some(1)), "déjà en chargement");
        assert!(!FileChoice::is_new_choice(0, Shown::Track(0), None), "déjà affichée");
        assert!(FileChoice::is_new_choice(0, Shown::Off, None));
    }

    fn opened(tracks: &SubtitleTracks) -> (FileChoice, Option<u32>) {
        let mut file = FileChoice::new_file();
        let restored = file.restore(tracks, true, french(), shown_full());
        (file, restored)
    }

    /// S1, S3, S11 : la piste retenue est rendue une seule fois, seulement si la case est cochée et « affichés ».
    #[test]
    fn given_an_opened_file_when_restored_then_the_track_comes_once_and_only_when_wanted() {
        let tracks = three_tracks();
        let (mut file, restored) = opened(&tracks);
        assert_eq!(restored, Some(3));
        assert_eq!(file.restore(&tracks, true, french(), shown_full()), None, "une seule fois");
        assert_eq!(file.take(), None, "activer d'office ne réécrit rien");
        let off = Some(SubtitleChoice { kind: SubtitleKind::Full, shown: false });
        for (remember, choice) in [(false, shown_full()), (true, off), (true, None)] {
            assert_eq!(FileChoice::new_file().restore(&tracks, remember, french(), choice), None);
        }
        let mut early = FileChoice::new_file();
        assert_eq!(early.restore(&SubtitleTracks::default(), true, french(), shown_full()), None);
        assert_eq!(early.restore(&tracks, true, french(), shown_full()), Some(3), "la sonde arrive ensuite");
    }

    /// S2, S14 : seul le dernier choix compte, et un choix fait avant la restauration l'emporte.
    #[test]
    fn given_several_choices_when_the_file_is_left_then_only_the_last_one_is_kept() {
        let tracks = three_tracks();
        let mut file = FileChoice::new_file();
        file.choose_track(&tracks.entries()[0], &data(), false);
        file.choose_off(true, &data(), false);
        file.choose_track(&tracks.entries()[1], &data(), false);
        file.loaded();
        assert_eq!(file.restore(&tracks, true, french(), shown_full()), None, "le choix fait l'emporte");
        let english = SubtitleLanguage::from_code("eng").expect("eng");
        assert_eq!(file.take(), Some((SubtitlePick::Track(english, SubtitleKind::Full), false)));
        assert_eq!(file.take(), None, "pris une seule fois");
    }

    /// S3, S4 : « Désactivés » n'est noté que si quelque chose s'affichait ; la ligne déjà cochée ne change rien.
    #[test]
    fn given_off_when_nothing_was_shown_then_nothing_is_recorded() {
        let mut file = FileChoice::new_file();
        file.choose_off(false, &data(), false);
        assert_eq!(file.take(), None);
        file.choose_off(true, &data(), true);
        assert_eq!(file.take(), Some((SubtitlePick::Off, true)), "et le dossier exclu est retenu avec le choix");
    }

    /// S8, S13 : une piste refusée au chargement rend le choix d'avant ; un fichier externe ou une piste sans langue ne
    /// modifient rien.
    #[test]
    fn given_a_failed_load_or_an_untagged_track_when_left_then_nothing_is_changed() {
        let tracks = three_tracks();
        let (mut file, _) = opened(&tracks);
        file.load_failed();
        assert_eq!(file.take(), None, "échec de la piste retenue : le choix ne change pas");

        file.choose_track(&tracks.entries()[0], &data(), false);
        file.loaded();
        file.choose_track(&tracks.entries()[1], &data(), false);
        file.load_failed();
        assert!(matches!(file.take(), Some((SubtitlePick::Track(language, _), _)) if Some(language) == french()));

        file.choose_track(&tracks.entries()[0], &data(), false);
        file.choose_external();
        assert_eq!(file.take(), None, "externe : rien");
        let untagged =
            SubtitleTracks::from_probe(&[TrackInfo { language: None, ..track(Codec::Srt, 9, false, false) }]);
        file.choose_track(&tracks.entries()[0], &data(), false);
        file.choose_track(&untagged.entries()[0], &data(), false);
        assert_eq!(file.take(), None, "sans langue : rien");
    }

    /// 11.3 : le cycle va de Désactivés à chaque piste activable, puis à la piste externe, puis revient à Désactivés ; la piste
    /// en images est sautée.
    #[test]
    fn given_two_readable_tracks_and_an_image_track_when_cycling_then_off_one_two_off_and_the_image_is_skipped() {
        let tracks = three_tracks();
        assert_eq!(tracks.next_choice(Shown::Off, false), Some(NextChoice::Track(3)));
        assert_eq!(tracks.next_choice(Shown::Track(0), false), Some(NextChoice::Track(4)));
        assert_eq!(tracks.next_choice(Shown::Track(1), false), Some(NextChoice::Off), "la piste 3 (images) est sautée");
    }

    #[test]
    fn given_an_external_track_when_cycling_then_it_comes_after_the_embedded_tracks() {
        let tracks = three_tracks();
        assert_eq!(tracks.next_choice(Shown::Track(1), true), Some(NextChoice::External));
        assert_eq!(tracks.next_choice(Shown::External, true), Some(NextChoice::Off));
        let none = SubtitleTracks::default();
        assert_eq!(none.next_choice(Shown::Off, true), Some(NextChoice::External));
        assert_eq!(none.next_choice(Shown::External, true), Some(NextChoice::Off));
    }

    /// 11.3, cas d'erreur : sans aucune piste activable ni externe, il n'y a rien à proposer (« Aucun sous-titre dans ce fichier »).
    #[test]
    fn given_no_selectable_track_when_cycling_then_there_is_nothing_to_propose() {
        assert_eq!(SubtitleTracks::default().next_choice(Shown::Off, false), None);
        let only_images =
            SubtitleTracks::from_probe(&[track(Codec::Pgs, 5, false, false), track(Codec::Unknown, 6, false, false)]);
        assert_eq!(only_images.next_choice(Shown::Off, false), None, "images et illisibles : rien à proposer");
        let mut refused = SubtitleTracks::from_probe(&[track(Codec::Srt, 3, false, false)]);
        refused.mark_refused(0);
        assert_eq!(refused.next_choice(Shown::Off, false), None, "une piste refusée par le fils n'est plus proposée");
    }

    /// 12 (relais) : le rang de la langue dans la liste fermée, 0 pour tout le reste.
    #[test]
    fn given_a_language_code_when_ranked_then_only_the_six_known_languages_have_a_rank() {
        assert_eq!(language_rank("fra"), 1);
        assert_eq!(language_rank("ita"), 6);
        assert_eq!(language_rank("fre"), 1, "code bibliographique");
        assert_eq!(language_rank("por"), 0, "hors de la liste des six");
        for code in ["", "FRA", "fr", "und", "fra\u{0}"] {
            assert_eq!(language_rank(code), 0, "{code:?}");
        }
    }

    /// Relais pour ST.12 : piste active en image ou non, et sa langue.
    #[test]
    fn given_an_active_track_when_its_info_is_read_then_image_flag_and_language_follow_it() {
        let mut tracks =
            SubtitleTracks::from_probe(&[track(Codec::Srt, 3, false, false), track(Codec::Pgs, 4, false, false)]);
        assert_eq!(tracks.active_info(true), (false, String::new()), "aucune piste active");
        tracks.set_active(0);
        assert_eq!(tracks.active_info(false), (false, String::new()), "piste désactivée : rien à relayer");
        tracks.set_active(0);
        assert_eq!(tracks.active_info(true), (false, "fra".to_owned()));
        tracks.set_active(1);
        assert_eq!(tracks.active_info(true), (true, "fra".to_owned()), "PGS est une piste image");
        tracks.mark_refused(1);
        assert_eq!(tracks.active_info(true), (false, String::new()), "une piste refusée n'est plus active");
    }

    #[test]
    fn given_the_active_track_when_disabled_then_none_is_active_and_the_list_stays() {
        let mut tracks = SubtitleTracks::from_probe(&[track(Codec::Srt, 3, false, false)]);
        tracks.set_active(0);
        tracks.clear_active();
        assert_eq!((tracks.active_track_id(), tracks.len()), (None, 1));
    }

    /// 11.5 (déjà vrai ici) : un titre hostile est assaini et tronqué à 40 caractères, sans le laisser dans `Debug`.
    #[test]
    fn given_a_hostile_title_when_labelled_then_it_is_cleaned_truncated_and_never_in_debug() {
        let mut hostile = track(Codec::Srt, 3, false, false);
        hostile.title = Title::sanitized(&"ZZ-TEST\u{202E}secret".repeat(20));
        let tracks = SubtitleTracks::from_probe(&[hostile]);
        let label = &tracks.entries()[0].label;
        assert!(label.chars().count() <= 40 && !label.contains('\u{202E}'), "{label}");
        assert!(!format!("{tracks:?}").contains("secret"));
    }

    /// 10.4 : une nouvelle liste (autre fichier) ne garde rien de la précédente.
    #[test]
    fn given_another_file_when_the_list_is_rebuilt_then_no_track_survives() {
        let mut tracks = SubtitleTracks::from_probe(&[track(Codec::Srt, 3, false, false)]);
        tracks.set_active(0);
        let next = SubtitleTracks::from_probe(&[]);
        assert!(next.is_empty() && next.active_track_id().is_none());
        assert_eq!(SubtitleTracks::default(), next);
    }
}

/// Les pistes intégrées déjà lues du fichier ouvert (lot S-a) : en mémoire seulement, jamais écrites ni journalisées.
/// `clear` change de génération : une piste lue de l'ancien fichier et arrivée en retard est jetée. Les plafonds du fils
/// bornent une session, pas leur cumul (jusqu'à 64 pistes demandées une à une) : le cache borne donc son total, et une
/// piste qui n'y tient pas est simplement relue à la demande.
#[derive(Debug)]
pub struct TrackCache<T> {
    generation: u32,
    tracks: std::collections::HashMap<u32, T>,
    bytes: usize,
}

/// Octets de répliques gardés pour un fichier : de quoi tenir un ensemble complet du fils (16 Mio de texte et ses
/// 100 000 répliques) avec de la marge.
pub const MAX_CACHE_BYTES: usize = 32 * 1024 * 1024;

impl<T> Default for TrackCache<T> {
    fn default() -> Self {
        Self { generation: 0, tracks: std::collections::HashMap::new(), bytes: 0 }
    }
}

impl<T> TrackCache<T> {
    pub fn generation(&self) -> u32 {
        self.generation
    }

    /// Garde la piste, qui pèse `bytes`, si elle est du fichier en cours, pas déjà là et sous le plafond.
    pub fn insert(&mut self, generation: u32, track_id: u32, track: T, bytes: usize) {
        let total = self.bytes.saturating_add(bytes);
        if generation == self.generation && total <= MAX_CACHE_BYTES && !self.tracks.contains_key(&track_id) {
            self.tracks.insert(track_id, track);
            self.bytes = total;
        }
    }

    pub fn get(&self, track_id: u32) -> Option<&T> {
        self.tracks.get(&track_id)
    }

    pub fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.tracks.clear();
        self.bytes = 0;
    }
}
