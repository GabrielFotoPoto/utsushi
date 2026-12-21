//! Coherence des erreurs de l'analyseur SRT : une cue fautive est ignoree quand il reste une cue valide,
//! un fichier sans aucune cue valide renvoie la premiere erreur rencontree, et le nombre de cues ignorees
//! est expose sans changer la signature de `parse_srt`. Donnees fictives ZZ-TEST-*.

use utsushi_analyze::subtitles::srt::{MAX_CUES, MAX_TAGS_PER_FILE, SrtError, parse_srt, parse_srt_report};

fn horodatage(ms: u64) -> String {
    format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1_000 % 60, ms % 1_000)
}

fn cue_valide(indexe: u32, debut_ms: u64, texte: &str) -> String {
    format!("{indexe}\n{} --> {}\n{texte}\n\n", horodatage(debut_ms), horodatage(debut_ms + 500))
}

#[test]
fn given_une_cue_malformee_et_des_cues_valides_when_analyse_then_cue_ignoree_et_suivantes_lues() {
    let mut srt = cue_valide(1, 1_000, "ZZ-TEST-avant");
    srt.push_str("2\n00:AA:02,000 --> 00:00:03,000\nZZ-TEST-fautive\n\n");
    srt.push_str(&cue_valide(3, 4_000, "ZZ-TEST-apres"));

    let rapport = parse_srt_report(srt.as_bytes()).expect("les cues valides restent lisibles");
    assert_eq!(rapport.cues.len(), 2);
    assert_eq!(rapport.ignored_cues, 1);
    assert_eq!(rapport.cues[0].plain_text(), "ZZ-TEST-avant");
    assert_eq!(rapport.cues[1].plain_text(), "ZZ-TEST-apres");
    assert_eq!(parse_srt(srt.as_bytes()).expect("meme lecture").len(), 2);
}

#[test]
fn given_une_cue_avec_balises_trop_imbriquees_when_analyse_then_cue_ignoree_et_suivantes_lues() {
    let mut srt = cue_valide(1, 1_000, "ZZ-TEST-avant");
    srt.push_str(&format!(
        "2\n00:00:02,000 --> 00:00:03,000\n{}ZZ-TEST-imbriquee{}\n\n",
        "<b>".repeat(64),
        "</b>".repeat(64)
    ));
    srt.push_str(&cue_valide(3, 4_000, "ZZ-TEST-apres"));

    let rapport = parse_srt_report(srt.as_bytes()).expect("les cues valides restent lisibles");
    assert_eq!(rapport.cues.len(), 2);
    assert_eq!(rapport.ignored_cues, 1);
    assert_eq!(rapport.cues[1].plain_text(), "ZZ-TEST-apres");
}

#[test]
fn given_un_fichier_sans_aucune_cue_valide_when_analyse_then_premiere_erreur_renvoyee() {
    let mut srt = String::from("1\n00:00:05,000 --> 00:00:04,999\nZZ-TEST-ordre\n\n");
    srt.push_str("2\n00:AA:02,000 --> 00:00:03,000\nZZ-TEST-minutage\n\n");

    assert_eq!(parse_srt_report(srt.as_bytes()).unwrap_err(), SrtError::InvalidTimingOrder);
    assert_eq!(parse_srt(srt.as_bytes()).unwrap_err(), SrtError::InvalidTimingOrder);

    let imbriquee = format!("1\n00:00:01,000 --> 00:00:02,000\n{}ZZ-TEST{}\n", "<b>".repeat(64), "</b>".repeat(64));
    assert_eq!(parse_srt(imbriquee.as_bytes()).unwrap_err(), SrtError::TagNestingTooDeep);
}

#[test]
fn given_des_cues_ignorees_et_un_fichier_valide_when_analyse_then_compteur_expose() {
    let mut srt = cue_valide(1, 1_000, "ZZ-TEST-une");
    srt.push_str("2\nligne sans minutage\nZZ-TEST-deux\n\n");
    srt.push_str("3\n00:00:00,000 --> 01:00:00,001\nZZ-TEST-trois\n\n");
    srt.push_str(&cue_valide(4, 5_000, "ZZ-TEST-quatre"));

    let rapport = parse_srt_report(srt.as_bytes()).expect("deux cues valides");
    assert_eq!(rapport.cues.len(), 2);
    assert_eq!(rapport.ignored_cues, 2);
    assert_eq!(parse_srt(srt.as_bytes()).expect("deux cues valides").len(), 2);

    let aucune = parse_srt_report(cue_valide(1, 1_000, "ZZ-TEST-seule").as_bytes()).expect("aucune cue ignoree");
    assert_eq!(aucune.ignored_cues, 0);
}

#[test]
fn given_une_cue_ignoree_avec_trop_de_balises_when_analyse_then_plafond_de_balises_toujours_fatal() {
    let mut srt = String::from("1\n00:AA:02,000 --> 00:00:03,000\n");
    let ligne = "<b></b>".repeat(15_000);
    for _ in 0..10 {
        srt.push_str(&ligne);
        srt.push('\n');
    }
    srt.push('\n');
    srt.push_str(&cue_valide(2, 4_000, "ZZ-TEST-apres"));
    assert!(srt.len() < 8 * 1024 * 1024, "le fichier doit rester sous 8 Mio");
    assert_eq!(parse_srt_report(srt.as_bytes()).unwrap_err(), SrtError::TooManyTags);
}

#[test]
fn given_des_blocs_ignores_au_dela_du_plafond_when_analyse_then_erreur_de_plafond_fatale() {
    let mut srt = String::new();
    for indexe in 0..MAX_CUES {
        srt.push_str(&format!("{indexe}\n00:AA:02,000 --> 00:00:03,000\nZZ-TEST-fautive\n\n"));
    }
    srt.push_str(&cue_valide(MAX_CUES as u32, 4_000, "ZZ-TEST-apres"));
    assert!(srt.len() < 8 * 1024 * 1024, "le fichier doit rester sous 8 Mio");
    assert_eq!(parse_srt_report(srt.as_bytes()).unwrap_err(), SrtError::TooManyCues);
}

#[test]
fn given_des_blocs_invalides_dont_la_premiere_ligne_porte_des_balises_when_analyse_then_plafond_fatal() {
    // Un bloc d'une seule ligne de texte (ni index ni minutage) est ignore, mais ses balises doivent compter.
    let ligne = "<>".repeat(65_000);
    assert!(ligne.len() < 128 * 1024, "la ligne doit rester sous 128 Kio");
    let mut srt = String::new();
    for _ in 0..2 {
        srt.push_str(&ligne);
        srt.push_str("\n\n");
    }
    srt.push_str(&cue_valide(1, 4_000, "ZZ-TEST-apres"));
    assert!(srt.len() < 8 * 1024 * 1024, "le fichier doit rester sous 8 Mio");
    let balises = 2 * ligne.bytes().filter(|octet| *octet == b'<').count();
    assert!(balises > MAX_TAGS_PER_FILE, "le test doit depasser le plafond de balises");
    assert_eq!(parse_srt_report(srt.as_bytes()).unwrap_err(), SrtError::TooManyTags);
}

#[test]
fn given_des_cues_trop_imbriquees_dont_le_reste_de_ligne_porte_des_balises_when_analyse_then_plafond_fatal() {
    // L'analyse s'arrete a la 17e balise ouverte : le reste de la ligne doit quand meme etre compte.
    let debut = "<b>".repeat(17);
    let reste = "<>".repeat(60_000);
    assert!(debut.len() + reste.len() + 8 < 128 * 1024, "la ligne doit rester sous 128 Kio");
    let mut srt = String::new();
    for indexe in 0..2u32 {
        srt.push_str(&format!("{indexe}\n00:00:01,000 --> 00:00:02,000\n{debut}{reste}ZZ-TEST\n\n"));
    }
    srt.push_str(&cue_valide(3, 4_000, "ZZ-TEST-apres"));
    assert!(srt.len() < 8 * 1024 * 1024, "le fichier doit rester sous 8 Mio");
    let balises = 2 * reste.bytes().filter(|octet| *octet == b'<').count();
    assert!(balises > MAX_TAGS_PER_FILE, "le test doit depasser le plafond de balises");
    assert_eq!(parse_srt_report(srt.as_bytes()).unwrap_err(), SrtError::TooManyTags);
}

#[test]
fn given_une_cue_ignoree_au_total_exact_de_balises_when_analyse_then_aucune_balise_fantome() {
    // Total reel du fichier : exactement MAX_TAGS_PER_FILE. La balise qui declenche TagNestingTooDeep est deja
    // comptee : le reste de la ligne ne doit pas la compter une seconde fois.
    let debut = "<b>".repeat(17);
    let corps = "<>".repeat(65_000);
    let ligne = "<>".repeat(3_800);
    let mut srt = format!("1\n00:00:01,000 --> 00:00:02,000\n{debut}{corps}ZZ-TEST\n");
    for _ in 0..9 {
        srt.push_str(&ligne);
        srt.push('\n');
    }
    srt.push('\n');
    let balises_ignoree = debut.len() / 3 + corps.len() / 2 + 9 * ligne.len() / 2;
    let reste = MAX_TAGS_PER_FILE - balises_ignoree;
    srt.push_str(&format!("2\n00:00:03,000 --> 00:00:04,000\n{}ZZ-TEST-apres\n\n", "<>".repeat(reste)));
    assert!(srt.len() < 8 * 1024 * 1024, "le fichier doit rester sous 8 Mio");
    let rapport = parse_srt_report(srt.as_bytes()).expect("total exact de balises : aucune balise fantome");
    assert_eq!(rapport.cues.len(), 1);
    assert_eq!(rapport.ignored_cues, 1);
}
