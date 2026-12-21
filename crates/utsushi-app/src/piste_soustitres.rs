//! Les pistes de sous-titres intégrées d'un fichier et le choix de l'utilisateur (lot ST.10, `docs/LOT-SOUS-TITRES.md`).
//!
//! La sonde dresse la liste ; **rien n'est jamais activé d'office** (décision du 19/12 : même une piste forcée et par défaut
//! est seulement listée). La règle « lisible » dit quelles pistes cette version sait lire : un codec de sous-titres connu et un
//! identifiant de conteneur pour la désigner. Une piste illisible porte sa raison et ne s'active pas ; la forcer (commande,
//! ligne de commande, menu futur) est refusé avec un avis, et la piste précédente reste active. Si le fils refuse une piste
//! à l'exécution (conteneur pas encore lu, flux abîmé), elle est marquée refusée et n'est plus proposée pour ce fichier.
//! Rien n'est écrit sur le disque : ni piste choisie, ni langue.

use utsushi_ipc::{Codec, TrackInfo, TrackKind};
use utsushi_ui::menu::display_label;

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

    use super::*;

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
