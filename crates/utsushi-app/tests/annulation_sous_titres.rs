//! Une lecture de sous-titres en cours s'arrête en moins d'une seconde et son fils disparaît : autre piste, sous-titres
//! coupés, autre fichier, lecteur fermé. Vrai fils confiné, MKV fabriqué (`ZZ-TEST`) assez long à balayer.
#![cfg(windows)]

mod commun;

use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use commun::proc_tree::{direct_children, processes};
use commun::{Scratch, child_exe};
use utsushi_analyze::corpus_subtitles::{MkvSubtitleTrack, build_mkv_subtitles};
use utsushi_app::subtitles::{SubtitleConfig, SubtitleJobs, analyse_tracks};
use utsushi_ipc::Codec;
use utsushi_process::Timeouts;

/// Variable qui fait du processus d'essai le « lecteur » fermé en pleine lecture.
const PLAYER: &str = "UTSUSHI_ESSAI_LECTEUR_FERME";
const LIMIT: Duration = Duration::from_secs(1);
/// Ce que fait l'utilisateur pendant la lecture.
type Action = fn(&SubtitleJobs);

/// 30 millions de petits éléments Void (2 octets, ignorés du balayage) : environ 5,7 s de lecture mesurée pour ~60 Mo,
/// bien plus que l'attente de 500 ms et que le délai d'arrêt d'une seconde.
fn long_mkv(path: &Path) {
    let mut head = build_mkv_subtitles(&[MkvSubtitleTrack::srt(2, "fra", "ZZ-TEST")]);
    let at = head.windows(4).position(|w| w == [0x18, 0x53, 0x80, 0x67]).expect("Segment") + 4;
    let width = head[at].leading_zeros() as usize + 1;
    head.splice(at..at + width, [0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    let mut cluster = vec![0xE7, 0x81, 0x00];
    for _ in 0..20_000 {
        cluster.extend_from_slice(&[0xEC, 0x80]);
    }
    let size = (0x0100_0000_0000_0000u64 | cluster.len() as u64).to_be_bytes();
    let mut out = std::io::BufWriter::new(File::create(path).expect("fichier"));
    out.write_all(&head).expect("en-tête");
    for _ in 0..1_500 {
        out.write_all(&[0x1F, 0x43, 0xB6, 0x75]).and_then(|()| out.write_all(&size)).expect("cluster");
        out.write_all(&cluster).expect("éléments");
    }
    out.flush().expect("vidage");
}

fn config() -> SubtitleConfig {
    SubtitleConfig { analyze_exe: child_exe("utsushi-analyze-child"), timeouts: Timeouts::default() }
}

fn start_reading(path: &Path, cancel: Arc<AtomicBool>) -> std::thread::JoinHandle<()> {
    let file = File::open(path).expect("MKV");
    std::thread::spawn(move || {
        let _ = analyse_tracks(&config(), &file, Some((2, Codec::Srt)), &cancel, |_, _| {});
    })
}

/// Attend le fils puis vérifie qu'il lit encore un peu plus tard.
fn wait_for_the_child() -> u32 {
    let started = Instant::now();
    loop {
        if let Some((pid, _)) = direct_children().into_iter().find(|(_, name)| name.contains("utsushi-analyze")) {
            std::thread::sleep(Duration::from_millis(500));
            assert!(is_alive(pid), "la lecture a fini trop tôt pour l'essai");
            return pid;
        }
        assert!(started.elapsed() < Duration::from_secs(10), "fils jamais lancé");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn is_alive(pid: u32) -> bool {
    processes().iter().any(|process| process.pid == pid)
}

#[test]
#[ignore = "lance le fils confiné réel : exige target/debug lisible par AppContainer (scripts/verify.ps1)"]
fn given_a_reading_under_way_when_it_is_no_longer_wanted_then_it_stops_within_a_second_and_the_child_is_gone() {
    if let Some(path) = std::env::var_os(PLAYER) {
        let _reading = start_reading(Path::new(&path), Arc::default());
        println!("fils={}", wait_for_the_child());
        // Fermeture brutale : aucun destructeur, seul le Job Object du système reste.
        std::process::exit(0);
    }
    let dir = Scratch::new("ZZ-TEST-annulation");
    let video = dir.path("ZZ-TEST-long.mkv");
    long_mkv(&video);

    let actions: [(&str, Action); 3] = [
        ("autre piste", |jobs| {
            jobs.next_reading();
        }),
        ("sous-titres coupés", SubtitleJobs::cancel_all),
        ("autre fichier", |jobs| {
            jobs.next();
        }),
    ];
    for (name, action) in actions {
        let jobs = SubtitleJobs::default();
        jobs.next_reading();
        let reading = start_reading(&video, jobs.token());
        let child = wait_for_the_child();
        let asked = Instant::now();
        action(&jobs);
        reading.join().expect("fil de lecture");
        assert!(!is_alive(child), "{name} : le fils vit encore");
        eprintln!("{name} : arrêt et fils disparu en {} ms", asked.elapsed().as_millis());
        assert!(asked.elapsed() < LIMIT, "{name} : {:?}", asked.elapsed());
    }

    let output = std::process::Command::new(std::env::current_exe().expect("essai"))
        .args(["--ignored", "--exact", "--nocapture"])
        .arg(
            "given_a_reading_under_way_when_it_is_no_longer_wanted_then_it_stops_within_a_second_and_the_child_is_gone",
        )
        .env(PLAYER, &video)
        .output()
        .expect("lecteur factice");
    let exited = Instant::now();
    let report = String::from_utf8_lossy(&output.stdout);
    let child: u32 = report
        .split("fils=")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|pid| pid.parse().ok())
        .expect("identifiant du fils");
    while is_alive(child) {
        assert!(exited.elapsed() < LIMIT, "lecteur fermé : le fils vit encore");
        std::thread::sleep(Duration::from_millis(20));
    }
    eprintln!("lecteur fermé : fils disparu {} ms après la fin du processus", exited.elapsed().as_millis());
}
