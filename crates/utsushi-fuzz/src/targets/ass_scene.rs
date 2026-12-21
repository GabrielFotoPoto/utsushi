//! Cible de fuzz pour le moteur de scene ASS pur (lot ST.16).

use utsushi_analyze::subtitles::ass_scene::{
    AssSceneScript, DrawingCommand, MAX_BLUR, MAX_BORDER, MAX_EVENTS, MAX_SCALE_PERCENT, MAX_SCENE_ITEMS, MAX_STYLES,
};
use utsushi_analyze::subtitles::text::sanitize_segment;

use crate::harness::Target;

pub const ASS_SCENE: Target =
    Target { name: "ass_scene", seeds: ass_scene_seeds, check: ass_scene_check, skeleton: false };

fn ass_scene_seeds() -> Vec<Vec<u8>> {
    vec![
        include_bytes!("../../../../fuzz/seeds/ass/st3-an8-and-overrides.ass").to_vec(),
        b"[Script Info]\nPlayResX: 640\nPlayResY: 360\n\n[Events]\nDialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\an5\\pos(320,180)\\fad(200,200)\\t(0,1000,\\fs40)}{\\k50}ZZ-TEST\n".to_vec(),
        b"[Events]\nDialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\p1}m 0 0 l 100 0 100 100{\\p0}\n".to_vec(),
    ]
}

/// Un script ASS accepte par le moteur de scene respecte tous les plafonds T2, reste fini apres mise a l'echelle
/// et n'emet aucun caractere de controle, BiDi ou invisible.
pub fn ass_scene_check(bytes: &[u8]) -> Result<(), String> {
    let Ok(script) = AssSceneScript::parse(bytes) else { return Ok(()) };
    if script.event_count() > MAX_EVENTS {
        return Err("nombre d'evenements ass_scene hors bornes".to_owned());
    }
    if script.style_count() > MAX_STYLES {
        return Err("nombre de styles ass_scene hors bornes".to_owned());
    }
    let scene = script.scene_at(1_500, 1_920, 1_080);
    if scene.items.len() > MAX_SCENE_ITEMS {
        return Err("nombre d'elements de scene hors bornes".to_owned());
    }
    for item in &scene.items {
        if !item.x.is_finite()
            || !item.y.is_finite()
            || !item.box_top.is_finite()
            || !item.box_bottom.is_finite()
            || !item.opacity.is_finite()
        {
            return Err("coordonnee ou opacite non finie dans ass_scene".to_owned());
        }
        for line in &item.lines {
            for span in &line.spans {
                if sanitize_segment(&span.text) != span.text {
                    return Err("texte ass_scene non assaini".to_owned());
                }
                if sanitize_segment(&span.style.font_name) != span.style.font_name {
                    return Err("nom de police ass_scene non assaini".to_owned());
                }
                if span.style.blur > MAX_BLUR
                    || span.style.outline > MAX_BORDER
                    || span.style.scale_x > MAX_SCALE_PERCENT
                    || span.style.scale_y > MAX_SCALE_PERCENT
                {
                    return Err("plafond de style ass_scene depasse".to_owned());
                }
                for cmd in &span.drawing {
                    let ok = match *cmd {
                        DrawingCommand::MoveTo(x, y) | DrawingCommand::LineTo(x, y) => x.is_finite() && y.is_finite(),
                        DrawingCommand::CubicTo(x1, y1, x2, y2, x3, y3) => {
                            x1.is_finite()
                                && y1.is_finite()
                                && x2.is_finite()
                                && y2.is_finite()
                                && x3.is_finite()
                                && y3.is_finite()
                        }
                    };
                    if !ok {
                        return Err("coordonnee de dessin non finie dans ass_scene".to_owned());
                    }
                }
            }
        }
    }
    Ok(())
}
