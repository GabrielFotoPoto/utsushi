//! Coherence des erreurs de l'analyseur ASS, alignee sur les regles de l'analyseur SRT : un evenement fautif est
//! ignore quand il reste au moins une cue valide, sinon la premiere erreur rencontree est renvoyee ; les plafonds
//! globaux restent fatals et cumules sur tout le fichier. Donnees fictives ZZ-TEST-* uniquement.

use utsushi_analyze::subtitles::ass::{
    AssError, MAX_CUE_TEXT_BYTES, MAX_EVENTS, MAX_TAGS_PER_FILE, parse_ass, parse_ass_report,
};

const EN_TETE: &str = "[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";

fn evenement(debut: &str, fin: &str, texte: &str) -> String {
    format!("Dialogue: 0,{debut},{fin},Default,,0,0,0,,{texte}\n")
}

#[test]
fn given_un_evenement_fautif_et_deux_valides_when_analyse_then_deux_cues_et_un_ignore() {
    let mut ass = String::from(EN_TETE);
    ass.push_str(&evenement("0:00:01.00", "0:00:02.00", "ZZ-TEST-avant"));
    ass.push_str(&evenement("0:AA:03.00", "0:00:04.00", "ZZ-TEST-fautif"));
    ass.push_str(&evenement("0:00:05.00", "0:00:06.00", "ZZ-TEST-apres"));

    let rapport = parse_ass_report(ass.as_bytes()).expect("les cues valides restent lisibles");
    assert_eq!(rapport.cues.len(), 2);
    assert_eq!(rapport.ignored_cues, 1);
    assert_eq!(rapport.cues[0].plain_text(), "ZZ-TEST-avant");
    assert_eq!(rapport.cues[1].plain_text(), "ZZ-TEST-apres");
    assert_eq!(parse_ass(ass.as_bytes()).expect("meme lecture").len(), 2);
}

#[test]
fn given_un_fichier_sans_aucune_cue_valide_when_analyse_then_premiere_erreur_renvoyee() {
    let mut ass = String::from(EN_TETE);
    ass.push_str(&evenement("0:00:05.00", "0:00:04.99", "ZZ-TEST-ordre"));
    ass.push_str(&evenement("0:AA:03.00", "0:00:04.00", "ZZ-TEST-minutage"));

    assert_eq!(parse_ass_report(ass.as_bytes()).unwrap_err(), AssError::InvalidTimingOrder);
    assert_eq!(parse_ass(ass.as_bytes()).unwrap_err(), AssError::InvalidTimingOrder);

    let imbrique =
        format!("{EN_TETE}{}", evenement("0:00:01.00", "0:00:02.00", &format!("{}{}ZZ-TEST", "{".repeat(200), "x")));
    assert_eq!(parse_ass(imbrique.as_bytes()).unwrap_err(), AssError::BraceNestingTooDeep);
}

#[test]
fn given_des_balises_reparties_sur_plusieurs_evenements_ignores_when_analyse_then_plafond_fatal() {
    // Chaque evenement ignore reste sous le plafond ; c'est le cumul sur tout le fichier qui le depasse.
    let surcharge = format!("{{{}}}", "\\b1".repeat(15_000));
    assert!(surcharge.len() < 128 * 1024, "la ligne doit rester sous 128 Kio");
    let mut ass = String::from(EN_TETE);
    for _ in 0..10 {
        ass.push_str(&evenement("0:AA:01.00", "0:00:02.00", &surcharge));
    }
    ass.push_str(&evenement("0:00:05.00", "0:00:06.00", "ZZ-TEST-apres"));
    assert!(ass.len() < 8 * 1024 * 1024, "le fichier doit rester sous 8 Mio");
    let balises = 10 * surcharge.bytes().filter(|octet| *octet == b'\\').count();
    assert!(balises > MAX_TAGS_PER_FILE, "le test doit depasser le plafond de balises");
    assert_eq!(parse_ass_report(ass.as_bytes()).unwrap_err(), AssError::TooManyTags);
}

#[test]
fn given_un_evenement_valide_puis_un_evenement_ignore_when_analyse_then_le_cumul_des_balises_reste_fatal() {
    // Chaque evenement reste sous le plafond ; c'est le cumul du valide et de l'ignore qui le depasse.
    // Un evenement ignore ne doit donc pas faire repartir le compteur de balises de zero.
    let surcharge = format!("{{{}}}", "\\".repeat(60_000));
    assert!(surcharge.len() < 128 * 1024, "la ligne doit rester sous 128 Kio");
    let tags_par_evenement = surcharge.bytes().filter(|octet| *octet == b'\\').count();
    assert!(tags_par_evenement < MAX_TAGS_PER_FILE, "chaque evenement doit rester sous le plafond");
    assert!(2 * tags_par_evenement > MAX_TAGS_PER_FILE, "le cumul doit depasser le plafond");

    let mut ass = String::from(EN_TETE);
    ass.push_str(&evenement("0:00:01.00", "0:00:02.00", &format!("ZZ-TEST-valide{surcharge}")));
    ass.push_str(&evenement("0:AA:03.00", "0:00:04.00", &format!("ZZ-TEST-ignore{surcharge}")));
    assert!(ass.len() < 8 * 1024 * 1024, "le fichier doit rester sous 8 Mio");
    assert_eq!(parse_ass_report(ass.as_bytes()).unwrap_err(), AssError::TooManyTags);
}

#[test]
fn given_une_cue_trop_grande_when_analyse_then_cue_too_large_fatale() {
    let trop_de_texte =
        format!("{EN_TETE}{}", evenement("0:00:01.00", "0:00:02.00", &"a".repeat(MAX_CUE_TEXT_BYTES + 1)));
    assert_eq!(parse_ass(trop_de_texte.as_bytes()).unwrap_err(), AssError::CueTooLarge);

    // Une cue valide a cote ne rend pas la borne moins fatale.
    let mut avec_valide = trop_de_texte;
    avec_valide.push_str(&evenement("0:00:05.00", "0:00:06.00", "ZZ-TEST-apres"));
    assert_eq!(parse_ass(avec_valide.as_bytes()).unwrap_err(), AssError::CueTooLarge);
}

#[test]
fn given_plus_d_evenements_que_le_plafond_when_analyse_then_erreur_fatale() {
    let mut ass = String::from(EN_TETE);
    for _ in 0..=MAX_EVENTS {
        ass.push_str(&evenement("0:AA:01.00", "0:00:02.00", "ZZ-TEST-fautif"));
    }
    ass.push_str(&evenement("0:00:05.00", "0:00:06.00", "ZZ-TEST-apres"));
    assert!(ass.len() < 8 * 1024 * 1024, "le fichier doit rester sous 8 Mio");
    assert_eq!(parse_ass_report(ass.as_bytes()).unwrap_err(), AssError::TooManyEvents);
}

#[test]
fn given_une_erreur_when_message_lu_then_sans_chemin_ni_contenu_de_cue() {
    let erreurs = [
        AssError::TooLarge,
        AssError::Empty,
        AssError::InvalidFormat,
        AssError::InvalidTimestamp,
        AssError::NegativeTimestamp,
        AssError::TimestampOutOfRange,
        AssError::InvalidTimingOrder,
        AssError::CueTooLong,
        AssError::TooManyEvents,
        AssError::TooManyStyles,
        AssError::CueTooLarge,
        AssError::BraceNestingTooDeep,
        AssError::TooManyTags,
    ];
    for erreur in erreurs {
        let message = erreur.to_string();
        assert!(!message.contains("ZZ-TEST"), "contenu de cue dans le message : {message}");
        assert!(!message.contains('\\'), "chemin dans le message : {message}");
        assert!(!message.contains('/'), "chemin dans le message : {message}");
        assert!(!message.contains(':'), "chemin dans le message : {message}");
    }

    let secret = format!("{EN_TETE}{}", evenement("0:AA:01.00", "0:00:02.00", "ZZ-TEST-CONTENU-CONFIDENTIEL"));
    let message = parse_ass(secret.as_bytes()).unwrap_err().to_string();
    assert!(!message.contains("ZZ-TEST"), "contenu de cue dans le message : {message}");
}

#[test]
fn given_un_fichier_valide_when_analyse_then_resultat_inchange() {
    let ass = b"[Script Info]\r\nTitle: ZZ-TEST-film.ass\r\n\r\n\
[V4+ Styles]\r\n\
Format: Alignment, Bold, Italic, Underline, PrimaryColour, Name\r\n\
Style: 2, -1, 0, 0, &H0000FF00, Default\r\n\r\n\
[Events]\r\n\
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\r\n\
Dialogue: 0,0:00:01.25,0:00:04.50,Default,,0,0,0,,Bonjour\\N{\\i1}monde\r\n\
Comment: 0,0:00:09.00,0:00:10.00,Default,,0,0,0,,Ignore\r\n\
Dialogue: 0,0:00:05.00,0:00:08.00,Default,,0,0,0,,{\\an8}En haut\r\n";

    let rapport = parse_ass_report(ass).expect("ASS valide");
    assert_eq!(rapport.ignored_cues, 0);
    assert_eq!(rapport.cues.len(), 2);
    assert_eq!(rapport.cues[0].plain_text(), "Bonjour\nmonde");
    assert_eq!(rapport.cues[0].start_ms, 1_250);
    assert_eq!(rapport.cues[0].end_ms, 4_500);
    assert_eq!(rapport.cues[1].plain_text(), "En haut");
    assert_eq!(parse_ass(ass).expect("meme lecture"), rapport.cues);
}

#[test]
fn given_un_defaut_deja_traite_par_le_srt_when_analyse_then_erreur_typee_ou_cue_ignoree_sans_panique() {
    let defauts = [
        ("0:-00:01.00", "0:00:02.00"),
        ("200:00:00.00", "200:00:02.00"),
        ("0:00:05.00", "0:00:05.00"),
        ("0:00:00.00", "1:00:01.00"),
        ("0:99:00.00", "0:99:02.00"),
    ];
    for (debut, fin) in defauts {
        let mut ass = String::from(EN_TETE);
        ass.push_str(&evenement(debut, fin, "ZZ-TEST-fautif"));
        ass.push_str(&evenement("0:00:05.00", "0:00:06.00", "ZZ-TEST-apres"));
        let rapport = parse_ass_report(ass.as_bytes()).expect("evenement fautif ignore");
        assert_eq!(rapport.cues.len(), 1, "defaut : {debut} --> {fin}");
        assert_eq!(rapport.ignored_cues, 1, "defaut : {debut} --> {fin}");
    }

    // Accolades trop imbriquees : evenement ignore a cote d'une cue valide.
    let mut ass = String::from(EN_TETE);
    ass.push_str(&evenement("0:00:01.00", "0:00:02.00", &format!("{}ZZ-TEST-imbrique", "{".repeat(200))));
    ass.push_str(&evenement("0:00:05.00", "0:00:06.00", "ZZ-TEST-apres"));
    let rapport = parse_ass_report(ass.as_bytes()).expect("evenement trop imbrique ignore");
    assert_eq!(rapport.cues.len(), 1);
    assert_eq!(rapport.ignored_cues, 1);

    // Un evenement sans texte reste ce qu'il etait : ni ignore, ni erreur, meme seul dans le fichier.
    let sans_texte = format!("{EN_TETE}{}", evenement("0:00:01.00", "0:00:02.00", ""));
    let rapport = parse_ass_report(sans_texte.as_bytes()).expect("evenement sans texte accepte");
    assert!(rapport.cues.is_empty());
    assert_eq!(rapport.ignored_cues, 0);
}
