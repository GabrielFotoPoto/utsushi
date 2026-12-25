//! Horloge de la lecture quand il y a du son : la position réellement entendue, ou son repli sur l'horloge du système quand
//! le son manque ou se fige. Commun aux moteurs Windows et macOS.

use utsushi_ui::ErrorKind;

use crate::audio::AudioControl;

/// Vitesses, en pour cent, où le son est joué. Au-delà la qualité ne tient plus : à 0,25x chaque fragment est rejoué
/// quatre fois, à 4x les trois quarts du signal sont sautés.
pub const AUDIBLE_RATES: std::ops::RangeInclusive<u32> = 50..=200;

/// Délai maximal sans progrès de l'horloge audio pendant la lecture avant de passer au repli mural.
const AUDIO_CLOCK_STALL_TIMEOUT_US: u64 = 500_000;

/// Écart de position sous lequel l'horloge du son n'a pas avancé : un fils muet la fait encore frémir de quelques
/// centaines de microsecondes, et chaque faux départ refigeait l'image 500 ms.
const AUDIO_CLOCK_MIN_PROGRESS_US: u64 = 2_000;

/// L'horloge du son avance par paliers (jusqu'à 60 ms à 2x), plus que le retard toléré d'une image : entre deux mesures
/// elle est estimée, sans dépasser la dernière de plus de ceci.
const AUDIO_CLOCK_MAX_ESTIMATE_US: i64 = 40_000;

#[derive(Default)]
pub struct AudioSyncState {
    /// Dernière position média publiée par l'horloge audio maître.
    pub(crate) last_audio_position_us: Option<i64>,
    /// Ancre du repli sans audio : `(position média, instant mural)` au moment de la bascule.
    fallback_since: Option<(i64, u64)>,
    /// Instant mural où la position audio a réellement progressé pour la dernière fois.
    last_progress_wall_us: Option<u64>,
    /// Instant mural de la mise en pause en cours : le repli ne doit pas avancer pendant ce temps.
    paused_at_wall_us: Option<u64>,
    /// Horloge audio silencieusement immobilisée : on utilise le repli tant qu'elle n'avance plus.
    stalled: bool,
    /// Dernière position publiée de l'époque : aucune bascule vers le repli ou retour audio ne la fait reculer.
    /// Le repli repart de ce plancher, ce qui borne à 500 ms un gel pendant le rattrapage après reprise.
    last_published_position_us: Option<i64>,
    /// Vitesse, en pour cent, de la dernière position audio suivie ; `None` : 1x.
    followed_rate: Option<i32>,
    /// Une mesure a été lue depuis la dernière coupure (remise à zéro, pause, son absent).
    has_measure: bool,
    /// L'horloge a avancé depuis : on peut estimer la suite. Sinon la mesure date peut-être d'avant la coupure.
    is_advancing: bool,
}

impl AudioSyncState {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn observe_paused(&mut self, now_wall_us: u64) {
        if self.paused_at_wall_us.is_none() {
            self.paused_at_wall_us = Some(now_wall_us);
        }
    }

    pub fn observe_unpaused(&mut self, now_wall_us: u64) {
        if let Some(paused_at) = self.paused_at_wall_us.take() {
            (self.has_measure, self.is_advancing) = (false, false);
            let paused_us = now_wall_us.saturating_sub(paused_at);
            if let Some((_, base_wall)) = &mut self.fallback_since {
                *base_wall = base_wall.saturating_add(paused_us);
            }
            if let Some(last_progress) = &mut self.last_progress_wall_us {
                *last_progress = last_progress.saturating_add(paused_us);
            }
        }
    }

    fn publish(&mut self, position: i64) -> i64 {
        let published = self.last_published_position_us.map_or(position, |last| last.max(position));
        self.last_published_position_us = Some(published);
        published
    }

    /// Horloge de référence : l'horloge audio maître quand elle est disponible et que le son joue à la vitesse
    /// demandée, sinon son repli ancré sur la dernière position audio connue, sinon `None` (le Pacer garde son horloge
    /// murale ancrée).
    pub fn master_clock_us(
        &mut self,
        audio: Option<&impl AudioControl>,
        requested_rate: i32,
        now_wall_us: u64,
    ) -> Option<i64> {
        let followed = self.followed_rate.unwrap_or(100);
        if requested_rate != audio.map_or(followed, AudioControl::rate_percent) {
            return None;
        }
        let Some((audio, position)) = audio.and_then(|audio| Some((audio, audio.clock_position_us()?))) else {
            self.stalled = false;
            self.last_progress_wall_us = None;
            (self.has_measure, self.is_advancing) = (false, false);
            return self.fallback_us(now_wall_us);
        };
        self.followed_rate = Some(requested_rate);
        if self.last_audio_position_us.is_none_or(|last| position.abs_diff(last) >= AUDIO_CLOCK_MIN_PROGRESS_US) {
            self.is_advancing = self.has_measure;
            self.last_audio_position_us = Some(position);
            self.last_progress_wall_us = Some(now_wall_us);
            self.stalled = false;
            self.fallback_since = None;
        } else if self.last_progress_wall_us.is_none() {
            self.last_progress_wall_us = Some(now_wall_us);
        }
        self.has_measure = true;
        if audio.clock_finished() {
            return self.fallback_us(now_wall_us);
        }
        let stalled = self
            .last_progress_wall_us
            .is_some_and(|last| now_wall_us.saturating_sub(last) >= AUDIO_CLOCK_STALL_TIMEOUT_US);
        if stalled {
            self.stalled = true;
            return self.fallback_us(now_wall_us);
        }
        self.fallback_since = None;
        Some(self.publish(position.saturating_add(self.since_measure_us(requested_rate, now_wall_us))))
    }

    /// Temps média écoulé depuis la dernière mesure, estimé et borné. Seulement au-dessus de 1x : à 1x et au ralenti, les
    /// paliers restent sous le retard toléré pour une image, et estimer rendait la cadence moins régulière.
    fn since_measure_us(&self, rate: i32, now_wall_us: u64) -> i64 {
        let Some(measured) = self.last_progress_wall_us.filter(|_| self.is_advancing && rate > 100) else {
            return 0;
        };
        let wall = i64::try_from(now_wall_us.saturating_sub(measured)).unwrap_or(i64::MAX);
        (wall.saturating_mul(i64::from(rate)) / 100).min(AUDIO_CLOCK_MAX_ESTIMATE_US)
    }

    fn fallback_us(&mut self, now_wall_us: u64) -> Option<i64> {
        let last = self.last_audio_position_us?;
        let floor = self.last_published_position_us.map_or(last, |published| published.max(last));
        let (base_position, base_wall) = *self.fallback_since.get_or_insert((floor, now_wall_us));
        let wall = i64::try_from(now_wall_us.saturating_sub(base_wall)).unwrap_or(i64::MAX);
        let elapsed = wall.saturating_mul(i64::from(self.followed_rate.unwrap_or(100))) / 100;
        Some(self.publish(base_position.saturating_add(elapsed)))
    }
}

/// Avance donnée au son quand il revient : le temps qu'il redémarre en silence pendant que l'image continue. Un
/// redémarrage mesuré à environ 150 ms sur une petite vidéo gelait l'image d'autant.
pub const REJOIN_LEAD_US: i64 = 400_000;

/// Délai entre la reprise demandée à la sortie et le premier son entendu : la reprise est demandée d'autant plus tôt.
/// L'écart avec ce délai est ce que l'image attend ou rattrape encore. Mesuré à environ 80 ms sur un PC Windows, et de 52
/// à 63 ms sur un Mac Apple Silicon, où 80 ms mettaient l'image jusqu'à 48 ms en retard : assez pour en jeter une.
#[cfg(not(target_os = "macos"))]
pub const OUTPUT_START_US: i64 = 80_000;
#[cfg(target_os = "macos")]
pub const OUTPUT_START_US: i64 = 60_000;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum MuteState {
    #[default]
    Audible,
    /// La vitesse appliquée est hors de [`AUDIBLE_RATES`].
    Muted,
    /// Le son est prêt, en pause, à `at_us`, et attend que l'image arrive à `due_us`. `past_damage` : il est parti
    /// au-delà d'un paquet bloquant, il ne doit pas revenir sur l'image.
    Rejoining { at_us: i64, due_us: i64, past_damage: bool },
}

/// Le son suit la vitesse appliquée dans [`AUDIBLE_RATES`] et se tait au-delà. À chaque changement il est préparé en
/// avance, en silence, et repart calé sur l'image sans l'arrêter : ce qui attendait dans la sortie (plus d'une seconde)
/// l'était à l'ancienne vitesse. La pause demandée par l'utilisateur, son volume et son muet ne sont pas touchés. Commun
/// aux deux moteurs.
#[derive(Debug, Default)]
pub struct SpeedMute {
    state: MuteState,
    /// La coupure a été dite et le son n'est pas revenu depuis.
    is_announced: bool,
}

impl SpeedMute {
    /// Vrai quand l'image ne doit pas suivre l'heure du son : il est coupé ou pas encore reparti.
    pub fn is_silent(&self) -> bool {
        self.state != MuteState::Audible
    }

    /// Où le son préparé attend l'image, s'il n'est pas encore reparti.
    #[cfg(target_os = "macos")]
    pub fn waiting_at_us(&self) -> Option<i64> {
        match self.state {
            MuteState::Rejoining { at_us, .. } => Some(at_us),
            MuteState::Audible | MuteState::Muted => None,
        }
    }

    /// L'état de pause à donner au son : celui de l'utilisateur, ou la pause forcée. À passer à tout ce qui reprend ou
    /// lance un son.
    pub fn paused(&self, user_paused: bool) -> bool {
        user_paused || self.is_silent()
    }

    /// Suit la vitesse appliquée, en pour cent. `position_us` : l'image montrée. Rend vrai quand le son vient d'être
    /// coupé : c'est le moment de le dire.
    pub fn follow(
        &mut self,
        percent: u32,
        position_us: i64,
        user_paused: bool,
        audio: Option<&mut impl AudioControl>,
        clock: &mut AudioSyncState,
    ) -> Result<bool, ErrorKind> {
        // Son perdu : son ancienne position ne doit pas servir de repli après un passage hors de 1x.
        if percent != 100 && audio.is_none() {
            clock.reset();
        }
        if !AUDIBLE_RATES.contains(&percent) {
            let was = std::mem::replace(&mut self.state, MuteState::Muted);
            let Some(audio) = audio else { return Ok(false) };
            if was != MuteState::Muted {
                audio.set_paused(true);
            }
            return Ok(!std::mem::replace(&mut self.is_announced, true));
        }
        let was_muted = self.state == MuteState::Muted;
        let rate = percent as i32;
        let Some(audio) = audio else {
            if was_muted {
                self.state = MuteState::Audible;
            }
            return Ok(false);
        };
        if !was_muted && audio.rate_percent() == rate {
            return Ok(false);
        }
        self.state = MuteState::Audible;
        // Sans cet oubli, l'image attendrait l'heure du son d'avant le changement.
        clock.reset();
        // La pause puis le saut avant toute reprise : le son gardé dans la sortie ne doit plus se faire entendre.
        audio.set_paused(true);
        audio.set_rate(rate);
        if user_paused {
            audio.seek(position_us)?;
            audio.set_paused(true);
            self.is_announced = false;
        } else {
            let at_us = self.lead(percent, position_us, None);
            audio.seek(at_us)?;
        }
        Ok(false)
    }

    /// Un son lancé ou replacé en avance sur l'image, à la position rendue : il attend, en pause, qu'elle le rejoigne.
    /// `floor_us` : position en deçà de laquelle le son ne doit pas repartir (paquet bloquant).
    pub fn lead(&mut self, percent: u32, position_us: i64, floor_us: Option<i64>) -> i64 {
        let scaled = |wall_us: i64| wall_us * i64::from(percent) / 100;
        let ahead_us = position_us.saturating_add(scaled(REJOIN_LEAD_US));
        let at_us = floor_us.map_or(ahead_us, |floor| ahead_us.max(floor));
        let due_us = at_us.saturating_sub(scaled(OUTPUT_START_US));
        self.state = MuteState::Rejoining { at_us, due_us, past_damage: at_us > ahead_us };
        at_us
    }

    /// Relance le son préparé quand l'image, à `media_us`, l'a rejoint.
    pub fn rejoin(&mut self, media_us: i64, audio: Option<&mut impl AudioControl>, clock: &mut AudioSyncState) {
        if let MuteState::Rejoining { due_us, .. } = self.state
            && media_us >= due_us
        {
            self.state = MuteState::Audible;
            self.is_announced = false;
            if let Some(audio) = audio {
                clock.reset();
                audio.set_paused(false);
            }
        }
    }

    /// Une pause ou un pas à pas avant que le son soit reparti : il revient sur l'image montrée, pas en avance.
    pub fn hold(&mut self, position_us: i64, audio: Option<&mut impl AudioControl>) -> Result<(), ErrorKind> {
        if matches!(self.state, MuteState::Rejoining { past_damage: false, .. }) {
            self.state = MuteState::Audible;
            self.is_announced = false;
            if let Some(audio) = audio {
                audio.seek(position_us)?;
            }
        }
        Ok(())
    }

    /// Un saut a déjà placé le son avec l'image : plus rien à attendre. Rend vrai s'il faut alors rétablir la pause de
    /// l'utilisateur sur le son.
    pub fn seeked(&mut self) -> bool {
        let was_rejoining = matches!(self.state, MuteState::Rejoining { .. });
        if was_rejoining {
            self.state = MuteState::Audible;
            self.is_announced = false;
        }
        was_rejoining
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use super::*;

    #[derive(Default)]
    struct Log(Vec<String>, Option<i32>);

    impl AudioControl for Log {
        fn set_paused(&mut self, paused: bool) {
            self.0.push(format!("pause {paused}"));
        }
        fn seek(&mut self, target_us: i64) -> Result<(), ErrorKind> {
            self.0.push(format!("saut {target_us}"));
            Ok(())
        }
        fn set_volume(&mut self, percent: i32) {
            self.0.push(format!("volume {percent}"));
        }
        fn set_rate(&mut self, percent: i32) {
            self.0.push(format!("vitesse {percent}"));
            self.1 = Some(percent);
        }
        fn rate_percent(&self) -> i32 {
            self.1.unwrap_or(100)
        }
        fn poll(&mut self, _file: &File) -> Result<(), ErrorKind> {
            Ok(())
        }
    }

    fn follow(mute: &mut SpeedMute, percent: u32, user_paused: bool, audio: &mut Log) -> (bool, Vec<String>) {
        let mut clock = AudioSyncState::default();
        let is_newly_muted = mute.follow(percent, 7_000, user_paused, Some(audio), &mut clock).expect("son");
        (is_newly_muted, std::mem::take(&mut audio.0))
    }

    fn rejoin(mute: &mut SpeedMute, media_us: i64, audio: &mut Log) -> Vec<String> {
        mute.rejoin(media_us, Some(audio), &mut AudioSyncState::default());
        std::mem::take(&mut audio.0)
    }

    fn target(percent: i64) -> i64 {
        7_000 + REJOIN_LEAD_US * percent / 100
    }

    fn resync(percent: i64) -> Vec<String> {
        vec!["pause true".into(), format!("vitesse {percent}"), format!("saut {}", target(percent))]
    }

    struct At(i64);

    impl AudioControl for At {
        fn set_paused(&mut self, _paused: bool) {}
        fn seek(&mut self, _target_us: i64) -> Result<(), ErrorKind> {
            Ok(())
        }
        fn set_volume(&mut self, _percent: i32) {}
        fn poll(&mut self, _file: &File) -> Result<(), ErrorKind> {
            Ok(())
        }
        fn clock_position_us(&self) -> Option<i64> {
            Some(self.0)
        }
    }

    /// Son perdu : après un passage hors de 1x, son ancienne position ne doit plus servir de repli, sinon l'image
    /// attend qu'un repli resté à 1x la rattrape.
    #[test]
    fn son_perdu_puis_autre_vitesse_l_ancienne_horloge_est_oubliee() {
        let (mut mute, mut clock) = (SpeedMute::default(), AudioSyncState::default());
        assert_eq!(clock.master_clock_us(Some(&At(1_000_000)), 100, 0), Some(1_000_000));
        mute.follow(100, 1_000_000, false, None::<&mut At>, &mut clock).expect("son");
        assert_eq!(clock.master_clock_us(None::<&At>, 100, 40_000), Some(1_000_000), "à 1x le repli continue");
        for percent in [25, 50, 125, 150, 200, 400] {
            let mut clock = AudioSyncState::default();
            clock.master_clock_us(Some(&At(1_000_000)), 100, 0);
            mute.follow(percent, 1_040_000, false, None::<&mut At>, &mut clock).expect("son");
            mute.follow(100, 121_040_000, false, None::<&mut At>, &mut clock).expect("son");
            assert_eq!(clock.master_clock_us(None::<&At>, 100, 60_000_000), None, "{percent} %");
        }
    }

    #[test]
    fn de_0_5x_a_2x_le_son_repart_a_la_vitesse_sans_annonce_et_quand_l_image_l_atteint() {
        for percent in [50_i64, 125, 150, 200] {
            let (mut mute, mut audio) = (SpeedMute::default(), Log::default());
            assert_eq!(follow(&mut mute, percent as u32, false, &mut audio), (false, resync(percent)));
            assert_eq!(follow(&mut mute, percent as u32, false, &mut audio), (false, vec![]), "rien de neuf");
            let due = target(percent) - OUTPUT_START_US * percent / 100;
            assert_eq!(rejoin(&mut mute, due - 1, &mut audio), Vec::<String>::new());
            assert_eq!(rejoin(&mut mute, due, &mut audio), ["pause false"]);
            assert!(!mute.is_silent());
        }
    }

    #[test]
    fn hors_de_0_5x_a_2x_le_son_est_coupe_une_fois_et_reste_coupe() {
        for percent in [25_u32, 49, 201, 400] {
            let (mut mute, mut audio) = (SpeedMute::default(), Log::default());
            assert_eq!(follow(&mut mute, percent, false, &mut audio), (true, vec!["pause true".to_string()]));
            assert_eq!(follow(&mut mute, 300, false, &mut audio), (false, vec![]));
            assert!(mute.paused(false), "une reprise ne réveille pas le son");
        }
    }

    #[test]
    fn revenu_dans_la_plage_le_son_repart_meme_a_la_vitesse_qu_il_avait() {
        let (mut mute, mut audio) = (SpeedMute::default(), Log::default());
        follow(&mut mute, 200, false, &mut audio);
        rejoin(&mut mute, i64::MAX, &mut audio);
        follow(&mut mute, 400, false, &mut audio);
        assert_eq!(follow(&mut mute, 200, false, &mut audio), (false, resync(200)));
        assert_eq!(follow(&mut mute, 100, false, &mut audio), (false, resync(100)));
    }

    #[test]
    fn en_pause_le_son_saute_sur_l_image_a_la_nouvelle_vitesse_et_reste_en_pause() {
        let (mut mute, mut audio) = (SpeedMute::default(), Log::default());
        let (_, calls) = follow(&mut mute, 150, true, &mut audio);
        assert_eq!(calls, ["pause true", "vitesse 150", "saut 7000", "pause true"]);
        assert!(!mute.paused(false) && mute.paused(true));
    }

    #[test]
    fn la_coupure_n_est_redite_qu_apres_un_son_reellement_revenu() {
        let (mut mute, mut audio) = (SpeedMute::default(), Log::default());
        assert!(follow(&mut mute, 400, false, &mut audio).0);
        follow(&mut mute, 100, false, &mut audio);
        assert!(!follow(&mut mute, 400, false, &mut audio).0, "le son n'était pas encore revenu");
        follow(&mut mute, 100, false, &mut audio);
        rejoin(&mut mute, i64::MAX, &mut audio);
        assert!(follow(&mut mute, 400, false, &mut audio).0);
    }

    #[test]
    fn une_pause_avant_la_reprise_ramene_le_son_sur_l_image_et_un_saut_annule_l_attente() {
        let (mut mute, mut audio) = (SpeedMute::default(), Log::default());
        follow(&mut mute, 200, false, &mut audio);
        mute.hold(9_000, Some(&mut audio)).expect("son");
        assert_eq!(std::mem::take(&mut audio.0), ["saut 9000"]);
        assert!(!mute.is_silent());

        follow(&mut mute, 100, false, &mut audio);
        assert!(mute.seeked());
        assert!(!mute.is_silent() && !mute.seeked());
    }

    #[test]
    fn sans_son_il_n_y_a_rien_a_dire() {
        let mut mute = SpeedMute::default();
        let mut clock = AudioSyncState::default();
        assert_eq!(mute.follow(400, 0, false, None::<&mut Log>, &mut clock), Ok(false));
        assert!(mute.paused(false), "un son qui démarrerait ensuite reste coupé");
        assert_eq!(mute.follow(100, 0, false, None::<&mut Log>, &mut clock), Ok(false));
        assert!(!mute.is_silent());
    }

    #[test]
    fn un_changement_de_vitesse_oublie_l_ancienne_horloge_du_son() {
        let (mut mute, mut audio) = (SpeedMute::default(), Log::default());
        let mut clock = AudioSyncState { last_audio_position_us: Some(1_000), ..Default::default() };
        mute.follow(150, 9_000, false, Some(&mut audio), &mut clock).expect("son");
        assert_eq!(clock.last_audio_position_us, None);
    }

    struct Heard(Option<i64>, i32);

    impl AudioControl for Heard {
        fn set_paused(&mut self, _paused: bool) {}
        fn seek(&mut self, _target_us: i64) -> Result<(), ErrorKind> {
            Ok(())
        }
        fn set_volume(&mut self, _percent: i32) {}
        fn rate_percent(&self) -> i32 {
            self.1
        }
        fn poll(&mut self, _file: &File) -> Result<(), ErrorKind> {
            Ok(())
        }
        fn clock_position_us(&self) -> Option<i64> {
            self.0
        }
    }

    #[test]
    fn l_image_suit_un_son_joue_a_la_meme_vitesse_et_le_repli_avance_a_cette_vitesse() {
        let mut clock = AudioSyncState::default();
        let heard = Heard(Some(1_000_000), 150);
        assert_eq!(clock.master_clock_us(Some(&heard), 100, 0), None, "le son ne joue pas à cette vitesse");
        assert_eq!(clock.master_clock_us(Some(&heard), 150, 0), Some(1_000_000));
        // Le son s'arrête (fin de piste, panne) : l'horloge continue à 1,5x.
        assert_eq!(clock.master_clock_us(None::<&Heard>, 150, 100_000), Some(1_000_000));
        assert_eq!(clock.master_clock_us(None::<&Heard>, 150, 300_000), Some(1_300_000));
        assert_eq!(
            clock.master_clock_us(None::<&Heard>, 100, 400_000),
            None,
            "le repli d'une autre vitesse ne vaut plus"
        );
    }

    /// Un fils muet : la sortie fait encore bouger sa position de quelques centaines de microsecondes. Ce n'est pas une
    /// reprise, l'image ne doit pas se refiger.
    #[test]
    fn une_horloge_qui_fremit_n_est_pas_une_reprise() {
        let mut clock = AudioSyncState::default();
        assert_eq!(estimate(&mut clock, Some(1_000_000), 100, 0), Some(1_000_000));
        assert_eq!(estimate(&mut clock, Some(1_000_000), 100, 600_000), Some(1_000_000), "gel détecté");
        assert_eq!(estimate(&mut clock, Some(1_000_000), 100, 700_000), Some(1_100_000));
        assert_eq!(estimate(&mut clock, Some(1_000_156), 100, 800_000), Some(1_200_000));
        assert_eq!(estimate(&mut clock, Some(1_000_400), 100, 900_000), Some(1_300_000));
        // Une vraie reprise, même par petits pas, rend la main au son.
        assert_eq!(estimate(&mut clock, Some(1_400_000), 100, 1_000_000), Some(1_400_000));
        assert_eq!(estimate(&mut clock, Some(1_401_500), 100, 1_010_000), Some(1_401_500));
        assert_eq!(estimate(&mut clock, Some(1_403_000), 100, 1_600_000), Some(1_403_000));
    }

    /// Position estimée à `wall_us`, l'horloge du son valant `position_us` (`None` : sortie perdue).
    fn estimate(clock: &mut AudioSyncState, position_us: Option<i64>, rate: i32, wall_us: u64) -> Option<i64> {
        clock.master_clock_us(Some(&Heard(position_us, rate)), rate, wall_us)
    }

    /// Une horloge par paliers de 60 ms (2x) : l'estimation avance entre deux mesures, sans reculer ni dépasser la
    /// dernière de plus de 40 ms.
    #[test]
    fn given_a_stepping_sound_clock_then_the_estimate_advances_without_going_back_or_past_40_ms() {
        for rate in [150, 200] {
            let mut clock = AudioSyncState::default();
            let step_us = 30_000_u64;
            let (mut last, mut seen) = (0, Vec::new());
            for tick in 0..60_u64 {
                let wall = tick * 5_000;
                let measure = i64::try_from(wall / step_us * step_us).expect("mesure") * i64::from(rate) / 100;
                let shown = estimate(&mut clock, Some(measure), rate, wall).expect("horloge");
                assert!(shown >= last, "{rate} : recul");
                assert!((0..=40_000).contains(&(shown - measure)), "{rate} : {shown} pour {measure}");
                last = shown;
                seen.push(shown);
            }
            seen.dedup();
            assert!(seen.len() > 30, "{rate} : l'estimation doit avancer entre les paliers, {}", seen.len());
        }
    }

    /// À 1x et au ralenti, rien n'est estimé : l'horloge est la mesure elle-même, par paliers.
    #[test]
    fn given_normal_speed_or_slower_then_the_clock_is_the_measure_itself() {
        for rate in [50, 100] {
            let mut clock = AudioSyncState::default();
            for tick in 0..60_u64 {
                let wall = tick * 5_000;
                let measure = i64::try_from(wall / 30_000 * 30_000).expect("mesure") * i64::from(rate) / 100;
                assert_eq!(estimate(&mut clock, Some(measure), rate, wall), Some(measure), "{rate} à {wall}");
            }
        }
    }

    /// 2x puis 0,5x sans remise à zéro : ni recul, ni saut de plus d'une mesure et de l'estimation.
    #[test]
    fn given_2x_then_half_speed_then_the_clock_never_goes_back_nor_jumps() {
        let mut clock = AudioSyncState::default();
        let (mut measure, mut last) = (0_i64, 0_i64);
        for tick in 0..90_u64 {
            let rate = if tick < 45 { 200 } else { 50 };
            if tick % 6 == 0 && tick > 0 {
                measure += 30_000 * i64::from(rate) / 100;
            }
            let shown = estimate(&mut clock, Some(measure), rate, tick * 5_000).expect("horloge");
            assert!(shown >= last, "recul au tour {tick}");
            assert!(shown - last <= 60_000, "saut au tour {tick} : {}", shown - last);
            assert!((0..=40_000).contains(&(shown - measure)), "tour {tick} : {shown} pour {measure}");
            last = shown;
        }
        assert_eq!(last, measure, "au ralenti, l'horloge a rejoint la mesure");
    }

    /// 1x, 2x puis 1x sans remise à zéro : ni recul, ni saut de plus d'une mesure et de l'estimation.
    #[test]
    fn given_1x_2x_1x_then_the_clock_never_goes_back_nor_jumps() {
        let mut clock = AudioSyncState::default();
        let (mut measure, mut last) = (0_i64, 0_i64);
        for tick in 0..90_u64 {
            let rate = if (30..60).contains(&tick) { 200 } else { 100 };
            if tick % 6 == 0 && tick > 0 {
                measure += 30_000 * i64::from(rate) / 100;
            }
            let shown = estimate(&mut clock, Some(measure), rate, tick * 5_000).expect("horloge");
            assert!(shown >= last, "recul au tour {tick}");
            assert!(shown - last <= 60_000, "saut au tour {tick} : {}", shown - last);
            assert!((0..=40_000).contains(&(shown - measure)), "tour {tick} : {shown} pour {measure}");
            last = shown;
        }
        assert_eq!(last, measure, "de retour à 1x, l'horloge a rejoint la mesure");
    }

    /// Une mesure qui tarde : l'estimation s'arrête à 40 ms de la dernière.
    #[test]
    fn given_a_late_measure_then_the_estimate_stops_40_ms_after_the_last_one() {
        let mut clock = AudioSyncState::default();
        estimate(&mut clock, Some(1_000_000), 200, 0);
        estimate(&mut clock, Some(1_060_000), 200, 30_000);
        assert_eq!(estimate(&mut clock, Some(1_060_000), 200, 40_000), Some(1_080_000));
        assert_eq!(estimate(&mut clock, Some(1_060_000), 200, 200_000), Some(1_100_000));
    }

    /// Pause, saut ou changement (horloge remise à zéro), sortie perdue : aucune estimation sur l'ancienne base.
    #[test]
    fn given_a_pause_a_reset_or_a_lost_output_then_nothing_is_estimated_from_the_old_base() {
        let playing = || {
            let mut clock = AudioSyncState::default();
            estimate(&mut clock, Some(1_000_000), 200, 0);
            estimate(&mut clock, Some(1_060_000), 200, 30_000);
            clock
        };
        let mut clock = playing();
        clock.observe_paused(30_000);
        clock.observe_unpaused(5_000_000);
        assert_eq!(estimate(&mut clock, Some(1_060_000), 200, 5_020_000), Some(1_060_000), "après la pause");
        assert_eq!(estimate(&mut clock, Some(1_060_000), 200, 5_030_000), Some(1_060_000));

        let mut clock = playing();
        clock.reset();
        assert_eq!(estimate(&mut clock, Some(9_000_000), 200, 40_000), Some(9_000_000), "après un saut");
        assert_eq!(estimate(&mut clock, Some(9_000_000), 200, 60_000), Some(9_000_000));

        let mut clock = playing();
        let lost = estimate(&mut clock, None, 200, 40_000).expect("repli");
        let back = estimate(&mut clock, Some(2_000_000), 200, 50_000).expect("son revenu");
        assert!(lost <= 1_100_000);
        assert_eq!((back, estimate(&mut clock, Some(2_000_000), 200, 70_000)), (2_000_000, Some(2_000_000)));
    }
}
