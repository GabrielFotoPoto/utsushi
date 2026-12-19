//! Tests T.1 (lot sous-titres) : analyseur SRT pur, donnees fictives ZZ-TEST-*.

use std::time::{Duration, Instant};

use utsushi_analyze::subtitles::srt::{
    MAX_CUE_LINES, MAX_CUE_TEXT_BYTES, MAX_CUES, MAX_SRT_BYTES, SrtError, parse_srt,
};

fn utf16_bytes(text: &str, little_endian: bool) -> Vec<u8> {
    let mut out = if little_endian { vec![0xFF, 0xFE] } else { vec![0xFE, 0xFF] };
    for code in text.encode_utf16() {
        if little_endian {
            out.extend_from_slice(&code.to_le_bytes());
        } else {
            out.extend_from_slice(&code.to_be_bytes());
        }
    }
    out
}

#[test]
fn given_un_srt_valide_when_il_est_analyse_then_cues_minutage_et_texte_brut_styles() {
    let srt = concat!(
        "1\r\n",
        "00:00:01,000 --> 00:00:02,500\r\n",
        "<b>ZZ-TEST-gras</b> <i>ital</i> <u>soul</u>\r\n",
        "seconde ligne\r\n",
        "\r\n",
        "2\r\n",
        "00:00:03,100 --> 00:00:04,200\r\n",
        "ZZ-TEST-suite\r\n"
    );
    let cues = parse_srt(srt.as_bytes()).expect("SRT valide");
    assert_eq!(cues.len(), 2);
    assert_eq!((cues[0].start_ms, cues[0].end_ms), (1_000, 2_500));
    assert_eq!(cues[0].plain_text(), "ZZ-TEST-gras ital soul\nseconde ligne");
    assert_eq!(cues[1].plain_text(), "ZZ-TEST-suite");
    assert_eq!(cues[1].start_ms, 3_100);
    assert_eq!(cues[1].end_ms, 4_200);
    assert!(cues[0].lines[0].spans.iter().any(|s| s.bold && s.text == "ZZ-TEST-gras"));
    assert!(cues[0].lines[0].spans.iter().any(|s| s.italic && s.text == "ital"));
    assert!(cues[0].lines[0].spans.iter().any(|s| s.underline && s.text == "soul"));
}

#[test]
fn given_un_fichier_invalide_ou_binaire_when_il_est_analyse_then_erreur_typee_sans_extrait() {
    let binary = b"\x00\x01\x02ZZ-TEST-secret-sans-timing\xff";
    let err = parse_srt(binary).expect_err("un binaire sans cue doit etre refuse");
    assert!(matches!(err, SrtError::InvalidCue | SrtError::InvalidTimestamp), "{err:?}");
    assert!(!err.to_string().contains("ZZ-TEST"), "le message ne doit pas contenir le fichier");

    let err = parse_srt(b"1\nZZ-TEST-texte-sans-minutage\n").expect_err("cue sans minutage refusee");
    assert!(matches!(err, SrtError::InvalidCue | SrtError::InvalidTimestamp), "{err:?}");
    assert!(!err.to_string().contains("ZZ-TEST"));
}

#[test]
fn given_un_srt_vide_when_il_est_analyse_then_erreur_typee() {
    assert_eq!(parse_srt(&[]).unwrap_err(), SrtError::Empty);
    assert_eq!(parse_srt(b"\r\n \n\t\r\n").unwrap_err(), SrtError::Empty);
}

#[test]
fn given_des_horodatages_hostiles_when_ils_sont_analyses_then_erreurs_typees() {
    let negative = b"1\n-00:00:01,000 --> 00:00:02,000\nZZ-TEST\n";
    assert_eq!(parse_srt(negative).unwrap_err(), SrtError::NegativeTimestamp);

    let beyond = b"1\n168:00:00,001 --> 168:00:00,002\nZZ-TEST\n";
    assert_eq!(parse_srt(beyond).unwrap_err(), SrtError::TimestampOutOfRange);

    let malformed = b"1\n00:AA:01,000 --> 00:00:02,000\nZZ-TEST\n";
    assert_eq!(parse_srt(malformed).unwrap_err(), SrtError::InvalidTimestamp);

    let reversed = b"1\n00:00:05,000 --> 00:00:04,999\nZZ-TEST\n";
    assert_eq!(parse_srt(reversed).unwrap_err(), SrtError::InvalidTimingOrder);

    let equal = b"1\n00:00:05,000 --> 00:00:05,000\nZZ-TEST\n";
    assert_eq!(parse_srt(equal).unwrap_err(), SrtError::InvalidTimingOrder);

    let too_long = b"1\n00:00:00,000 --> 01:00:00,001\nZZ-TEST\n";
    assert_eq!(parse_srt(too_long).unwrap_err(), SrtError::CueTooLong);
}

#[test]
fn given_un_fichier_de_plus_de_8_mio_when_il_est_analyse_then_refus_immediat() {
    let mut huge = vec![b' '; MAX_SRT_BYTES + 1];
    huge[0] = b'1';
    let started = Instant::now();
    assert_eq!(parse_srt(&huge).unwrap_err(), SrtError::TooLarge);
    assert!(started.elapsed() < Duration::from_secs(2), "refus de taille trop lent");
}

#[test]
fn given_un_trop_grand_nombre_de_cues_when_il_est_analyse_then_borne_refusee_rapidement() {
    let mut srt = Vec::new();
    for i in 0..=MAX_CUES {
        srt.extend_from_slice(format!("{i}\n00:00:00,000 --> 00:00:00,100\nZZ-TEST\n\n").as_bytes());
    }
    assert!(srt.len() < MAX_SRT_BYTES);
    let started = Instant::now();
    assert_eq!(parse_srt(&srt).unwrap_err(), SrtError::TooManyCues);
    assert!(started.elapsed() < Duration::from_secs(2), "limite de cues trop lente");
}

#[test]
fn given_une_cue_geante_ou_trop_de_lignes_when_elle_est_analysee_then_erreur_typee_rapide() {
    let giant_text = format!("1\n00:00:00,000 --> 00:00:01,000\n{}\n", "A".repeat(1024 * 1024));
    let started = Instant::now();
    assert_eq!(parse_srt(giant_text.as_bytes()).unwrap_err(), SrtError::CueTooLarge);
    assert!(started.elapsed() < Duration::from_secs(2), "ligne geante trop lente");

    let mut many_lines = String::from("1\n00:00:00,000 --> 00:00:01,000\n");
    for _ in 0..=MAX_CUE_LINES {
        many_lines.push_str("ZZ-TEST\n");
    }
    assert_eq!(parse_srt(many_lines.as_bytes()).unwrap_err(), SrtError::CueTooLarge);

    let mut too_many_bytes = String::from("1\n00:00:00,000 --> 00:00:01,000\n");
    too_many_bytes.push_str(&"B".repeat(MAX_CUE_TEXT_BYTES + 1));
    too_many_bytes.push('\n');
    assert_eq!(parse_srt(too_many_bytes.as_bytes()).unwrap_err(), SrtError::CueTooLarge);

    let mut limit_ok = String::from("1\n00:00:00,000 --> 00:00:01,000\n");
    for _ in 0..MAX_CUE_LINES {
        limit_ok.push('x');
        limit_ok.push('\n');
    }
    let cues = parse_srt(limit_ok.as_bytes()).expect("borne exacte acceptee");
    assert_eq!(cues[0].lines.len(), MAX_CUE_LINES);
    let mut exact_bytes = String::from("1\n00:00:00,000 --> 00:00:01,000\n");
    exact_bytes.push_str(&"C".repeat(MAX_CUE_TEXT_BYTES));
    exact_bytes.push('\n');
    assert_eq!(
        parse_srt(exact_bytes.as_bytes()).expect("2048 octets acceptes")[0].plain_text().len(),
        MAX_CUE_TEXT_BYTES
    );
}

#[test]
fn given_des_tags_hostiles_when_ils_sont_analyses_then_balises_inconnues_retirees_et_bornes() {
    let srt = concat!(
        "1\n00:00:00,000 --> 00:00:01,000\n",
        "<script>alert('ZZ-TEST')</script><a href=\"https://exemple.invalid/ZZ-TEST\">lien ZZ-TEST</a> ",
        "<font color=\"red\">texte</font><b>gras</b>\n"
    );
    let cues = parse_srt(srt.as_bytes()).expect("balises inoffensives");
    let text = cues[0].plain_text();
    assert_eq!(text, "lien ZZ-TEST textegras");
    assert!(!text.contains('<') && !text.contains('>') && !text.contains("script") && !text.contains("alert"));
    assert!(cues[0].lines[0].spans.iter().any(|s| s.bold && s.text == "gras"));

    let nested =
        format!("1\n00:00:00,000 --> 00:00:01,000\n{}ZZ-TEST{}\n", "<b>".repeat(10_000), "</b>".repeat(10_000));
    let err = parse_srt(nested.as_bytes()).expect_err("imbrication de balises refusee");
    assert!(matches!(err, SrtError::TagNestingTooDeep | SrtError::CueTooLarge), "{err:?}");
    assert!(!err.to_string().contains("ZZ-TEST"));

    let mut too_many_tags = String::new();
    for cue in 0..100 {
        too_many_tags.push_str(&format!("{cue}\n00:00:00,000 --> 00:00:01,000\n"));
        for line in 0..MAX_CUE_LINES {
            for _ in 0..50 {
                too_many_tags.push_str("<b></b>");
            }
            too_many_tags.push('x');
            if cue == 99 && line == MAX_CUE_LINES - 1 {
                too_many_tags.push_str("<b>");
            }
            too_many_tags.push('\n');
        }
        too_many_tags.push('\n');
    }
    assert!(too_many_tags.len() < MAX_SRT_BYTES);
    assert_eq!(parse_srt(too_many_tags.as_bytes()).unwrap_err(), SrtError::TooManyTags);
}

#[test]
fn given_des_encodages_valides_et_invalides_when_ils_sont_analyses_then_texte_correct() {
    let texte = "1\n00:00:00,000 --> 00:00:01,000\nZZ-TEST-éàü\n";
    assert_eq!(parse_srt(texte.as_bytes()).expect("UTF-8")[0].plain_text(), "ZZ-TEST-éàü");

    let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
    utf8_bom.extend_from_slice(texte.as_bytes());
    assert_eq!(parse_srt(&utf8_bom).expect("UTF-8 BOM")[0].plain_text(), "ZZ-TEST-éàü");

    let mut utf8_invalid = vec![0xEF, 0xBB, 0xBF];
    utf8_invalid.extend_from_slice(b"1\n00:00:00,000 --> 00:00:01,000\nZZ-TEST-\xFF-fin\n");
    assert_eq!(parse_srt(&utf8_invalid).expect("UTF-8 BOM invalide")[0].plain_text(), "ZZ-TEST-\u{FFFD}-fin");

    assert_eq!(parse_srt(&utf16_bytes(texte, true)).expect("UTF-16 LE")[0].plain_text(), "ZZ-TEST-éàü");
    assert_eq!(parse_srt(&utf16_bytes(texte, false)).expect("UTF-16 BE")[0].plain_text(), "ZZ-TEST-éàü");

    let mut utf16_invalid = vec![0xFF, 0xFE];
    for unit in "1\n00:00:00,000 --> 00:00:01,000\nZZ-TEST-".encode_utf16() {
        utf16_invalid.extend_from_slice(&unit.to_le_bytes());
    }
    utf16_invalid.extend_from_slice(&0xD800u16.to_le_bytes());
    for unit in "-\n".encode_utf16() {
        utf16_invalid.extend_from_slice(&unit.to_le_bytes());
    }
    assert_eq!(parse_srt(&utf16_invalid).expect("UTF-16 invalide")[0].plain_text(), "ZZ-TEST-\u{FFFD}-");

    let mut cp1252 = Vec::new();
    cp1252.extend_from_slice(b"1\n00:00:00,000 --> 00:00:01,000\n");
    cp1252.extend_from_slice("ZZ-TEST-é".as_bytes());
    cp1252.extend_from_slice(b"\n");
    cp1252.extend_from_slice(b"ligne-\x80-\x81-\x8D-\x8F-\x90-\x9D\n");
    let cues = parse_srt(&cp1252).expect("repli CP1252");
    assert_eq!(cues[0].plain_text(), "ZZ-TEST-Ã©\nligne-€-\u{FFFD}-\u{FFFD}-\u{FFFD}-\u{FFFD}-\u{FFFD}");
}

#[test]
fn given_des_caracteres_de_controle_et_bidi_when_ils_sont_analyses_then_nettoyes_et_marques_gardees() {
    let mut srt = String::from("1\n00:00:00,000 --> 00:00:01,000\n");
    srt.push_str("ZZ-TEST-\u{0000}\u{0007}\t\u{007F}\u{0085}\u{009B}");
    srt.push_str("\u{202A}\u{202E}\u{2066}\u{2069}\u{200B}\u{200D}\u{2060}\u{FEFF}");
    srt.push_str("\u{200E}\u{200F}\u{061C}مرحبا שלום\u{FFFD}");
    srt.push('\n');
    let cues = parse_srt(srt.as_bytes()).expect("controles nettoyes");
    let text = cues[0].plain_text();
    assert_eq!(text, "ZZ-TEST- \u{200E}\u{200F}\u{061C}مرحبا שלום\u{FFFD}");
    assert!(!text.chars().any(|c| c <= '\u{001F}' || ('\u{007F}'..='\u{009F}').contains(&c)));
    assert!(!text.chars().any(|c| {
        matches!(
            c,
            '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{200B}'..='\u{200D}'
                | '\u{2060}'
                | '\u{FEFF}'
        )
    }));
}

#[test]
fn given_des_caracteres_interdits_ct16_etendus_et_une_tabulation_when_ils_sont_analyses_then_retires_ou_espaces() {
    let forbidden = concat!(
        "\u{2028}\u{2029}\u{2061}\u{2062}\u{2063}\u{2064}",
        "\u{E0000}\u{E0001}\u{E007F}\u{180E}\u{3164}\u{FFA0}"
    );
    let srt = format!("1\n00:00:00,000 --> 00:00:01,000\nZZ-TEST-mot\tmot{forbidden}fin\u{200E}\u{200F}\u{061C}\n");
    let cues = parse_srt(srt.as_bytes()).expect("caracteres interdits retires");
    let text = cues[0].plain_text();
    assert_eq!(text, "ZZ-TEST-mot motfin\u{200E}\u{200F}\u{061C}");
    for c in forbidden.chars() {
        assert!(!text.contains(c), "caractere interdit restant U+{:04X}", c as u32);
    }
}

#[test]
fn given_60_cues_de_128_kio_avec_2048_chevrons_sans_fermeture_when_elles_sont_analysees_then_temps_lineaire() {
    let mut srt = String::new();
    let prefix = "<".repeat(2_048);
    let filler = "\u{200B}".repeat((128 * 1024 - prefix.len()) / '\u{200B}'.len_utf8());
    for cue in 0..60 {
        srt.push_str(&format!("{cue}\n00:00:00,000 --> 00:00:01,000\n{prefix}{filler}\n\n"));
    }
    assert!(srt.len() < MAX_SRT_BYTES, "le cas hostile doit rester sous 8 Mio : {}", srt.len());
    let started = Instant::now();
    let cues = parse_srt(srt.as_bytes()).expect("le cas hostile lineaire reste valide");
    let elapsed = started.elapsed();
    assert_eq!(cues.len(), 60);
    assert!(cues.iter().all(|cue| cue.plain_text().len() == 2_048));
    assert!(elapsed < Duration::from_millis(200), "analyse quadratique : {elapsed:?}");
}
