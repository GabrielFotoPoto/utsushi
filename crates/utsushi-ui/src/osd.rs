//! Retours à l'écran (sous-lot 2.8, C63) : ce que la superposition montre et pendant combien de temps.
//!
//! Le texte lui-même n'est jamais fabriqué ici : le modèle ne donne que le **genre** et la **valeur** du retour
//! (`forward` et 5 pour « +5 s »), et l'interface (`ui/texts.slint`) les met en phrase dans la langue courante. Aucun
//! texte venu d'un fichier ne passe par ce module : il n'y a rien à interpréter, ni à journaliser.
//!
//! Un seul retour est montré à la fois : un second **remplace** le premier (pas d'empilement) et repart pour toute la
//! durée. Le module ne connaît ni l'horloge ni la fenêtre : l'appelant donne `now` et pose un minuteur.

use std::time::Duration;

/// Combien de temps un retour reste affiché (maquette de l'OSD, valeur validée).
pub const OSD_DURATION: Duration = Duration::from_millis(1500);

/// Un retour à l'écran. D'autres genres s'ajoutent ici (volume : sous-lot 2.13).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    /// Piste audio choisie, `index` sur `total` (rangs à partir de 1, lot M.1). L'intitulé de la piste, venu du fichier,
    /// est assaini avant d'arriver ici et accompagne le retour hors de ce type (texte brut, jamais interprété).
    AudioTrack { index: u8, total: u8 },
    /// Une seule piste audio lisible : rien ne change (lot M.1).
    SingleAudioTrack,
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
    pub fn kind(self) -> &'static str {
        match self {
            Self::Rate { bounded: true, .. } => "bound",
            Self::Rate { .. } => "rate",
            Self::Limited { .. } => "limited",
            OsdMessage::Skip { seconds } if seconds > 0 => "forward",
            OsdMessage::Skip { .. } => "back",
            OsdMessage::Debit { kbps: Some(_) } => "debit",
            OsdMessage::Debit { kbps: None } => "debit-unknown",
            Self::Volume { .. } => "volume",
            Self::Muted => "muted",
            Self::AudioTrack { .. } => "audio-track",
            Self::SingleAudioTrack => "audio-single",
        }
    }

    /// La valeur affichée, toujours positive (le signe est dans le genre) ; sans objet pour `debit-unknown`.
    pub fn amount(self) -> i32 {
        match self {
            Self::Rate { percent, .. } | Self::Limited { percent, .. } => percent,
            OsdMessage::Skip { seconds } => i32::try_from(seconds.unsigned_abs()).unwrap_or(i32::MAX),
            OsdMessage::Debit { kbps } => kbps.and_then(|kbps| i32::try_from(kbps).ok()).unwrap_or(0),
            Self::Volume { percent } => percent,
            Self::Muted | Self::SingleAudioTrack => 0,
            // Rang et total dans un seul entier : rang x 1000 + total (les deux tiennent dans un octet).
            Self::AudioTrack { index, total } => i32::from(index) * 1000 + i32::from(total),
        }
    }
}

/// Le retour en cours et l'instant où il disparaît.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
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
        self.shown = Some((message, now + OSD_DURATION));
    }

    /// Le retour à montrer à l'instant `now`, s'il y en a un.
    pub fn current(&self, now: Duration) -> Option<OsdMessage> {
        self.shown.filter(|(_, until)| now < *until).map(|(message, _)| message)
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
    fn given_an_audio_track_choice_when_described_then_rank_and_total_are_packed_in_the_amount() {
        let message = OsdMessage::AudioTrack { index: 2, total: 3 };
        assert_eq!((message.kind(), message.amount()), ("audio-track", 2003));
        let extreme = OsdMessage::AudioTrack { index: u8::MAX, total: u8::MAX };
        assert_eq!(extreme.amount(), 255_255);
        let single = OsdMessage::SingleAudioTrack;
        assert_eq!((single.kind(), single.amount()), ("audio-single", 0));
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
        osd.show(message, MS(1000));
        assert_eq!(osd.current(MS(1000)), Some(message));
        assert_eq!(osd.current(MS(1000) + OSD_DURATION - MS(1)), Some(message));
        assert_eq!(osd.current(MS(1000) + OSD_DURATION), None, "échu à la durée exacte");
    }

    #[test]
    fn given_two_quick_messages_when_shown_then_the_second_replaces_the_first_and_restarts_the_duration() {
        let mut osd = Osd::new();
        let (first, second) = (OsdMessage::skip(5_000_000).unwrap(), OsdMessage::skip(-5_000_000).unwrap());
        osd.show(first, MS(0));
        osd.show(second, MS(1000));
        assert_eq!(osd.current(MS(1100)), Some(second), "remplacé, jamais empilé");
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
        osd.show(skip, MS(0));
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
}
