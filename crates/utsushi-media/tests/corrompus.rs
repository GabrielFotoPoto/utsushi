//! Fichiers abîmés face au décodeur (C9, C10) : une erreur typée ou un fils tué, jamais un principal planté ni un
//! décodeur qui reste bloqué. Le corpus est celui du sous-lot 1.5 (`utsushi-analyze`, généré par du code, aucun
//! fichier personnel), plus des troncatures et des mutations à graine fixe d'une vraie vidéo de synthèse.
//!
//! Le décodeur ouvre ses fichiers par poignée avec le vrai Media Foundation : ces tests exigent donc un GPU et sont
//! locaux (`scripts/verify.ps1`). Le principal (ce test) ne lit jamais le fichier : il n'ouvre que la poignée.
#![cfg(windows)]

mod commun;

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use commun::{Outcome, Scratch, default_luid, run_to_outcome, video};
use utsushi_analyze::corpus::{Rng, mutate, samples};
use utsushi_ipc::ErrorCode;
use utsushi_media::synth::{Spec, VideoCodec};
use utsushi_process::Timeouts;

fn timeouts() -> Timeouts {
    Timeouts {
        handshake: Duration::from_secs(10),
        probe: Duration::from_secs(10),
        frame: Duration::from_secs(8),
        fence: Duration::from_secs(5),
        ..Timeouts::default()
    }
}

/// Ce qu'un fichier abîmé a le droit de produire : une erreur typée, ou une lecture menée au bout (Media Foundation
/// sait relire un fichier tronqué ou muté sans que rien ne soit faux). Un décodeur arrêté pour avoir cessé de
/// répondre (`NoFrame`) est « tué » au sens de C10 mais signale un blocage de Media Foundation : il est compté à part.
fn classify(outcome: &Outcome) -> &'static str {
    match outcome {
        Outcome::Reported(_) => "erreur typée",
        Outcome::Finished => "lu jusqu'au bout",
        Outcome::Killed(cause) if cause.contains("NoFrame") => "tué : aucune image",
        Outcome::Killed(_) => "tué : autre",
    }
}

fn tally(results: &[(String, Outcome)]) -> BTreeMap<&'static str, usize> {
    let mut counts = BTreeMap::new();
    for (_, outcome) in results {
        *counts.entry(classify(outcome)).or_insert(0) += 1;
    }
    counts
}

/// C9. GIVEN un MP4 de synthèse tronqué à divers endroits (dont un seul octet en moins) WHEN il est ouvert THEN le
/// décodage échoue avec une erreur typée (`moov` est à la fin du fichier : sans lui, rien ne se lit), jamais un blocage.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_a_truncated_mp4_when_opened_then_a_typed_error_is_reported() {
    let source = std::fs::read(video(Spec::new(VideoCodec::H264, 1920, 1080, 60, 120))).unwrap();
    let scratch = Scratch::new("tronque");
    let mut results = Vec::new();
    for (name, keep) in [
        ("un-octet-en-moins", source.len() - 1),
        ("90-pour-cent", source.len() * 9 / 10),
        ("moitie", source.len() / 2),
        ("10-pour-cent", source.len() / 10),
        ("en-tete-seul", 32),
        ("vide", 0),
    ] {
        let path = scratch.write(&format!("ZZ-TEST-{name}.mp4"), &source[..keep]);
        results.push((name.to_string(), run_to_outcome(&path, default_luid(), timeouts())));
    }
    for (name, outcome) in &results {
        println!("{name} : {outcome:?}");
        assert!(
            matches!(outcome, Outcome::Reported(ErrorCode::CorruptMedia | ErrorCode::UnsupportedFormat)),
            "{name} : {outcome:?}"
        );
    }
}

/// C10. GIVEN le corpus de fichiers corrompus générés de 1.5 (au moins 50 fichiers : tailles de boîtes mensongères,
/// en-têtes abîmés, octets aléatoires) WHEN le décodeur les ouvre THEN chacun donne une erreur typée, est lu jusqu'au
/// bout ou voit son décodeur tué ; **aucun** ne laisse le décodeur bloqué ni ne fait planter le principal.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_the_generated_corrupt_corpus_when_opened_then_typed_error_or_killed_never_a_crash() {
    let corpus = samples();
    assert!(corpus.len() >= 50, "au moins 50 fichiers corrompus attendus, {} générés", corpus.len());
    let scratch = Scratch::new("corpus");
    // Un échantillon sur quatre est rejoué par défaut (chaque ouverture lance un processus et un périphérique GPU) ;
    // `UTSUSHI_CORPUS_ALL=1` rejoue les 748. L'échantillonnage est déterministe.
    let step = if std::env::var_os("UTSUSHI_CORPUS_ALL").is_some() { 1 } else { 4 };
    let started = Instant::now();
    let mut results = Vec::new();
    let mut unreadable = Vec::new();
    for sample in corpus.iter().step_by(step) {
        let path = scratch.write(&format!("ZZ-TEST-{}.mp4", sample.name), &sample.bytes);
        // Un antivirus peut retirer un fichier fabriqué aussitôt écrit (constaté pour un `stsd` de 4 Gio) : il est
        // compté à part et signalé, pas rejoué ; le principal n'a rien à ouvrir.
        if std::fs::File::open(&path).is_err() {
            unreadable.push(sample.name.clone());
            continue;
        }
        results.push((sample.name.clone(), run_to_outcome(&path, default_luid(), timeouts())));
    }
    println!(
        "{} fichiers sur {} rejoués en {:?} : {:?}",
        results.len(),
        corpus.len(),
        started.elapsed(),
        tally(&results)
    );
    println!("fichiers retirés ou refusés avant l'ouverture (hors du décodeur) : {unreadable:?}");
    assert!(unreadable.len() <= 5, "trop de fichiers inaccessibles : {unreadable:?}");
    assert!(results.len() >= 50);
    let stuck: Vec<_> = results.iter().filter(|(_, o)| classify(o) == "tué : aucune image").collect();
    assert!(stuck.is_empty(), "décodeurs bloqués (tués par le délai) : {stuck:?}");
    let crashed: Vec<_> = results.iter().filter(|(_, o)| classify(o) == "tué : autre").collect();
    assert!(crashed.is_empty(), "décodeurs sortis sans erreur annoncée : {crashed:?}");
}

/// C10. GIVEN 60 mutations à graine fixe d'une vraie vidéo H.264 (octets changés, supprimés, insérés, dans le conteneur
/// comme dans les images) WHEN le décodeur les lit THEN jamais de blocage ni de sortie sans erreur annoncée.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_mutations_of_a_real_video_when_decoded_then_typed_error_or_clean_end_never_a_crash() {
    let source = std::fs::read(video(Spec::new(VideoCodec::H264, 640, 360, 30, 60))).unwrap();
    let scratch = Scratch::new("mutations");
    let mut rng = Rng::new(0x5EED_0014);
    let mut results = Vec::new();
    for n in 0..60 {
        let mutant = mutate(&mut rng, &source);
        let path = scratch.write(&format!("ZZ-TEST-mutant-{n:02}.mp4"), &mutant);
        results.push((format!("mutant-{n:02}"), run_to_outcome(&path, default_luid(), timeouts())));
    }
    println!("{:?}", tally(&results));
    let bad: Vec<_> =
        results.iter().filter(|(_, o)| matches!(classify(o), "tué : aucune image" | "tué : autre")).collect();
    assert!(bad.is_empty(), "{bad:?}");
}
