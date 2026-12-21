//! Le moteur de lecture sur macOS avec les vrais fils confinés (analyse et décodage), le vrai GPU et des vidéos de
//! synthèse, sans fenêtre (sous-lot M.8a de `docs/LOT-MACOS.md`).
//!
//! Les tests qui lisent une vidéo exigent le décodeur matériel : ignorés par défaut, lancés par `scripts/verify.sh`.

#![cfg(target_os = "macos")]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

use utsushi_analyze::corpus_mov::{SynthMovSpec, build_synth_mov};
use utsushi_app::macos::engine::{Command, Engine, EngineConfig, Event, Started};
use utsushi_ipc::{Codec, PixelFormat};
use utsushi_media::macos::synth::Recipe;
use utsushi_process::Timeouts;
use utsushi_render::ColorSetting;
use utsushi_ui::ErrorKind;

const LIMIT: Duration = Duration::from_secs(20);
const FRAME_US: i64 = 40_000;
/// 10 s à 25 images par seconde.
const FILM_US: i64 = 250 * FRAME_US;

/// Un exécutable livré, à côté des tests. Cargo ne donne pas à un test ceux d'une autre crate : ils sont construits ici.
fn executable(name: &str) -> PathBuf {
    static BUILD: Once = Once::new();
    let test = std::env::current_exe().expect("exécutable du test");
    let profile = test.ancestors().find(|dir| dir.ends_with("debug") || dir.ends_with("release")).expect("profil");
    BUILD.call_once(|| {
        let mut build = std::process::Command::new(env!("CARGO"));
        build.args(["build", "--quiet", "--locked", "-p", "utsushi-media", "-p", "utsushi-analyze"]);
        build.args(["-p", "utsushi-process"]).args(profile.ends_with("release").then_some("--release"));
        assert!(build.status().expect("cargo").success(), "construction des fils");
    });
    profile.join(name)
}

fn config() -> EngineConfig {
    EngineConfig {
        reaper_exe: executable("utsushi-reaper"),
        analyze_exe: executable("utsushi-analyze-child"),
        decode_exe: executable("utsushi-decode"),
        timeouts: Timeouts::default(),
        color: ColorSetting::default(),
    }
}

/// Un film H.264 avec des images B, dans un MOV.
fn film() -> &'static [u8] {
    static FILM: OnceLock<Vec<u8>> = OnceLock::new();
    FILM.get_or_init(|| {
        let (width, height, count) = (640, 360, 250);
        let format = PixelFormat::Nv12;
        let recipe = Recipe { codec: Codec::H264, format, width, height, count, keyframe_every: 25, reordered: true };
        let clip = recipe.encode();
        let offsets: Vec<i32> = clip.frames.iter().zip(0..).map(|(frame, dts)| frame.number as i32 - dts).collect();
        let delay = -offsets.iter().min().unwrap();
        build_synth_mov(&SynthMovSpec {
            codec_fourcc: *b"avc1",
            config_fourcc: *b"avcC",
            config_bytes: clip.codec_private,
            width: width as u16,
            height: height as u16,
            timescale: 25_000,
            frame_delta: 1_000,
            ctts_pattern: offsets.iter().map(|offset| (offset + delay) * 1_000).collect(),
            simple_edts_media_time: Some(delay * 1_000),
            samples: clip.frames.into_iter().map(|frame| (frame.data, frame.is_key)).collect(),
            ..SynthMovSpec::default()
        })
    })
}

/// Un fichier temporaire, effacé à la fin du test.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str, bytes: &[u8]) -> Scratch {
        let path = std::env::temp_dir().join(format!("DEMO-utsushi-{}-{name}", std::process::id()));
        std::fs::write(&path, bytes).expect("écriture");
        Scratch(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct Player {
    engine: Engine,
    events: Receiver<Event>,
    serial: u32,
}

impl Player {
    fn new(config: EngineConfig) -> Player {
        let (sender, events) = mpsc::channel();
        let engine = Engine::start(config, None, move |event| drop(sender.send(event))).expect("moteur");
        Player { engine, events, serial: 0 }
    }

    fn open(&mut self, path: &Path) {
        self.serial += 1;
        self.engine.send(Command::Open { path: path.into(), serial: self.serial });
    }

    fn seek(&mut self, target_us: i64) {
        self.serial += 1;
        self.engine.send(Command::Seek { target_us, serial: self.serial });
    }

    fn next(&self) -> Event {
        self.events.recv_timeout(LIMIT).expect("aucun événement")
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

    // La fin, puis un retour au début sans rouvrir le fichier.
    player.seek(FILM_US - 400_000);
    let events = player.during(Duration::from_millis(1_500));
    assert_eq!(events.last(), Some(&Event::Ended), "{events:?}");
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
