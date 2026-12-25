//! Lot S-a : mesure de la latence d'un choix de piste de sous-titres avec le vrai fils confiné, sur un MKV fictif
//! fabriqué (`UTSUSHI_MESURE_MKV`, pistes texte 2 et 3). Aucun seuil ici : les chiffres vont dans la PR.
#![cfg(windows)]

mod commun;

use std::fs::File;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use commun::{Scratch, child_exe};
use utsushi_app::subtitles::{SubtitleConfig, analyse_tracks};
use utsushi_ipc::{Codec, Message, Peer};
use utsushi_process::{AppContainerProfile, Child, ChildSpec, Confinement, Event, Policies, Supervisor, Timeouts};

#[test]
#[ignore = "mesure manuelle : poser UTSUSHI_MESURE_MKV, fils réel (ACE AppContainer)"]
fn mesure_du_choix_d_une_piste() {
    let path = std::env::var_os("UTSUSHI_MESURE_MKV").expect("UTSUSHI_MESURE_MKV");
    let config = SubtitleConfig { analyze_exe: child_exe("utsushi-analyze-child"), timeouts: Timeouts::default() };
    for track in [2, 3, 2, 3] {
        let file = File::open(&path).expect("MKV de mesure");
        let started = Instant::now();
        let mut primary = None;
        let mut others = 0;
        let cancel = AtomicBool::new(false);
        let result = analyse_tracks(&config, &file, Some((track, Codec::Srt)), &cancel, |id, cues| match id {
            None => primary = Some((started.elapsed().as_millis(), cues.len())),
            Some(_) => others += 1,
        });
        eprintln!(
            "piste {track} : {result:?}, affichée (ms, cues) {primary:?}, {others} autres en {} ms",
            started.elapsed().as_millis()
        );
    }
}

/// Mesure d'un film long à piste TrueHD : 10 millions de blocs (1,1 Go fabriqué), lu par le vrai fils confiné.
#[test]
#[ignore = "mesure manuelle : 1,1 Go fabriqué, fils confiné réel"]
fn mesure_de_dix_millions_de_blocs() {
    use std::io::Write as _;
    use utsushi_analyze::corpus_subtitles::{MkvSubtitleTrack, build_mkv_subtitles};

    let dir = Scratch::new("st-elements");
    let mut head = build_mkv_subtitles(&[MkvSubtitleTrack::srt(2, "fra", "ZZ-TEST")]);
    let at = head.windows(4).position(|w| w == [0x18, 0x53, 0x80, 0x67]).expect("Segment") + 4;
    let width = head[at].leading_zeros() as usize + 1;
    head.splice(at..at + width, [0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    let mut cluster = vec![0xE7, 0x81, 0x00];
    for _ in 0..1_000 {
        cluster.extend_from_slice(&[0xA3, 0x40, 0x68, 0x81, 0, 0, 0x80]);
        cluster.extend_from_slice(&[0; 100]);
    }
    let path = dir.path("ZZ-TEST-blocs.mkv");
    let mut out = std::io::BufWriter::new(File::create(&path).expect("fichier"));
    out.write_all(&head).expect("en-tête");
    for _ in 0..10_000 {
        out.write_all(&[0x1F, 0x43, 0xB6, 0x75]).expect("cluster");
        out.write_all(&(0x0100_0000_0000_0000u64 | cluster.len() as u64).to_be_bytes()).expect("taille");
        out.write_all(&cluster).expect("blocs");
    }
    out.flush().expect("vidage");
    drop(out);
    let file = File::open(&path).expect("MKV");
    let spec = ChildSpec {
        exe: child_exe("utsushi-analyze-child"),
        args: vec!["--subtitles".into()],
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::ANALYZE),
    };
    let supervisor = Supervisor::new().expect("superviseur");
    let timeouts = Timeouts { probe: Duration::from_secs(600), ..Timeouts::default() };
    let mut child = supervisor.spawn(&spec, Peer::Subtitles, timeouts).expect("fils");
    while !matches!(child.next_event(Duration::from_millis(100)), Some(Event::Message(Message::Hello { .. }))) {}
    let started = std::time::Instant::now();
    child.open_subtitles(&file, 1, 2, Codec::Srt).expect("OpenSubtitles");
    let events = loop_until_done(&mut child);
    eprintln!(
        "10 millions de blocs : {} ms, pic {} Mio, {events}",
        started.elapsed().as_millis(),
        child.peak_memory_bytes().expect("pic") / (1024 * 1024)
    );
}

fn loop_until_done(child: &mut Child) -> String {
    let started = std::time::Instant::now();
    while started.elapsed() < Duration::from_secs(590) {
        match child.next_event(Duration::from_millis(100)) {
            Some(Event::Message(Message::SubtitleTracksDone)) => return "terminé".to_owned(),
            Some(Event::Failed(failure)) => return format!("{failure:?}"),
            _ => {}
        }
    }
    "pas de fin".to_owned()
}
