//! Le son d'une lecture : la piste choisie, le fil qui la joue et l'horloge que l'image suit. Une faute du son n'arrête jamais
//! la vidéo : elle devient un avis.

use std::collections::VecDeque;
use std::fs::File;
use std::sync::Arc;

use utsushi_ipc::ProbeInfo;
use utsushi_ui::ErrorKind;

use crate::audio::{AudioControl, AudioThread};
use crate::audio_sync::{AUDIBLE_RATES, AudioSyncState, SpeedMute};
use crate::piste_audio::{AudioRetry, AudioStart, AudioTracks, NextTrack, SKIPPED_NOTICE, plan_audio};

/// Ce que le son annonce à l'interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SoundEvent {
    /// La vidéo continue sans ce son, ou avec un autre.
    Notice(ErrorKind),
    /// La piste `index` sur `total` joue, à la demande de l'utilisateur.
    Switched { index: u8, total: u8, label: String },
    /// Aucune autre piste lisible.
    SingleTrack,
    /// Le son vient d'être coupé : la vitesse appliquée, `percent`, n'est pas 1x.
    Muted { percent: i32 },
}

pub struct Sound<S = AudioThread> {
    file: Arc<File>,
    player: Option<S>,
    retry: AudioRetry<S>,
    tracks: AudioTracks,
    /// Rang, dans `tracks`, de la piste demandée et pas encore obtenue.
    pending_switch: Option<usize>,
    /// Rang de la dernière piste voulue, demandée pendant qu'une autre bascule attendait.
    queued_switch: Option<usize>,
    /// L'image montrée, ou la cible du dernier saut : une piste qui n'a plus de son reprend là.
    shown_us: i64,
    /// La vidéo est finie : le son se tait jusqu'au prochain saut.
    is_finished: bool,
    clock: AudioSyncState,
    /// Coupe le son hors de 1x, puis le fait rejoindre l'image.
    speed_mute: SpeedMute,
    is_paused: bool,
    volume: i32,
    /// Vitesse appliquée, en pour cent.
    rate: i32,
    events: VecDeque<SoundEvent>,
}

impl<S: AudioControl> Sound<S> {
    /// Choisit la piste d'après la sonde et la lance avec `spawn`. Sans piste lisible, il n'y a que des avis.
    pub fn start(
        file: Arc<File>,
        info: &ProbeInfo,
        volume: i32,
        is_paused: bool,
        spawn: impl FnMut(AudioStart) -> Result<S, ErrorKind> + 'static,
    ) -> Sound<S> {
        let plan = plan_audio(&info.tracks);
        let mut sound = Sound {
            file,
            player: None,
            retry: AudioRetry::new(plan.candidates, plan.default_skipped, Box::new(spawn)),
            tracks: AudioTracks::from_probe(&info.tracks),
            pending_switch: None,
            queued_switch: None,
            shown_us: 0,
            is_finished: false,
            clock: AudioSyncState::default(),
            speed_mute: SpeedMute::default(),
            is_paused,
            volume,
            rate: 100,
            events: VecDeque::new(),
        };
        if plan.none_readable {
            sound.events.push_back(SoundEvent::Notice(ErrorKind::UnsupportedAudio));
        } else if sound.retry.remaining() > 0 && !sound.start_next_track(0, plan.default_skipped) {
            sound.events.push_back(SoundEvent::Notice(ErrorKind::AudioStopped));
        }
        sound
    }

    /// Lance la première piste restante qui démarre. `is_notice_due` : ce n'est pas la piste par défaut.
    fn start_next_track(&mut self, start_us: i64, is_notice_due: bool) -> bool {
        self.player = self.retry.next(start_us, self.speed_mute.paused(self.is_paused), self.volume);
        if !is_notice_due {
            self.retry.notice_given();
        }
        if let (Some(_), Some(rank)) = (&self.player, self.retry.last_rank()) {
            self.tracks.set_active_rank(rank);
        }
        self.player.is_some()
    }

    /// Fait avancer le son et rend ce qu'il y a à dire. `position_us` : l'image montrée, où une autre piste reprendrait.
    pub fn poll(&mut self, position_us: i64) -> Option<SoundEvent> {
        self.shown_us = position_us;
        if let Some(player) = &mut self.player {
            match player.poll(&self.file) {
                Ok(()) => {
                    let has_played = player.blocks_received() > 0;
                    let answer = player.take_track_result();
                    if let Some(answer) = answer {
                        self.on_switch_answer(answer);
                    }
                    if has_played && self.retry.notice_due() {
                        self.retry.notice_given();
                        self.events.push_back(SoundEvent::Notice(SKIPPED_NOTICE));
                    }
                }
                Err(kind) => {
                    let has_played = player.blocks_received() > 0;
                    self.on_failure(kind, has_played, position_us);
                }
            }
        }
        self.events.pop_front()
    }

    /// Refusée avant d'avoir joué, la piste laisse sa place à la suivante ; tombée ensuite, elle laisse la vidéo muette.
    fn on_failure(&mut self, kind: ErrorKind, has_played: bool, position_us: i64) {
        self.player = None;
        self.pending_switch = None;
        self.queued_switch = None;
        // Une piste de secours part de l'image montrée : elle n'a pas à attendre comme le son préparé en avance.
        self.speed_mute.seeked();
        if has_played || !self.start_next_track(position_us, true) {
            self.events.push_back(SoundEvent::Notice(kind));
        }
    }

    fn on_switch_answer(&mut self, answer: Result<u32, ErrorKind>) {
        let Some(wanted) = self.pending_switch.take() else { return };
        match answer {
            Ok(_) => {
                self.tracks.set_active(wanted);
                if let Some(entry) = self.tracks.entries().get(wanted) {
                    let small = |count: usize| u8::try_from(count).unwrap_or(u8::MAX);
                    let (index, total) = (small(wanted + 1), small(self.tracks.len()));
                    self.events.push_back(SoundEvent::Switched { index, total, label: entry.label.clone() });
                }
            }
            Err(kind) => {
                // Un refus du décodeur vaut pour toujours ; un échec de transport ne dit rien de la piste.
                if kind == ErrorKind::UnsupportedAudio {
                    self.tracks.mark_unreadable(wanted);
                }
                self.events.push_back(SoundEvent::Notice(kind));
            }
        }
        // Un fils arrêté refuserait aussi la suivante : un seul avis.
        let queued = self.queued_switch.take().filter(|_| answer != Err(ErrorKind::AudioStopped));
        if let Some(next) = queued.filter(|&next| Some(next) != self.tracks.active()) {
            self.ask_for(next);
        }
    }

    /// Passe à la piste lisible suivante, en cycle. Sans effet tant que rien n'a joué ; pendant qu'une demande attend,
    /// la piste voulue est retenue et demandée à sa réponse.
    pub fn next_track(&mut self) {
        if self.tracks.is_empty() {
            return;
        }
        let mut from_last_wanted = self.tracks.clone();
        if let Some(last) = self.queued_switch.or(self.pending_switch) {
            from_last_wanted.set_active(last);
        }
        let wanted = match from_last_wanted.next() {
            NextTrack::Single => return self.events.push_back(SoundEvent::SingleTrack),
            NextTrack::To(wanted) => wanted,
        };
        if self.pending_switch.is_some() {
            self.queued_switch = Some(wanted);
        } else if self.player.as_ref().is_some_and(|player| player.blocks_received() > 0 || player.has_ended()) {
            // Une piste finie sans avoir rien donné (saut au-delà de sa fin) se quitte aussi.
            self.ask_for(wanted);
        }
    }

    fn ask_for(&mut self, wanted: usize) {
        let track_id = self.tracks.entries().get(wanted).and_then(|entry| entry.track_id);
        if let (Some(player), Some(track_id)) = (&mut self.player, track_id) {
            // Un son préparé en avance après un changement de vitesse : la nouvelle piste attend au même endroit.
            player.select_track_at(track_id, self.speed_mute.waiting_at_us().unwrap_or(self.shown_us));
            self.pending_switch = Some(wanted);
        }
    }

    pub fn set_paused(&mut self, is_paused: bool) {
        self.is_paused = is_paused;
        if let Some(player) = self.player.as_mut().filter(|_| !self.is_finished) {
            player.set_paused(self.speed_mute.paused(is_paused));
        }
    }

    /// La dernière image est passée. Coupé par la vitesse, le son ne revient plus avant un saut.
    pub fn finish(&mut self) {
        self.is_finished = !AUDIBLE_RATES.contains(&self.rate.unsigned_abs());
    }

    pub fn set_volume(&mut self, percent: i32) {
        self.volume = percent;
        if let Some(player) = &mut self.player {
            player.set_volume(percent);
        }
    }

    pub fn seek(&mut self, target_us: i64) {
        self.shown_us = target_us;
        self.clock.reset();
        let was_finished = std::mem::take(&mut self.is_finished);
        let was_rejoining = self.speed_mute.seeked();
        let Some(player) = &mut self.player else { return };
        if let Err(kind) = player.seek(target_us) {
            return self.on_failure(kind, true, target_us);
        }
        // Après le saut, qui vide la sortie : elle rejouerait sinon ce qu'elle gardait.
        if was_finished || was_rejoining {
            player.set_paused(self.speed_mute.paused(self.is_paused));
        }
    }

    /// Suit la vitesse appliquée : hors de [`AUDIBLE_RATES`] le son est coupé, et [`SoundEvent::Muted`] le dit une fois.
    /// Dans la plage, il se prépare à cette vitesse devant l'image, à `position_us`, et attend [`Sound::rejoin`].
    pub fn set_rate(&mut self, percent: i32, position_us: i64) {
        self.rate = percent;
        let is_held = self.is_paused || self.is_finished;
        let applied = percent.unsigned_abs();
        match self.speed_mute.follow(applied, position_us, is_held, self.player.as_mut(), &mut self.clock) {
            Ok(true) => self.events.push_back(SoundEvent::Muted { percent }),
            Ok(false) => {}
            Err(kind) => self.on_failure(kind, true, position_us),
        }
    }

    /// Relance le son préparé quand l'image, à `media_us`, l'a rejoint.
    pub fn rejoin(&mut self, media_us: i64) {
        self.speed_mute.rejoin(media_us, self.player.as_mut(), &mut self.clock);
    }

    /// Avant une pause : un son préparé en avance revient sur l'image montrée.
    pub fn hold(&mut self, position_us: i64) {
        if let Err(kind) = self.speed_mute.hold(position_us, self.player.as_mut()) {
            self.on_failure(kind, true, position_us);
        }
    }

    /// L'heure du son que l'image doit suivre ; `None` : l'horloge du système.
    pub fn clock_us(&mut self, now_us: u64) -> Option<i64> {
        if self.speed_mute.is_silent() {
            return None;
        }
        if self.is_paused {
            self.clock.observe_paused(now_us);
            return None;
        }
        self.clock.observe_unpaused(now_us);
        self.clock.master_clock_us(self.player.as_ref(), self.rate, now_us)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use utsushi_ipc::{Codec, Container, Title, TrackInfo, TrackKind};

    use crate::audio_sync::{OUTPUT_START_US, REJOIN_LEAD_US};

    use super::*;

    /// Ce que le faux lecteur a reçu, et ce qu'il doit répondre.
    #[derive(Default)]
    struct Script {
        log: Vec<String>,
        failure: Option<ErrorKind>,
        answer: Option<Result<u32, ErrorKind>>,
        blocks: u64,
        position: Option<i64>,
        /// Vitesse reçue par le lecteur en cours, en pour cent ; `None` : 1x.
        rate: Option<i32>,
        /// Le lecteur a tout lu.
        ended: bool,
        /// Image montrée donnée à la dernière demande de piste.
        shown: Option<i64>,
    }

    #[derive(Clone, Default)]
    struct Fake(Rc<RefCell<Script>>);

    impl Fake {
        fn log(&self, line: String) {
            self.0.borrow_mut().log.push(line);
        }

        fn take_log(&self) -> Vec<String> {
            std::mem::take(&mut self.0.borrow_mut().log)
        }
    }

    impl AudioControl for Fake {
        fn set_paused(&mut self, paused: bool) {
            self.log(format!("pause {paused}"));
        }
        fn seek(&mut self, target_us: i64) -> Result<(), ErrorKind> {
            self.log(format!("saut {target_us}"));
            Ok(())
        }
        fn set_volume(&mut self, percent: i32) {
            self.log(format!("volume {percent}"));
        }
        fn set_rate(&mut self, percent: i32) {
            self.log(format!("vitesse {percent}"));
            self.0.borrow_mut().rate = Some(percent);
        }
        fn rate_percent(&self) -> i32 {
            self.0.borrow().rate.unwrap_or(100)
        }
        fn poll(&mut self, _file: &File) -> Result<(), ErrorKind> {
            self.0.borrow_mut().failure.take().map_or(Ok(()), Err)
        }
        fn clock_position_us(&self) -> Option<i64> {
            self.0.borrow().position
        }
        fn blocks_received(&self) -> u64 {
            self.0.borrow().blocks
        }
        fn select_track(&mut self, track_id: u32) {
            self.log(format!("piste {track_id}"));
        }
        fn take_track_result(&mut self) -> Option<Result<u32, ErrorKind>> {
            self.0.borrow_mut().answer.take()
        }
        fn select_track_at(&mut self, track_id: u32, shown_us: i64) {
            self.0.borrow_mut().shown = Some(shown_us);
            self.select_track(track_id);
        }
        fn has_ended(&self) -> bool {
            self.0.borrow().ended
        }
    }

    fn track(track_id: u32, codec: Codec) -> TrackInfo {
        let plain = TrackInfo::basic(TrackKind::Audio, None, Title::default());
        TrackInfo { codec, track_id, channels: 2, sample_rate: 48_000, default: track_id == 1, ..plain }
    }

    fn sound(tracks: &[TrackInfo]) -> (Sound<Fake>, Fake) {
        let info = ProbeInfo {
            container: Container::Mp4,
            duration_ms: 10_000,
            video: None,
            tracks: tracks.to_vec(),
            chapters: Vec::new(),
        };
        let fake = Fake::default();
        let player = fake.clone();
        let file = Arc::new(File::open(std::env::current_exe().unwrap()).unwrap());
        let sound = Sound::start(file, &info, 80, false, move |start: AudioStart| {
            // Un nouveau lecteur part à 1x.
            player.0.borrow_mut().rate = None;
            let paused = if start.paused { " en pause" } else { "" };
            player.log(format!("lance {:?} à {} volume {}{paused}", start.track_id, start.start_us, start.volume));
            Ok(player.clone())
        });
        (sound, fake)
    }

    fn events(sound: &mut Sound<Fake>) -> Vec<SoundEvent> {
        std::iter::from_fn(|| sound.poll(700)).collect()
    }

    #[test]
    fn une_piste_refusee_laisse_sa_place_a_la_suivante_avec_un_seul_avis() {
        let (mut sound, fake) = sound(&[track(1, Codec::Aac), track(2, Codec::Flac)]);
        assert_eq!((events(&mut sound), sound.tracks.active()), (vec![], Some(0)));
        fake.0.borrow_mut().failure = Some(ErrorKind::UnsupportedAudio);
        assert_eq!((events(&mut sound), sound.tracks.active()), (vec![], Some(1)));
        assert_eq!(fake.take_log(), ["lance Some(1) à 0 volume 80", "lance Some(2) à 700 volume 80"]);
        fake.0.borrow_mut().blocks = 1;
        assert_eq!(events(&mut sound), [SoundEvent::Notice(SKIPPED_NOTICE)]);
        assert_eq!(events(&mut sound), []);
        // Elle a joué : sa panne laisse la vidéo muette.
        fake.0.borrow_mut().failure = Some(ErrorKind::AudioStopped);
        assert_eq!(events(&mut sound), [SoundEvent::Notice(ErrorKind::AudioStopped)]);
        assert!(sound.player.is_none() && fake.take_log().is_empty());
    }

    #[test]
    fn la_piste_par_defaut_ne_donne_aucun_avis_et_un_fichier_sans_piste_lisible_un_seul() {
        let (mut readable, fake) = sound(&[track(1, Codec::Aac)]);
        events(&mut readable);
        fake.0.borrow_mut().blocks = 1;
        assert_eq!(events(&mut readable), []);

        let (mut unreadable, fake) = sound(&[track(1, Codec::Opus)]);
        assert_eq!(events(&mut unreadable), [SoundEvent::Notice(ErrorKind::UnsupportedAudio)]);
        assert!(fake.take_log().is_empty(), "aucun fils lancé");

        let (mut silent, _) = sound(&[]);
        assert_eq!(events(&mut silent), []);
        silent.next_track();
        assert_eq!(events(&mut silent), []);
    }

    #[test]
    fn la_piste_suivante_attend_la_reponse_et_un_refus_garde_la_precedente() {
        let (mut sound, fake) = sound(&[track(1, Codec::Aac), track(2, Codec::Flac), track(3, Codec::Mp3)]);
        events(&mut sound);
        fake.take_log();
        sound.next_track();
        assert!(fake.take_log().is_empty(), "rien n'a encore joué");
        fake.0.borrow_mut().blocks = 1;
        sound.next_track();
        sound.next_track();
        assert_eq!(fake.take_log(), ["piste 2"], "une demande à la fois");
        fake.0.borrow_mut().answer = Some(Err(ErrorKind::UnsupportedAudio));
        assert_eq!(events(&mut sound), [SoundEvent::Notice(ErrorKind::UnsupportedAudio)]);
        assert_eq!(sound.tracks.active(), Some(0));
        sound.next_track();
        assert_eq!(fake.take_log(), ["piste 3"], "la piste refusée n'est plus proposée");
        fake.0.borrow_mut().answer = Some(Ok(3));
        assert!(matches!(events(&mut sound)[..], [SoundEvent::Switched { index: 3, total: 3, .. }]));
        assert_eq!(sound.tracks.active(), Some(2));
    }

    /// Piste finie avant l'image, sans un seul bloc : on la quitte quand même, et la suivante reçoit l'image montrée.
    #[test]
    fn une_piste_finie_sans_avoir_rien_donne_se_quitte_a_la_position_montree() {
        let (mut sound, fake) = sound(&[track(1, Codec::Aac), track(2, Codec::Flac)]);
        fake.take_log();
        fake.0.borrow_mut().ended = true;
        assert_eq!(events(&mut sound), []);
        sound.next_track();
        assert_eq!((fake.take_log(), fake.0.borrow().shown), (vec!["piste 2".to_string()], Some(700)));
    }

    /// Un saut demandé juste avant la bascule : la piste reprend à sa cible, pas à l'image d'avant.
    #[test]
    fn apres_un_saut_la_piste_reprend_a_la_cible() {
        let (mut sound, fake) = sound(&[track(1, Codec::Aac), track(2, Codec::Flac)]);
        fake.0.borrow_mut().blocks = 1;
        events(&mut sound);
        sound.seek(23_000_000);
        sound.next_track();
        assert_eq!(fake.0.borrow().shown, Some(23_000_000));
    }

    /// Vitesse tout juste changée : le son attend en avance de l'image, la nouvelle piste doit attendre au même endroit.
    #[test]
    fn pendant_le_retour_apres_un_changement_de_vitesse_la_piste_reprend_en_avance() {
        let (mut sound, fake) = sound(&[track(1, Codec::Aac), track(2, Codec::Flac)]);
        fake.0.borrow_mut().blocks = 1;
        events(&mut sound);
        sound.set_rate(150, 1_000_000);
        events(&mut sound);
        sound.next_track();
        assert_eq!(fake.0.borrow().shown, Some(1_000_000 + REJOIN_LEAD_US * 150 / 100));
    }

    #[test]
    fn deux_demandes_coup_sur_coup_finissent_sur_la_derniere_piste_voulue() {
        let (mut sound, fake) = sound(&[track(1, Codec::Aac), track(2, Codec::Flac), track(3, Codec::Mp3)]);
        fake.0.borrow_mut().blocks = 1;
        events(&mut sound);
        fake.take_log();
        sound.next_track();
        sound.next_track();
        assert_eq!(fake.take_log(), ["piste 2"], "une demande à la fois");
        fake.0.borrow_mut().answer = Some(Ok(2));
        events(&mut sound);
        assert_eq!(fake.take_log(), ["piste 3"]);
        fake.0.borrow_mut().answer = Some(Ok(3));
        assert!(matches!(events(&mut sound)[..], [SoundEvent::Switched { index: 3, total: 3, .. }]));
        assert_eq!((sound.pending_switch, sound.tracks.active()), (None, Some(2)));
        assert!(fake.take_log().is_empty(), "rien de plus");
    }

    /// Autant de demandes que de pistes : retour à la piste demandée en premier, sans seconde bascule.
    #[test]
    fn un_tour_complet_pendant_une_bascule_ne_demande_rien_de_plus() {
        let (mut sound, fake) = sound(&[track(1, Codec::Aac), track(2, Codec::Flac)]);
        fake.0.borrow_mut().blocks = 1;
        events(&mut sound);
        fake.take_log();
        for _ in 0..3 {
            sound.next_track();
        }
        fake.0.borrow_mut().answer = Some(Ok(2));
        events(&mut sound);
        assert_eq!((fake.take_log(), sound.tracks.active()), (vec!["piste 2".to_string()], Some(1)));
    }

    /// Le fils accepte une bascule après la fin : un refus est un vrai refus, dit sans saut ni seconde demande.
    #[test]
    fn un_fils_du_son_arrete_est_dit_aussitot() {
        let (mut sound, fake) = sound(&[track(1, Codec::Aac), track(2, Codec::Flac)]);
        fake.0.borrow_mut().blocks = 1;
        events(&mut sound);
        fake.take_log();
        sound.next_track();
        fake.0.borrow_mut().answer = Some(Err(ErrorKind::AudioStopped));
        assert_eq!(events(&mut sound), [SoundEvent::Notice(ErrorKind::AudioStopped)]);
        assert_eq!(fake.take_log(), ["piste 2"]);
        assert_eq!((sound.pending_switch, sound.tracks.active()), (None, Some(0)));
    }

    /// Ce que reçoit le lecteur quand le son doit repartir à `percent`, l'image étant à `position_us` : la pause, puis le
    /// saut, avant toute reprise.
    fn resync(percent: i32, position_us: i64) -> Vec<String> {
        let at_us = position_us + REJOIN_LEAD_US * i64::from(percent) / 100;
        vec!["pause true".into(), format!("vitesse {percent}"), format!("saut {at_us}")]
    }

    /// Une vitesse sans son : le film fini, il ne doit pas repartir au retour à 1x, seulement après un saut.
    #[test]
    fn en_accelere_le_son_ne_continue_pas_apres_la_derniere_image() {
        let (mut sound, fake) = sound(&[track(1, Codec::Aac)]);
        fake.take_log();
        sound.finish();
        assert!(fake.take_log().is_empty(), "à la vitesse normale, il finit avec le film");
        sound.set_rate(400, 0);
        sound.finish();
        sound.set_paused(true);
        sound.set_paused(false);
        assert_eq!(fake.take_log(), ["pause true"]);
        sound.seek(0);
        assert_eq!(fake.take_log(), ["saut 0", "pause true"], "toujours à 4x : il reste coupé");
        sound.finish();
        sound.set_rate(100, 0);
        sound.rejoin(i64::MAX);
        let held = ["pause true", "vitesse 100", "saut 0", "pause true"];
        assert_eq!(fake.take_log(), held, "le film fini, il ne repart pas avec la vitesse normale");
        sound.seek(0);
        assert_eq!(fake.take_log(), ["saut 0", "pause false"]);
    }

    /// De 0,5x à 2x le son finit avec le film, comme à 1x, et obéit encore à la pause.
    #[test]
    fn a_une_vitesse_audible_le_son_finit_avec_le_film() {
        for rate in [50, 200] {
            let (mut sound, fake) = sound(&[track(1, Codec::Aac)]);
            sound.set_rate(rate, 0);
            sound.rejoin(i64::MAX);
            fake.take_log();
            sound.finish();
            assert!(fake.take_log().is_empty(), "{rate}");
            sound.set_paused(true);
            assert_eq!(fake.take_log(), ["pause true"], "{rate}");
        }
    }

    /// Au retour à 1x, le son est préparé en avance ; l'image garde l'horloge du système jusqu'à l'avoir rejoint.
    #[test]
    fn l_image_suit_le_son_sauf_en_pause_ou_quand_il_est_coupe() {
        let (mut sound, fake) = sound(&[track(1, Codec::Aac)]);
        fake.take_log();
        assert_eq!(sound.clock_us(0), None, "rien n'a encore joué");
        fake.0.borrow_mut().position = Some(1_000);
        assert_eq!(sound.clock_us(10), Some(1_000));
        sound.set_paused(true);
        assert_eq!(sound.clock_us(20), None);
        sound.set_paused(false);
        sound.set_rate(300, 5_000);
        assert_eq!(sound.clock_us(30), None);
        sound.set_rate(400, 6_000);
        sound.set_rate(100, 9_000);
        sound.set_rate(100, 9_500);
        let mut expected = vec!["pause true".to_string(), "pause false".into(), "pause true".into()];
        expected.extend(resync(100, 9_000));
        assert_eq!(fake.take_log(), expected, "préparé une seule fois");
        let target = 9_000 + REJOIN_LEAD_US;
        fake.0.borrow_mut().position = Some(target);
        assert_eq!(sound.clock_us(40), None, "pas encore rejoint");
        sound.rejoin(9_000);
        assert!(fake.take_log().is_empty());
        sound.rejoin(target);
        assert_eq!(fake.take_log(), ["pause false"]);
        assert_eq!(sound.clock_us(50), Some(target));
    }

    /// De 0,5x à 2x : le son repart à la vitesse, sans rien dire, et l'image suit son heure dès qu'elle l'a rejoint.
    #[test]
    fn de_0_5x_a_2x_le_son_prend_la_vitesse_et_l_image_le_suit() {
        for rate in [50, 125, 150, 200] {
            let (mut sound, fake) = sound(&[track(1, Codec::Aac)]);
            fake.take_log();
            sound.set_rate(rate, 9_000);
            sound.set_rate(rate, 9_500);
            assert_eq!(fake.take_log(), resync(rate, 9_000), "{rate} : préparé une seule fois");
            fake.0.borrow_mut().position = Some(700_000);
            assert_eq!(sound.clock_us(0), None, "{rate} : pas encore rejoint");
            let due_us = 9_000 + (REJOIN_LEAD_US - OUTPUT_START_US) * i64::from(rate) / 100;
            sound.rejoin(due_us - 1);
            assert!(fake.take_log().is_empty(), "{rate}");
            sound.rejoin(due_us);
            assert_eq!(fake.take_log(), ["pause false"], "{rate}");
            assert_eq!(sound.clock_us(10), Some(700_000), "{rate}");
            assert_eq!(events(&mut sound), [], "{rate} : aucun message");
        }
    }

    // --- Le son coupé en dehors de 0,5x à 2x (#69) ------------------------------------------------------------------

    fn muted(percent: i32) -> SoundEvent {
        SoundEvent::Muted { percent }
    }

    #[test]
    fn hors_de_la_plage_le_son_est_coupe_et_dit_une_fois_sans_toucher_au_volume() {
        for (first, second) in [(300, 400), (25, 300)] {
            let (mut sound, fake) = sound(&[track(1, Codec::Aac)]);
            fake.take_log();
            sound.set_rate(first, 0);
            sound.set_rate(second, 0);
            assert_eq!(fake.take_log(), ["pause true"]);
            assert_eq!(events(&mut sound), [muted(first)]);
        }
    }

    #[test]
    fn coupe_une_pause_une_reprise_ou_un_saut_ne_reveillent_pas_le_son() {
        let (mut sound, fake) = sound(&[track(1, Codec::Aac)]);
        sound.set_rate(300, 0);
        fake.take_log();
        sound.hold(0);
        sound.set_paused(true);
        sound.set_paused(false);
        sound.seek(5_000_000);
        sound.set_paused(true);
        assert_eq!(fake.take_log(), ["pause true", "pause true", "saut 5000000", "pause true"]);
        assert_eq!(events(&mut sound), [muted(300)], "une seule annonce");

        sound.set_rate(100, 5_000_000);
        let held = ["pause true", "vitesse 100", "saut 5000000", "pause true"];
        assert_eq!(fake.take_log(), held, "en pause, il attend sur l'image");
        sound.set_paused(false);
        assert_eq!(fake.take_log(), ["pause false"]);
    }

    /// La vitesse audible ne change rien à la pause ni au saut : le son les suit comme à 1x.
    #[test]
    fn a_une_vitesse_audible_le_son_suit_la_pause_la_reprise_et_le_saut() {
        let (mut sound, fake) = sound(&[track(1, Codec::Aac)]);
        sound.set_rate(150, 0);
        sound.rejoin(i64::MAX);
        fake.take_log();
        sound.hold(0);
        sound.set_paused(true);
        sound.set_paused(false);
        sound.seek(5_000_000);
        assert_eq!(fake.take_log(), ["pause true", "pause false", "saut 5000000"]);
        sound.set_paused(true);
        sound.set_rate(200, 5_000_000);
        sound.set_paused(false);
        let expected = ["pause true", "pause true", "vitesse 200", "saut 5000000", "pause true", "pause false"];
        assert_eq!(fake.take_log(), expected, "changée en pause, elle vaut à la reprise");
        assert_eq!(events(&mut sound), []);
    }

    #[test]
    fn un_son_pret_a_repartir_suit_l_image_apres_une_pause_ou_un_saut() {
        for (from, to) in [(300, 100), (25, 100), (100, 150), (200, 50)] {
            let (mut sound, fake) = sound(&[track(1, Codec::Aac)]);
            let prepare = |sound: &mut Sound<Fake>| {
                sound.set_rate(from, 3_000_000);
                sound.set_rate(to, 3_000_000);
                fake.take_log();
            };
            prepare(&mut sound);
            sound.hold(3_100_000);
            sound.set_paused(true);
            assert_eq!(fake.take_log(), ["saut 3100000", "pause true"], "{from} puis {to}");
            sound.set_paused(false);
            assert_eq!(fake.take_log(), ["pause false"], "{from} puis {to}");

            prepare(&mut sound);
            sound.seek(5_000_000);
            assert_eq!(fake.take_log(), ["saut 5000000", "pause false"], "{from} puis {to}");
            sound.rejoin(i64::MAX);
            assert!(fake.take_log().is_empty(), "plus rien à attendre");
        }
    }

    #[test]
    fn coupe_la_piste_de_secours_demarre_coupee_au_meme_volume() {
        let (mut sound, fake) = sound(&[track(1, Codec::Aac), track(2, Codec::Flac)]);
        sound.set_volume(40);
        sound.set_rate(300, 0);
        fake.take_log();
        fake.0.borrow_mut().failure = Some(ErrorKind::UnsupportedAudio);
        assert_eq!(events(&mut sound), [muted(300)]);
        assert_eq!(fake.take_log(), ["lance Some(2) à 700 volume 40 en pause"]);
    }

    /// Elle part de l'image montrée, pas en avance : elle n'a rien à attendre.
    #[test]
    fn une_piste_de_secours_lancee_pendant_le_retour_a_1x_joue_tout_de_suite() {
        let (mut sound, fake) = sound(&[track(1, Codec::Aac), track(2, Codec::Flac)]);
        sound.set_rate(300, 0);
        sound.set_rate(100, 0);
        fake.take_log();
        fake.0.borrow_mut().failure = Some(ErrorKind::UnsupportedAudio);
        events(&mut sound);
        assert_eq!(fake.take_log(), ["lance Some(2) à 700 volume 80"]);
        sound.rejoin(i64::MAX);
        assert!(fake.take_log().is_empty());
    }

    /// Un nouveau lecteur part à 1x : le moteur redonne la vitesse à chaque image, ce qui le recale.
    #[test]
    fn a_une_vitesse_audible_la_piste_de_secours_prend_la_vitesse() {
        let (mut sound, fake) = sound(&[track(1, Codec::Aac), track(2, Codec::Flac)]);
        sound.set_rate(150, 0);
        sound.rejoin(i64::MAX);
        fake.take_log();
        fake.0.borrow_mut().failure = Some(ErrorKind::UnsupportedAudio);
        assert_eq!(events(&mut sound), []);
        fake.0.borrow_mut().position = Some(1_000);
        assert_eq!(sound.clock_us(0), None, "encore à 1x : l'image ne le suit pas");
        sound.set_rate(150, 700);
        let mut expected = vec!["lance Some(2) à 700 volume 80".to_string()];
        expected.extend(resync(150, 700));
        assert_eq!(fake.take_log(), expected);
    }

    #[test]
    fn pres_de_la_fin_changer_de_piste_ne_reveille_pas_un_son_coupe() {
        for (rate, said) in [(300, vec![muted(300)]), (150, vec![])] {
            let (mut sound, fake) = sound(&[track(1, Codec::Aac), track(2, Codec::Flac)]);
            fake.0.borrow_mut().blocks = 1;
            sound.set_rate(rate, 0);
            sound.rejoin(i64::MAX);
            assert_eq!(events(&mut sound), said, "{rate}");
            sound.next_track();
            fake.take_log();
            fake.0.borrow_mut().answer = Some(Ok(2));
            assert!(matches!(events(&mut sound)[..], [SoundEvent::Switched { index: 2, .. }]), "{rate}");
            assert!(fake.take_log().is_empty(), "{rate} : ni saut ni reprise");
        }
    }

    #[test]
    fn une_vitesse_ramenee_par_le_decodeur_ne_dit_rien_de_plus_et_rend_le_son_dans_la_plage() {
        for (limited, expected) in [(300, vec![]), (150, resync(150, 0)), (100, resync(100, 0))] {
            let (mut sound, fake) = sound(&[track(1, Codec::Aac)]);
            sound.set_rate(400, 0);
            events(&mut sound);
            fake.take_log();
            sound.set_rate(limited, 0);
            assert_eq!((fake.take_log(), events(&mut sound)), (expected, vec![]), "{limited}");
        }
    }

    #[test]
    fn sans_son_changer_de_vitesse_ne_dit_rien() {
        let (mut sound, _) = sound(&[]);
        for rate in [400, 200, 25, 100] {
            sound.set_rate(rate, 0);
            sound.rejoin(i64::MAX);
            assert_eq!(events(&mut sound), [], "{rate}");
        }
    }

    /// Son perdu, puis une autre vitesse : son ancienne heure ne doit plus retenir l'image au retour à 1x (#329).
    #[test]
    fn un_son_perdu_ne_retient_pas_l_image_au_retour_a_1x() {
        for rate in [25, 150, 200, 400] {
            let (mut sound, fake) = sound(&[track(1, Codec::Aac)]);
            fake.0.borrow_mut().blocks = 1;
            fake.0.borrow_mut().position = Some(1_000_000);
            assert_eq!(sound.clock_us(0), Some(1_000_000));
            fake.0.borrow_mut().failure = Some(ErrorKind::AudioStopped);
            assert_eq!(events(&mut sound), [SoundEvent::Notice(ErrorKind::AudioStopped)]);
            assert_eq!(sound.clock_us(40_000), Some(1_000_000), "à 1x, l'heure continue sans le son");
            sound.set_rate(rate, 1_040_000);
            sound.clock_us(50_000);
            sound.set_rate(100, 121_040_000);
            assert_eq!(sound.clock_us(60_000_000), None, "{rate}");
        }
    }
}
