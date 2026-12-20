//! Tests du moteur de scène ASS pur (lot ST.16, critères 16.1, 16.2, 16.3).
//! Aucun pixel, aucune police, données fictives `ZZ-TEST` uniquement.

use std::time::Instant;

use utsushi_analyze::subtitles::ass::AssAlignment;
use utsushi_analyze::subtitles::ass_scene::{
    AssSceneScript, MAX_BLUR, MAX_EVENTS, MAX_SCALE_PERCENT, Rgba, SceneError,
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
    assert_eq!(item1.alignment, AssAlignment::new(5).unwrap());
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

/// 16.3 : \t imbriqués à 1 000 niveaux, \p1 avec 1 million de points, \blur 10 000, \fscx 100 000,
/// script avec > MAX_EVENTS -> plafonds 4.3 tenus, < 50 ms par événement.
#[test]
fn given_hostile_scene_inputs_when_built_then_capped_or_typed_error_under_50ms() {
    // 1) \t imbriqués à 1 000 niveaux -> TransformNestingTooDeep en < 50 ms.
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
    assert!(t0.elapsed().as_millis() < 50, "nested \\t trop lent: {:?}", t0.elapsed());

    // 2) \p1 avec > 10 000 points (15 000 points, ou 1M refusé par LineTooLarge / TooManyDrawingPoints) en < 50 ms.
    let t1 = Instant::now();
    let mut drawing = String::from("[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\\p1}m 0 0 l ");
    for i in 0..15_000 {
        drawing.push_str(&format!("{i} {i} "));
    }
    let res = AssSceneScript::parse(drawing.as_bytes());
    assert!(matches!(res, Err(SceneError::TooManyDrawingPoints | SceneError::LineTooLarge)), "res={res:?}");
    assert!(t1.elapsed().as_millis() < 50, "drawing trop lent: {:?}", t1.elapsed());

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
    assert!(t2.elapsed().as_millis() < 50, "clamp trop lent: {:?}", t2.elapsed());

    // 4) Script avec > MAX_EVENTS (20 001 événements) -> TooManyEvents.
    let mut many = String::from("[Events]\n");
    for _ in 0..=MAX_EVENTS {
        many.push_str("Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,a\n");
    }
    assert_eq!(AssSceneScript::parse(many.as_bytes()).unwrap_err(), SceneError::TooManyEvents);
}
