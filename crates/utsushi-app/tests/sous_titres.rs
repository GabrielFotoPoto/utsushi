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
