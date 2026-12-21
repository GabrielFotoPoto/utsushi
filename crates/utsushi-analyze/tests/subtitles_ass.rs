//! Tests de l'analyseur ASS/SSA texte simple (lot ST.3, critères 3.1 à 3.5 + cas hostiles T2).
//! Données fictives `ZZ-TEST` uniquement.

use std::time::Instant;

use utsushi_analyze::subtitles::ass::{
    Alignment, AssError, Color, MAX_ASS_BYTES, MAX_EVENTS, MAX_STYLES, MAX_TAGS_PER_FILE, parse_ass, parse_ass_header,
    parse_mkv_ass_block, resolved_alignment,
};

/// 3.1 : [Script Info], [V4+ Styles], Format: aux colonnes réordonnées, Dialogue:, \N, \b \i \u \c \an.
#[test]
fn given_ass_with_reordered_format_and_overrides_when_parsed_then_styles_and_overrides_applied() {
    let input = b"[Script Info]\r\n\
Title: ZZ-TEST-film.ass\r\n\
ScriptType: v4.00+\r\n\r\n\
[V4+ Styles]\r\n\
Format: Alignment, Bold, Italic, Underline, PrimaryColour, Name\r\n\
Style: 2, -1, 0, 0, &H0000FF00, Default\r\n\
Style: 8, 0, -1, -1, &H000000FF, Titre\r\n\r\n\
[Events]\r\n\
Format: Text, End, Start, Style, Layer\r\n\
Dialogue: Bonjour\\N{\\i1\\c&HFF0000&}monde{\\b0\\u1}!, 0:00:04.50, 0:00:01.25, Default, 0\r\n\
Dialogue: {\\an8}En haut, 0:00:08.00, 0:00:05.00, Default, 0\r\n\
Comment: 0,0:00:09.00,0:00:10.00,Default,,0,0,0,,Ignore\r\n";

    let cues = parse_ass(input).expect("ASS valide");
    assert_eq!(cues.len(), 2);

    assert_eq!(cues[0].start_ms, 1_250);
    assert_eq!(cues[0].end_ms, 4_500);
    assert_eq!(cues[0].alignment, Alignment::from_ass_an(2));
    assert_eq!(cues[0].plain_text(), "Bonjour\nmonde!");
    assert_eq!(cues[0].lines.len(), 2);
    // Ligne 1 : style Default (bold=true, green).
    let s0 = &cues[0].lines[0].spans[0];
    assert_eq!(s0.text, "Bonjour");
    assert!(s0.bold && !s0.italic && !s0.underline);
    assert_eq!(s0.color, Some(Color { r: 0, g: 255, b: 0 }));
    // Ligne 2 : "monde" en italic + bleu (&HFF0000 = BGR bleu), "!" en bold=false + underline=true.
    let s1 = &cues[0].lines[1].spans[0];
    assert_eq!(s1.text, "monde");
    assert!(s1.bold && s1.italic && !s1.underline);
    assert_eq!(s1.color, Some(Color { r: 0, g: 0, b: 255 }));
    let s2 = &cues[0].lines[1].spans[1];
    assert_eq!(s2.text, "!");
    assert!(!s2.bold && s2.italic && s2.underline);

    assert_eq!(cues[1].alignment, Alignment::from_ass_an(8));
    assert!(cues[1].alignment.unwrap().is_top());
}

/// 3.2 : bloc MKV S_TEXT/ASS (« ReadOrder,Layer,Style,...,Texte ») et CodecPrivate : style retrouvé, minutage du bloc.
#[test]
fn given_mkv_ass_block_and_codec_private_when_parsed_then_style_resolved_and_block_timing_used() {
    let codec_private = b"[Script Info]\nScriptType: v4.00+\n\n\
[V4+ Styles]\n\
Format: Name, PrimaryColour, Bold, Italic, Underline, Alignment\n\
Style: Default, &H00FFFFFF, 0, 0, 0, 2\n\
Style: Panneau, &H000000FF, -1, 0, 0, 8\n";

    let header = parse_ass_header(codec_private).expect("CodecPrivate valide");
    let block = b"42,0,Panneau,Speaker,0,0,0,,ZZ-TEST, texte avec virgule\\Nligne 2";
    let cue = parse_mkv_ass_block(block, 12_340, 15_670, &header).expect("bloc MKV ASS valide").expect("cue non vide");

    assert_eq!(cue.start_ms, 12_340);
    assert_eq!(cue.end_ms, 15_670);
    assert_eq!(cue.alignment, Alignment::from_ass_an(8));
    assert_eq!(cue.plain_text(), "ZZ-TEST, texte avec virgule\nligne 2");
    assert!(cue.lines[0].spans[0].bold);
    assert_eq!(cue.lines[0].spans[0].color, Some(Color { r: 255, g: 0, b: 0 }));
}

/// 3.3 : \p1, \fn, \move, \t, \clip, [Fonts] retirés, texte restant conservé en texte brut (CT15).
#[test]
fn given_drawings_fonts_and_effects_when_parsed_then_stripped_and_plain_text_kept() {
    let input = b"[Script Info]\nScriptType: v4.00+\n\n\
[Fonts]\n\
fontname: ZZ-TEST.ttf\n\
!!!!DATA_FONT_IGNORED!!!!\n\n\
[Graphics]\n\
filename: ZZ-TEST.bmp\n\
!!!!DATA_GFX_IGNORED!!!!\n\n\
[Events]\n\
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,Banner;10,{\\fnArial\\move(0,0,100,100)\\t(\\b1)\\clip(0,0,10,10)}Visible{\\p1}m 0 0 l 100 0 100 100{\\p0} fin\n";

    let cues = parse_ass(input).expect("effets et dessins jetes");
    assert_eq!(cues.len(), 1);
    assert_eq!(cues[0].plain_text(), "Visible fin");
    // \t(\b1) ne doit pas activer le gras.
    assert!(!cues[0].lines[0].spans[0].bold);
}

/// 3.4 : 10 000 niveaux d'accolades, ligne 1 Mio, > MAX_EVENTS, style inexistant (repli Default),
/// couleur &HZZZZZZ& (ignorée), couche négative -> borné ou erreur typée en < 2 s.
#[test]
fn given_hostile_ass_inputs_when_parsed_then_bounded_fast_and_fallbacks_hold() {
    let start = Instant::now();

    // > 8 Mio : refusé avant décodage.
    let too_big = vec![b'A'; MAX_ASS_BYTES + 1];
    assert_eq!(parse_ass(&too_big), Err(AssError::TooLarge));

    // 10 000 niveaux d'accolades -> BraceNestingTooDeep.
    let mut nested = String::from("[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,");
    for _ in 0..10_000 {
        nested.push('{');
    }
    nested.push('x');
    assert_eq!(parse_ass(nested.as_bytes()), Err(AssError::BraceNestingTooDeep));

    // Ligne de 1 Mio -> CueTooLarge.
    let mut huge_line = b"[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,".to_vec();
    huge_line.extend(std::iter::repeat_n(b'x', 1024 * 1024));
    assert_eq!(parse_ass(&huge_line), Err(AssError::CueTooLarge));

    // > MAX_EVENTS (20 001 événements) -> TooManyEvents.
    let mut many = String::from("[Events]\n");
    for _ in 0..=MAX_EVENTS {
        many.push_str("Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,a\n");
    }
    assert_eq!(parse_ass(many.as_bytes()), Err(AssError::TooManyEvents));

    // Style inexistant -> repli sur Default ; couleur &HZZZZZZ& -> ignorée ; couche négative -> acceptée.
    let fallback_input = b"[V4+ Styles]\n\
Format: Name, PrimaryColour, Bold, Italic, Underline, Alignment\n\
Style: Default, &H0000FF00, -1, 0, 0, 2\n\n\
[Events]\n\
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
Dialogue: -5,0:00:01.00,0:00:03.00,StyleInexistant,,0,0,0,,{\\c&HZZZZZZ&}ZZ-TEST-repli\n";
    let cues = parse_ass(fallback_input).expect("repli Default et couleur invalide ignoree");
    assert_eq!(cues.len(), 1);
    assert_eq!(cues[0].plain_text(), "ZZ-TEST-repli");
    assert!(cues[0].lines[0].spans[0].bold, "repli sur Default (bold)");
    assert_eq!(cues[0].lines[0].spans[0].color, Some(Color { r: 0, g: 255, b: 0 }), "couleur invalide ignoree");

    // Aucune fuite de texte dans les erreurs.
    let err = parse_ass(b"ZZ-TEST-SECRET-BINAIRE").expect_err("format invalide");
    assert_eq!(err, AssError::InvalidFormat);
    assert!(!err.to_string().contains("ZZ-TEST"));

    assert!(start.elapsed().as_secs() < 2, "analyse hostile trop lente: {:?}", start.elapsed());
}

/// 3.5 : alignement \an8 -> « en haut » quand « respecter le style du fichier » est coché, sinon style utilisateur.
#[test]
fn given_an8_cue_when_respect_file_style_toggled_then_top_or_user_default() {
    let input = b"[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\\an8}ZZ-TEST-haut\n";
    let cues = parse_ass(input).expect("cue \\an8");
    assert_eq!(cues.len(), 1);
    assert_eq!(resolved_alignment(&cues[0], true), Alignment::from_ass_an(8));
    assert!(resolved_alignment(&cues[0], true).unwrap().is_top());
    assert_eq!(resolved_alignment(&cues[0], false), None);
}

/// Format standard avec Text en dernier (virgules dans le texte), \r (reset), accolades imbriquées (libass),
/// [V4 Styles] hérité et Style avant Format (cohérent entre parse_ass et parse_ass_header).
#[test]
fn given_standard_format_v4_legacy_reset_and_braces_when_parsed_then_expected_cues() {
    let input = b"[Script Info]\nScriptType: v4.00\n\n\
[V4 Styles]\n\
Style: AvantFormat, &H00FFFFFF, 0, 0, 0, 2\n\
Format: Name, PrimaryColour, Bold, Italic, Underline, Alignment\n\
Style: Default, &H00FFFFFF, 0, 0, 0, 2\n\
Style: Haut, &H000000FF, -1, 0, 0, 6\n\
Style: Milieu, &H0000FF00, 0, -1, 0, 10\n\n\
[Events]\n\
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
Dialogue: 0,0:00:01.00,0:00:03.00,Haut,,0,0,0,,Un, deux, trois\n\
Dialogue: 0,0:00:04.00,0:00:06.00,Milieu,,0,0,0,,{\\b1}Gras{\\r}Reset{\\rHaut}Rouge\n\
Dialogue: 0,0:00:07.00,0:00:08.00,Default,,0,0,0,,{\\b1{imbrique}ZZ-TEST-libass\n";

    let header = parse_ass_header(input).expect("Style avant Format ignore dans header");
    assert_eq!(header.style_count(), 3);

    let cues = parse_ass(input).expect("ASS V4 et Format standard");
    assert_eq!(cues.len(), 3);
    assert_eq!(cues[0].plain_text(), "Un, deux, trois");
    assert_eq!(cues[0].alignment, Some(Alignment::TopCenter));
    assert_eq!(cues[1].alignment, Some(Alignment::MiddleCenter));
    let spans = &cues[1].lines[0].spans;
    assert!(spans[0].bold && spans[0].italic && spans[0].text == "Gras");
    assert!(!spans[1].bold && spans[1].italic && spans[1].text == "Reset");
    assert!(spans[2].bold && !spans[2].italic && spans[2].text == "Rouge");
    assert_eq!(spans[2].color, Some(Color { r: 255, g: 0, b: 0 }));

    // Accolade imbriquée : fermée au premier `}` comme libass.
    assert_eq!(cues[2].plain_text(), "ZZ-TEST-libass");
    assert!(cues[2].lines[0].spans[0].bold);
}

/// Événements fautifs (horodatages négatifs, > 7 j, invalides, durée nulle, > 1 h) ignorés sans casser le fichier ;
/// plafonds globaux TooManyStyles (1 025) et TooManyTags restent des erreurs du fichier entier.
#[test]
fn given_faulty_events_and_global_limits_when_parsed_then_faulty_skipped_and_limits_enforced() {
    let mixed = b"[Events]\n\
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
Dialogue: 0,-0:00:01.00,0:00:02.00,Default,,0,0,0,,Negatif\n\
Dialogue: 0,200:00:00.00,200:00:02.00,Default,,0,0,0,,Au-dela 7j\n\
Dialogue: 0,0:99:00.00,0:99:02.00,Default,,0,0,0,,Invalide\n\
Dialogue: 0,0:00:05.00,0:00:05.00,Default,,0,0,0,,Duree nulle\n\
Dialogue: 0,0:00:00.00,1:00:01.00,Default,,0,0,0,,Duree > 1h\n\
Dialogue: 0,0:00:10.00,0:00:12.00,Default,,0,0,0,,ZZ-TEST-valide\n";
    let cues = parse_ass(mixed).expect("evenements fautifs ignores");
    assert_eq!(cues.len(), 1);
    assert_eq!(cues[0].plain_text(), "ZZ-TEST-valide");

    // TooManyStyles (1 025 styles).
    let mut too_many_styles = String::from("[V4+ Styles]\nFormat: Name\n");
    for i in 0..=MAX_STYLES {
        too_many_styles.push_str(&format!("Style: S{i}\n"));
    }
    assert_eq!(parse_ass(too_many_styles.as_bytes()), Err(AssError::TooManyStyles));

    // TooManyTags (> MAX_TAGS_PER_FILE balises).
    let mut too_many_tags = String::from("[Events]\n");
    let per_event = 1_000;
    let event_count = (MAX_TAGS_PER_FILE / per_event) + 2;
    for _ in 0..event_count {
        too_many_tags.push_str("Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{");
        for _ in 0..per_event {
            too_many_tags.push_str("\\b1");
        }
        too_many_tags.push_str("}a\n");
    }
    assert_eq!(parse_ass(too_many_tags.as_bytes()), Err(AssError::TooManyTags));
}

/// Bloc MKV S_TEXT/ASS : erreurs (< 9 champs, durée invalide / > 1 h, > 128 Kio) et UTF-8 lossy.
#[test]
fn given_invalid_mkv_ass_blocks_when_parsed_then_typed_errors_and_utf8_lossy() {
    let header = parse_ass_header(b"[Script Info]\n").expect("en-tete minimal");
    assert_eq!(parse_mkv_ass_block(b"1,0,Default,a,0,0,0", 0, 1_000, &header), Err(AssError::InvalidFormat));
    assert_eq!(
        parse_mkv_ass_block(b"1,0,Default,,0,0,0,,ok", 2_000, 2_000, &header),
        Err(AssError::InvalidTimingOrder)
    );
    assert_eq!(parse_mkv_ass_block(b"1,0,Default,,0,0,0,,ok", 0, 3_600_001, &header), Err(AssError::CueTooLong));
    let huge = vec![b'a'; 128 * 1024 + 1];
    assert_eq!(parse_mkv_ass_block(&huge, 0, 1_000, &header), Err(AssError::CueTooLarge));

    // Octet invalide en UTF-8 (0x80) : remplacé par U+FFFD (pas décodé en Windows-1252 `€`).
    let mut bad_utf8 = b"1,0,Default,,0,0,0,,ZZ-".to_vec();
    bad_utf8.push(0x80);
    let cue = parse_mkv_ass_block(&bad_utf8, 0, 1_000, &header).expect("utf8 lossy").expect("cue");
    assert_eq!(cue.plain_text(), "ZZ-\u{FFFD}");
}
