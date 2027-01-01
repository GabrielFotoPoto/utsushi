//! Retours à l'écran (sous-lot 2.8, C63) : ce que la superposition montre et pendant combien de temps.
//!
//! Le texte lui-même n'est jamais fabriqué ici : le modèle ne donne que le **genre** et la **valeur** du retour
//! (`forward` et 5 pour « +5 s »), et l'interface (`ui/texts.slint`) les met en phrase dans la langue courante.
//! Seul `OsdMessage::Chapter` transporte un titre issu du fichier (déjà assaini par `Title`) ; son `Debug` masque ce
//! contenu (règle C29) pour éviter toute fuite en journal.
//!
//! Un seul retour est montré à la fois : un second **remplace** le premier (pas d'empilement) et repart pour toute la
//! durée. Le module ne connaît ni l'horloge ni la fenêtre : l'appelant donne `now` et pose un minuteur.

use std::time::Duration;

use crate::menu::{MenuNightStrength, MenuNormalizationStatus};

/// Combien de temps un retour reste affiché (maquette de l'OSD, valeur validée).
pub const OSD_DURATION: Duration = Duration::from_millis(1500);

/// Raison d'un echec de capture d'image (issue #75) : aucun chemin, jamais journalise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureErrorKind {
    FolderMissing = 1,
    PermissionDenied = 2,
    DiskFull = 3,
    ClipboardFailed = 4,
    Failed = 5,
}

/// Un retour à l'écran. D'autres genres s'ajoutent ici (volume : sous-lot 2.13, chapitres : #76).
#[derive(Clone, PartialEq, Eq)]
pub enum OsdMessage {
    /// Vitesse choisie, en pour cent ; `bounded` quand la demande a été ramenée à 25 ou 400 (C71).
    Rate { percent: i32, bounded: bool },
    /// Vitesse réellement appliquée, en pour cent, parce que le décodeur ne tient pas la `requested` (C72).
    Limited { percent: i32, requested: i32 },
    /// Un saut dans le temps, en secondes entières, signé : positif vers l'avant, négatif vers l'arrière.
    Skip { seconds: i64 },
    /// Débit vidéo courant, en kb/s ; `None` si le flux ne le déclare pas (2.16, C75).
    Debit { kbps: Option<u32> },
    /// Volume réglé, en pour cent de 0 à 100 (2.13).
    Volume { percent: i32 },
    /// Son coupé par la touche muet (2.13, #70).
    Muted,
    /// Son coupé parce que la vitesse appliquée, en pour cent, n'est pas 1x. Le muet et le volume ne changent pas.
    SoundOff { percent: i32 },
    /// Saut de chapitre (#76) : index 1..=total, nombre total, titre déjà assaini par `Title`.
    Chapter { index: u16, total: u16, title: String },
    /// Piste audio choisie, `index` sur `total` (rangs à partir de 1, lot M.1) ; `label` est l'intitulé brut de la piste,
    /// déjà assaini et tronqué (texte brut, jamais interprété ni journalisé).
    AudioTrack { index: u8, total: u8, label: String },
    /// Piste audio externe choisie (lot Son 0.5) ; `label` est le nom de fichier assaini, jamais un chemin (C29).
    ExternalAudioTrack { label: String },
    /// Une seule piste audio lisible : rien ne change (lot M.1).
    SingleAudioTrack,
    /// Décalage audio/vidéo en millisecondes (`+` = son retardé, `-` = son avancé) ; `bounded` si bloqué à la borne.
    AudioDelay { ms: i32, bounded: bool },
    /// Bascule « Voix claires » depuis le menu Audio (lot Son 0.5).
    ClearVoices { enabled: bool },
    /// Bascule « Mode nuit » depuis le menu Audio (lot Son 0.5).
    NightMode { enabled: bool, strength: MenuNightStrength },
    /// Bascule « Même volume pour tous les fichiers » depuis le menu Audio (#7).
    Normalize { status: MenuNormalizationStatus },
    /// Piste de sous-titres choisie (lot ST.11) ; `label` est l'intitulé brut, déjà assaini et tronqué (texte brut, jamais
    /// interprété ni journalisé).
    SubtitleTrack { label: String },
    /// Plus aucun sous-titre à l'écran (lot ST.11).
    SubtitlesOff,
    /// Aucune piste de sous-titres à proposer dans ce fichier (lot ST.11).
    NoSubtitleTrack,
    /// Début retenu pour le dossier, passé à l'ouverture (lot D-b) : en secondes.
    IntroSkipped { secs: u32 },
    /// Début retenu pour le dossier (lot D-b3) ; `session` : rien n'est écrit.
    IntroSet { secs: u32, session: bool },
    /// Le début du dossier n'est plus passé ; `session` : pour cette session seulement.
    IntroForgotten { session: bool },
    /// La taille de fenêtre demandée dépassait l'écran (lot Z) : `percent` est celle réellement obtenue.
    ScaleAdapted { requested: u32, percent: u32 },
    /// Taille de fenêtre plus petite que la fenêtre minimale (lot Z).
    ScaleRefused { percent: u32 },
    /// Bascule du mode aleatoire de la liste de lecture (vrai : aleatoire, faux : sequentiel).
    PlaylistShuffle { enabled: bool },
    /// Lecture d'une piste de sous-titres encore en cours après une seconde : reste jusqu'à son résultat.
    SubtitlesLoading,
    /// Capture d'image enregistree : `name` est uniquement le nom neutre (`utsushi-capture-AAAAMMJJ-HHMMSS.png`).
    /// `note` : 0 normal, 1 dossier non retenu en mode prive, 2 dossier non retenu.
    CaptureSaved { name: String, note: u8 },
    /// Image copiee dans le presse-papiers.
    CaptureCopied,
    /// Echec de capture d'image ou de copie (message lisible, sans chemin).
    CaptureError(CaptureErrorKind),
}

/// Texte brut venu d'un fichier (intitulé de piste) : son `Debug` n'en montre que la taille (C29).
#[derive(Clone, PartialEq, Eq)]
pub struct HiddenText(pub String);

impl std::fmt::Debug for HiddenText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HiddenText({} octets)", self.0.len())
    }
}

impl std::fmt::Debug for OsdMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rate { percent, bounded } => {
                f.debug_struct("Rate").field("percent", percent).field("bounded", bounded).finish()
            }
            Self::Limited { percent, requested } => {
                f.debug_struct("Limited").field("percent", percent).field("requested", requested).finish()
            }
            Self::Skip { seconds } => f.debug_struct("Skip").field("seconds", seconds).finish(),
            Self::Debit { kbps } => f.debug_struct("Debit").field("kbps", kbps).finish(),
            Self::Volume { percent } => f.debug_struct("Volume").field("percent", percent).finish(),
            Self::IntroSkipped { secs } => f.debug_struct("IntroSkipped").field("secs", secs).finish(),
            Self::IntroSet { secs, session } => {
                f.debug_struct("IntroSet").field("secs", secs).field("session", session).finish()
            }
            Self::IntroForgotten { session } => f.debug_struct("IntroForgotten").field("session", session).finish(),
            Self::Muted => write!(f, "Muted"),
            Self::SoundOff { percent } => f.debug_struct("SoundOff").field("percent", percent).finish(),
            Self::Chapter { index, total, title } => f
                .debug_struct("Chapter")
                .field("index", index)
                .field("total", total)
                .field("title_bytes", &title.len())
                .finish(),
            Self::AudioTrack { index, total, label } => f
                .debug_struct("AudioTrack")
                .field("index", index)
                .field("total", total)
                .field("label_bytes", &label.len())
                .finish(),
            Self::ExternalAudioTrack { label } => {
                f.debug_struct("ExternalAudioTrack").field("label_bytes", &label.len()).finish()
            }
            Self::SingleAudioTrack => write!(f, "SingleAudioTrack"),
            Self::AudioDelay { ms, bounded } => {
                f.debug_struct("AudioDelay").field("ms", ms).field("bounded", bounded).finish()
            }
            Self::ClearVoices { enabled } => f.debug_struct("ClearVoices").field("enabled", enabled).finish(),
            Self::NightMode { enabled, strength } => {
                f.debug_struct("NightMode").field("enabled", enabled).field("strength", strength).finish()
            }
            Self::Normalize { status } => f.debug_struct("Normalize").field("status", status).finish(),
            Self::SubtitleTrack { label } => {
                f.debug_struct("SubtitleTrack").field("label_bytes", &label.len()).finish()
            }
            Self::SubtitlesOff => write!(f, "SubtitlesOff"),
            Self::NoSubtitleTrack => write!(f, "NoSubtitleTrack"),
            Self::ScaleAdapted { requested, percent } => {
                f.debug_struct("ScaleAdapted").field("requested", requested).field("percent", percent).finish()
            }
            Self::ScaleRefused { percent } => f.debug_struct("ScaleRefused").field("percent", percent).finish(),
            Self::PlaylistShuffle { enabled } => f.debug_struct("PlaylistShuffle").field("enabled", enabled).finish(),
            Self::SubtitlesLoading => write!(f, "SubtitlesLoading"),
            Self::CaptureSaved { name, note } => {
                f.debug_struct("CaptureSaved").field("name", name).field("note", note).finish()
            }
            Self::CaptureCopied => write!(f, "CaptureCopied"),
            Self::CaptureError(kind) => f.debug_tuple("CaptureError").field(kind).finish(),
        }
    }
}

impl OsdMessage {
    /// Le retour d'un saut de `delta_us` microsecondes ; `None` pour un saut nul (rien à dire).
    pub fn skip(delta_us: i64) -> Option<OsdMessage> {
        let seconds = (delta_us as f64 / 1_000_000.0).round() as i64;
        (seconds != 0).then_some(OsdMessage::Skip { seconds })
    }

    /// Le retour d'un débit répondu par le moteur (bits par seconde, `None` si inconnu).
    pub fn debit(bps: Option<u32>) -> OsdMessage {
        OsdMessage::Debit { kbps: bps.map(|bps| bps / 1000) }
    }

    /// Identifiant stable du genre, traduit par `Texts.osd` (`ui/texts.slint`).
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Rate { bounded: true, .. } => "bound",
            Self::Rate { .. } => "rate",
            Self::Limited { .. } => "limited",
            OsdMessage::Skip { seconds } if *seconds > 0 => "forward",
            OsdMessage::Skip { .. } => "back",
            OsdMessage::Debit { kbps: Some(_) } => "debit",
            OsdMessage::Debit { kbps: None } => "debit-unknown",
            Self::Volume { .. } => "volume",
            Self::Muted => "muted",
            Self::SoundOff { .. } => "sound-off",
            Self::Chapter { .. } => "chapter",
            Self::AudioTrack { .. } => "audio-track",
            Self::ExternalAudioTrack { .. } => "external-audio-track",
            Self::SingleAudioTrack => "audio-single",
            Self::AudioDelay { ms, bounded: true } if *ms > 0 => "audio-delay-plus-bound",
            Self::AudioDelay { ms, bounded: true } if *ms < 0 => "audio-delay-minus-bound",
            Self::AudioDelay { ms, .. } if *ms > 0 => "audio-delay-plus",
            Self::AudioDelay { ms, .. } if *ms < 0 => "audio-delay-minus",
            Self::AudioDelay { .. } => "audio-delay-zero",
            Self::ClearVoices { enabled: true } => "audio-clear-voices-on",
            Self::ClearVoices { enabled: false } => "audio-clear-voices-off",
            Self::NightMode { enabled: false, .. } => "audio-night-off",
            Self::NightMode { enabled: true, strength: MenuNightStrength::Light } => "audio-night-light",
            Self::NightMode { enabled: true, strength: MenuNightStrength::Medium } => "audio-night-medium",
            Self::NightMode { enabled: true, strength: MenuNightStrength::Strong } => "audio-night-strong",
            Self::Normalize { status: MenuNormalizationStatus::Off } => "audio-normalize-off",
            Self::Normalize { status: MenuNormalizationStatus::Analyzing } => "audio-normalize-analyzing",
            Self::Normalize { status: MenuNormalizationStatus::NoEffect | MenuNormalizationStatus::Applied(0) } => {
                "audio-normalize-no-effect"
            }
            Self::Normalize { status: MenuNormalizationStatus::Applied(db) } if *db > 0 => "audio-normalize-plus",
            Self::Normalize { status: MenuNormalizationStatus::Applied(_) } => "audio-normalize-minus",
            Self::SubtitleTrack { .. } => "subtitle-track",
            Self::SubtitlesOff => "subtitle-off",
            Self::NoSubtitleTrack => "subtitle-none",
            Self::IntroSkipped { .. } => "intro-skipped",
            Self::IntroSet { session: false, .. } => "intro-set",
            Self::IntroSet { session: true, .. } => "intro-set-session",
            Self::IntroForgotten { session: false } => "intro-cleared",
            Self::IntroForgotten { session: true } => "intro-cleared-session",
            Self::ScaleAdapted { .. } => "scale-adapted",
            Self::ScaleRefused { .. } => "scale-refused",
            Self::PlaylistShuffle { enabled: true } => "playlist-shuffle-on",
            Self::PlaylistShuffle { enabled: false } => "playlist-shuffle-off",
            Self::SubtitlesLoading => "subtitle-loading",
            Self::CaptureSaved { .. } => "capture-saved",
            Self::CaptureCopied => "capture-copied",
            Self::CaptureError(_) => "capture-error",
        }
    }

    /// Combien de temps ce retour reste affiché.
    pub fn duration(&self) -> Duration {
        match self {
            // Deux lignes ou une phrase à lire (lots D-b et Z).
            Self::ScaleAdapted { .. }
            | Self::ScaleRefused { .. }
            | Self::IntroSkipped { .. }
            | Self::IntroSet { session: true, .. }
            | Self::IntroForgotten { session: true }
            | Self::CaptureSaved { .. }
            | Self::CaptureCopied
            | Self::CaptureError(_) => Duration::from_secs(3),
            // Retirée par le résultat de la lecture, dont c'est la durée maximale.
            Self::SubtitlesLoading => Duration::from_secs(600),
            _ => OSD_DURATION,
        }
    }

    /// La valeur affichée, toujours positive (le signe est dans le genre) ; sans objet pour `debit-unknown`.
    pub fn amount(&self) -> i32 {
        match self {
            Self::Rate { percent, .. } | Self::Limited { percent, .. } | Self::SoundOff { percent } => *percent,
            OsdMessage::Skip { seconds } => i32::try_from(seconds.unsigned_abs()).unwrap_or(i32::MAX),
            OsdMessage::Debit { kbps } => kbps.and_then(|kbps| i32::try_from(kbps).ok()).unwrap_or(0),
            Self::Volume { percent } => *percent,
            Self::IntroSkipped { secs } | Self::IntroSet { secs, .. } => i32::try_from(*secs).unwrap_or(i32::MAX),
            Self::IntroForgotten { .. } => 0,
            Self::ScaleAdapted { percent, .. } | Self::ScaleRefused { percent } => {
                i32::try_from(*percent).unwrap_or(i32::MAX)
            }
            Self::Muted
            | Self::SingleAudioTrack
            | Self::ClearVoices { .. }
            | Self::NightMode { .. }
            | Self::ExternalAudioTrack { .. }
            | Self::SubtitleTrack { .. }
            | Self::SubtitlesOff
            | Self::NoSubtitleTrack
            | Self::PlaylistShuffle { .. }
            | Self::SubtitlesLoading
            | Self::CaptureCopied => 0,
            Self::CaptureSaved { note, .. } => i32::from(*note),
            Self::CaptureError(kind) => *kind as i32,
            Self::Chapter { index, .. } => i32::from(*index),
            Self::AudioTrack { index, .. } => i32::from(*index),
            Self::AudioDelay { ms, .. } => i32::try_from(ms.unsigned_abs()).unwrap_or(i32::MAX),
            Self::Normalize { status: MenuNormalizationStatus::Applied(db) } => i32::from(db.unsigned_abs()),
            Self::Normalize { .. } => 0,
        }
    }

    /// Seconde valeur numérique (vitesse demandée pour `Limited`, total de chapitres pour `Chapter`).
    pub fn requested(&self) -> i32 {
        match self {
            Self::Limited { requested, .. } => *requested,
            Self::Chapter { total, .. } => i32::from(*total),
            Self::AudioTrack { total, .. } => i32::from(*total),
            Self::ScaleAdapted { requested, .. } => i32::try_from(*requested).unwrap_or(i32::MAX),
            _ => 0,
        }
    }

    /// Libellé assaini optionnel (titre du chapitre pour `Chapter`).
    pub fn detail(&self) -> &str {
        match self {
            Self::Chapter { title, .. } => title.as_str(),
            Self::AudioTrack { label, .. } | Self::ExternalAudioTrack { label } | Self::SubtitleTrack { label } => {
                label.as_str()
            }
            Self::CaptureSaved { name, .. } => name.as_str(),
            _ => "",
        }
    }
}

/// Le retour en cours et l'instant où il disparaît.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Osd {
    shown: Option<(OsdMessage, Duration)>,
}

impl Osd {
    pub fn new() -> Osd {
        Osd::default()
    }

    /// Montre `message` à l'instant `now` (durée écoulée depuis l'origine de l'horloge de l'appelant). Un retour déjà
    /// montré est remplacé, et la durée repart de zéro.
    pub fn show(&mut self, message: OsdMessage, now: Duration) {
        let until = now + message.duration();
        self.shown = Some((message, until));
    }

    /// Le retour à montrer à l'instant `now`, s'il y en a un.
    pub fn current(&self, now: Duration) -> Option<OsdMessage> {
        self.shown.as_ref().filter(|(_, until)| now < *until).map(|(message, _)| message.clone())
    }

    /// Efface le retour échu. Vrai si un retour vient de disparaître (la fenêtre doit alors se cacher).
    pub fn expire(&mut self, now: Duration) -> bool {
        match self.shown {
            Some((_, until)) if now >= until => {
                self.shown = None;
                true
            }
            _ => false,
        }
    }

    /// Efface le retour de débit s'il est montré, sans toucher un autre retour (2.16, C74). Vrai s'il a disparu.
    pub fn clear_debit(&mut self) -> bool {
        if matches!(self.shown, Some((OsdMessage::Debit { .. }, _))) {
            self.shown = None;
            return true;
        }
        false
    }

    /// Efface l'attente des sous-titres si elle est montrée, sans toucher un autre retour. Vrai si elle a disparu.
    pub fn clear_subtitles_loading(&mut self) -> bool {
        if matches!(self.shown, Some((OsdMessage::SubtitlesLoading, _))) {
            self.shown = None;
            return true;
        }
        false
    }

    /// Efface tout, échu ou non (autre fichier, plein écran quitté, fenêtre indisponible). Vrai s'il y avait un retour.
    pub fn clear(&mut self) -> bool {
        self.shown.take().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    #[test]
    fn given_a_forward_jump_of_five_seconds_when_described_then_it_is_forward_5() {
        let message = OsdMessage::skip(5_000_000).expect("un saut");
        assert_eq!((message.kind(), message.amount()), ("forward", 5));
    }

    #[test]
    fn given_a_backward_jump_when_described_then_the_sign_is_in_the_kind_and_the_amount_is_positive() {
        let message = OsdMessage::skip(-30_000_000).expect("un saut");
        assert_eq!((message.kind(), message.amount()), ("back", 30));
    }

    // GIVEN l'attente des sous-titres à l'écran WHEN le résultat arrive THEN elle disparaît, et elle seule.
    #[test]
    fn given_the_subtitle_wait_when_the_result_arrives_then_only_that_message_is_removed() {
        let mut osd = Osd::default();
        osd.show(OsdMessage::SubtitlesLoading, MS(0));
        assert!(!osd.expire(MS(60_000)), "elle reste tant que la lecture dure");
        assert!(osd.clear_subtitles_loading());
        osd.show(OsdMessage::Muted, MS(0));
        assert!(!osd.clear_subtitles_loading(), "un autre retour n'est pas touché");
    }

    #[test]
    fn given_a_null_jump_when_described_then_there_is_nothing_to_show() {
        assert_eq!(OsdMessage::skip(0), None);
        assert_eq!(OsdMessage::skip(400_000), None, "moins d'une demi-seconde : arrondi à zéro");
    }

    #[test]
    fn given_an_absurd_jump_when_described_then_the_amount_stays_in_range() {
        let message = OsdMessage::skip(i64::MIN).expect("un saut");
        assert_eq!(message.kind(), "back");
        assert!(message.amount() > 0);
    }

    #[test]
    fn given_a_known_bitrate_when_described_then_it_is_debit_in_kbps() {
        let message = OsdMessage::debit(Some(2_500_000));
        assert_eq!((message.kind(), message.amount()), ("debit", 2500));
    }

    #[test]
    fn given_the_sound_muted_by_the_speed_when_described_then_the_speed_is_the_amount() {
        let message = OsdMessage::SoundOff { percent: 150 };
        assert_eq!((message.kind(), message.amount()), ("sound-off", 150));
    }

    #[test]
    fn given_an_audio_track_choice_when_described_then_rank_total_and_label_are_separate() {
        let message = OsdMessage::AudioTrack { index: 2, total: 3, label: "eng - Commentary".to_owned() };
        assert_eq!(
            (message.kind(), message.amount(), message.requested(), message.detail()),
            ("audio-track", 2, 3, "eng - Commentary")
        );
        let single = OsdMessage::SingleAudioTrack;
        assert_eq!((single.kind(), single.amount()), ("audio-single", 0));
        // Le journal de débogage ne recopie jamais l'intitulé (C29).
        assert!(!format!("{message:?}").contains("Commentary"));
    }

    #[test]
    fn given_a_subtitle_track_choice_when_described_then_the_label_is_the_detail_and_nothing_is_logged() {
        let message = OsdMessage::SubtitleTrack { label: "fra - ZZ-TEST (SRT)".to_owned() };
        assert_eq!((message.kind(), message.amount(), message.detail()), ("subtitle-track", 0, "fra - ZZ-TEST (SRT)"));
        assert!(!format!("{message:?}").contains("ZZ-TEST"), "le journal ne recopie jamais l'intitulé (C29)");
        assert_eq!(OsdMessage::SubtitlesOff.kind(), "subtitle-off");
        assert_eq!(OsdMessage::NoSubtitleTrack.kind(), "subtitle-none");
    }

    #[test]
    fn given_an_unknown_bitrate_when_described_then_the_kind_says_so_without_an_amount() {
        let message = OsdMessage::debit(None);
        assert_eq!((message.kind(), message.amount()), ("debit-unknown", 0));
    }

    #[test]
    fn given_a_volume_message_when_described_then_it_is_volume_with_its_percentage() {
        let message = OsdMessage::Volume { percent: 95 };
        assert_eq!((message.kind(), message.amount()), ("volume", 95));
        let silent = OsdMessage::Volume { percent: 0 };
        assert_eq!((silent.kind(), silent.amount()), ("volume", 0));
    }

    #[test]
    fn given_a_muted_message_when_described_then_it_is_muted_without_an_amount() {
        let message = OsdMessage::Muted;
        assert_eq!((message.kind(), message.amount()), ("muted", 0));
    }

    #[test]
    fn given_a_message_when_shown_then_it_stays_for_the_whole_duration_and_then_goes() {
        let mut osd = Osd::new();
        let message = OsdMessage::skip(5_000_000).unwrap();
        assert_eq!(osd.current(MS(0)), None, "rien avant le premier retour");
        osd.show(message.clone(), MS(1000));
        assert_eq!(osd.current(MS(1000)), Some(message.clone()));
        assert_eq!(osd.current(MS(1000) + OSD_DURATION - MS(1)), Some(message));
        assert_eq!(osd.current(MS(1000) + OSD_DURATION), None, "échu à la durée exacte");
    }

    #[test]
    fn given_an_intro_confirmation_when_it_is_session_only_then_it_says_so_and_stays_three_seconds() {
        let written = OsdMessage::IntroSet { secs: 42, session: false };
        assert_eq!((written.kind(), written.amount(), written.duration()), ("intro-set", 42, OSD_DURATION));
        let session = OsdMessage::IntroSet { secs: 42, session: true };
        assert_eq!((session.kind(), session.duration()), ("intro-set-session", MS(3_000)));
        assert_eq!(OsdMessage::IntroForgotten { session: false }.kind(), "intro-cleared");
        assert_eq!(OsdMessage::IntroForgotten { session: true }.kind(), "intro-cleared-session");
    }

    #[test]
    fn given_a_skipped_intro_when_shown_then_it_stays_three_seconds() {
        let message = OsdMessage::IntroSkipped { secs: 42 };
        assert_eq!((message.kind(), message.amount()), ("intro-skipped", 42));
        let mut osd = Osd::new();
        osd.show(message.clone(), MS(0));
        assert_eq!(osd.current(MS(2_999)), Some(message));
        assert_eq!(osd.current(MS(3_000)), None);
    }

    #[test]
    fn given_a_window_size_message_when_described_then_it_stays_three_seconds() {
        let adapted = OsdMessage::ScaleAdapted { requested: 200, percent: 79 };
        assert_eq!((adapted.kind(), adapted.requested(), adapted.amount()), ("scale-adapted", 200, 79));
        let refused = OsdMessage::ScaleRefused { percent: 50 };
        assert_eq!((refused.kind(), refused.amount()), ("scale-refused", 50));
        assert_eq!((adapted.duration(), refused.duration()), (MS(3_000), MS(3_000)));
    }

    #[test]
    fn given_two_quick_messages_when_shown_then_the_second_replaces_the_first_and_restarts_the_duration() {
        let mut osd = Osd::new();
        let (first, second) = (OsdMessage::skip(5_000_000).unwrap(), OsdMessage::skip(-5_000_000).unwrap());
        osd.show(first, MS(0));
        osd.show(second.clone(), MS(1000));
        assert_eq!(osd.current(MS(1100)), Some(second.clone()), "remplacé, jamais empilé");
        assert_eq!(osd.current(MS(2000)), Some(second), "la durée repart du second retour (1000 + 1500 > 2000)");
        assert_eq!(osd.current(MS(2500)), None);
    }

    #[test]
    fn given_a_message_that_expired_when_expired_then_it_reports_once_that_it_went() {
        let mut osd = Osd::new();
        osd.show(OsdMessage::skip(5_000_000).unwrap(), MS(0));
        assert!(!osd.expire(MS(1000)), "pas encore échu");
        assert!(osd.expire(OSD_DURATION), "vient de disparaître");
        assert!(!osd.expire(OSD_DURATION + MS(1)), "une seule fois");
        assert_eq!(osd.current(OSD_DURATION), None);
    }

    #[test]
    fn given_the_bitrate_shown_when_it_is_cleared_then_it_goes_at_once_and_another_message_stays() {
        let mut osd = Osd::new();
        osd.show(OsdMessage::debit(Some(4_000_000)), MS(0));
        assert!(osd.clear_debit(), "le débit disparaît sans attendre 1,5 s");
        assert_eq!(osd.current(MS(1)), None);
        assert!(!osd.clear_debit(), "une seule fois");
        let skip = OsdMessage::skip(5_000_000).unwrap();
        osd.show(skip.clone(), MS(0));
        assert!(!osd.clear_debit(), "un autre retour n'est pas touché");
        assert_eq!(osd.current(MS(1)), Some(skip));
    }

    #[test]
    fn given_a_message_when_cleared_then_it_goes_at_once_and_clearing_again_does_nothing() {
        let mut osd = Osd::new();
        osd.show(OsdMessage::skip(5_000_000).unwrap(), MS(0));
        assert!(osd.clear());
        assert_eq!(osd.current(MS(1)), None);
        assert!(!osd.clear());
    }

    #[test]
    fn given_an_audio_delay_message_when_described_then_sign_value_and_bound_are_exact() {
        let plus = OsdMessage::AudioDelay { ms: 100, bounded: false };
        assert_eq!((plus.kind(), plus.amount()), ("audio-delay-plus", 100));
        let minus = OsdMessage::AudioDelay { ms: -50, bounded: false };
        assert_eq!((minus.kind(), minus.amount()), ("audio-delay-minus", 50));
        let zero = OsdMessage::AudioDelay { ms: 0, bounded: false };
        assert_eq!((zero.kind(), zero.amount()), ("audio-delay-zero", 0));
        let plus_bound = OsdMessage::AudioDelay { ms: 5000, bounded: true };
        assert_eq!((plus_bound.kind(), plus_bound.amount()), ("audio-delay-plus-bound", 5000));
        let minus_bound = OsdMessage::AudioDelay { ms: -5000, bounded: true };
        assert_eq!((minus_bound.kind(), minus_bound.amount()), ("audio-delay-minus-bound", 5000));
    }
}
