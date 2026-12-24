//! Horloge de la lecture quand il y a du son : la position réellement entendue, ou son repli sur l'horloge du système quand
//! le son manque ou se fige. Commun aux moteurs Windows et macOS.

use utsushi_ui::ErrorKind;

use crate::audio::AudioControl;

/// Délai maximal sans progrès de l'horloge audio pendant la lecture avant de passer au repli mural.
const AUDIO_CLOCK_STALL_TIMEOUT_US: u64 = 500_000;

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

    /// Horloge de référence : l'horloge audio maître à 1x quand elle est disponible, sinon son repli ancré
    /// sur la dernière position audio connue, sinon `None` (le Pacer garde son horloge murale ancrée).
    pub fn master_clock_us(
        &mut self,
        audio: Option<&impl AudioControl>,
        requested_rate: i32,
        now_wall_us: u64,
    ) -> Option<i64> {
        if requested_rate != 100 {
            return None;
        }
        let Some((audio, position)) = audio.and_then(|audio| Some((audio, audio.clock_position_us()?))) else {
            self.stalled = false;
            self.last_progress_wall_us = None;
            return self.fallback_us(now_wall_us);
        };
        if self.last_audio_position_us != Some(position) {
            self.last_audio_position_us = Some(position);
            self.last_progress_wall_us = Some(now_wall_us);
            self.stalled = false;
            self.fallback_since = None;
        } else if self.last_progress_wall_us.is_none() {
            self.last_progress_wall_us = Some(now_wall_us);
        }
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
        Some(self.publish(position))
    }

    fn fallback_us(&mut self, now_wall_us: u64) -> Option<i64> {
        let last = self.last_audio_position_us?;
        let floor = self.last_published_position_us.map_or(last, |published| published.max(last));
        let (base_position, base_wall) = *self.fallback_since.get_or_insert((floor, now_wall_us));
        let elapsed = i64::try_from(now_wall_us.saturating_sub(base_wall)).unwrap_or(i64::MAX);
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
    /// La vitesse appliquée n'est pas 1x.
    Muted,
    /// De retour à 1x : le son est prêt, en pause, à `at_us`, et attend que l'image y arrive.
    Rejoining { at_us: i64 },
}

/// Jusqu'à ce que le son sache changer de vitesse (lot S.8), il se tait hors de 1x et repart calé sur l'image, sans
/// l'arrêter. La pause demandée par l'utilisateur, son volume et son muet ne sont pas touchés. Commun aux deux moteurs.
#[derive(Debug, Default)]
pub struct SpeedMute {
    state: MuteState,
}

impl SpeedMute {
    /// Vrai quand l'image ne doit pas suivre l'heure du son : il est coupé ou pas encore reparti.
    pub fn is_silent(&self) -> bool {
        self.state != MuteState::Audible
    }

    /// L'état de pause à donner au son : celui de l'utilisateur, ou la pause forcée. À passer à tout ce qui reprend ou
    /// lance un son.
    pub fn paused(&self, user_paused: bool) -> bool {
        user_paused || self.is_silent()
    }

    /// Suit la vitesse appliquée, en pour cent. `position_us` : l'image montrée. Rend vrai quand un son audible vient
    /// d'être coupé : c'est le moment de le dire.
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
        if percent != 100 {
            let was = std::mem::replace(&mut self.state, MuteState::Muted);
            let Some(audio) = audio else { return Ok(false) };
            if was != MuteState::Muted {
                audio.set_paused(true);
            }
            return Ok(was == MuteState::Audible);
        }
        if self.state != MuteState::Muted {
            return Ok(false);
        }
        self.state = MuteState::Audible;
        let Some(audio) = audio else { return Ok(false) };
        // Sans cet oubli, l'image attendrait l'heure du son d'avant la coupure.
        clock.reset();
        // Le saut avant toute reprise : le son gardé depuis la coupure ne doit pas se faire entendre.
        if user_paused {
            audio.seek(position_us)?;
            audio.set_paused(true);
        } else {
            let at_us = position_us.saturating_add(REJOIN_LEAD_US);
            audio.seek(at_us)?;
            self.state = MuteState::Rejoining { at_us };
        }
        Ok(false)
    }

    /// Relance le son préparé quand l'image, à `media_us`, l'a rejoint.
    pub fn rejoin(&mut self, media_us: i64, audio: Option<&mut impl AudioControl>, clock: &mut AudioSyncState) {
        if let MuteState::Rejoining { at_us } = self.state
            && media_us >= at_us.saturating_sub(OUTPUT_START_US)
        {
            self.state = MuteState::Audible;
            if let Some(audio) = audio {
                clock.reset();
                audio.set_paused(false);
            }
        }
    }

    /// Une pause ou un pas à pas avant que le son soit reparti : il revient sur l'image montrée, pas en avance.
    pub fn hold(&mut self, position_us: i64, audio: Option<&mut impl AudioControl>) -> Result<(), ErrorKind> {
        if matches!(self.state, MuteState::Rejoining { .. }) {
            self.state = MuteState::Audible;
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
        }
        was_rejoining
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use super::*;

    #[derive(Default)]
    struct Log(Vec<String>);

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

    const TARGET: i64 = 7_000 + REJOIN_LEAD_US;

    #[test]
    fn hors_de_1x_le_son_est_coupe_une_fois_et_reste_coupe() {
        let (mut mute, mut audio) = (SpeedMute::default(), Log::default());
        assert_eq!(follow(&mut mute, 100, false, &mut audio), (false, vec![]));
        assert_eq!(follow(&mut mute, 200, false, &mut audio), (true, vec!["pause true".to_string()]));
        assert_eq!(follow(&mut mute, 150, false, &mut audio), (false, vec![]));
        assert!(mute.paused(false), "une reprise ne réveille pas le son");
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
        mute.follow(200, 1_040_000, false, None::<&mut At>, &mut clock).expect("son");
        mute.follow(100, 121_040_000, false, None::<&mut At>, &mut clock).expect("son");
        assert_eq!(clock.master_clock_us(None::<&At>, 100, 60_000_000), None);
    }

    #[test]
    fn au_retour_a_1x_le_son_se_prepare_en_avance_et_repart_quand_l_image_l_atteint() {
        let (mut mute, mut audio) = (SpeedMute::default(), Log::default());
        follow(&mut mute, 50, false, &mut audio);
        assert_eq!(follow(&mut mute, 100, false, &mut audio), (false, vec![format!("saut {TARGET}")]));
        assert!(mute.is_silent());
        assert_eq!(rejoin(&mut mute, TARGET - OUTPUT_START_US - 1, &mut audio), Vec::<String>::new());
        assert_eq!(rejoin(&mut mute, TARGET - OUTPUT_START_US, &mut audio), ["pause false"]);
        assert!(!mute.is_silent());
        assert_eq!(rejoin(&mut mute, TARGET + 1, &mut audio), Vec::<String>::new(), "une seule fois");
    }

    #[test]
    fn au_retour_a_1x_en_pause_le_son_saute_sur_l_image_et_reste_en_pause() {
        let (mut mute, mut audio) = (SpeedMute::default(), Log::default());
        follow(&mut mute, 50, false, &mut audio);
        let (_, calls) = follow(&mut mute, 100, true, &mut audio);
        assert_eq!(calls, ["saut 7000", "pause true"]);
        assert!(!mute.paused(false) && mute.paused(true));
    }

    #[test]
    fn repartir_hors_de_1x_avant_la_reprise_ne_redit_rien() {
        let (mut mute, mut audio) = (SpeedMute::default(), Log::default());
        follow(&mut mute, 200, false, &mut audio);
        follow(&mut mute, 100, false, &mut audio);
        assert_eq!(follow(&mut mute, 150, false, &mut audio), (false, vec!["pause true".to_string()]));
        assert_eq!(rejoin(&mut mute, i64::MAX, &mut audio), Vec::<String>::new());
    }

    #[test]
    fn une_pause_avant_la_reprise_ramene_le_son_sur_l_image_et_un_saut_annule_l_attente() {
        let (mut mute, mut audio) = (SpeedMute::default(), Log::default());
        follow(&mut mute, 200, false, &mut audio);
        follow(&mut mute, 100, false, &mut audio);
        mute.hold(9_000, Some(&mut audio)).expect("son");
        assert_eq!(std::mem::take(&mut audio.0), ["saut 9000"]);
        assert!(!mute.is_silent());

        follow(&mut mute, 200, false, &mut audio);
        follow(&mut mute, 100, false, &mut audio);
        assert!(mute.seeked());
        assert!(!mute.is_silent() && !mute.seeked());
    }

    #[test]
    fn sans_son_il_n_y_a_rien_a_dire() {
        let mut mute = SpeedMute::default();
        let mut clock = AudioSyncState::default();
        assert_eq!(mute.follow(200, 0, false, None::<&mut Log>, &mut clock), Ok(false));
        assert!(mute.paused(false), "un son qui démarrerait ensuite reste coupé");
        assert_eq!(mute.follow(100, 0, false, None::<&mut Log>, &mut clock), Ok(false));
        assert!(!mute.is_silent());
    }

    #[test]
    fn le_retour_a_1x_oublie_l_ancienne_horloge_du_son() {
        let (mut mute, mut audio) = (SpeedMute::default(), Log::default());
        let mut clock = AudioSyncState { last_audio_position_us: Some(1_000), ..Default::default() };
        mute.follow(200, 0, false, Some(&mut audio), &mut clock).expect("son");
        mute.follow(100, 9_000, false, Some(&mut audio), &mut clock).expect("son");
        assert_eq!(clock.last_audio_position_us, None);
    }
}
