//! Le son d'une lecture : la piste choisie, le fil qui la joue et l'horloge que l'image suit. Une faute du son n'arrête jamais
//! la vidéo : elle devient un avis.

use std::collections::VecDeque;
use std::fs::File;
use std::sync::Arc;

use utsushi_ipc::ProbeInfo;
use utsushi_ui::ErrorKind;

use crate::audio::{AudioControl, AudioThread};
use crate::audio_sync::AudioSyncState;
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
}

pub struct Sound<S = AudioThread> {
    file: Arc<File>,
    player: Option<S>,
    retry: AudioRetry<S>,
    tracks: AudioTracks,
    /// Rang, dans `tracks`, de la piste demandée et pas encore obtenue.
    pending_switch: Option<usize>,
    /// La piste demandée l'a déjà été une seconde fois.
    is_switch_retried: bool,
    /// Le son vient de repartir de lui-même : son heure manque un instant.
    has_restarted: bool,
    /// La vidéo est finie : le son se tait jusqu'au prochain saut.
    is_finished: bool,
    clock: AudioSyncState,
    is_paused: bool,
    volume: i32,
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
            is_switch_retried: false,
            has_restarted: false,
            is_finished: false,
            clock: AudioSyncState::default(),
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
        self.player = self.retry.next(start_us, self.is_paused, self.volume);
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
        if let Some(player) = &mut self.player {
            match player.poll(&self.file) {
                Ok(()) => {
                    let has_played = player.blocks_received() > 0;
                    let answer = player.take_track_result();
                    if let Some(answer) = answer {
                        self.on_switch_answer(answer, position_us);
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
        if has_played || !self.start_next_track(position_us, true) {
            self.events.push_back(SoundEvent::Notice(kind));
        }
    }

    fn on_switch_answer(&mut self, answer: Result<u32, ErrorKind>, position_us: i64) {
        let Some(wanted) = self.pending_switch.take() else { return };
        // Le fils a quelques secondes d'avance : près de la fin il a tout lu, et refuse. Un saut sur place le relance.
        if answer == Err(ErrorKind::AudioStopped) && !std::mem::replace(&mut self.is_switch_retried, true) {
            self.seek(position_us);
            // Le fil du son applique un saut après les commandes qui le suivent, sauf une pause.
            self.set_paused(self.is_paused);
            self.has_restarted = true;
            return self.ask_for(wanted);
        }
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
    }

    /// Passe à la piste lisible suivante, en cycle. Sans effet tant que rien n'a joué ou qu'une demande attend.
    pub fn next_track(&mut self) {
        if self.tracks.is_empty() || self.pending_switch.is_some() {
            return;
        }
        let wanted = match self.tracks.next() {
            NextTrack::Single => return self.events.push_back(SoundEvent::SingleTrack),
            NextTrack::To(wanted) => wanted,
        };
        if self.player.as_ref().is_some_and(|player| player.blocks_received() > 0) {
            self.is_switch_retried = false;
            self.ask_for(wanted);
        }
    }

    fn ask_for(&mut self, wanted: usize) {
        let track_id = self.tracks.entries().get(wanted).and_then(|entry| entry.track_id);
        if let (Some(player), Some(track_id)) = (&mut self.player, track_id) {
            player.select_track(track_id);
            self.pending_switch = Some(wanted);
        }
    }

    pub fn set_paused(&mut self, is_paused: bool) {
        self.is_paused = is_paused;
        if let Some(player) = self.player.as_mut().filter(|_| !self.is_finished) {
            player.set_paused(is_paused);
        }
    }

    /// La dernière image est passée. En accéléré, le son en est encore loin : il ne continue pas seul.
    pub fn finish(&mut self) {
        if self.rate > 100
            && let Some(player) = &mut self.player
        {
            self.is_finished = true;
            player.set_paused(true);
        }
    }

    pub fn set_volume(&mut self, percent: i32) {
        self.volume = percent;
        if let Some(player) = &mut self.player {
            player.set_volume(percent);
        }
    }

    pub fn seek(&mut self, target_us: i64) {
        self.clock.reset();
        let was_finished = std::mem::take(&mut self.is_finished);
        let Some(player) = &mut self.player else { return };
        if let Err(kind) = player.seek(target_us) {
            return self.on_failure(kind, true, target_us);
        }
        // Après le saut, qui vide la sortie : elle rejouerait sinon ce qu'elle gardait.
        if was_finished {
            player.set_paused(self.is_paused);
        }
    }

    /// Le son reste à sa vitesse (lot S.8) : hors de 100 % l'image ne le suit plus. Au retour, il la rejoint.
    pub fn set_rate(&mut self, percent: i32, position_us: i64) {
        if percent == 100 && self.rate != 100 && !self.is_finished {
            self.seek(position_us);
        }
        self.rate = percent;
    }

    /// Vrai une fois après que le son est reparti de lui-même.
    pub fn take_restart(&mut self) -> bool {
        std::mem::take(&mut self.has_restarted)
    }

    /// L'heure du son que l'image doit suivre ; `None` : l'horloge du système.
    pub fn clock_us(&mut self, now_us: u64) -> Option<i64> {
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

    use super::*;

    /// Ce que le faux lecteur a reçu, et ce qu'il doit répondre.
    #[derive(Default)]
    struct Script {
        log: Vec<String>,
        failure: Option<ErrorKind>,
        answer: Option<Result<u32, ErrorKind>>,
        blocks: u64,
        position: Option<i64>,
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
            player.log(format!("lance {:?} à {} volume {}", start.track_id, start.start_us, start.volume));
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

    #[test]
    fn pres_de_la_fin_la_piste_est_redemandee_une_fois_apres_un_saut_sur_place() {
        let (mut sound, fake) = sound(&[track(1, Codec::Aac), track(2, Codec::Flac)]);
        fake.0.borrow_mut().blocks = 1;
        events(&mut sound);
        fake.take_log();
        sound.next_track();
        fake.0.borrow_mut().answer = Some(Err(ErrorKind::AudioStopped));
        assert_eq!(events(&mut sound), []);
        assert_eq!(fake.take_log(), ["piste 2", "saut 700", "pause false", "piste 2"]);
        assert!(sound.take_restart() && !sound.take_restart());
        fake.0.borrow_mut().answer = Some(Ok(2));
        assert!(matches!(events(&mut sound)[..], [SoundEvent::Switched { index: 2, total: 2, .. }]));

        sound.next_track();
        fake.0.borrow_mut().answer = Some(Err(ErrorKind::AudioStopped));
        assert_eq!(events(&mut sound), []);
        fake.0.borrow_mut().answer = Some(Err(ErrorKind::AudioStopped));
        assert_eq!(events(&mut sound), [SoundEvent::Notice(ErrorKind::AudioStopped)]);
        assert_eq!(fake.take_log(), ["piste 1", "saut 700", "pause false", "piste 1"], "une seule nouvelle demande");
        assert_eq!((sound.pending_switch, sound.tracks.active()), (None, Some(1)));
    }

    #[test]
    fn en_accelere_le_son_ne_continue_pas_apres_la_derniere_image() {
        let (mut sound, fake) = sound(&[track(1, Codec::Aac)]);
        fake.take_log();
        sound.finish();
        assert!(fake.take_log().is_empty(), "à la vitesse normale, il finit avec le film");
        sound.set_rate(200, 0);
        sound.finish();
        sound.set_paused(true);
        sound.set_paused(false);
        assert_eq!(fake.take_log(), ["pause true"]);
        sound.seek(0);
        assert_eq!(fake.take_log(), ["saut 0", "pause false"]);
        sound.finish();
        fake.take_log();
        sound.set_rate(100, 0);
        assert!(fake.take_log().is_empty(), "le film fini, le son ne repart pas avec la vitesse normale");
        sound.seek(0);
        assert_eq!(fake.take_log(), ["saut 0", "pause false"]);
    }

    #[test]
    fn l_image_suit_le_son_sauf_en_pause_ou_hors_de_la_vitesse_normale() {
        let (mut sound, fake) = sound(&[track(1, Codec::Aac)]);
        fake.take_log();
        assert_eq!(sound.clock_us(0), None, "rien n'a encore joué");
        fake.0.borrow_mut().position = Some(1_000);
        assert_eq!(sound.clock_us(10), Some(1_000));
        sound.set_paused(true);
        assert_eq!(sound.clock_us(20), None);
        sound.set_paused(false);
        sound.set_rate(200, 5_000);
        assert_eq!(sound.clock_us(30), None);
        sound.set_rate(150, 6_000);
        sound.set_rate(100, 9_000);
        sound.set_rate(100, 9_500);
        assert_eq!(fake.take_log(), ["pause true", "pause false", "saut 9000"], "le son rejoint l'image une fois");
        fake.0.borrow_mut().position = Some(9_000);
        assert_eq!(sound.clock_us(40), Some(9_000));
    }
}
