//! Le moteur de lecture sur macOS avec les vrais fils confinés (analyse et décodage), le vrai GPU et des vidéos de
//! synthèse, sans fenêtre (sous-lot M.8a de `docs/LOT-MACOS.md`).
//!
//! Les tests qui lisent une vidéo exigent le décodeur matériel : ignorés par défaut, lancés par `scripts/verify.sh`.

#![cfg(target_os = "macos")]

mod macos_commun;

use std::cell::Cell;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use utsushi_app::macos::engine::{Command, Engine, EngineConfig, Event, Started};
use utsushi_process::Timeouts;
use utsushi_render::ColorSetting;
use utsushi_ui::ErrorKind;

use macos_commun::{FRAME_US, Scratch, executable, film, fixture};

const LIMIT: Duration = Duration::from_secs(20);
/// 10 s à 25 images par seconde.
const FILM_US: i64 = 250 * FRAME_US;

fn config() -> EngineConfig {
    EngineConfig {
        reaper_exe: executable("utsushi-reaper"),
        analyze_exe: executable("utsushi-analyze-child"),
        decode_exe: executable("utsushi-decode"),
        audio_exe: executable("utsushi-audio"),
        timeouts: Timeouts::default(),
        color: ColorSetting::default(),
        // Rien ne s'entend, tout se joue.
        volume: 0,
    }
}

struct Player {
    engine: Engine,
    events: Receiver<Event>,
    serial: u32,
    /// Taille du dernier fichier reconnu, avec la série de sa demande.
    probed: Cell<Option<(u32, u64)>>,
}

impl Player {
    fn new(config: EngineConfig) -> Player {
        let (sender, events) = mpsc::channel();
        let engine = Engine::start(config, None, move |event| drop(sender.send(event))).expect("moteur");
        Player { engine, events, serial: 0, probed: Cell::default() }
    }

    fn open(&mut self, path: &Path) {
        self.serial += 1;
        self.engine.send(Command::Open { path: path.into(), serial: self.serial });
    }

    fn seek(&mut self, target_us: i64) {
        self.serial += 1;
        self.engine.send(Command::Seek { target_us, serial: self.serial });
    }

    /// Le prochain événement, sauf la sonde, seulement retenue.
    fn next(&self) -> Event {
        loop {
            match self.events.recv_timeout(LIMIT).expect("aucun événement") {
                Event::Probed { file_size, serial, .. } => self.probed.set(file_size.map(|size| (serial, size))),
                event => return event,
            }
        }
    }

    fn started(&self) -> Started {
        match self.next() {
            Event::Started(started) => started,
            other => panic!("lecture non démarrée : {other:?}"),
        }
    }

    fn failure(&self) -> ErrorKind {
        match self.next() {
            Event::Failed { error, serial } => {
                assert_eq!(serial, self.serial);
                error.kind
            }
            other => panic!("erreur attendue : {other:?}"),
        }
    }

    /// La prochaine position de la dernière demande.
    fn position(&self) -> i64 {
        loop {
            match self.next() {
                Event::Position { us, serial } if serial == self.serial => return us,
                Event::Position { .. } => {}
                other => panic!("position attendue : {other:?}"),
            }
        }
    }

    /// Tout ce qui arrive pendant `duration`.
    fn during(&self, duration: Duration) -> Vec<Event> {
        let end = Instant::now() + duration;
        let mut events = Vec::new();
        loop {
            match self.events.recv_timeout(end.saturating_duration_since(Instant::now())) {
                Ok(event) => events.push(event),
                Err(RecvTimeoutError::Timeout) => return events,
                Err(RecvTimeoutError::Disconnected) => panic!("moteur arrêté"),
            }
        }
    }
}

/// Le numéro de l'image affichée à `us`.
fn image(us: i64) -> i64 {
    (us + FRAME_US / 2) / FRAME_US
}

#[test]
#[ignore = "décodeur matériel exigé"]
fn un_film_se_lit_a_sa_vitesse_jusqu_a_la_fin_puis_se_relit() {
    let file = Scratch::new("vitesse.mov", film());
    let mut player = Player::new(config());
    player.open(&file.0);
    let started = player.started();
    assert_eq!((started.serial, started.width, started.height, started.aspect), (1, 640, 360, (16, 9)));
    assert!((started.duration_us - FILM_US).abs() < 100_000, "{started:?}");
    assert_eq!(player.probed.get(), Some((1, film().len() as u64)), "les propriétés arrivent avant l'image");

    let begin = Instant::now();
    let first = player.position();
    let mut last = first;
    while last < 3_000_000 {
        let next = player.position();
        assert!((200_000..=400_000).contains(&(next - last)), "de {last} à {next}");
        last = next;
    }
    let elapsed = begin.elapsed().as_micros() as i64;
    assert!((elapsed - (last - first)).abs() < 300_000, "{last} us de film en {elapsed} us");

    player.engine.send(Command::Stats);
    let answers = player.during(Duration::from_millis(300));
    let bitrate = answers.iter().find_map(|event| if let Event::Bitrate(bitrate) = event { *bitrate } else { None });
    let average = film().len() as f64 * 8.0 / (FILM_US as f64 / 1e6);
    let ratio = bitrate.map(f64::from).unwrap_or_default() / average;
    assert!((0.5..2.0).contains(&ratio), "{bitrate:?} pour {average} en moyenne");

    // La fin, puis un retour au début sans rouvrir le fichier.
    player.seek(FILM_US - 400_000);
    let events = player.during(Duration::from_millis(1_500));
    assert_eq!(events.last(), Some(&Event::Ended { serial: player.serial }), "{events:?}");
    player.seek(0);
    assert_eq!(image(player.position()), 0);

    player.engine.send(Command::Rate(200));
    let begin = Instant::now();
    while player.position() < 4_000_000 {}
    assert!((1_500..2_800).contains(&begin.elapsed().as_millis()), "{:?} pour 4 s à 2x", begin.elapsed());
}

#[test]
#[ignore = "décodeur matériel exigé"]
fn en_pause_rien_ne_bouge_sauf_un_saut_ou_une_image() {
    let file = Scratch::new("pause.mov", film());
    let mut player = Player::new(config());
    player.open(&file.0);
    player.started();
    player.position();
    player.engine.send(Command::Pause);
    player.during(Duration::from_millis(100));
    // Plus que le délai de garde du superviseur : une image en attente n'est pas une faute.
    assert_eq!(player.during(Duration::from_millis(2_500)), []);

    player.seek(5_000_000);
    let shown = player.position();
    assert_eq!(image(shown), 125);
    for step in 1..=8 {
        player.engine.send(Command::StepFrame);
        assert_eq!(image(player.position()), 125 + step);
    }
    // D'autres pas, tous demandés d'un coup.
    (0..6).for_each(|_| player.engine.send(Command::StepFrame));
    let shown: Vec<i64> = (0..6).map(|_| image(player.position())).collect();
    assert_eq!(shown, [134, 135, 136, 137, 138, 139]);
    assert_eq!(player.during(Duration::from_millis(300)), []);

    player.engine.send(Command::Resume);
    let next = player.position();
    assert_eq!(image(next), 140, "la reprise suit l'image affichée");
    player.engine.send(Command::Pause);
    player.engine.send(Command::Resume);
    assert!(player.position() > next);
}

/// L'interface attend `Started` pour quitter l'écran d'ouverture.
#[test]
#[ignore = "décodeur matériel exigé"]
fn l_ouverture_est_annoncee_meme_en_pause_ou_apres_la_derniere_image() {
    let file = Scratch::new("ouverture.mov", film());
    let mut player = Player::new(config());
    player.open(&file.0);
    player.engine.send(Command::Pause);
    player.started();
    assert_eq!(image(player.position()), 0);
    assert_eq!(player.during(Duration::from_millis(300)), []);

    // Une position hors du film est ramenée dans ses bornes.
    for target_us in [i64::MIN, i64::MAX] {
        player.open(&file.0);
        player.seek(target_us);
        player.started();
        let events = player.during(Duration::from_millis(500));
        assert!(!events.iter().any(|event| matches!(event, Event::Failed { .. })), "{events:?}");
    }
}

#[test]
#[ignore = "décodeur matériel exigé"]
fn vingt_sauts_d_un_coup_finissent_sur_le_dernier() {
    let file = Scratch::new("sauts.mov", film());
    let mut player = Player::new(config());
    player.open(&file.0);
    // Avant la première image : la lecture commence là.
    player.seek(2_000_000);
    player.started();
    assert_eq!(image(player.position()), 50);
    for target in 1..=20 {
        player.seek(target * 400_000);
    }
    let begin = Instant::now();
    assert_eq!(image(player.position()), 200);
    assert!(begin.elapsed() < Duration::from_secs(1), "{:?}", begin.elapsed());
}

#[test]
#[ignore = "décodeur matériel exigé"]
fn un_fichier_illisible_donne_une_seule_erreur_puis_le_suivant_se_lit() {
    let whole = Scratch::new("bon.mov", film());
    let cut = Scratch::new("coupe.mov", &film()[..film().len() / 2]);
    let noise = Scratch::new("bruit.mov", &[0x5A; 4096]);
    let mut player = Player::new(config());
    for (path, expected) in [
        (Path::new("/DEMO-absent/film.mov"), &[ErrorKind::Missing][..]),
        (&std::env::temp_dir(), &[ErrorKind::OpenFailed]),
        (&noise.0, &[ErrorKind::Unsupported, ErrorKind::Corrupt]),
        (&cut.0, &[ErrorKind::Corrupt]),
    ] {
        player.open(path);
        let kind = player.failure();
        assert!(expected.contains(&kind), "{kind:?} au lieu de {expected:?}");
        assert_eq!(player.during(Duration::from_millis(200)), [], "{kind:?}");
    }
    player.open(&whole.0);
    player.started();
    // Le fichier suivant remplace celui qui joue.
    player.open(&whole.0);
    while !matches!(player.next(), Event::Started(started) if started.serial == player.serial) {}
    player.engine.send(Command::Close);
    player.during(Duration::from_millis(200));
    assert_eq!(player.during(Duration::from_millis(400)), []);
}

/// Sans décodeur matériel : les fautes d'avant le décodage.
#[test]
fn un_fils_absent_ou_un_fichier_refuse_est_une_erreur_lisible() {
    let mut player = Player::new(EngineConfig { analyze_exe: "/DEMO-absent/fils".into(), ..config() });
    player.open(&std::env::current_exe().unwrap());
    assert_eq!(player.failure(), ErrorKind::DecoderStopped);
    player.open(Path::new("/DEMO-absent/film.mov"));
    assert_eq!(player.failure(), ErrorKind::Missing);

    // Un tube sans écrivain bloquerait celui qui l'ouvre.
    let pipe = Scratch::new("tube.mov", &[]);
    std::fs::remove_file(&pipe.0).unwrap();
    assert!(std::process::Command::new("mkfifo").arg(&pipe.0).status().unwrap().success());
    player.open(&pipe.0);
    assert_eq!(player.failure(), ErrorKind::OpenFailed);
    let secret = Scratch::new("interdit.mov", &[]);
    std::fs::set_permissions(&secret.0, std::fs::Permissions::from_mode(0o000)).unwrap();
    player.open(&secret.0);
    assert_eq!(player.failure(), ErrorKind::Denied);

    let absent = EngineConfig { reaper_exe: "/DEMO-absent/faucheur".into(), ..config() };
    assert!(Engine::start(absent, None, |_| {}).is_err());
}

// --- Le son (M.10b) -------------------------------------------------------------------------------------------------

impl Player {
    /// Tout ce qui arrive jusqu'à la fin de la vidéo.
    fn until_end(&self) -> Vec<Event> {
        let mut events = Vec::new();
        loop {
            match self.next() {
                Event::Ended { .. } => return events,
                Event::Failed { error, .. } => panic!("la vidéo s'arrête : {:?}", error.kind),
                event => events.push(event),
            }
        }
    }

    /// Demande une autre piste jusqu'à une réponse : avant le premier son, la demande est sans effet. Ces films durent
    /// 3 s : on repart du début avant de redemander.
    fn next_track(&self) -> Event {
        for _ in 0..5 {
            self.engine.send(Command::NextAudioTrack);
            let is_answer = |event: &Event| {
                matches!(event, Event::AudioNotice { .. } | Event::AudioTrack { .. } | Event::AudioTrackSingle { .. })
            };
            if let Some(answer) = self.during(Duration::from_secs(3)).into_iter().find(is_answer) {
                return answer;
            }
            self.engine.send(Command::Seek { target_us: 0, serial: self.serial });
            self.during(Duration::from_millis(500));
        }
        panic!("aucune réponse du son");
    }
}

fn notices(events: &[Event]) -> Vec<ErrorKind> {
    let kind = |event: &Event| match event {
        Event::AudioNotice { kind, .. } => Some(*kind),
        _ => None,
    };
    events.iter().filter_map(kind).collect()
}

/// CM19 : la vidéo garde sa vitesse quand elle suit le son, sans avis, y compris après une pause et un saut.
#[test]
#[ignore = "décodeur matériel exigé"]
fn une_video_avec_du_son_se_lit_a_sa_vitesse() {
    for name in ["ZZ-TEST-s3-h264-aac.mp4", "ZZ-TEST-s3-h264-aac51.mkv", "ZZ-TEST-s3-h264-ac3.mkv"] {
        let mut player = Player::new(config());
        player.open(&fixture(name));
        player.started();
        let begin = Instant::now();
        assert_eq!(notices(&player.until_end()), [], "{name}");
        let elapsed = begin.elapsed();
        assert!((2_600..3_500).contains(&elapsed.as_millis()), "{name} : 3 s lues en {elapsed:?}");

        player.seek(500_000);
        player.position();
        player.engine.send(Command::Pause);
        player.during(Duration::from_millis(200));
        assert_eq!(player.during(Duration::from_millis(700)), [], "{name} : en pause, l'image bouge");
        player.engine.send(Command::Resume);
        let begin = Instant::now();
        assert_eq!(notices(&player.until_end()), [], "{name}");
        let elapsed = begin.elapsed();
        assert!((1_500..3_000).contains(&elapsed.as_millis()), "{name} : moins de 2,5 s lues en {elapsed:?}");
    }
}

#[test]
#[ignore = "décodeur matériel exigé"]
fn revenir_a_la_vitesse_normale_ne_fige_pas_l_image() {
    let mut player = Player::new(config());
    player.open(&fixture("ZZ-TEST-s3-h264-aac.mp4"));
    player.started();
    player.engine.send(Command::Rate(400));
    let mut has_been_muted = false;
    loop {
        match player.next() {
            Event::SoundMuted { percent: 400, .. } if !has_been_muted => has_been_muted = true,
            Event::Position { us, .. } if us >= 1_500_000 => break,
            Event::Position { .. } => {}
            other => panic!("position attendue : {other:?}"),
        }
    }
    assert!(has_been_muted);
    player.engine.send(Command::Rate(100));
    let begin = Instant::now();
    assert_eq!(notices(&player.until_end()), []);
    assert!(begin.elapsed() < Duration::from_millis(2_300), "{:?}", begin.elapsed());
}

fn muted_percents(events: &[Event]) -> Vec<i32> {
    let percent = |event: &Event| match event {
        Event::SoundMuted { percent, .. } => Some(*percent),
        _ => None,
    };
    events.iter().filter_map(percent).collect()
}

/// Temps écoulé, en millisecondes, et vidéo parcourue, en microsecondes, entre les positions annoncées pendant `duration`.
fn position_gaps(player: &Player, duration: Duration) -> Vec<(u128, i64)> {
    let end = Instant::now() + duration;
    let mut seen = Vec::new();
    while let Ok(event) = player.events.recv_timeout(end.saturating_duration_since(Instant::now())) {
        match event {
            Event::Position { us, .. } => seen.push((Instant::now(), us)),
            other => panic!("rien d'autre à dire : {other:?}"),
        }
    }
    seen.windows(2).map(|pair| ((pair[1].0 - pair[0].0).as_millis(), pair[1].1 - pair[0].1)).collect()
}

/// Une position au moins toutes les 300 ms de vidéo (10 images par seconde) : un gel l'espacerait, un saut l'élargirait.
fn assert_smooth(gaps: &[(u128, i64)], what: &str) {
    println!("{what} : (ms, us de vidéo) {gaps:?}");
    assert!(gaps.len() >= 2 && gaps.iter().all(|&(ms, us)| ms < 390 && us <= 300_000), "{what} : {gaps:?}");
}

/// En dehors de 0,5x à 2x le son est coupé et dit une fois ; au retour, sans avis, l'image ne gèle ni ne saute.
#[test]
#[ignore = "décodeur matériel exigé"]
fn hors_de_la_plage_le_son_est_coupe_une_fois_et_le_retour_ne_fige_ni_ne_saute() {
    for (rate, off_ms) in [(300, 400), (25, 600), (400, 300)] {
        let mut player = Player::new(config());
        player.open(&fixture("ZZ-TEST-s3-h264-aac.mp4"));
        player.started();
        player.during(Duration::from_millis(400));
        player.engine.send(Command::Rate(rate));
        let off = player.during(Duration::from_millis(off_ms));
        assert_eq!(muted_percents(&off), [rate], "{off:?}");
        player.engine.send(Command::Rate(100));
        assert_smooth(&position_gaps(&player, Duration::from_millis(900)), &format!("retour depuis {rate} %"));
    }
}

/// Pause, saut et changement de piste à une autre vitesse, puis retour à 1x, sans avis. À 3x le son reste coupé et n'est
/// annoncé qu'une fois ; à 1,5x il joue, rien n'est dit.
#[test]
#[ignore = "décodeur matériel exigé"]
fn a_une_autre_vitesse_pause_saut_et_piste_suivante_puis_retour_a_1x() {
    for (rate, said) in [(300, vec![300]), (150, vec![])] {
        let mut player = Player::new(config());
        player.open(&fixture("ZZ-TEST-m1-trois-pistes.mkv"));
        player.started();
        player.during(Duration::from_millis(300));
        player.engine.send(Command::Rate(rate));
        let mut events = player.during(Duration::from_millis(200));
        player.engine.send(Command::Pause);
        // Près du début : à 3x, le film de 3 s finirait avant le retour à 1x.
        player.seek(300_000);
        player.engine.send(Command::Resume);
        events.extend(player.during(Duration::from_millis(200)));
        assert_eq!((muted_percents(&events), notices(&events)), (said, vec![]), "{rate} : {events:?}");
        player.engine.send(Command::NextAudioTrack);
        loop {
            match player.next() {
                Event::Position { .. } => {}
                Event::AudioTrack { index: 3, total: 3, .. } => break,
                other => panic!("{rate} : piste 3 attendue : {other:?}"),
            }
        }
        if rate == 150 {
            // La nouvelle piste part devant l'image, qui la rattrape en sautant (à 1x aussi) : ce n'est pas ce qu'on mesure.
            player.during(Duration::from_millis(200));
        }
        player.engine.send(Command::Rate(100));
        let what = format!("{rate} % : retour après pause, saut et piste");
        assert_smooth(&position_gaps(&player, Duration::from_millis(900)), &what);
    }
}

/// CS24, vrais fils : de 0,5x à 2x le son reste actif, rien n'est annoncé, et la vidéo, calée sur lui, avance à la vitesse
/// demandée à 7 % près (sur une à deux secondes ; `audio.rs` vérifie les 5 % de CS24 sur la durée).
#[test]
#[ignore = "décodeur matériel exigé"]
fn de_0_5x_a_2x_la_video_avance_a_la_vitesse_du_son_sans_message() {
    for rate in [50, 125, 150, 200] {
        let mut player = Player::new(config());
        player.open(&fixture("ZZ-TEST-s3-h264-aac.mp4"));
        player.started();
        player.during(Duration::from_millis(200));
        player.engine.send(Command::Rate(rate));
        // Le temps que le son reparte à la nouvelle vitesse, l'image ne s'arrête pas.
        let before = player.during(Duration::from_millis(500));
        assert!(before.iter().all(|event| matches!(event, Event::Position { .. })), "{rate} : {before:?}");
        assert!(!before.is_empty(), "{rate} : image figée");
        // À 0,5x une position n'arrive que toutes les 600 ms ; à 2x, le film de 3 s finirait pendant une seconde de mesure.
        let window_ms = match rate {
            50 => 2_200,
            200 => 600,
            _ => 900,
        };
        let gaps = position_gaps(&player, Duration::from_millis(window_ms));
        let (ms, us) = gaps.iter().fold((0, 0), |(ms, us), &(a, b)| (ms + a, us + b));
        let measured = us as f64 / (ms as f64 * 10.0);
        println!("{rate} % demandés, {measured:.1} % mesurés : {gaps:?}");
        assert!((measured - f64::from(rate)).abs() <= f64::from(rate) * 0.07, "{rate} : {measured}");
    }
}

/// Fin du film à 2x, son actif : la lecture se termine à l'heure, sans avis ni rien après, puis se relit à 1x.
#[test]
#[ignore = "décodeur matériel exigé"]
fn a_2x_le_film_va_jusqu_au_bout_et_finit_proprement() {
    let mut player = Player::new(config());
    player.open(&fixture("ZZ-TEST-s3-h264-aac.mp4"));
    player.started();
    player.engine.send(Command::Rate(200));
    let begin = Instant::now();
    let events = player.until_end();
    let elapsed = begin.elapsed();
    assert_eq!((notices(&events), muted_percents(&events)), (vec![], vec![]), "{events:?}");
    // 3 s de film à 2x.
    assert!((1_200..1_900).contains(&elapsed.as_millis()), "{elapsed:?}");
    assert_eq!(player.during(Duration::from_millis(500)), []);
    player.engine.send(Command::Rate(100));
    assert_eq!(player.during(Duration::from_millis(500)), [], "changer de vitesse ne relance rien");
    player.seek(0);
    assert_eq!(notices(&player.until_end()), []);
}

/// Sans piste audio, aucun son n'est coupé : rien à dire.
#[test]
#[ignore = "décodeur matériel exigé"]
fn une_video_sans_son_change_de_vitesse_sans_message() {
    let file = Scratch::new("sans-son.mov", film());
    let mut player = Player::new(config());
    player.open(&file.0);
    player.started();
    let mut events = Vec::new();
    for rate in [200, 400, 100] {
        player.engine.send(Command::Rate(rate));
        events.extend(player.during(Duration::from_millis(400)));
    }
    assert!(events.iter().all(|event| matches!(event, Event::Position { .. })), "{events:?}");
}

/// Tout près de la fin, le son préparé en avance tomberait après le film : ni avis, ni arrêt, et le film se relit avec son.
#[test]
#[ignore = "décodeur matériel exigé"]
fn revenir_a_1x_tout_pres_de_la_fin_finit_le_film_sans_avis() {
    let mut player = Player::new(config());
    player.open(&fixture("ZZ-TEST-s3-h264-aac.mp4"));
    let end_us = player.started().duration_us;
    player.engine.send(Command::Rate(200));
    player.seek(end_us - 500_000);
    player.during(Duration::from_millis(120));
    player.engine.send(Command::Rate(100));
    assert_eq!(notices(&player.until_end()), []);
    assert_eq!(player.during(Duration::from_millis(500)), []);
    player.seek(0);
    let replayed = player.until_end();
    assert_eq!((notices(&replayed), muted_percents(&replayed)), (vec![], vec![]), "{replayed:?}");
}

/// Le son repart avant l'image : celle du saut se montre quand même, au lieu d'être jetée pour son retard.
#[test]
#[ignore = "décodeur matériel exigé"]
fn un_saut_tout_pres_de_la_fin_montre_une_image() {
    let mut player = Player::new(config());
    player.open(&fixture("ZZ-TEST-s3-h264-aac.mp4"));
    let end_us = player.started().duration_us;
    // Dix images par seconde : la dernière commence 100 ms avant la fin.
    for before_end_us in [120_000, 100_000, 200_000, 150_000] {
        player.seek(end_us - before_end_us);
        let shown = player.until_end();
        let is_new = |event: &Event| matches!(event, Event::Position { serial, .. } if *serial == player.serial);
        assert!(shown.iter().any(is_new), "{before_end_us} : {shown:?}");
    }
}

#[test]
#[ignore = "décodeur matériel exigé"]
fn la_piste_audio_suivante_joue_et_une_piste_illisible_est_sautee() {
    let mut player = Player::new(config());
    player.open(&fixture("ZZ-TEST-m1-trois-pistes.mkv"));
    player.started();
    for expected in [3, 1] {
        match player.next_track() {
            Event::AudioTrack { index, total: 3, serial: 1, .. } => assert_eq!(index, expected),
            other => panic!("piste {expected} attendue : {other:?}"),
        }
        // Le film est fini : de retour au début.
        player.engine.send(Command::Seek { target_us: 0, serial: 1 });
    }

    player.open(&fixture("ZZ-TEST-s3-h264-aac.mp4"));
    assert_eq!(player.next_track(), Event::AudioTrackSingle { serial: 2 });
}

#[test]
#[ignore = "décodeur matériel exigé"]
fn sans_piste_lisible_ou_sans_fils_du_son_la_video_continue_avec_un_seul_avis() {
    let missing = EngineConfig { audio_exe: "/DEMO/absent".into(), ..config() };
    for (name, config, expected) in [
        ("ZZ-TEST-r4-opus-puis-flac.mkv", config(), ErrorKind::AudioTrackSkipped),
        ("ZZ-TEST-r4-opus-seul.mkv", config(), ErrorKind::UnsupportedAudio),
        ("ZZ-TEST-s3-h264-aac.mp4", missing, ErrorKind::AudioStopped),
    ] {
        let mut player = Player::new(config);
        player.open(&fixture(name));
        // Un refus connu dès la sonde est dit avant la première image.
        let mut events = Vec::new();
        loop {
            match player.next() {
                Event::Started(_) => break,
                event => events.push(event),
            }
        }
        events.extend(player.until_end());
        assert_eq!(notices(&events), [expected], "{name}");
    }
}

/// Image de 40 s et trois pistes AAC : 40 s (par défaut), 10 s, 40 s. Ouverte, puis menée à `at_us`.
fn trois_pistes_a(at_us: i64) -> Player {
    let mut player = Player::new(config());
    player.open(&fixture("ZZ-TEST-piste-finie-au-milieu.mkv"));
    player.started();
    player.during(Duration::from_millis(600));
    player.seek(at_us);
    player.during(Duration::from_millis(1_000));
    player
}

fn switched_to(events: &[Event]) -> Vec<u8> {
    let index = |event: &Event| match event {
        Event::AudioTrack { index, .. } => Some(*index),
        _ => None,
    };
    events.iter().filter_map(index).collect()
}

/// Les positions se suivent : aucune bascule ne fait sauter l'image de plus d'un pas d'annonce.
fn assert_no_jump(events: &[Event], what: &str) {
    let shown: Vec<i64> = events
        .iter()
        .filter_map(|event| match event {
            Event::Position { us, .. } => Some(*us),
            _ => None,
        })
        .collect();
    assert!(shown.windows(2).all(|pair| (0..=500_000).contains(&(pair[1] - pair[0]))), "{what} : {shown:?}");
}

#[test]
#[ignore = "décodeur matériel exigé"]
fn apres_la_fin_d_une_piste_courte_la_suivante_joue_sans_avis() {
    for (rate, paused) in [(100, false), (100, true), (50, false), (200, false), (300, false)] {
        let what = format!("{rate} %, pause {paused}");
        let player = trois_pistes_a(23_000_000);
        player.engine.send(Command::Rate(rate));
        player.during(Duration::from_millis(500));
        if paused {
            player.engine.send(Command::Pause);
            player.during(Duration::from_millis(300));
        }
        for expected in [2, 3] {
            player.engine.send(Command::NextAudioTrack);
            let events = player.during(Duration::from_millis(1_500));
            assert_eq!((switched_to(&events), notices(&events)), (vec![expected], vec![]), "{what} : {events:?}");
            assert_no_jump(&events, &what);
            if paused {
                assert!(!events.iter().any(|event| matches!(event, Event::Position { .. })), "{what} : {events:?}");
            }
        }
    }
}

#[test]
#[ignore = "décodeur matériel exigé"]
fn changer_de_piste_dans_la_derniere_seconde_finit_le_film_sans_avis() {
    let mut player = trois_pistes_a(5_000_000);
    player.seek(39_200_000);
    player.during(Duration::from_millis(150));
    player.engine.send(Command::NextAudioTrack);
    let mut events = player.until_end();
    events.extend(player.during(Duration::from_millis(500)));
    assert_eq!((switched_to(&events), notices(&events)), (vec![2], vec![]), "{events:?}");
}

#[test]
#[ignore = "décodeur matériel exigé"]
fn deux_changements_coup_sur_coup_menent_a_la_derniere_piste_sans_saut() {
    let player = trois_pistes_a(5_000_000);
    player.engine.send(Command::NextAudioTrack);
    player.engine.send(Command::NextAudioTrack);
    let events = player.during(Duration::from_millis(2_000));
    assert_eq!((switched_to(&events).last(), notices(&events)), (Some(&3), vec![]), "{events:?}");
    assert_no_jump(&events, "coup sur coup");
}
