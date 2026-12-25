//! Lot T.2b : l'analyse d'un SRT externe avec le **vrai** fils confiné (`utsushi-analyze-child --subtitles`), la poignée en
//! lecture seule et le chien de garde. Critères CT2, CT11, CT13, CT17 et A3. Données fictives `ZZ-TEST`.
//!
//! Les tests qui lancent le fils sont `#[ignore]` (comme les autres tests de fils du dépôt) : le fils confiné exige que
//! `target/debug` soit lisible par AppContainer (ACE RX `*S-1-15-2-1`), ce que le runner de la CI n'a pas ; ils tournent par
//! `scripts/verify.ps1`. Restent en CI : refus du principal (UNC, dossier, absent, trop gros) et fils introuvable.
#![cfg(windows)]

mod commun;

use std::path::Path;
use std::time::Duration;

use commun::{Scratch, child_exe};
use utsushi_app::subtitles::{SubtitleConfig, SubtitleError, analyse_file, open_subtitle_file, timed_text};
use utsushi_process::Timeouts;
use utsushi_ui::subtitles::SubtitleTrack;

const SRT: &str =
    "1\n00:00:01,000 --> 00:00:02,500\n<b>ZZ-TEST</b> premiere\n\n2\n00:00:03,000 --> 00:00:04,000\nseconde\nligne\n";

fn config() -> SubtitleConfig {
    SubtitleConfig { analyze_exe: child_exe("utsushi-analyze-child"), timeouts: Timeouts::default() }
}

fn analyse(path: &Path) -> Result<Vec<utsushi_ipc::SubtitleCue>, SubtitleError> {
    let file = open_subtitle_file(path)?;
    analyse_file(&config(), &file)
}

/// CT2 : GIVEN `ZZ-TEST-film.fr.srt` WHEN il est analysé par le fils confiné THEN les cues arrivent revalidées, triées.
#[test]
#[ignore = "lance le fils confiné réel : exige target/debug lisible par AppContainer (scripts/verify.ps1)"]
fn given_un_srt_valide_when_il_est_analyse_par_le_fils_confine_then_les_cues_arrivent() {
    let dir = Scratch::new("st-valide");
    let path = dir.write("ZZ-TEST-film.fr.srt", SRT.as_bytes());
    let cues = analyse(&path).expect("analyse");
    assert_eq!(cues.len(), 2);
    assert_eq!((cues[0].start_ms, cues[0].end_ms), (1_000, 2_500));
    assert_eq!((cues[1].start_ms, cues[1].end_ms), (3_000, 4_000));
    assert!(cues[0].lines[0].spans.iter().any(|s| s.bold && s.text == "ZZ-TEST"));
    assert_eq!(cues[1].lines.len(), 2);
}

/// ST.9 (9.2) : le contenu décide du format, jamais l'extension : un WebVTT et un ASS nommés `.srt` sont lus par le vrai
/// fils confiné, avec l'alignement et la couleur de l'ASS.
#[test]
#[ignore = "lance le fils confiné réel : exige target/debug lisible par AppContainer (scripts/verify.ps1)"]
fn given_un_webvtt_et_un_ass_nommes_srt_when_ils_sont_analyses_then_le_contenu_decide_du_format() {
    let dir = Scratch::new("st-contenu");
    let vtt = dir.write(
        "ZZ-TEST-faux-vtt.srt",
        b"WEBVTT

00:01.000 --> 00:02.500
ZZ-TEST <i>vtt</i>
",
    );
    let cues = analyse(&vtt).expect("analyse du WebVTT");
    assert_eq!((cues.len(), cues[0].start_ms, cues[0].end_ms), (1, 1_000, 2_500));
    assert!(cues[0].lines[0].spans.iter().any(|s| s.italic && s.text == "vtt"));

    let ass = "[Script Info]
ScriptType: v4.00+

[V4+ Styles]
Format: Name, PrimaryColour, Bold, Italic, Underline, Alignment
Style: Default, &H00FFFFFF, 0, 0, 0, 2

[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\an8}ZZ-TEST ass
";
    let faux = dir.write("ZZ-TEST-faux-ass.srt", ass.as_bytes());
    let cues = analyse(&faux).expect("analyse de l'ASS");
    assert_eq!((cues.len(), cues[0].alignment), (1, 8));
}

// ---- ST.9 : OpenSubtitles, .sup et fenêtres d'images avec le vrai fils confiné --------------------------------------

use std::fs::File;
use std::time::Instant;

use utsushi_ipc::{Codec, ErrorCode, Message, Peer};
use utsushi_process::{AppContainerProfile, Child, ChildSpec, Confinement, Event, Failure, Policies, Supervisor};

fn spawn_subtitles_child() -> (Supervisor, Child) {
    let supervisor = Supervisor::new().expect("job object");
    let spec = ChildSpec {
        exe: child_exe("utsushi-analyze-child"),
        args: vec!["--subtitles".into()],
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::ANALYZE),
    };
    let mut child = supervisor.spawn(&spec, Peer::Subtitles, Timeouts::default()).expect("fils lancé");
    // La poignée de main du fils précède toute ouverture.
    wait_for(&mut child, |event| matches!(event, Event::Message(Message::Hello { .. })));
    (supervisor, child)
}

/// Lit les événements jusqu'à celui que `until` accepte (ou une défaillance, ou 20 s) et rend tous ceux lus avant lui.
fn wait_for(child: &mut Child, until: impl Fn(&Event) -> bool) -> Vec<Event> {
    let mut seen = Vec::new();
    let end = Instant::now() + Duration::from_secs(20);
    while Instant::now() < end {
        if let Some(event) = child.next_event(Duration::from_millis(100)) {
            let done = until(&event) || matches!(event, Event::Failed(_));
            seen.push(event);
            if done {
                return seen;
            }
        }
    }
    panic!("événement attendu non reçu : {seen:?}");
}

fn sup_segment(pts_ms: u64, seg_type: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = b"PG".to_vec();
    out.extend_from_slice(&u32::try_from(pts_ms * 90).unwrap().to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.push(seg_type);
    out.extend_from_slice(&u16::try_from(payload.len()).unwrap().to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// Un flux `.sup` synthétique de `count` sous-titres d'une image 8 x 4 (le n-ième de `2 000 n + 1 000` à `+ 2 500` ms).
fn sup_stream(count: u64) -> Vec<u8> {
    let mut stream = Vec::new();
    for n in 0..count {
        let start = 2_000 * n + 1_000;
        let mut pcs = Vec::new();
        for v in [1920u16, 1080] {
            pcs.extend_from_slice(&v.to_be_bytes());
        }
        pcs.push(0x10);
        pcs.extend_from_slice(&u16::try_from(2 * n + 1).unwrap().to_be_bytes());
        pcs.extend_from_slice(&[0x80, 0x00, 0, 1]);
        pcs.extend_from_slice(&0u16.to_be_bytes());
        pcs.extend_from_slice(&[0, 0x00]);
        pcs.extend_from_slice(&100u16.to_be_bytes());
        pcs.extend_from_slice(&100u16.to_be_bytes());
        let mut wds = vec![1u8, 0];
        for v in [100u16, 100, 8, 4] {
            wds.extend_from_slice(&v.to_be_bytes());
        }
        let mut rle = Vec::new();
        for _ in 0..4 {
            rle.extend_from_slice(&[0x00, 0x88, 1, 0x00, 0x00]);
        }
        let mut ods = vec![0u8, 0, 0, 0xC0];
        let total = 4 + rle.len();
        ods.extend_from_slice(&[(total >> 16) as u8, (total >> 8) as u8, total as u8]);
        ods.extend_from_slice(&8u16.to_be_bytes());
        ods.extend_from_slice(&4u16.to_be_bytes());
        ods.extend_from_slice(&rle);
        let pds = [0u8, 0, 0, 16, 128, 128, 0, 1, 235, 128, 128, 255];
        let mut clear = Vec::new();
        for v in [1920u16, 1080] {
            clear.extend_from_slice(&v.to_be_bytes());
        }
        clear.push(0x10);
        clear.extend_from_slice(&u16::try_from(2 * n + 2).unwrap().to_be_bytes());
        clear.extend_from_slice(&[0x00, 0x00, 0, 0]);
        stream.extend_from_slice(&sup_segment(start, 0x16, &pcs));
        stream.extend_from_slice(&sup_segment(start, 0x17, &wds));
        stream.extend_from_slice(&sup_segment(start, 0x14, &pds));
        stream.extend_from_slice(&sup_segment(start, 0x15, &ods));
        stream.extend_from_slice(&sup_segment(start, 0x80, &[]));
        stream.extend_from_slice(&sup_segment(start + 1_500, 0x16, &clear));
        stream.extend_from_slice(&sup_segment(start + 1_500, 0x80, &[]));
    }
    stream
}

/// ST.9 (9.2, 9.3, 9.5) : un `.sup` ouvert par `OpenSubtitles` dans le vrai fils confiné (poignée en lecture seule, fil de
/// lecture du service sous AppContainer) : deux fenêtres reçoivent leurs images puis `SubtitleWindowDone`, et chaque
/// message passe par l'automate du principal (`Child::next_event`), qui refuserait tout écart au contrat.
#[test]
#[ignore = "lance le fils confiné réel : exige target/debug lisible par AppContainer (scripts/verify.ps1)"]
fn given_un_sup_when_open_subtitles_et_deux_fenetres_then_les_images_arrivent_puis_window_done() {
    let dir = Scratch::new("st-sup");
    let path = dir.write("ZZ-TEST-film.sup", &sup_stream(4));
    let file = File::open(&path).expect("fichier");
    let (_supervisor, mut child) = spawn_subtitles_child();
    child.open_subtitles(&file, 1, 0, Codec::Pgs).expect("OpenSubtitles");

    child.send(Message::SubtitleWindow { epoch: 1, from_ms: 0, to_ms: 4_000 }).expect("fenêtre 1");
    let events = wait_for(&mut child, |e| matches!(e, Event::Message(Message::SubtitleWindowDone { .. })));
    let images = events.iter().filter(|e| matches!(e, Event::Message(Message::SubtitleImage(_)))).count();
    assert_eq!(images, 2, "cues de 1 000 et de 3 000 : {events:?}");
    assert!(matches!(events.last(), Some(Event::Message(Message::SubtitleWindowDone { epoch: 1, from_ms: 0 }))));

    // Un saut : une fenêtre d'une époque supérieure est servie à son tour.
    child.send(Message::SubtitleWindow { epoch: 2, from_ms: 6_000, to_ms: 9_000 }).expect("fenêtre 2");
    let events = wait_for(&mut child, |e| matches!(e, Event::Message(Message::SubtitleWindowDone { .. })));
    assert!(events.iter().any(|e| matches!(e, Event::Message(Message::SubtitleImage(h)) if h.epoch == 2)));
    assert!(matches!(events.last(), Some(Event::Message(Message::SubtitleWindowDone { epoch: 2, from_ms: 6_000 }))));
}

/// ST.9 (9.2) : un contenu inconnu, ou un `.sup` dans une session texte, reçoit `UnsupportedSubtitle` du vrai fils ; un
/// WebVTT sans indice est lu en cues.
#[test]
#[ignore = "lance le fils confiné réel : exige target/debug lisible par AppContainer (scripts/verify.ps1)"]
fn given_open_subtitles_when_le_contenu_est_inconnu_ou_vtt_then_erreur_typee_ou_cues() {
    let dir = Scratch::new("st-open-subtitles");
    let inconnu = dir.write("ZZ-TEST-inconnu.srt", b"ZZ-TEST rien de connu ici\n");
    let (_supervisor, mut child) = spawn_subtitles_child();
    child.open_subtitles(&File::open(&inconnu).unwrap(), 1, 0, Codec::Srt).expect("OpenSubtitles");
    let events = wait_for(&mut child, |_| false);
    assert!(
        matches!(events.last(), Some(Event::Failed(Failure::Reported(ErrorCode::UnsupportedSubtitle)))),
        "{events:?}"
    );

    let vtt = dir.write("ZZ-TEST-film.vtt", b"WEBVTT\n\n00:01.000 --> 00:02.500\nZZ-TEST vtt\n");
    let (_supervisor, mut child) = spawn_subtitles_child();
    child.open_subtitles(&File::open(&vtt).unwrap(), 1, 0, Codec::Unknown).expect("OpenSubtitles");
    let events = wait_for(&mut child, |e| matches!(e, Event::Message(Message::SubtitleCues { last: true, .. })));
    assert!(matches!(events.last(), Some(Event::Message(Message::SubtitleCues { cues, .. })) if cues.len() == 1));
}

/// CT11 : fichier qui n'est pas du SRT (ou vide, ou texte binaire) : erreur typée, jamais de plantage.
#[test]
#[ignore = "lance le fils confiné réel : exige target/debug lisible par AppContainer (scripts/verify.ps1)"]
fn given_un_fichier_invalide_when_il_est_analyse_then_erreur_invalid() {
    let dir = Scratch::new("st-invalide");
    for (nom, octets) in [
        ("ZZ-TEST-pas-srt.srt", b"ceci n'est pas un fichier de sous-titres".to_vec()),
        ("ZZ-TEST-vide.srt", Vec::new()),
        ("ZZ-TEST-binaire.srt", (0u8..=255).cycle().take(4096).collect()),
    ] {
        let path = dir.write(nom, &octets);
        assert_eq!(analyse(&path).unwrap_err(), SubtitleError::Invalid, "{nom}");
    }
}

/// CT13 : un fichier de plus de 8 Mio est refusé avant même de lancer le fils, sans lire son contenu.
#[test]
fn given_un_fichier_de_plus_de_8_mio_when_il_est_ouvert_then_erreur_too_large_sans_fils() {
    let dir = Scratch::new("st-gros");
    let gros = dir.write("ZZ-TEST-gros.srt", &vec![b'a'; 8 * 1024 * 1024 + 1]);
    assert_eq!(open_subtitle_file(&gros).unwrap_err(), SubtitleError::TooLarge);
}

/// CT13 (défense en profondeur) : même un fichier qui franchit la pré-vérification du principal (il grossit après) est
/// refusé par le fils, qui borne sa lecture.
#[test]
#[ignore = "lance le fils confiné réel : exige target/debug lisible par AppContainer (scripts/verify.ps1)"]
fn given_un_srt_a_trop_de_cues_when_le_fils_l_analyse_then_erreur_too_large() {
    let dir = Scratch::new("st-cues");
    let mut srt = String::new();
    for i in 0..60_000 {
        srt.push_str(&format!("{}\n00:00:00,000 --> 00:00:01,000\nZ\n\n", i + 1));
    }
    let path = dir.write("ZZ-TEST-cues.srt", srt.as_bytes());
    assert_eq!(analyse(&path).unwrap_err(), SubtitleError::TooLarge);
}

/// CT17 : un chemin réseau UNC, un dossier ou un fichier absent sont refusés par le principal, sans lancer le fils.
#[test]
fn given_un_chemin_reseau_un_dossier_ou_un_fichier_absent_when_ouverts_then_refus_typed() {
    assert_eq!(open_subtitle_file(Path::new(r"\\serveur\partage\ZZ-TEST.srt")).unwrap_err(), SubtitleError::Network);
    assert_eq!(
        open_subtitle_file(Path::new(r"\\?\UNC\serveur\partage\ZZ-TEST.srt")).unwrap_err(),
        SubtitleError::Network
    );
    let dir = Scratch::new("st-refus");
    assert_eq!(open_subtitle_file(dir.dir()).unwrap_err(), SubtitleError::Unreadable);
    assert_eq!(open_subtitle_file(&dir.path("ZZ-TEST-absent.srt")).unwrap_err(), SubtitleError::Unreadable);
}

/// A3 : GIVEN un fils absent ou qui ne peut pas démarrer WHEN l'analyse est demandée THEN `Failed` (un avis, sans chemin),
/// rien ne plante.
#[test]
fn given_un_fils_introuvable_when_l_analyse_est_demandee_then_erreur_failed() {
    let dir = Scratch::new("st-fils");
    let path = dir.write("ZZ-TEST-film.fr.srt", SRT.as_bytes());
    let file = open_subtitle_file(&path).expect("ouvert");
    let absent = SubtitleConfig {
        analyze_exe: dir.path("utsushi-analyze-child-absent.exe"),
        timeouts: Timeouts { probe: Duration::from_secs(2), ..Timeouts::default() },
    };
    assert_eq!(analyse_file(&absent, &file).unwrap_err(), SubtitleError::Failed);
}

/// Un message d'erreur n'expose ni chemin ni texte du fichier.
#[test]
#[ignore = "lance le fils confiné réel : exige target/debug lisible par AppContainer (scripts/verify.ps1)"]
fn given_une_erreur_when_elle_est_affichee_then_aucun_chemin_ni_texte_du_fichier() {
    let dir = Scratch::new("st-msg");
    let path = dir.write("ZZ-TEST-secret-dialogue.srt", b"ZZ-TEST-dialogue-secret seulement du texte");
    let erreur = analyse(&path).unwrap_err();
    for texte in [format!("{erreur}"), format!("{erreur:?}")] {
        assert!(!texte.contains("secret") && !texte.contains("ZZ-TEST"), "{texte}");
    }
}

/// A2 : GIVEN `ZZ-TEST-film.fr.srt` analysé par le vrai fils WHEN la position avance THEN la cue s'affiche de son début
/// (inclus) à sa fin (exclue), en texte brut, et rien en dehors.
#[test]
#[ignore = "lance le fils confiné réel : exige target/debug lisible par AppContainer (scripts/verify.ps1)"]
fn given_un_srt_analyse_par_le_fils_when_la_position_avance_then_la_cue_s_affiche_de_son_debut_inclus_a_sa_fin_exclue()
{
    let dir = Scratch::new("st-a2");
    let path = dir.write("ZZ-TEST-film.fr.srt", SRT.as_bytes());
    let piste = SubtitleTrack::new("ZZ-TEST-film.fr.srt", timed_text(&analyse(&path).expect("analyse")));
    assert_eq!(piste.label(), "ZZ-TEST-film.fr.srt");
    assert_eq!(piste.text_at(999), None);
    assert_eq!(piste.text_at(1_000).as_deref(), Some("ZZ-TEST premiere"));
    assert_eq!(piste.text_at(2_499).as_deref(), Some("ZZ-TEST premiere"));
    assert_eq!(piste.text_at(2_500), None);
    assert_eq!(
        piste.text_at(3_000).as_deref(),
        Some(
            "seconde
ligne"
        )
    );
    assert_eq!(piste.text_at(4_000), None);
}

// ---- ST.10 : plafond mémoire du fils, piste intégrée refusée proprement, annulation ------------------------------------

use std::sync::atomic::{AtomicBool, Ordering};

use utsushi_app::subtitles::{analyse_track, analyse_tracks};
use utsushi_process::SUBTITLE_MEMORY_LIMIT_BYTES;

/// Critère 9.4 (ouvert par ST.9, fermé ici) : le fils de sous-titres tourne sous un Job Object à plafond mémoire, et un SRT
/// proche du maximum (6,4 Mio, 49 000 cues de deux lignes) passe en dessous : le pic mesuré par le noyau reste sous le plafond
/// (81 Mio mesurés pour 256 Mio de plafond ; à 64 Mio le fils était tué, voir `SUBTITLE_MEMORY_LIMIT_BYTES`).
#[test]
#[ignore = "lance le fils confiné réel : exige target/debug lisible par AppContainer (scripts/verify.ps1)"]
fn given_un_srt_proche_du_maximum_when_le_fils_l_analyse_then_le_pic_memoire_reste_sous_le_plafond_du_job() {
    let dir = Scratch::new("st-memoire");
    let heure =
        |ms: usize| format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1_000 % 60, ms % 1_000);
    let mut srt = String::new();
    let mut i = 0usize;
    while srt.len() < 8 * 1024 * 1024 - 400 && i < 49_000 {
        srt.push_str(&format!(
            "{}\n{} --> {}\n<b>ZZ-TEST</b> ligne un de la cue numero {i}\nligne deux de la cue numero {i} avec du texte\n\n",
            i + 1,
            heure(i * 100),
            heure(i * 100 + 50)
        ));
        i += 1;
    }
    let path = dir.write("ZZ-TEST-gros.srt", srt.as_bytes());
    let file = File::open(&path).expect("fichier");
    let (_supervisor, mut child) = spawn_subtitles_child();
    assert!(child.peak_memory_bytes().is_ok(), "le fils de sous-titres a son Job Object à plafond mémoire");
    child.open(&file, 1, 0).expect("Open");
    let events = wait_for(&mut child, |e| matches!(e, Event::Message(Message::SubtitleCues { last: true, .. })));
    let cues: usize = events
        .iter()
        .map(|e| match e {
            Event::Message(Message::SubtitleCues { cues, .. }) => cues.len(),
            _ => 0,
        })
        .sum();
    assert!(
        cues >= 10_000 && matches!(events.last(), Some(Event::Message(Message::SubtitleCues { last: true, .. }))),
        "le gros fichier est entièrement analysé : {cues} cues, fin : {:?}, taille {} octets",
        events.last().map(|e| match e {
            Event::Failed(f) => format!("{f:?}"),
            _ => "message".to_owned(),
        }),
        srt.len()
    );
    let peak = child.peak_memory_bytes().expect("pic mesuré");
    assert!(peak <= SUBTITLE_MEMORY_LIMIT_BYTES, "pic {peak} octets > plafond {SUBTITLE_MEMORY_LIMIT_BYTES}");
    eprintln!("pic mémoire du fils de sous-titres : {} Mio pour {cues} cues", peak / (1024 * 1024));
}

/// 10.3 : une piste intégrée texte (`OpenSubtitles` avec `track_id` non nul) que le fils ne sait pas encore lire (conteneur :
/// ST.7 et ST.8) reçoit `UnsupportedSubtitle` du vrai fils, que le principal traduit en `Unsupported` ; une piste image est
/// refusée tout de suite (dessin : ST.14) sans lancer le fils : un avis, rien ne plante.
#[test]
#[ignore = "lance le fils confiné réel : exige target/debug lisible par AppContainer (scripts/verify.ps1)"]
fn given_une_piste_integree_when_le_fils_ne_sait_pas_la_lire_then_erreur_unsupported_sans_plantage() {
    let dir = Scratch::new("st-integree");
    let video = dir.write("ZZ-TEST-film.mkv", b"ZZ-TEST contenu de conteneur factice");
    let file = File::open(&video).expect("fichier");
    for codec in [Codec::Srt, Codec::Pgs] {
        let resultat = analyse_track(&config(), &file, Some((2, codec)), &AtomicBool::new(false));
        assert_eq!(resultat.unwrap_err(), SubtitleError::Unsupported, "{codec:?}");
    }
}

/// ST.7b : lecture de bout en bout d'une piste MKV (SRT) et d'une piste MP4 (`tx3g`) dans le vrai fils confine
/// (`utsushi-analyze-child --subtitles`), plus refus `Unsupported` sur une piste MKV compressee zlib.
#[test]
#[ignore = "lance le fils confiné réel : exige target/debug lisible par AppContainer (scripts/verify.ps1)"]
fn given_un_mkv_et_un_mp4_valides_when_piste_integree_lue_par_le_fils_confine_then_cues_et_zlib_refuse() {
    use utsushi_analyze::corpus_subtitles::{reference_mkv_compressed, reference_mkv_subtitles, reference_mp4_tx3g};

    let dir = Scratch::new("st7b-conteneurs");
    let mkv_path = dir.write("ZZ-TEST-sous-titres.mkv", &reference_mkv_subtitles());
    let mkv_cues =
        analyse_track(&config(), &File::open(&mkv_path).expect("mkv"), Some((2, Codec::Srt)), &AtomicBool::new(false))
            .expect("piste SRT MKV lue par le fils confine");
    assert_eq!(mkv_cues.len(), 1);
    assert_eq!((mkv_cues[0].start_ms, mkv_cues[0].end_ms), (4_000, 6_000));

    let mp4_path = dir.write("ZZ-TEST-film.mp4", &reference_mp4_tx3g());
    let mp4_cues =
        analyse_track(&config(), &File::open(&mp4_path).expect("mp4"), Some((2, Codec::Tx3g)), &AtomicBool::new(false))
            .expect("piste tx3g MP4 lue par le fils confine");
    assert_eq!(mp4_cues.len(), 3);
    assert_eq!(mp4_cues[0].lines[0].spans[0].text, "ZZ-TEST Bonjour");

    let zlib_path = dir.write("ZZ-TEST-compresse.mkv", &reference_mkv_compressed());
    let err = analyse_track(
        &config(),
        &File::open(&zlib_path).expect("mkv zlib"),
        Some((2, Codec::Srt)),
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert_eq!(err, SubtitleError::Unsupported);
}

/// 10.4 : un travail annulé (changement de fichier, fermeture, autre choix) s'arrête tout de suite, sans lancer le fils.
#[test]
fn given_un_travail_annule_when_l_analyse_demarre_then_elle_s_arrete_sans_lancer_le_fils() {
    let dir = Scratch::new("st-annule");
    let path = dir.write("ZZ-TEST-film.fr.srt", SRT.as_bytes());
    let file = open_subtitle_file(&path).expect("ouvert");
    let absent = SubtitleConfig {
        analyze_exe: dir.path("utsushi-analyze-child-absent.exe"),
        timeouts: Timeouts { probe: Duration::from_secs(2), ..Timeouts::default() },
    };
    let cancel = AtomicBool::new(true);
    assert!(cancel.load(Ordering::Acquire));
    assert_eq!(analyse_track(&absent, &file, None, &cancel).unwrap_err(), SubtitleError::Failed);
}

/// Variante gourmande du texte : 4 000 cues de deux lignes aux fragments de style nombreux (22 balises par cue, soit environ
/// 88 000 des 100 000 balises que l'analyseur accepte par fichier). Le fils doit la servir sous le plafond.
#[test]
#[ignore = "lance le fils confiné réel : exige target/debug lisible par AppContainer (scripts/verify.ps1)"]
fn given_un_srt_a_fragments_de_style_nombreux_when_le_fils_l_analyse_then_le_pic_memoire_reste_sous_le_plafond() {
    let dir = Scratch::new("st-memoire-styles");
    let heure =
        |ms: usize| format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1_000 % 60, ms % 1_000);
    let mut srt = String::new();
    let mut i = 0usize;
    while srt.len() < 8 * 1024 * 1024 - 400 && i < 4_000 {
        srt.push_str(&format!(
            "{}
{} --> {}
<b>a</b><i>b</i><u>c</u><b>d</b><i>e</i><u>f</u><b>g</b><i>h</i>
<i>un</i> <b>deux</b> <u>trois</u> quatre

",
            i + 1,
            heure(i * 100),
            heure(i * 100 + 50)
        ));
        i += 1;
    }
    let path = dir.write("ZZ-TEST-styles.srt", srt.as_bytes());
    let file = File::open(&path).expect("fichier");
    let (_supervisor, mut child) = spawn_subtitles_child();
    child.open(&file, 1, 0).expect("Open");
    let events = wait_for(&mut child, |e| matches!(e, Event::Message(Message::SubtitleCues { last: true, .. })));
    assert!(
        matches!(events.last(), Some(Event::Message(Message::SubtitleCues { last: true, .. }))),
        "analysé jusqu'au bout ({} octets, {i} cues), fin : {:?}",
        srt.len(),
        events.last().map(|e| match e {
            Event::Failed(f) => format!("{f:?}"),
            _ => "message".to_owned(),
        })
    );
    let peak = child.peak_memory_bytes().expect("pic mesuré");
    assert!(peak <= SUBTITLE_MEMORY_LIMIT_BYTES, "pic {peak} octets > plafond {SUBTITLE_MEMORY_LIMIT_BYTES}");
    eprintln!(
        "pic mémoire du fils (SRT à fragments de style, {i} cues, {} Mio) : {} Mio",
        srt.len() / (1024 * 1024),
        peak / (1024 * 1024)
    );
}

/// Forme hostile mais bornée en octets : 50 000 cues de dix lignes de deux caractères (le maximum de lignes par cue : 500 000
/// fragments, au-delà des 200 000 que le contrat accepte). Le fils doit la refuser sans abîmer le principal : soit par le code
/// `LimitExceeded`, soit tué par le plafond mémoire si l'analyse l'atteint avant. Jamais un succès, jamais un plantage du principal.
#[test]
#[ignore = "lance le fils confiné réel : exige target/debug lisible par AppContainer (scripts/verify.ps1)"]
fn given_un_srt_hostile_de_dix_lignes_courtes_par_cue_when_le_fils_l_analyse_then_il_est_refuse_sans_abimer_le_principal()
 {
    let dir = Scratch::new("st-hostile-lignes");
    let heure =
        |ms: usize| format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1_000 % 60, ms % 1_000);
    let mut srt = String::new();
    for i in 0..50_000usize {
        srt.push_str(&format!(
            "{}
{} --> {}
{}
",
            i + 1,
            heure(i * 100),
            heure(i * 100 + 50),
            "ab
"
            .repeat(10)
        ));
    }
    let path = dir.write("ZZ-TEST-lignes.srt", srt.as_bytes());
    let file = File::open(&path).expect("fichier");
    let (_supervisor, mut child) = spawn_subtitles_child();
    child.open(&file, 1, 0).expect("Open");
    let events = wait_for(&mut child, |e| matches!(e, Event::Message(Message::SubtitleCues { last: true, .. })));
    assert!(
        matches!(
            events.last(),
            Some(Event::Failed(
                Failure::Reported(ErrorCode::LimitExceeded | ErrorCode::SubtitleTooLarge) | Failure::Exited(_)
            ))
        ),
        "refus attendu, fin : {:?}",
        events.last().map(|e| match e {
            Event::Failed(f) => format!("{f:?}"),
            _ => "message".to_owned(),
        })
    );
}

/// Un flux `.sup` de `count` sous-titres plein cadre `width` x `height` (image unie), assez gros pour approcher le budget de
/// 32 Mio d'octets indexés vivants du décodeur PGS : le n-ième de `2 000 n + 1 000` à `+ 1 500` ms.
fn sup_stream_big(count: u64, width: u16, height: u16) -> Vec<u8> {
    let mut stream = Vec::new();
    for n in 0..count {
        let start = 2_000 * n + 1_000;
        let mut pcs = Vec::new();
        for v in [width, height] {
            pcs.extend_from_slice(&v.to_be_bytes());
        }
        pcs.push(0x10);
        pcs.extend_from_slice(&u16::try_from(2 * n + 1).unwrap().to_be_bytes());
        pcs.extend_from_slice(&[0x80, 0x00, 0, 1]);
        pcs.extend_from_slice(&0u16.to_be_bytes());
        pcs.extend_from_slice(&[0, 0x00]);
        pcs.extend_from_slice(&0u16.to_be_bytes());
        pcs.extend_from_slice(&0u16.to_be_bytes());
        let mut wds = vec![1u8, 0];
        for v in [0u16, 0, width, height] {
            wds.extend_from_slice(&v.to_be_bytes());
        }
        // Une ligne = une course de `width` pixels de couleur 1 (code 0x00, 0xC0 | haut, bas, couleur), puis fin de ligne.
        let run = [0x00, 0xC0 | (width >> 8) as u8, (width & 0xFF) as u8, 1, 0x00, 0x00];
        let rle: Vec<u8> = (0..height).flat_map(|_| run).collect();
        let mut ods = vec![0u8, 0, 0, 0xC0];
        let total = 4 + rle.len();
        ods.extend_from_slice(&[(total >> 16) as u8, (total >> 8) as u8, total as u8]);
        ods.extend_from_slice(&width.to_be_bytes());
        ods.extend_from_slice(&height.to_be_bytes());
        ods.extend_from_slice(&rle);
        let pds = [0u8, 0, 0, 16, 128, 128, 0, 1, 235, 128, 128, 255];
        let mut clear = Vec::new();
        for v in [width, height] {
            clear.extend_from_slice(&v.to_be_bytes());
        }
        clear.push(0x10);
        clear.extend_from_slice(&u16::try_from(2 * n + 2).unwrap().to_be_bytes());
        clear.extend_from_slice(&[0x00, 0x00, 0, 0]);
        stream.extend_from_slice(&sup_segment(start, 0x16, &pcs));
        stream.extend_from_slice(&sup_segment(start, 0x17, &wds));
        stream.extend_from_slice(&sup_segment(start, 0x14, &pds));
        stream.extend_from_slice(&sup_segment(start, 0x15, &ods));
        stream.extend_from_slice(&sup_segment(start, 0x80, &[]));
        stream.extend_from_slice(&sup_segment(start + 1_500, 0x16, &clear));
        stream.extend_from_slice(&sup_segment(start + 1_500, 0x80, &[]));
    }
    stream
}

/// Pire cas légitime du fils pour le plafond mémoire : un `.sup` proche du budget de 32 Mio d'octets indexés vivants du
/// décodeur PGS (douze images de 2 048 x 1 500, 3 Mpx chacune), lu par fenêtres. Il doit être servi sans que le fils soit tué, et
/// le pic mesuré par le noyau reste sous `SUBTITLE_MEMORY_LIMIT_BYTES`.
#[test]
#[ignore = "lance le fils confiné réel : exige target/debug lisible par AppContainer (scripts/verify.ps1)"]
fn given_un_sup_proche_du_budget_pgs_when_le_fils_le_sert_par_fenetres_then_le_pic_memoire_reste_sous_le_plafond() {
    let dir = Scratch::new("st-memoire-pgs");
    let stream = sup_stream_big(12, 2_048, 1_500);
    let path = dir.write("ZZ-TEST-gros.sup", &stream);
    let file = File::open(&path).expect("fichier");
    let (_supervisor, mut child) = spawn_subtitles_child();
    child.open_subtitles(&file, 1, 0, Codec::Pgs).expect("OpenSubtitles");
    child.send(Message::SubtitleWindow { epoch: 1, from_ms: 0, to_ms: 30_000 }).expect("fenêtre");
    let events = wait_for(&mut child, |e| matches!(e, Event::Message(Message::SubtitleWindowDone { .. })));
    let images = events.iter().filter(|e| matches!(e, Event::Message(Message::SubtitleImage(_)))).count();
    assert!(
        matches!(events.last(), Some(Event::Message(Message::SubtitleWindowDone { epoch: 1, from_ms: 0 }))),
        "fin : {:?}",
        events.last().map(|e| format!("{e:?}").chars().take(120).collect::<String>())
    );
    assert!(images >= 6, "des images de 3 Mpx arrivent : {images}");
    let peak = child.peak_memory_bytes().expect("pic mesuré");
    assert!(peak <= SUBTITLE_MEMORY_LIMIT_BYTES, "pic {peak} octets > plafond {SUBTITLE_MEMORY_LIMIT_BYTES}");
    eprintln!(
        "pic mémoire du fils pour {images} images de 3 Mpx ({} Mio de .sup) : {} Mio",
        stream.len() / (1024 * 1024),
        peak / (1024 * 1024)
    );
}

/// Lot S-a (S17, S20) : GIVEN un MKV à trois pistes texte WHEN l'une est choisie THEN le **même** fils confiné rend la
/// piste demandée d'abord, puis les deux autres.
#[test]
#[ignore = "lance le fils confiné réel : exige target/debug lisible par AppContainer (scripts/verify.ps1)"]
fn given_un_mkv_a_trois_pistes_when_une_est_choisie_then_les_autres_arrivent_de_la_meme_session() {
    use utsushi_analyze::corpus_subtitles::{MkvSubtitleTrack, build_mkv_subtitles};

    let dir = Scratch::new("sa-pistes");
    let tracks = [2, 3, 4].map(|number| MkvSubtitleTrack::srt(number, "fre", "ZZ-TEST"));
    let video = dir.write("ZZ-TEST-pistes.mkv", &build_mkv_subtitles(&tracks));
    let file = File::open(&video).expect("fichier");
    let mut received = Vec::new();
    analyse_tracks(&config(), &file, Some((3, Codec::Srt)), &AtomicBool::new(false), |id, cues| {
        received.push((id, cues.len()));
    })
    .expect("analyse");
    assert_eq!(received, [(None, 1), (Some(2), 1), (Some(4), 1)]);
}

/// Lot S-a : GIVEN de grosses pistes (des centaines de lots) WHEN le principal met du temps à traiter la piste affichée
/// THEN les autres pistes arrivent quand même : la file de réception bornée ne déborde pas.
#[test]
#[ignore = "lance le fils confiné réel : exige target/debug lisible par AppContainer (scripts/verify.ps1)"]
fn given_de_grosses_pistes_when_le_principal_traine_then_toutes_les_pistes_arrivent() {
    use utsushi_analyze::corpus_subtitles::{MkvSubtitleBlock, MkvSubtitleTrack, build_mkv_subtitles};

    let dir = Scratch::new("sa-grosses");
    let tracks = [2, 3, 4, 5].map(|number| {
        let mut track = MkvSubtitleTrack::srt(number, "fre", "ZZ-TEST");
        track.blocks = (0..20_000)
            .map(|i| MkvSubtitleBlock {
                timestamp_ms: (i % 30_000) as i16,
                duration_ms: Some(1),
                data: format!("ZZ-TEST replique fictive numero {i}, assez longue pour remplir des lots").into_bytes(),
            })
            .collect();
        track
    });
    let video = dir.write("ZZ-TEST-grosses.mkv", &build_mkv_subtitles(&tracks));
    let file = File::open(&video).expect("fichier");
    let mut received = Vec::new();
    analyse_tracks(&config(), &file, Some((2, Codec::Srt)), &AtomicBool::new(false), |id, _| {
        std::thread::sleep(Duration::from_millis(500));
        received.push(id);
    })
    .expect("analyse");
    assert_eq!(received, [None, Some(3), Some(4), Some(5)]);
}

/// Lot S-a (S19) : GIVEN des pistes au plafond d'ensemble (près de 100 000 cues et 16 Mio) WHEN l'une est choisie THEN le
/// pic mémoire du fils, mesuré par le noyau, reste sous le plafond de son Job Object.
#[test]
#[ignore = "lance le fils confiné réel : exige target/debug lisible par AppContainer (scripts/verify.ps1)"]
fn given_des_pistes_au_plafond_d_ensemble_when_le_fils_les_lit_then_le_pic_memoire_reste_sous_le_plafond() {
    use utsushi_analyze::corpus_subtitles::{MkvSubtitleBlock, MkvSubtitleTrack, build_mkv_subtitles};

    let dir = Scratch::new("sa-memoire");
    let tracks = [2, 3, 4].map(|number| {
        let mut track = MkvSubtitleTrack::srt(number, "fre", "ZZ-TEST");
        track.blocks = (0..49_000)
            .map(|i| MkvSubtitleBlock {
                timestamp_ms: (i % 30_000) as i16,
                duration_ms: Some(1),
                data: format!("<b>ZZ-TEST</b> replique fictive {i}\nseconde ligne fictive {i:0>100}").into_bytes(),
            })
            .collect();
        track
    });
    let video = dir.write("ZZ-TEST-plafond.mkv", &build_mkv_subtitles(&tracks));
    let file = File::open(&video).expect("fichier");
    let (_supervisor, mut child) = spawn_subtitles_child();
    child.open_subtitles(&file, 1, 2, Codec::Srt).expect("OpenSubtitles");
    let events = wait_for(&mut child, |e| matches!(e, Event::Message(Message::SubtitleTracksDone)));
    let extras = events.iter().filter(|e| matches!(e, Event::Message(Message::SubtitleNextTrack { .. }))).count();
    assert!(matches!(events.last(), Some(Event::Message(Message::SubtitleTracksDone))), "session incomplète");
    let peak = child.peak_memory_bytes().expect("pic mesuré");
    assert!(peak <= SUBTITLE_MEMORY_LIMIT_BYTES, "pic {peak} octets > plafond");
    eprintln!("pic mémoire du fils : {} Mio, {extras} autre(s) piste(s)", peak / (1024 * 1024));
}

/// Au plafond d'une piste ASS intégrée (50 000 événements, près de 8 Mio, 200 000 fragments), le vrai fils reste sous le
/// plafond mémoire de son Job Object.
#[test]
#[ignore = "lance le fils confiné réel : exige target/debug lisible par AppContainer (scripts/verify.ps1)"]
fn given_une_piste_ass_au_plafond_when_le_fils_la_lit_then_le_pic_memoire_reste_sous_le_plafond_du_job() {
    use utsushi_analyze::corpus_subtitles::{MkvSubtitleBlock, MkvSubtitleTrack, build_mkv_subtitles};

    let dir = Scratch::new("st-memoire-ass");
    let text =
        format!("0,0,Default,,0,0,0,,{}", r"{\pos(100,200)\fs40\i1}ZZ-TEST{\i0\frz12\blur0.6} panneau ".repeat(2));
    let mut track = MkvSubtitleTrack::ass(2, "fra", "ZZ-TEST plafond");
    track.blocks = (0..50_000)
        .map(|_| MkvSubtitleBlock { timestamp_ms: 0, duration_ms: Some(10), data: text.clone().into_bytes() })
        .collect();
    let file = File::open(dir.write("ZZ-TEST-plafond.mkv", &build_mkv_subtitles(&[track]))).expect("MKV");
    let (_supervisor, mut child) = spawn_subtitles_child();
    let started = std::time::Instant::now();
    child.open_subtitles(&file, 1, 2, Codec::Ass).expect("OpenSubtitles");
    let events = wait_for(&mut child, |e| matches!(e, Event::Message(Message::SubtitleTracksDone)));
    let cues: usize = events
        .iter()
        .map(|e| match e {
            Event::Message(Message::SubtitleCues { cues, .. }) => cues.len(),
            _ => 0,
        })
        .sum();
    let peak = child.peak_memory_bytes().expect("pic mesuré");
    eprintln!(
        "ASS au plafond : {} Mio, {cues} cues, {} ms, {} octets de blocs",
        peak / (1024 * 1024),
        started.elapsed().as_millis(),
        50_000 * text.len()
    );
    assert_eq!(cues, 50_000);
    assert!(peak <= SUBTITLE_MEMORY_LIMIT_BYTES, "pic {peak} octets > plafond {SUBTITLE_MEMORY_LIMIT_BYTES}");
}
