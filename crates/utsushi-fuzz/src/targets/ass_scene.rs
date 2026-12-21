//! Cible de fuzz pour le moteur de scene ASS pur (lot ST.16).

use utsushi_analyze::subtitles::ass_scene::{
    AssSceneScript, DrawingCommand, MAX_BLUR, MAX_BORDER, MAX_CUE_TEXT_BYTES, MAX_DRAWING_POINTS, MAX_EVENT_LINES,
    MAX_EVENTS, MAX_SCALE_PERCENT, MAX_SCENE_ITEMS, MAX_SPANS_PER_EVENT, MAX_STYLES, MAX_TIME_MS,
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

fn derive_probe_params(bytes: &[u8]) -> [(u64, u32, u32); 2] {
    let mut acc: u64 = 0x9E37_79B9_7F4A_7C15;
    for &b in bytes.iter().take(16).chain(bytes.iter().rev().take(16)) {
        acc = acc.wrapping_mul(31).wrapping_add(u64::from(b));
    }
    let t_varied = acc % (MAX_TIME_MS.min(10_000) + 1);
    let widths = [0u32, 384, 1_280, 1_920, 3_840, u32::MAX];
    let heights = [0u32, 288, 720, 1_080, 2_160, u32::MAX];
    let w = widths[(acc as usize) % widths.len()];
    let h = heights[((acc >> 8) as usize) % heights.len()];
    [(1_500, 1_920, 1_080), (t_varied, w, h)]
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
    for (time_ms, vw, vh) in derive_probe_params(bytes) {
        let scene = script.scene_at(time_ms, vw, vh);
        if scene.items.len() > MAX_SCENE_ITEMS {
            return Err("nombre d'elements de scene hors bornes".to_owned());
        }
        for item in &scene.items {
            if !item.x.is_finite()
                || !item.y.is_finite()
                || !item.box_top.is_finite()
                || !item.box_bottom.is_finite()
                || !item.opacity.is_finite()
                || !(0.0..=1.0).contains(&item.opacity)
            {
                return Err("coordonnee ou opacite invalide dans ass_scene".to_owned());
            }
            if item.lines.len() > MAX_EVENT_LINES {
                return Err("nombre de lignes ass_scene hors bornes".to_owned());
            }
            let mut span_total = 0usize;
            let mut text_bytes = 0usize;
            let mut drawing_points = 0usize;
            for line in &item.lines {
                for span in &line.spans {
                    span_total += 1;
                    text_bytes += span.text.len();
                    if sanitize_segment(&span.text) != span.text {
                        return Err("texte ass_scene non assaini".to_owned());
                    }
                    if sanitize_segment(&span.style.font_name) != span.style.font_name {
                        return Err("nom de police ass_scene non assaini".to_owned());
                    }
                    let st = &span.style;
                    if !st.blur.is_finite()
                        || !(0.0..=MAX_BLUR).contains(&st.blur)
                        || !st.outline.is_finite()
                        || !(0.0..=MAX_BORDER).contains(&st.outline)
                        || !st.scale_x.is_finite()
                        || !(0.0..=MAX_SCALE_PERCENT).contains(&st.scale_x)
                        || !st.scale_y.is_finite()
                        || !(0.0..=MAX_SCALE_PERCENT).contains(&st.scale_y)
                        || !st.font_size.is_finite()
                        || st.font_size < 1.0
                    {
                        return Err("style ass_scene non fini ou hors bornes".to_owned());
                    }
                    for cmd in &span.drawing {
                        let (ok, pts) = match *cmd {
                            DrawingCommand::MoveTo(x, y) | DrawingCommand::LineTo(x, y) => {
                                (x.is_finite() && y.is_finite(), 1)
                            }
                            DrawingCommand::CubicTo(x1, y1, x2, y2, x3, y3) => (
                                x1.is_finite()
                                    && y1.is_finite()
                                    && x2.is_finite()
                                    && y2.is_finite()
                                    && x3.is_finite()
                                    && y3.is_finite(),
                                3,
                            ),
                        };
                        if !ok {
                            return Err("coordonnee de dessin non finie dans ass_scene".to_owned());
                        }
                        drawing_points += pts;
                    }
                }
            }
            if span_total > MAX_SPANS_PER_EVENT {
                return Err("nombre de spans ass_scene hors bornes".to_owned());
            }
            if text_bytes > MAX_CUE_TEXT_BYTES {
                return Err("volume de texte ass_scene hors bornes".to_owned());
            }
            if drawing_points > MAX_DRAWING_POINTS {
                return Err("nombre de points de dessin ass_scene hors bornes".to_owned());
            }
        }
    }
    Ok(())
}
