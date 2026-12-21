//! Tests de l'analyseur ASS/SSA texte simple (lot ST.3, critères 3.1 à 3.5 + cas hostiles T2).
//! Données fictives `ZZ-TEST` uniquement.

use std::time::Instant;

use utsushi_analyze::subtitles::ass::{
    Alignment, AssError, Color, MAX_ASS_BYTES, MAX_EVENTS, parse_ass, parse_ass_header, parse_mkv_ass_block,
    resolved_alignment,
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
