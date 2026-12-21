//! Tests de l'analyseur WebVTT pur (lot ST.2, critères 2.1 à 2.5 + cas hostiles T2).
//! Données fictives `ZZ-TEST` uniquement.

use std::time::Instant;

use utsushi_analyze::subtitles::webvtt::{
    Alignment, MAX_CUES, MAX_TAGS_PER_FILE, MAX_VTT_BYTES, WebVttError, parse_webvtt,
};

/// 2.1 : en-tête WEBVTT, deux formes d'horodatage (mm:ss.mmm et hh:mm:ss.mmm), <b> <i> <u> et <v Voix>.
#[test]
fn given_valid_vtt_with_both_timestamps_and_tags_when_parsed_then_styles_kept_and_voice_stripped() {
    let input = b"\xEF\xBB\xBFWEBVTT - ZZ-TEST-film.vtt\r\nKind: captions\r\nLanguage: fr\r\n\r\n\
00:01.250 --> 00:04.500\r\n\
<v Narrateur>Bonjour <b>le</b> <i>monde</i> <u>ici</u></v>\r\n\r\n\
cue-2\r\n\
01:02:03.004 --> 01:02:06.500\r\n\
<c.yellow>Texte</c> <01:02:04.000>karaoke &amp; &lt;echappe&gt;\r\n";

    let cues = parse_webvtt(input).expect("WebVTT valide");
    assert_eq!(cues.len(), 2);

    assert_eq!(cues[0].start_ms, 1_250);
    assert_eq!(cues[0].end_ms, 4_500);
    assert_eq!(cues[0].alignment, None);
    assert_eq!(cues[0].plain_text(), "Bonjour le monde ici");
    let spans = &cues[0].lines[0].spans;
    assert!(spans.iter().any(|s| s.text == "le" && s.bold && !s.italic && !s.underline));
    assert!(spans.iter().any(|s| s.text == "monde" && !s.bold && s.italic && !s.underline));
    assert!(spans.iter().any(|s| s.text == "ici" && !s.bold && !s.italic && s.underline));

    assert_eq!(cues[1].start_ms, 3_723_004);
    assert_eq!(cues[1].end_ms, 3_726_500);
    assert_eq!(cues[1].plain_text(), "Texte karaoke & <echappe>");
}

/// 2.2 : les blocs NOTE, STYLE et REGION sont ignorés.
#[test]
fn given_note_style_and_region_blocks_when_parsed_then_ignored() {
    let input = b"WEBVTT\n\n\
NOTE Ceci est un commentaire\n\
sur plusieurs lignes\n\n\
STYLE\n\
::cue { color: yellow; }\n\n\
REGION\n\
id:r1\n\
width:40%\n\n\
00:01.000 --> 00:03.000\n\
ZZ-TEST-dialogue\n\n\
NOTE fin de fichier\n";

    let cues = parse_webvtt(input).expect("blocs NOTE/STYLE/REGION ignores");
    assert_eq!(cues.len(), 1);
    assert_eq!(cues[0].plain_text(), "ZZ-TEST-dialogue");
}

/// 2.3 : fichier sans en-tête WEBVTT ou binaire -> erreur typée « format invalide », aucun extrait dans le message.
#[test]
fn given_missing_header_or_binary_when_parsed_then_invalid_format_without_excerpt() {
    let secret = b"ZZ-TEST-CONTENU-CONFIDENTIEL\n00:01.000 --> 00:02.000\nSalut\n";
    let err = parse_webvtt(secret).expect_err("en-tete WEBVTT absent");
    assert_eq!(err, WebVttError::InvalidFormat);
    let msg = err.to_string();
    assert!(!msg.contains("ZZ-TEST"), "fuite de contenu dans Display: {msg}");

    let binary = [0x00u8, 0xFF, 0xFE, 0x1A, 0x45, 0xDF, 0xA3, 0x9F];
    assert_eq!(parse_webvtt(&binary), Err(WebVttError::InvalidFormat));

    // Signature collée à un caractère non blanc : invalide selon W3C WebVTT.
    assert_eq!(parse_webvtt(b"WEBVTTX\n\n00:01.000 --> 00:02.000\nTest\n"), Err(WebVttError::InvalidFormat));
}

/// 2.4 : entrées hostiles (taille > 8 Mio, > 50 000 cues, cue 1 Mio, 100 000 lignes, minutages négatifs / > 7 j,
/// 10 000 niveaux de balises, UTF-8 invalide, <script>) -> borné ou erreur typée en moins de 2 s.
#[test]
fn given_hostile_inputs_when_parsed_then_bounded_and_fast() {
    let start = Instant::now();

    // Fichier > 8 Mio : refusé avant décodage.
    let too_big = vec![b'A'; MAX_VTT_BYTES + 1];
    assert_eq!(parse_webvtt(&too_big), Err(WebVttError::TooLarge));

    // Cue de 1 Mio sur une ligne.
    let mut huge_cue = b"WEBVTT\n\n00:01.000 --> 00:02.000\n".to_vec();
    huge_cue.extend(std::iter::repeat_n(b'x', 1024 * 1024));
    assert_eq!(parse_webvtt(&huge_cue), Err(WebVttError::CueTooLarge));

    // 100 000 lignes dans un fichier (200 001 lignes avec les lignes vides) : accepte (0 cues).
    let mut many_lines = b"WEBVTT\n\n".to_vec();
    for _ in 0..100_000 {
        many_lines.extend_from_slice(b"NOTE x\n\n");
    }
    assert_eq!(parse_webvtt(&many_lines), Ok(Vec::new()));

    // > MAX_CUES (50 001 cues) : refusé en TooManyCues.
    let mut many_cues = String::from("WEBVTT\n\n");
    for _ in 0..=MAX_CUES {
        many_cues.push_str("00:01.000 --> 00:02.000\na\n\n");
    }
    assert_eq!(parse_webvtt(many_cues.as_bytes()), Err(WebVttError::TooManyCues));

    // Cues fautives (minutage négatif, > 7 j, fin <= début, durée > 1 h, 00:61.000, un chiffre, bloc invalide) :
    // ignorées sans faire échouer les cues valides du fichier.
    let mixed_faulty = b"WEBVTT\n\n\
-00:01.000 --> 00:02.000\nNegatif\n\n\
200:00:00.000 --> 200:00:02.000\nTrop tard\n\n\
00:05.000 --> 00:05.000\nDuree nulle\n\n\
00:00.000 --> 01:00:01.000\nTrop long\n\n\
00:61.000 --> 00:62.000\nSecondes 61\n\n\
0:01.000 --> 00:02.000\nUn seul chiffre\n\n\
bloc sans horodatage\n\n\
00:10.000 --> 00:12.000\nZZ-TEST-valide\n";
    let cues = parse_webvtt(mixed_faulty).expect("cues fautives ignorees");
    assert_eq!(cues.len(), 1);
    assert_eq!(cues[0].plain_text(), "ZZ-TEST-valide");

    // 10 000 niveaux de balises imbriquées (style et non-style) et fermeture non appariée `</x>`.
    let mut nested_b = String::from("WEBVTT\n\n00:01.000 --> 00:02.000\n");
    for _ in 0..10_000 {
        nested_b.push_str("<b>");
    }
    nested_b.push('x');
    assert_eq!(parse_webvtt(nested_b.as_bytes()), Err(WebVttError::TagNestingTooDeep));

    let mut nested_v = String::from("WEBVTT\n\n00:01.000 --> 00:02.000\n");
    for _ in 0..10_000 {
        nested_v.push_str("<v a>");
    }
    nested_v.push('x');
    assert_eq!(parse_webvtt(nested_v.as_bytes()), Err(WebVttError::TagNestingTooDeep));

    // `</x>` ne doit pas dépiler `<b>` : 16 `<b>` + `</x>` + `<b>` dépasse MAX_TAG_DEPTH.
    let mut unmatched_close = String::from("WEBVTT\n\n00:01.000 --> 00:02.000\n");
    for _ in 0..16 {
        unmatched_close.push_str("<b>");
    }
    unmatched_close.push_str("</x><b>z");
    assert_eq!(parse_webvtt(unmatched_close.as_bytes()), Err(WebVttError::TagNestingTooDeep));

    // TooManyTags : > MAX_TAGS_PER_FILE balises sur le fichier.
    let mut many_tags = String::from("WEBVTT\n\n");
    let per_cue = 1_000;
    let cue_count = (MAX_TAGS_PER_FILE / (per_cue * 2)) + 2;
    for i in 0..cue_count {
        many_tags.push_str(&format!("00:{:02}.000 --> 00:{:02}.500\n", i % 59, i % 59));
        for _ in 0..per_cue {
            many_tags.push_str("<b></b>");
        }
        many_tags.push_str("a\n\n");
    }
    assert_eq!(parse_webvtt(many_tags.as_bytes()), Err(WebVttError::TooManyTags));

    // B1 : 7 000 `<script></script>` sur une ligne (119 Kio < 128 Kio), coût linéaire en moins de 2 s.
    let script_start = Instant::now();
    let mut many_scripts = String::from("WEBVTT\n\n00:01.000 --> 00:02.000\n");
    for _ in 0..7_000 {
        many_scripts.push_str("<script></script>");
    }
    many_scripts.push_str("ZZ-TEST-ok\n");
    let script_cues = parse_webvtt(many_scripts.as_bytes()).expect("7000 script/script lineaire");
    assert_eq!(script_cues.len(), 1);
    assert_eq!(script_cues[0].plain_text(), "ZZ-TEST-ok");
    assert!(script_start.elapsed().as_secs() < 2, "script repete trop lent: {:?}", script_start.elapsed());

    // UTF-8 invalide dans une cue : U+FFFD, pas de panique.
    let mut bad_utf8 = b"WEBVTT\n\n00:01.000 --> 00:02.000\nZZ-TEST-".to_vec();
    bad_utf8.extend_from_slice(&[0xFF, 0xFE, b'\n']);
    let cues = parse_webvtt(&bad_utf8).expect("UTF-8 invalide remplace par U+FFFD");
    assert_eq!(cues.len(), 1);
    assert!(cues[0].plain_text().contains('\u{FFFD}'));

    // BiDi et <script> retirés.
    let dirty = "WEBVTT\n\n00:01.000 --> 00:02.000\nZZ\u{202E}RLE<script>alert(1)</script>OK\n";
    let cues = parse_webvtt(dirty.as_bytes()).expect("assainissement BiDi et script");
    assert_eq!(cues[0].plain_text(), "ZZRLEOK");

    assert!(start.elapsed().as_secs() < 2, "analyse hostile trop lente: {:?}", start.elapsed());
}

/// Cue collée à l'en-tête sans ligne vide : ne doit pas être avalée.
#[test]
fn given_cue_glued_to_header_when_parsed_then_cue_is_kept() {
    let input = b"WEBVTT\n00:01.000 --> 00:02.000\nZZ-TEST-collee\n";
    let cues = parse_webvtt(input).expect("cue collee a l'en-tete");
    assert_eq!(cues.len(), 1);
    assert_eq!(cues[0].plain_text(), "ZZ-TEST-collee");
}

/// 2.5 : `line:0` ou `line:0%..=10%` -> en haut (`TopCenter`) ; toute autre valeur (dont `1e1%`, `10.1%`) -> en bas (`None`).
#[test]
fn given_line_settings_when_parsed_then_top_only_for_zero_or_top_percent() {
    let input = b"WEBVTT\n\n\
00:01.000 --> 00:02.000 line:0\n\
Haut 0\n\n\
00:03.000 --> 00:04.000 position:50% line:5% align:center\n\
Haut 5%\n\n\
00:05.000 --> 00:06.000 line:10%\n\
Haut 10%\n\n\
00:07.000 --> 00:08.000 line:10.1%\n\
Borne 10.1% -> bas\n\n\
00:09.000 --> 00:10.000 line:1e1%\n\
Notation scientifique -> bas\n\n\
00:11.000 --> 00:12.000 line:50%\n\
Milieu -> bas\n\n\
00:13.000 --> 00:14.000 line:-1\n\
Negatif -> bas\n\n\
00:15.000 --> 00:16.000 line:2\n\
Ligne 2 -> bas\n\n\
00:17.000 --> 00:18.000 line:auto\n\
Auto -> bas\n";

    let cues = parse_webvtt(input).expect("reglages line:");
    assert_eq!(cues.len(), 9);
    assert_eq!(cues[0].alignment, Some(Alignment::TopCenter));
    assert!(cues[0].alignment.unwrap().is_top());
    assert_eq!(cues[1].alignment, Some(Alignment::TopCenter));
    assert_eq!(cues[2].alignment, Some(Alignment::TopCenter));
    assert_eq!(cues[3].alignment, None);
    assert_eq!(cues[4].alignment, None);
    assert_eq!(cues[5].alignment, None);
    assert_eq!(cues[6].alignment, None);
    assert_eq!(cues[7].alignment, None);
    assert_eq!(cues[8].alignment, None);
}

#[test]
fn given_fuzz_seeds_webvtt_when_parsed_then_no_panic_and_valid_seeds_succeed() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/seeds/webvtt");
    let mut count = 0usize;
    for entry in std::fs::read_dir(&dir).expect("dossier fuzz/seeds/webvtt") {
        let path = entry.expect("entree").path();
        if path.extension().and_then(|e| e.to_str()) != Some("vtt") {
            continue;
        }
        let bytes = std::fs::read(&path).expect("lecture graine");
        let name = path.file_name().unwrap().to_string_lossy();
        let res = parse_webvtt(&bytes);
        if name.starts_with("06-") {
            assert!(res.is_err(), "{name} devrait echouer");
        } else {
            let cues = res.unwrap_or_else(|e| panic!("{name} devrait reussir: {e}"));
            assert!(!cues.is_empty(), "{name} doit produire au moins une cue");
        }
        count += 1;
    }
    assert_eq!(count, 6);
}
