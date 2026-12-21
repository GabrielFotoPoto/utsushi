//! Tests du moteur de scène ASS pur (lot ST.16, critères 16.1, 16.2, 16.3).
//! Aucun pixel, aucune police, données fictives `ZZ-TEST` uniquement.

use std::time::Instant;

use utsushi_analyze::subtitles::ass::{Alignment, MAX_STYLES, MAX_TAGS_PER_FILE};
use utsushi_analyze::subtitles::ass_scene::{
    AssSceneScript, DrawingCommand, MAX_BLUR, MAX_BRACE_DEPTH, MAX_CUE_TEXT_BYTES, MAX_EVENTS, MAX_SCALE_PERCENT,
    MAX_SCENE_ITEMS, MAX_SPANS_PER_EVENT, MAX_TRANSFORMS_PER_EVENT, Rgba, SceneError,
};

/// 16.1 : \pos, \an, marges, \fad(200,200), \t sur 1 s, \k (karaoké) et mise à l'échelle PlayRes -> vidéo.
#[test]
fn given_script_with_pos_fad_transform_and_karaoke_when_scene_evaluated_then_exact_at_t() {
    let script_bytes = b"[Script Info]\n\
PlayResX: 640\n\
PlayResY: 360\n\n\
[V4+ Styles]\n\
Format: Name, Fontname, Fontsize, PrimaryColour, Bold, Italic, Underline, ScaleX, ScaleY, Outline, Alignment, MarginL, MarginR, MarginV\n\
Style: Default, Arial, 20, &H00FFFFFF, 0, 0, 0, 100, 100, 2, 2, 20, 20, 15\n\n\
[Events]\n\
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\an5\\pos(320,180)\\fad(200,200)\\t(0,1000,\\fs40\\c&H000000FF&)}{\\k50}Bon{\\k50}jour\n";

    let script = AssSceneScript::parse(script_bytes).expect("script ST.16 valide");
    // Vidéo 1920x1080 -> échelle exacte x3 par rapport à 640x360.
    // À T = 1100 ms (rel = 100 ms) : fad(200,200) -> opacité 0.5 ; \t(0,1000) -> p=0.1 ; \k50 (500ms) -> 0.2.
    let s1 = script.scene_at(1_100, 1_920, 1_080);
    assert_eq!(s1.items.len(), 1);
    let item1 = &s1.items[0];
    assert_eq!(item1.alignment, Alignment::MiddleCenter);
    assert!(item1.explicit_position);
    assert!((item1.x - 960.0).abs() < 0.01, "x={}", item1.x);
    assert!((item1.y - 540.0).abs() < 0.01, "y={}", item1.y);
    assert!((item1.opacity - 0.5).abs() < 0.01, "opacity={}", item1.opacity);
    assert_eq!(item1.plain_text(), "Bonjour");
    let sp0 = &item1.lines[0].spans[0];
    let sp1 = &item1.lines[0].spans[1];
    assert_eq!(sp0.text, "Bon");
    assert!((sp0.karaoke.unwrap().progress - 0.2).abs() < 0.01);
    assert_eq!(sp1.text, "jour");
    assert!((sp1.karaoke.unwrap().progress - 0.0).abs() < 0.01);

    // À T = 1500 ms (rel = 500 ms) : fad=1.0, \t p=0.5 -> font_size = (20+30)/2=30 * 3 = 90 px, couleur intermédiaire.
    let s2 = script.scene_at(1_500, 1_920, 1_080);
    let item2 = &s2.items[0];
    assert!((item2.opacity - 1.0).abs() < 0.01);
    assert!((item2.lines[0].spans[0].style.font_size - 90.0).abs() < 0.5);
    assert_eq!(item2.lines[0].spans[0].style.primary_color, Rgba { r: 255, g: 128, b: 128, a: 255 });
    assert!((item2.lines[0].spans[0].karaoke.unwrap().progress - 1.0).abs() < 0.01);
    assert!((item2.lines[0].spans[1].karaoke.unwrap().progress - 0.0).abs() < 0.01);

    // À T = 2900 ms (100 ms avant fin) : fad out -> opacité 0.5, \t terminé -> font_size = 40 * 3 = 120 px.
    let s3 = script.scene_at(2_900, 1_920, 1_080);
    let item3 = &s3.items[0];
    assert!((item3.opacity - 0.5).abs() < 0.01);
    assert!((item3.lines[0].spans[0].style.font_size - 120.0).abs() < 0.5);
    assert_eq!(item3.lines[0].spans[0].style.primary_color, Rgba { r: 255, g: 0, b: 0, a: 255 });
    assert!((item3.lines[0].spans[1].karaoke.unwrap().progress - 1.0).abs() < 0.01);
}

/// 16.2 : couches (Layer) triées dans l'ordre du peintre et empilement automatique des collisions.
#[test]
fn given_overlapping_events_when_scene_built_then_layers_ordered_and_collisions_stacked() {
    let script_bytes = b"[Script Info]\nPlayResX: 1280\nPlayResY: 720\nCollisions: Normal\n\n\
[V4+ Styles]\n\
Format: Name, Fontsize, Alignment, MarginV\n\
Style: Default, 40, 2, 20\n\n\
[Events]\n\
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
Dialogue: 2,0:00:01.00,0:00:05.00,Default,,0,0,0,,Couche haute\n\
Dialogue: 0,0:00:01.00,0:00:05.00,Default,,0,0,0,,Premier bas\n\
Dialogue: 0,0:00:01.00,0:00:05.00,Default,,0,0,0,,Second bas\n";

    let script = AssSceneScript::parse(script_bytes).expect("script collisions");
    let scene = script.scene_at(2_000, 1_280, 720);
    assert_eq!(scene.items.len(), 3);
    // Tri par Layer croissant : 0, 0, puis 2.
    assert_eq!(scene.items[0].layer, 0);
    assert_eq!(scene.items[1].layer, 0);
    assert_eq!(scene.items[2].layer, 2);
    // Les deux éléments de couche 0 ne se recouvrent plus : le second est empilé au-dessus du premier.
    assert!(
        scene.items[1].box_bottom <= scene.items[0].box_top + 0.01,
        "collision non resolue: item0=[{},{}], item1=[{},{}]",
        scene.items[0].box_top,
        scene.items[0].box_bottom,
        scene.items[1].box_top,
        scene.items[1].box_bottom
    );
}

/// 16.3 : \t imbriqués à 1 000 niveaux, \p1 avec > 10 000 points, \blur 10 000, \fscx 100 000,
/// script avec > MAX_EVENTS -> plafonds 4.3 tenus dans le budget de temps.
#[test]
fn given_hostile_scene_inputs_when_built_then_capped_or_typed_error_within_budget() {
    // 1) \t imbriqués à 1 000 niveaux -> TransformNestingTooDeep.
    let t0 = Instant::now();
    let mut nested_t = String::from("[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{");
    for _ in 0..1_000 {
        nested_t.push_str("\\t(");
    }
    nested_t.push_str("\\b1");
    for _ in 0..1_000 {
        nested_t.push(')');
    }
    nested_t.push_str("}x\n");
    assert_eq!(AssSceneScript::parse(nested_t.as_bytes()).unwrap_err(), SceneError::TransformNestingTooDeep);
    assert!(t0.elapsed().as_millis() < 2_000, "nested \\t trop lent: {:?}", t0.elapsed());

    // 2) \p1 avec > 10 000 points sur une ligne < 128 Kio -> TooManyDrawingPoints (et non LineTooLarge).
    let t1 = Instant::now();
    let mut drawing = String::from("[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\\p1}m 0 0 l ");
    for _ in 0..10_005 {
        drawing.push_str("1 1 ");
    }
    assert!(drawing.len() < 128 * 1024);
    assert_eq!(AssSceneScript::parse(drawing.as_bytes()).unwrap_err(), SceneError::TooManyDrawingPoints);
    assert!(t1.elapsed().as_millis() < 2_000, "drawing trop lent: {:?}", t1.elapsed());

    // 3) \blur10000 et \fscx100000 -> plafonnés à MAX_BLUR (32) et MAX_SCALE_PERCENT (1000).
    let t2 = Instant::now();
    let clamped_bytes =
        b"[Script Info]\nPlayResX: 1280\nPlayResY: 720\n\n[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\\blur10000\\fscx100000\\bord9999}ZZ-TEST\n";
    let script = AssSceneScript::parse(clamped_bytes).expect("valeurs plafonnees");
    let scene = script.scene_at(1_500, 1_280, 720);
    let st = &scene.items[0].lines[0].spans[0].style;
    assert_eq!(st.blur, MAX_BLUR);
    assert_eq!(st.scale_x, MAX_SCALE_PERCENT);
    assert_eq!(st.outline, 32.0);
    assert!(t2.elapsed().as_millis() < 2_000, "clamp trop lent: {:?}", t2.elapsed());

    // 4) Script avec > MAX_EVENTS (20 001 événements) -> TooManyEvents.
    let mut many = String::from("[Events]\n");
    for _ in 0..=MAX_EVENTS {
        many.push_str("Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,a\n");
    }
    assert_eq!(AssSceneScript::parse(many.as_bytes()).unwrap_err(), SceneError::TooManyEvents);
}

/// B1 : assainissement BiDi, contrôles et invisibles sur SceneSpan.text et font_name (styles + \fn).
#[test]
fn given_bidi_controls_in_text_and_font_when_parsed_then_sanitized() {
    let input = "[V4+ Styles]\n\
Format: Name, Fontname\n\
Style: Default, Ar\u{202E}ial\u{200B}\x07\n\n\
[Events]\n\
Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,ZZ\u{202E}TEST\u{200B}\x01{\\fnNo\u{202E}to\x07}Suite\n";
    let script = AssSceneScript::parse(input.as_bytes()).expect("assainissement B1");
    let scene = script.scene_at(1_500, 1_280, 720);
    let spans = &scene.items[0].lines[0].spans;
    assert_eq!(spans[0].text, "ZZTEST");
    assert_eq!(spans[0].style.font_name, "Arial");
    assert_eq!(spans[1].text, "Suite");
    assert_eq!(spans[1].style.font_name, "Noto");
}

/// B2 : pire cas `a{}a{}...`, plafond spans/texte par événement, et points `\p` cumulés sur tout l'événement.
#[test]
fn given_fragmented_spans_and_split_drawings_when_parsed_then_bounded() {
    let mut fragmented = String::from("[Events]\nDialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,");
    for _ in 0..1_000 {
        fragmented.push_str("a{}");
    }
    fragmented.push('\n');
    let script = AssSceneScript::parse(fragmented.as_bytes()).expect("a{} fusionne");
    let scene = script.scene_at(1_500, 1_280, 720);
    assert_eq!(scene.items.len(), 1);
    assert_eq!(scene.items[0].lines[0].spans.len(), 1);
    assert_eq!(scene.items[0].plain_text().len(), 1_000);

    // Points \p cumulés sur deux segments distincts (6 000 + 6 000 = 12 000 > 10 000) -> TooManyDrawingPoints.
    let mut seg = String::from("m 0 0 l ");
    for i in 0..6_000 {
        seg.push_str(&format!("{} {} ", i % 10, i % 10));
    }
    let split_drawing = format!(
        "[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{{\\p1}}{seg}{{\\p0}}ok{{\\p1}}{seg}{{\\p0}}\n"
    );
    assert_eq!(AssSceneScript::parse(split_drawing.as_bytes()).unwrap_err(), SceneError::TooManyDrawingPoints);
}

/// B3 : coordonnées 3e38 sur \pos, \move et \p -> bornées et toujours finies après mise à l'échelle.
#[test]
fn given_extreme_floats_when_scaled_then_all_coordinates_remain_finite() {
    let input = b"[Script Info]\nPlayResX: 384\nPlayResY: 288\n\n[Events]\n\
Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\pos(3e38,-3e38)}Pos\n\
Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\move(3e38,0,-3e38,3e38,0,1000)}Move\n\
Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\p1}m 3e38 -3e38 l -3e38 3e38\n";
    let script = AssSceneScript::parse(input).expect("flottants extremes bornes");
    let scene = script.scene_at(1_500, 1_920, 1_080);
    assert_eq!(scene.items.len(), 3);
    for item in &scene.items {
        assert!(item.x.is_finite() && item.y.is_finite(), "x={}, y={}", item.x, item.y);
        assert!(item.box_top.is_finite() && item.box_bottom.is_finite());
        for line in &item.lines {
            for sp in &line.spans {
                for cmd in &sp.drawing {
                    match *cmd {
                        DrawingCommand::MoveTo(x, y) | DrawingCommand::LineTo(x, y) => {
                            assert!(x.is_finite() && y.is_finite());
                        }
                        DrawingCommand::CubicTo(x1, y1, x2, y2, x3, y3) => {
                            assert!(
                                x1.is_finite()
                                    && y1.is_finite()
                                    && x2.is_finite()
                                    && y2.is_finite()
                                    && x3.is_finite()
                                    && y3.is_finite()
                            );
                        }
                    }
                }
            }
        }
    }
}

/// B4 + mineurs : UTF-16 LE BOM, accolades fermées au premier `}` (libass), événements fautifs ignorés,
/// > 32 `\t` comptés, et tri par Layer AVANT troncature à 64 dans scene_at.
#[test]
fn given_utf16_libass_braces_faulty_events_and_over_64_layers_when_parsed_then_consistent() {
    let text = "[Events]\n\
Dialogue: 0,0:00:05.00,0:00:05.00,Default,,0,0,0,,Duree nulle\n\
Dialogue: 0,-0:00:01.00,0:00:02.00,Default,,0,0,0,,Negatif\n\
Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\b1{imbrique}ZZ-TEST-utf16\n";
    let mut utf16 = vec![0xFFu8, 0xFE];
    for u in text.encode_utf16() {
        utf16.extend_from_slice(&u.to_le_bytes());
    }
    let script = AssSceneScript::parse(&utf16).expect("UTF-16 et fautifs ignores");
    assert_eq!(script.event_count(), 1);
    let scene = script.scene_at(1_500, 1_280, 720);
    assert_eq!(scene.items[0].plain_text(), "ZZ-TEST-utf16");
    assert!(scene.items[0].lines[0].spans[0].style.bold);

    // > 32 \t sur un événement : les supplémentaires sont ignorés et comptés.
    let mut many_t = String::from("[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{");
    for _ in 0..(MAX_TRANSFORMS_PER_EVENT + 5) {
        many_t.push_str("\\t(\\fs30)");
    }
    many_t.push_str("}ZZ-TEST\n");
    let script_t = AssSceneScript::parse(many_t.as_bytes()).expect("> 32 \\t");
    assert_eq!(script_t.ignored_transforms(), 5);

    // > 64 événements simultanés : tri par Layer AVANT troncature à MAX_SCENE_ITEMS.
    let mut layered = String::from("[Events]\n");
    for i in 0..70 {
        layered.push_str(&format!("Dialogue: 10,0:00:01.00,0:00:05.00,Default,,0,0,0,,H{i}\n"));
    }
    layered.push_str("Dialogue: 0,0:00:01.00,0:00:05.00,Default,,0,0,0,,CoucheZero\n");
    let script_l = AssSceneScript::parse(layered.as_bytes()).expect("71 couches");
    let scene_l = script_l.scene_at(2_000, 1_280, 720);
    assert_eq!(scene_l.items.len(), MAX_SCENE_ITEMS);
    assert_eq!(scene_l.items[0].layer, 0);
    assert_eq!(scene_l.items[0].plain_text(), "CoucheZero");
}

/// 16.1 + 16.2 : \move, \fade complet (7 args), marges + \an 1..=9, Collisions: Reverse et alignements haut/milieu.
#[test]
fn given_move_fade_all_alignments_and_reverse_collisions_when_evaluated_then_exact() {
    let mut script_s = String::from(
        "[Script Info]\nPlayResX: 1000\nPlayResY: 500\nCollisions: Reverse\n\n\
[V4+ Styles]\nFormat: Name, Fontsize, Alignment, MarginL, MarginR, MarginV\n\
Style: Default, 20, 2, 50, 40, 30\n\n[Events]\n\
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\move(100,100,300,200,0,1000)\\fade(255,0,255,0,500,1500,2000)}MoveFade\n\
Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\an8}Haut1\n\
Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\an8}Haut2\n\
Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\an5}Milieu1\n\
Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\an5}Milieu2\n",
    );
    for an in 1..=9u8 {
        script_s.push_str(&format!("Dialogue: {an},0:00:05.00,0:00:06.00,Default,,0,0,0,,{{\\an{an}}}An{an}\n"));
    }
    let script = AssSceneScript::parse(script_s.as_bytes()).expect("16.1 + 16.2 complet");

    // T = 1500 ms (rel = 500 ms) : move à mi-parcours -> (200, 150), fade a2=0 -> opacité 1.0.
    let s1 = script.scene_at(1_500, 1_000, 500);
    let mv = &s1.items[0];
    assert!(mv.explicit_position);
    assert!((mv.x - 200.0).abs() < 0.01);
    assert!((mv.y - 150.0).abs() < 0.01);
    assert!((mv.opacity - 1.0).abs() < 0.01);

    // T = 2750 ms (rel = 1750 ms) : fade entre t3=1500 et t4=2000 -> alpha 127.5 -> opacité ~0.5.
    let s2 = script.scene_at(2_750, 1_000, 500);
    assert!((s2.items[0].opacity - 0.5).abs() < 0.02);

    // Collisions haut (\an8) et milieu (\an5) : pas de recouvrement sur la même couche.
    let h1 = &s1.items[1];
    let h2 = &s1.items[2];
    assert!(h1.box_bottom <= h2.box_top + 0.01 || h2.box_bottom <= h1.box_top + 0.01);

    // \an 1..=9 avec marges (50, 40, 30) sur 1000x500.
    let s_an = script.scene_at(5_500, 1_000, 500);
    assert_eq!(s_an.items.len(), 9);
    assert_eq!(s_an.items[0].alignment, Alignment::BottomLeft);
    assert!((s_an.items[0].x - 50.0).abs() < 0.01);
    assert_eq!(s_an.items[2].alignment, Alignment::BottomRight);
    assert!((s_an.items[2].x - 960.0).abs() < 0.01);
    assert_eq!(s_an.items[7].alignment, Alignment::TopCenter);
    assert!((s_an.items[7].y - 30.0).abs() < 0.01);
}

/// Tests directs des plafonds restants, UTF-8 octets sur font_name, \p9999, NaN/inf, PlayResX: 0, video_width 0/MAX.
#[test]
fn given_remaining_limits_and_edge_cases_when_parsed_and_evaluated_then_safe_and_bounded() {
    // 1) MAX_FONT_NAME_BYTES en octets sur frontière UTF-8 (128 caractères 4 octets -> <= 128 octets).
    let long_emoji_font = "😀".repeat(128);
    let font_script = format!(
        "[V4+ Styles]\nFormat: Name, Fontname\nStyle: Default, {long_emoji_font}\n\n\
[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,ZZ-TEST\n"
    );
    let script = AssSceneScript::parse(font_script.as_bytes()).expect("police UTF-8 tronquee en octets");
    let scene = script.scene_at(1_500, 1_280, 720);
    let fname = &scene.items[0].lines[0].spans[0].style.font_name;
    assert!(fname.len() <= 128, "font_name depasse 128 octets: {}", fname.len());
    assert!(!fname.is_empty());

    // 2) \p9999 borné à l'échelle 8 (diviseur 2^7 = 128, et non repli sur 1).
    let p_high = b"[Script Info]\nPlayResX: 1000\nPlayResY: 500\n\n\
[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\\p9999}m 0 0 l 128 0\n";
    let script_p = AssSceneScript::parse(p_high).expect("\\p9999 borne a 8");
    let scene_p = script_p.scene_at(1_500, 1_000, 500);
    assert_eq!(
        scene_p.items[0].lines[0].spans[0].drawing,
        vec![DrawingCommand::MoveTo(0.0, 0.0), DrawingCommand::LineTo(1.0, 0.0)]
    );

    // 3) MAX_SPANS_PER_EVENT et MAX_CUE_TEXT_BYTES : événements dépassant le plafond ignorés, valide conservé.
    let mut too_many_spans = String::from("[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,");
    for i in 0..=MAX_SPANS_PER_EVENT {
        too_many_spans.push_str(&format!("{{\\b{}}}x", i % 2));
    }
    too_many_spans.push_str("\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,");
    too_many_spans.push_str(&"a".repeat(MAX_CUE_TEXT_BYTES + 1));
    too_many_spans.push_str("\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,ZZ-TEST-ok\n");
    let script_s = AssSceneScript::parse(too_many_spans.as_bytes()).expect("spans/texte hors bornes ignores");
    assert_eq!(script_s.event_count(), 1);
    assert_eq!(script_s.scene_at(1_500, 1_280, 720).items[0].plain_text(), "ZZ-TEST-ok");

    // 4) MAX_BRACE_DEPTH, MAX_STYLES, MAX_TAGS_PER_FILE -> erreurs globales typées.
    let deep_braces =
        format!("[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{}x\n", "{".repeat(MAX_BRACE_DEPTH + 1));
    assert_eq!(AssSceneScript::parse(deep_braces.as_bytes()).unwrap_err(), SceneError::BraceNestingTooDeep);

    let mut too_many_styles = String::from("[V4+ Styles]\nFormat: Name\n");
    for i in 0..=MAX_STYLES {
        too_many_styles.push_str(&format!("Style: S{i}\n"));
    }
    assert_eq!(AssSceneScript::parse(too_many_styles.as_bytes()).unwrap_err(), SceneError::TooManyStyles);

    let mut too_many_tags = String::from("[Events]\n");
    let per_ev = 1_000;
    for _ in 0..=(MAX_TAGS_PER_FILE / per_ev) {
        too_many_tags.push_str("Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{");
        for _ in 0..per_ev {
            too_many_tags.push_str("\\b1");
        }
        too_many_tags.push_str("}a\n");
    }
    assert_eq!(AssSceneScript::parse(too_many_tags.as_bytes()).unwrap_err(), SceneError::TooManyTags);

    // 5) NaN, inf, PlayResX: 0, PlayResY: 0, video_width 0 et u32::MAX -> toutes sorties finies et bornées.
    let edge_num = b"[Script Info]\nPlayResX: 0\nPlayResY: 0\n\n[Events]\n\
Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\pos(NaN,inf)\\blurNaN\\bordinf\\fscxNaN\\fscyinf\\fsNaN}ZZ-TEST\n";
    let script_e = AssSceneScript::parse(edge_num).expect("NaN/inf/PlayRes0");
    assert_eq!(script_e.play_res_x, 384);
    assert_eq!(script_e.play_res_y, 288);
    for (vw, vh) in [(0u32, 0u32), (u32::MAX, u32::MAX)] {
        let sc = script_e.scene_at(1_500, vw, vh);
        assert_eq!(sc.items.len(), 1);
        let it = &sc.items[0];
        assert!(it.x.is_finite() && it.y.is_finite() && it.opacity.is_finite());
        let st = &it.lines[0].spans[0].style;
        assert!(st.font_size.is_finite() && st.font_size >= 1.0);
        assert!(st.blur.is_finite() && (0.0..=MAX_BLUR).contains(&st.blur));
        assert!(st.scale_x.is_finite() && (0.0..=MAX_SCALE_PERCENT).contains(&st.scale_x));
        assert!(st.scale_y.is_finite() && (0.0..=MAX_SCALE_PERCENT).contains(&st.scale_y));
    }
}
