//! Sous-lot 2.5, boucles avec le vrai moteur (C57, C59) : vrais fils, vrai rendu GPU **hors écran** (aucune fenêtre
//! montrée), vidéos de synthèse. Le modèle d'interface est câblé comme dans `app.rs` (mêmes effets, mêmes numéros de
//! seek). Tests `#[ignore]` : GPU et fils construits, par `scripts/verify.ps1` (le runner de la CI n'a pas de GPU).
#![cfg(windows)]

mod commun;

use std::path::Path;
use std::time::{Duration, Instant};

use commun::*;
use utsushi_app::engine::{Command, Event};
use utsushi_ui::actions::{ActionId, ActionTable};
use utsushi_ui::model::{Effect, Model};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{GetProcessHandleCount, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

/// Borne proposée pour l'écart entre l'image montrée à B et la première à A (C57, « borne à fixer » au cadrage) :
/// le seek précis recrée le lecteur côté décodage ; la mesure de C4 (1000 seeks en 23 s) le dit coût de l'ordre de
/// quelques dizaines de millisecondes. 500 ms laisse la marge des fils de Media Foundation, à valider.
const AB_GAP_MAX: Duration = Duration::from_millis(500);
/// Budget de poignées du décodeur après 1 000 boucles (C59) : celui de C4 pour H.264 (bruit des fils Media Foundation).
const LOOP_HANDLE_BUDGET: u32 = 12;

fn seconds(n: i64) -> i64 {
    n * 1_000_000
}

fn model() -> Model {
    Model::new(ActionTable::standard().expect("table"))
}

fn seeks(effects: &[Effect]) -> Vec<i64> {
    effects
        .iter()
        .filter_map(|e| if let Effect::Seek { target_us, .. } = e { Some(*target_us) } else { None })
        .collect()
}

/// Ouvre par le modèle (le numéro de seek est le sien, comme dans `app.rs`).
fn open(harness: &mut Harness, m: &mut Model, path: &Path) {
    m.opening();
    harness.engine.send(Command::Open {
        path: path.to_path_buf(),
        serial: m.seek_serial(),
        resume_secs: None,
        intro_secs: None,
    });
    let events = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    for event in &events {
        if let Event::Started(started) = event {
            m.started(started.duration_us);
        }
    }
    assert!(matches!(events.last(), Some(Event::Started(_))), "lecture non démarrée : {events:?}");
}

/// Les effets du modèle vers le moteur, comme `App::apply` pour la lecture.
fn apply(harness: &mut Harness, effects: Vec<Effect>) {
    for effect in effects {
        match effect {
            Effect::Seek { target_us, serial } => harness.engine.send(Command::Seek { target_us, serial }),
            Effect::Resume => harness.engine.send(Command::Resume),
            Effect::Pause => harness.engine.send(Command::Pause),
            other => panic!("effet non câblé dans ce test : {other:?}"),
        }
    }
}

/// Le processus du décodeur par son nom d'image (une copie unique, pour ne pas lire celui d'un autre test).
fn pid_of(image: &str) -> Option<u32> {
    // SAFETY : instantané système, entrée de taille déclarée, poignée refermée.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        let mut found = None;
        while more {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            if name.eq_ignore_ascii_case(image) {
                found = Some(entry.th32ProcessID);
                break;
            }
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
        found
    }
}

fn handle_count(pid: u32) -> u32 {
    // SAFETY : poignée de requête limitée ouverte puis fermée ; sortie locale.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).expect("ouverture du décodeur");
        let mut count = 0u32;
        GetProcessHandleCount(process, &mut count).expect("poignées du décodeur");
        let _ = CloseHandle(process);
        count
    }
}

// --- C57 : reprise à A, mesurée -----------------------------------------------------------------------------------

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_at_2_and_b_at_4_when_playback_reaches_b_then_it_returns_to_a_quickly_without_earlier_images() {
    let mut harness = Harness::new();
    let mut m = model();
    open(&mut harness, &mut m, &video(LONG));
    m.set_marker_a_at(seconds(2));
    m.set_marker_b_at(seconds(4));

    // Jusqu'à l'image à B : le modèle émet le seek de boucle. L'instant de l'annonce à B est pris à sa réception.
    let mut at_b = None;
    let mut loop_effects = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(15);
    while loop_effects.is_empty() {
        let event = harness.next(deadline.saturating_duration_since(Instant::now())).expect("position attendue");
        if let Event::Position { us, serial } = event {
            if us >= seconds(4) && at_b.is_none() {
                at_b = Some(Instant::now());
            }
            let effects = m.position(us, serial);
            if !effects.is_empty() {
                loop_effects = effects;
            }
        }
    }
    let at_b = at_b.expect("une image à B avant la boucle");
    assert_eq!(seeks(&loop_effects), [seconds(2)]);
    apply(&mut harness, loop_effects);
    let loop_serial = m.seek_serial();

    // Première image à A, chronométrée ; aucune image de la nouvelle époque avant A (C3).
    let mut at_a = None;
    let deadline = Instant::now() + Duration::from_secs(5);
    while at_a.is_none() {
        let event = harness.next(deadline.saturating_duration_since(Instant::now())).expect("image après la boucle");
        if let Event::Position { us, serial } = event {
            assert!(serial < loop_serial || us >= seconds(2), "image antérieure à A : {us}");
            if serial >= loop_serial && us >= seconds(2) {
                at_a = Some(Instant::now());
            }
        }
    }
    let gap = at_a.expect("image à A").duration_since(at_b);
    println!("  écart image à B -> première image à A : {} ms", gap.as_millis());
    assert!(gap < AB_GAP_MAX, "écart B -> A trop grand : {gap:?}");

    // La boucle se répète : la lecture repart de A et revient à B.
    let mut second = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while second.is_empty() {
        let event = harness.next(deadline.saturating_duration_since(Instant::now())).expect("seconde boucle");
        if let Event::Position { us, serial } = event {
            let effects = m.position(us, serial);
            if !effects.is_empty() {
                second = effects;
            }
        }
    }
    assert_eq!(seeks(&second), [seconds(2)]);
}

// --- C59 : 1 000 boucles du fichier, poignées stables --------------------------------------------------------------

/// Une boucle : seek près de la fin, fin du flux, reprise à 0 par le modèle, première image de la reprise.
fn one_file_loop(harness: &mut Harness, m: &mut Model) {
    let effects = m.seek_absolute(9_900_000);
    apply(harness, effects);
    let mut restart = Vec::new();
    let deadline = Instant::now() + WAIT;
    while restart.is_empty() {
        let event = harness.next(deadline.saturating_duration_since(Instant::now())).expect("fin attendue");
        match event {
            Event::Ended => restart = m.ended(),
            Event::Position { us, serial } => apply(harness, m.position(us, serial)),
            Event::Failed { error, .. } => panic!("lecture en échec pendant la boucle : {error:?}"),
            Event::Probed { .. }
            | Event::Started(_)
            | Event::Bitrate(_)
            | Event::Limited { .. }
            | Event::AudioNotice { .. }
            | Event::AudioTrack { .. }
            | Event::AudioTrackSingle { .. }
            | Event::SoundMuted { .. }
            | Event::AudioTracks { .. }
            | Event::AudioDelay { .. }
            | Event::ExternalAudioTrack { .. }
            | Event::AudioNormalization { .. } => {}
        }
    }
    assert_eq!(seeks(&restart), [0], "la boucle du fichier reprend à 0");
    apply(harness, restart);
    let serial = m.seek_serial();
    let deadline = Instant::now() + WAIT;
    loop {
        let event = harness.next(deadline.saturating_duration_since(Instant::now())).expect("reprise attendue");
        if let Event::Position { us, serial: announced } = event {
            apply(harness, m.position(us, announced));
            if announced >= serial {
                break;
            }
        }
    }
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_the_file_loop_when_1000_loops_run_then_the_decoder_handles_stay_stable() {
    let scratch = Scratch::new("c59");
    let (decoder, image) = unique_decoder(&scratch, "c59");
    let mut harness = Harness::with_decoder(decoder);
    let mut m = model();
    open(&mut harness, &mut m, &video(SHORT));
    m.perform(ActionId::ToggleFileLoop);

    // Échauffement (comme C4) : les fils de Media Foundation ont leurs poignées de départ.
    for _ in 0..20 {
        one_file_loop(&mut harness, &mut m);
    }
    let pid = pid_of(&image).expect("processus du décodeur");
    let before = handle_count(pid);
    for _ in 0..1000 {
        one_file_loop(&mut harness, &mut m);
    }
    let after = handle_count(pid);
    println!("  poignées du décodeur : {before} après 20 boucles, {after} après 1 020");
    assert!(
        after <= before + LOOP_HANDLE_BUDGET,
        "poignées en croissance : {before} -> {after} (budget +{LOOP_HANDLE_BUDGET})"
    );
    assert!(m.is_playing(), "la lecture tourne toujours après 1 000 boucles");
}
