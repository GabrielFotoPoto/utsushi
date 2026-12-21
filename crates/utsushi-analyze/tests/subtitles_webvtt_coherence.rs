//! Coherence des erreurs de l'analyseur WebVTT, alignee sur les regles de l'analyseur SRT : une cue fautive est
//! ignoree quand il reste au moins une cue valide, sinon la premiere erreur rencontree est renvoyee ; les plafonds
//! globaux restent fatals et cumules sur tout le fichier. Donnees fictives ZZ-TEST-* uniquement.

use utsushi_analyze::subtitles::webvtt::{
    MAX_CUE_LINES, MAX_CUE_TEXT_BYTES, MAX_CUES, MAX_TAGS_PER_FILE, WebVttError, parse_webvtt, parse_webvtt_report,
};

fn cue_valide(debut: &str, texte: &str) -> String {
    format!("00:{debut}.000 --> 00:{debut}.500\n{texte}\n\n")
}

#[test]
fn given_une_cue_fautive_et_deux_valides_when_analyse_then_deux_cues_et_une_ignoree() {
    let mut vtt = String::from("WEBVTT\n\n");
    vtt.push_str(&cue_valide("01", "ZZ-TEST-avant"));
    vtt.push_str("00:AA.000 --> 00:03.000\nZZ-TEST-fautive\n\n");
    vtt.push_str(&cue_valide("04", "ZZ-TEST-apres"));

    let rapport = parse_webvtt_report(vtt.as_bytes()).expect("les cues valides restent lisibles");
    assert_eq!(rapport.cues.len(), 2);
    assert_eq!(rapport.ignored_cues, 1);
    assert_eq!(rapport.cues[0].plain_text(), "ZZ-TEST-avant");
    assert_eq!(rapport.cues[1].plain_text(), "ZZ-TEST-apres");
    assert_eq!(parse_webvtt(vtt.as_bytes()).expect("meme lecture").len(), 2);
}

#[test]
fn given_un_fichier_sans_aucune_cue_valide_when_analyse_then_premiere_erreur_renvoyee() {
    let mut vtt = String::from("WEBVTT\n\n");
    vtt.push_str("00:05.000 --> 00:04.999\nZZ-TEST-ordre\n\n");
    vtt.push_str("00:AA.000 --> 00:03.000\nZZ-TEST-minutage\n\n");

    assert_eq!(parse_webvtt_report(vtt.as_bytes()).unwrap_err(), WebVttError::InvalidTimingOrder);
    assert_eq!(parse_webvtt(vtt.as_bytes()).unwrap_err(), WebVttError::InvalidTimingOrder);

    let imbriquee = format!("WEBVTT\n\n00:01.000 --> 00:02.000\n{}ZZ-TEST{}\n", "<b>".repeat(64), "</b>".repeat(64));
    assert_eq!(parse_webvtt(imbriquee.as_bytes()).unwrap_err(), WebVttError::TagNestingTooDeep);
}

#[test]
fn given_des_balises_reparties_sur_plusieurs_cues_ignorees_when_analyse_then_plafond_fatal() {
    // Chaque cue ignoree reste sous le plafond ; c'est le cumul sur tout le fichier qui le depasse.
    let ligne = "<>".repeat(15_000);
    assert!(ligne.len() < 128 * 1024, "la ligne doit rester sous 128 Kio");
    let mut vtt = String::from("WEBVTT\n\n");
    for _ in 0..10 {
        vtt.push_str("00:AA.000 --> 00:03.000\n");
        vtt.push_str(&ligne);
        vtt.push_str("\n\n");
    }
    vtt.push_str(&cue_valide("04", "ZZ-TEST-apres"));
    assert!(vtt.len() < 8 * 1024 * 1024, "le fichier doit rester sous 8 Mio");
    let balises = 10 * ligne.bytes().filter(|octet| *octet == b'<').count();
    assert!(balises > MAX_TAGS_PER_FILE, "le test doit depasser le plafond de balises");
    assert_eq!(parse_webvtt_report(vtt.as_bytes()).unwrap_err(), WebVttError::TooManyTags);
}

#[test]
fn given_une_cue_valide_puis_une_cue_ignoree_when_analyse_then_le_cumul_des_balises_reste_fatal() {
    // Chaque cue reste sous le plafond ; c'est le cumul de la cue valide et de la cue ignoree qui le depasse.
    // Une cue ignoree ne doit donc pas faire repartir le compteur de balises de zero.
    let ligne = "<>".repeat(15_000);
    assert!(ligne.len() < 128 * 1024, "la ligne doit rester sous 128 Kio");
    let tags_par_cue = 4 * ligne.bytes().filter(|octet| *octet == b'<').count();
    assert!(tags_par_cue < MAX_TAGS_PER_FILE, "chaque cue doit rester sous le plafond");
    assert!(2 * tags_par_cue > MAX_TAGS_PER_FILE, "le cumul doit depasser le plafond");

    let mut vtt = String::from("WEBVTT\n\n");
    vtt.push_str(&cue_valide("01", &format!("ZZ-TEST-valide\n{ligne}\n{ligne}\n{ligne}\n{ligne}")));
    vtt.push_str("00:AA.000 --> 00:03.000\n");
    for _ in 0..4 {
        vtt.push_str(&ligne);
        vtt.push('\n');
    }
    vtt.push('\n');
    assert!(vtt.len() < 8 * 1024 * 1024, "le fichier doit rester sous 8 Mio");
    assert_eq!(parse_webvtt_report(vtt.as_bytes()).unwrap_err(), WebVttError::TooManyTags);
}

#[test]
fn given_une_cue_trop_grande_when_analyse_then_cue_too_large_fatale() {
    // Trop de lignes dans le bloc.
    let mut trop_de_lignes = String::from("WEBVTT\n\n00:01.000 --> 00:02.000\n");
    for index in 0..=2 + MAX_CUE_LINES {
        trop_de_lignes.push_str(&format!("ZZ-TEST-ligne-{index}\n"));
    }
    trop_de_lignes.push('\n');
    assert_eq!(parse_webvtt(trop_de_lignes.as_bytes()).unwrap_err(), WebVttError::CueTooLarge);

    // Texte d'une cue au-dela de la borne de 2 048 octets.
    let trop_de_texte = format!("WEBVTT\n\n00:01.000 --> 00:02.000\n{}\n", "a".repeat(MAX_CUE_TEXT_BYTES + 1));
    assert_eq!(parse_webvtt(trop_de_texte.as_bytes()).unwrap_err(), WebVttError::CueTooLarge);

    // Une cue valide a cote ne rend pas la borne moins fatale.
    let mut avec_valide = trop_de_texte;
    avec_valide.push_str(&cue_valide("04", "ZZ-TEST-apres"));
    assert_eq!(parse_webvtt(avec_valide.as_bytes()).unwrap_err(), WebVttError::CueTooLarge);
}

#[test]
fn given_plus_de_cues_que_le_plafond_when_analyse_then_erreur_fatale() {
    let mut vtt = String::from("WEBVTT\n\n");
    for _ in 0..MAX_CUES {
        vtt.push_str("00:AA.000 --> 00:03.000\nZZ-TEST-fautive\n\n");
    }
    vtt.push_str(&cue_valide("04", "ZZ-TEST-apres"));
    assert!(vtt.len() < 8 * 1024 * 1024, "le fichier doit rester sous 8 Mio");
    assert_eq!(parse_webvtt_report(vtt.as_bytes()).unwrap_err(), WebVttError::TooManyCues);
}

#[test]
fn given_une_erreur_when_message_lu_then_sans_chemin_ni_contenu_de_cue() {
    let erreurs = [
        WebVttError::TooLarge,
        WebVttError::Empty,
        WebVttError::InvalidFormat,
        WebVttError::InvalidCue,
        WebVttError::InvalidTimestamp,
        WebVttError::NegativeTimestamp,
        WebVttError::TimestampOutOfRange,
        WebVttError::InvalidTimingOrder,
        WebVttError::CueTooLong,
        WebVttError::TooManyCues,
        WebVttError::CueTooLarge,
        WebVttError::TooManyTags,
        WebVttError::TagNestingTooDeep,
    ];
    for erreur in erreurs {
        let message = erreur.to_string();
        assert!(!message.contains("ZZ-TEST"), "contenu de cue dans le message : {message}");
        assert!(!message.contains('\\'), "chemin dans le message : {message}");
        assert!(!message.contains('/'), "chemin dans le message : {message}");
        assert!(!message.contains(':'), "chemin dans le message : {message}");
    }

    let secret = b"WEBVTT\n\n00:AA.000 --> 00:02.000\nZZ-TEST-CONTENU-CONFIDENTIEL\n";
    let message = parse_webvtt(secret).unwrap_err().to_string();
    assert!(!message.contains("ZZ-TEST"), "contenu de cue dans le message : {message}");
}

#[test]
fn given_un_fichier_valide_when_analyse_then_resultat_inchange() {
    let vtt = b"WEBVTT - ZZ-TEST-film.vtt\r\nKind: captions\r\n\r\n\
NOTE un commentaire\r\nsur deux lignes\r\n\r\n\
00:01.250 --> 00:04.500\r\n\
<v Narrateur>Bonjour <b>le</b> <i>monde</i></v>\r\n\r\n\
01:02:03.004 --> 01:02:06.500\r\n\
<c.yellow>Texte</c> &amp; suite\r\n";

    let rapport = parse_webvtt_report(vtt).expect("WebVTT valide");
    assert_eq!(rapport.ignored_cues, 0);
    assert_eq!(rapport.cues.len(), 2);
    assert_eq!(rapport.cues[0].plain_text(), "Bonjour le monde");
    assert_eq!(rapport.cues[1].plain_text(), "Texte & suite");
    assert_eq!(rapport.cues[0].start_ms, 1_250);
    assert_eq!(rapport.cues[1].end_ms, 3_726_500);
    assert_eq!(parse_webvtt(vtt).expect("meme lecture"), rapport.cues);
}

#[test]
fn given_un_defaut_deja_traite_par_le_srt_when_analyse_then_erreur_typee_ou_cue_ignoree_sans_panique() {
    let defauts = [
        "-00:01.000 --> 00:02.000\nZZ-TEST-negatif\n\n",
        "200:00:00.000 --> 200:00:02.000\nZZ-TEST-hors-bornes\n\n",
        "00:05.000 --> 00:05.000\nZZ-TEST-duree-nulle\n\n",
        "00:00.000 --> 01:00:01.000\nZZ-TEST-trop-long\n\n",
        "00:61.000 --> 00:62.000\nZZ-TEST-secondes\n\n",
        "bloc sans horodatage\n\n",
    ];
    for defaut in defauts {
        let vtt = format!("WEBVTT\n\n{defaut}{}", cue_valide("04", "ZZ-TEST-apres"));
        let rapport = parse_webvtt_report(vtt.as_bytes()).expect("cue fautive ignoree");
        assert_eq!(rapport.cues.len(), 1, "defaut : {defaut}");
        assert_eq!(rapport.ignored_cues, 1, "defaut : {defaut}");
    }

    // Balises trop imbriquees : cue ignoree a cote d'une cue valide.
    let imbriquee = format!(
        "WEBVTT\n\n00:01.000 --> 00:02.000\n{}ZZ-TEST{}x\n\n{}",
        "<b>".repeat(64),
        "</b>".repeat(64),
        cue_valide("04", "ZZ-TEST-apres")
    );
    let rapport = parse_webvtt_report(imbriquee.as_bytes()).expect("cue trop imbriquee ignoree");
    assert_eq!(rapport.cues.len(), 1);
    assert_eq!(rapport.ignored_cues, 1);

    // Une cue sans texte reste ce qu'elle etait : ni ignoree, ni erreur, meme seule dans le fichier.
    let sans_texte = b"WEBVTT\n\n00:01.000 --> 00:02.000\n\n";
    let rapport = parse_webvtt_report(sans_texte).expect("cue sans texte acceptee");
    assert!(rapport.cues.is_empty());
    assert_eq!(rapport.ignored_cues, 0);
}
