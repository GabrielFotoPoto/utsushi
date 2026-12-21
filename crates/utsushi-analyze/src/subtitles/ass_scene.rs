//! Moteur de scène ASS pur (lot ST.16, sans pixel, sans police, sans dépendance).
//!
//! Construit une représentation de scène résolue à un instant `T` pour une résolution vidéo cible :
//! - mise à l'échelle `PlayResX`/`PlayResY` vers la vidéo ;
//! - styles, marges effectives, alignement `\an` (1 à 9), `\pos`, `\move` ;
//! - opacité `\fad(t1, t2)` / `\fade(...)`, transformations `\t([t1,t2,[accel,]]tags)` ;
//! - avancement du karaoké (`\k`, `\K`, `\kf`, `\ko`) par syllabe ;
//! - couches (`Layer`) et empilement automatique des collisions (`Collisions: Normal` / `Reverse`) ;
//! - dessins vectoriels `\p1`..`\p9` bornés à `MAX_DRAWING_POINTS` (10 000 points).
//!
//! Plafonds de sécurité T2 (cadrage 4.3, critère 16.3) : 8 Mio, 20 000 événements, 1 024 styles,
//! 64 niveaux d'accolades, 8 niveaux d'imbrication `\t`, 10 000 points de dessin, flou/bordure <= 32 px,
//! échelles `fscx`/`fscy` <= 1 000 %.

use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

use super::ass::{
    AssError, MAX_ASS_BYTES, Section, map_legacy_ssa_alignment, parse_ass_color, parse_ass_timestamp,
    parse_section_header, strip_prefix_ignore_ascii_case,
};
pub use super::ass::{MAX_BRACE_DEPTH, MAX_EVENTS, MAX_STYLES};
use super::cue::{Alignment, Color, MAX_CUE_DURATION_MS, MAX_CUE_LINES};
pub use super::cue::{MAX_CUE_TEXT_BYTES, MAX_TIME_MS};
use super::text::{
    MAX_RAW_LINE_BYTES, MAX_TAGS_PER_FILE, MAX_TOTAL_LINES, decode_text, normalize_newlines, sanitize_segment,
};

/// Taille maximale du script ASS (8 Mio, cadrage 4.3).
pub const MAX_SCRIPT_BYTES: usize = MAX_ASS_BYTES;
/// Profondeur maximale d'imbrication `\t(...)` (cadrage 16.3).
pub const MAX_TRANSFORM_DEPTH: usize = 8;
/// Nombre maximal de transformations `\t` retenues par événement (les suivantes sont ignorées et comptées).
pub const MAX_TRANSFORMS_PER_EVENT: usize = 32;
/// Nombre maximal de points de dessin vectoriel `\p` cumulés sur un événement (10 000, cadrage 4.3).
pub const MAX_DRAWING_POINTS: usize = 10_000;
/// Nombre maximal de fragments (spans) par événement.
pub const MAX_SPANS_PER_EVENT: usize = 64;
/// Rayon de flou maximal en pixels (32 px, cadrage 4.3).
pub const MAX_BLUR: f32 = 32.0;
/// Largeur de bordure maximale en pixels (32 px, cadrage 4.3).
pub const MAX_BORDER: f32 = 32.0;
/// Échelle maximale `\fscx`/`\fscy` en pour cent (cadrage 4.3 / 16.3).
pub const MAX_SCALE_PERCENT: f32 = 1_000.0;
/// Nombre maximal d'éléments simultanés dans une scène résolue.
pub const MAX_SCENE_ITEMS: usize = 64;
/// Nombre maximal de lignes par événement.
pub const MAX_EVENT_LINES: usize = MAX_CUE_LINES;
/// Durée maximale d'un événement (1 h).
pub const MAX_EVENT_DURATION_MS: u64 = MAX_CUE_DURATION_MS;

const DEFAULT_PLAY_RES_X: u32 = 384;
const DEFAULT_PLAY_RES_Y: u32 = 288;
const MAX_PLAY_RES: u32 = 16_384;
/// Borne absolue d'une coordonnée de scène ou de dessin avant et après mise à l'échelle (évite ±inf / NaN).
const MAX_COORD: f32 = (MAX_PLAY_RES as f32) * 8.0;
const MAX_FONT_NAME_BYTES: usize = 128;

/// Erreur typée du moteur de scène ASS. Aucun extrait du fichier dans les messages (C29).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SceneError {
    TooLarge,
    Empty,
    InvalidFormat,
    InvalidTimestamp,
    NegativeTimestamp,
    TimestampOutOfRange,
    InvalidTimingOrder,
    EventTooLong,
    TooManyEvents,
    TooManyStyles,
    LineTooLarge,
    BraceNestingTooDeep,
    TransformNestingTooDeep,
    TooManyDrawingPoints,
    TooManyTags,
}

impl fmt::Display for SceneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            SceneError::TooLarge => "le script ASS est trop volumineux",
            SceneError::Empty => "le script ASS est vide",
            SceneError::InvalidFormat => "le format du script ASS est invalide",
            SceneError::InvalidTimestamp => "un horodatage ASS est invalide",
            SceneError::NegativeTimestamp => "un horodatage ASS est négatif",
            SceneError::TimestampOutOfRange => "un horodatage ASS est hors bornes",
            SceneError::InvalidTimingOrder => "la fin d'un événement ASS doit être postérieure à son début",
            SceneError::EventTooLong => "un événement ASS dépasse la durée maximale",
            SceneError::TooManyEvents => "le script ASS contient trop d'événements",
            SceneError::TooManyStyles => "le script ASS contient trop de styles",
            SceneError::LineTooLarge => "une ligne du script ASS dépasse la borne de taille",
            SceneError::BraceNestingTooDeep => "les accolades ASS sont trop imbriquées",
            SceneError::TransformNestingTooDeep => "les transformations \\t ASS sont trop imbriquées",
            SceneError::TooManyDrawingPoints => "un dessin vectoriel ASS dépasse la limite de points",
            SceneError::TooManyTags => "un événement ASS contient trop de balises",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for SceneError {}

/// Mode de résolution des collisions (`Collisions:` dans `[Script Info]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CollisionsMode {
    #[default]
    Normal,
    Reverse,
}

/// Couleur RGBA résolue (`alpha`: `0` = transparent, `255` = opaque ; inversé par rapport à ASS).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const WHITE: Self = Self { r: 255, g: 255, b: 255, a: 255 };
    pub const BLACK: Self = Self { r: 0, g: 0, b: 0, a: 255 };

    fn from_ass_color(c: Color, alpha: u8) -> Self {
        Self { r: c.r, g: c.g, b: c.b, a: alpha }
    }

    fn lerp(self, other: Self, t: f32) -> Self {
        let mix = |a: u8, b: u8| -> u8 {
            let v = f32::from(a) + (f32::from(b) - f32::from(a)) * t;
            v.round().clamp(0.0, 255.0) as u8
        };
        Self { r: mix(self.r, other.r), g: mix(self.g, other.g), b: mix(self.b, other.b), a: mix(self.a, other.a) }
    }
}

/// Style de scène complet issu de `[V4+ Styles]` / `[V4 Styles]`.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneStyle {
    pub font_name: String,
    pub font_size: f32,
    pub primary_color: Rgba,
    pub secondary_color: Rgba,
    pub outline_color: Rgba,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub scale_x: f32,
    pub scale_y: f32,
    pub outline: f32,
    pub shadow: f32,
    pub blur: f32,
    pub alignment: Alignment,
    pub margin_l: f32,
    pub margin_r: f32,
    pub margin_v: f32,
}

impl Default for SceneStyle {
    fn default() -> Self {
        Self {
            font_name: "Arial".to_owned(),
            font_size: 20.0,
            primary_color: Rgba::WHITE,
            secondary_color: Rgba { r: 255, g: 0, b: 0, a: 255 },
            outline_color: Rgba::BLACK,
            bold: false,
            italic: false,
            underline: false,
            scale_x: 100.0,
            scale_y: 100.0,
            outline: 2.0,
            shadow: 0.0,
            blur: 0.0,
            alignment: Alignment::BottomCenter,
            margin_l: 10.0,
            margin_r: 10.0,
            margin_v: 10.0,
        }
    }
}

/// Avancement du karaoké pour un fragment de texte à l'instant `T`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KaraokeState {
    /// Début de la syllabe relatif au début de l'événement (ms).
    pub start_rel_ms: u64,
    /// Durée de la syllabe (ms).
    pub duration_ms: u64,
    /// Avancement dans `[0.0, 1.0]` à l'instant `T`.
    pub progress: f32,
}

/// Commande vectorielle d'un dessin `\p1`..`\p9` (coordonnées mises à l'échelle vidéo, aucun pixel).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DrawingCommand {
    MoveTo(f32, f32),
    LineTo(f32, f32),
    CubicTo(f32, f32, f32, f32, f32, f32),
}

/// Fragment de texte résolu dans une scène à l'instant `T` (`Debug` porte du texte issu du fichier : à ne pas journaliser).
#[derive(Debug, Clone, PartialEq)]
pub struct SceneSpan {
    pub text: String,
    pub style: SceneStyle,
    pub karaoke: Option<KaraokeState>,
    pub drawing: Vec<DrawingCommand>,
}

/// Ligne résolue d'un élément de scène.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SceneLine {
    pub spans: Vec<SceneSpan>,
}

impl SceneLine {
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for s in &self.spans {
            out.push_str(&s.text);
        }
        out
    }
}

/// Élément résolu dans la scène à l'instant `T` (prêt pour la rasterisation ST.18).
#[derive(Debug, Clone, PartialEq)]
pub struct SceneItem {
    pub layer: i32,
    pub event_index: usize,
    pub alignment: Alignment,
    /// Position résolue en coordonnées vidéo `(x, y)` (ancrée selon `alignment`).
    pub x: f32,
    pub y: f32,
    /// Vrai si placé par `\pos` ou `\move` (exempté d'empilement automatique).
    pub explicit_position: bool,
    /// Opacité globale dans `[0.0, 1.0]` (incluant `\fad` / `\fade`).
    pub opacity: f32,
    /// Boîte englobante estimée en coordonnées vidéo `(top, bottom)` pour les tests de collision.
    pub box_top: f32,
    pub box_bottom: f32,
    pub lines: Vec<SceneLine>,
}

impl SceneItem {
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for (i, line) in self.lines.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(&line.plain_text());
        }
        out
    }
}

/// Scène complète évaluée à l'instant `time_ms` pour une vidéo `video_width x video_height`
/// (`Debug` porte du texte issu du fichier : à ne pas journaliser).
#[derive(Debug, Clone, PartialEq)]
pub struct AssScene {
    pub time_ms: u64,
    pub video_width: u32,
    pub video_height: u32,
    /// Éléments triés par `(layer, event_index)` (ordre du peintre).
    pub items: Vec<SceneItem>,
}

// --- Représentation interne d'un script compilé ---

#[derive(Debug, Clone)]
enum FadeSpec {
    Simple { in_ms: u64, out_ms: u64 },
    Complex { a1: u8, a2: u8, a3: u8, t1: u64, t2: u64, t3: u64, t4: u64 },
}

#[derive(Debug, Clone, Copy)]
enum PositionSpec {
    Auto,
    Pos(f32, f32),
    Move { x1: f32, y1: f32, x2: f32, y2: f32, t1: Option<u64>, t2: Option<u64> },
}

#[derive(Debug, Clone, Default, PartialEq)]
struct TransformTarget {
    font_size: Option<f32>,
    scale_x: Option<f32>,
    scale_y: Option<f32>,
    blur: Option<f32>,
    outline: Option<f32>,
    primary_color: Option<Rgba>,
    alpha: Option<u8>,
}

#[derive(Debug, Clone, PartialEq)]
struct TransformSpec {
    t1_ms: Option<u64>,
    t2_ms: Option<u64>,
    accel: f32,
    target: TransformTarget,
}

#[derive(Debug, Clone)]
struct ParsedSpan {
    text: String,
    style: Rc<SceneStyle>,
    transforms: Rc<Vec<TransformSpec>>,
    karaoke: Option<(u64, u64)>, // (start_rel_ms, duration_ms)
    drawing: Vec<DrawingCommand>,
}

#[derive(Debug, Clone, Default)]
struct ParsedLine {
    spans: Vec<ParsedSpan>,
}

#[derive(Debug, Clone)]
struct ParsedEvent {
    index: usize,
    layer: i32,
    start_ms: u64,
    end_ms: u64,
    alignment: Alignment,
    margin_l: f32,
    margin_r: f32,
    margin_v: f32,
    position: PositionSpec,
    fade: Option<FadeSpec>,
    lines: Vec<ParsedLine>,
}

/// Script ASS compilé pour l'évaluation rapide de scènes à n'importe quel instant `T`.
#[derive(Debug, Clone)]
pub struct AssSceneScript {
    pub play_res_x: u32,
    pub play_res_y: u32,
    pub collisions: CollisionsMode,
    styles: HashMap<String, SceneStyle>,
    events: Vec<ParsedEvent>,
    ignored_transforms: usize,
}

impl AssSceneScript {
    pub fn event_count(&self) -> usize {
        self.events.len()
    }

    pub fn style_count(&self) -> usize {
        self.styles.len()
    }

    /// Nombre de transformations `\t` ignorées car au-delà de [`MAX_TRANSFORMS_PER_EVENT`] sur leur événement.
    pub fn ignored_transforms(&self) -> usize {
        self.ignored_transforms
    }

    /// Analyse un script ASS complet avec tous les plafonds T2 (cadrage 4.3, critère 16.3).
    pub fn parse(bytes: &[u8]) -> Result<Self, SceneError> {
        if bytes.is_empty() {
            return Err(SceneError::Empty);
        }
        let decoded = decode_text(bytes, MAX_SCRIPT_BYTES).map_err(|_| SceneError::TooLarge)?;
        let normalized = normalize_newlines(&decoded);
        if normalized.chars().all(char::is_whitespace) {
            return Err(SceneError::Empty);
        }

        let mut play_res_x = DEFAULT_PLAY_RES_X;
        let mut play_res_y = DEFAULT_PLAY_RES_Y;
        let mut collisions = CollisionsMode::Normal;
        let mut styles: HashMap<String, SceneStyle> = HashMap::new();
        let mut events: Vec<ParsedEvent> = Vec::new();
        let mut processed_events = 0usize;
        let mut tag_count = 0usize;
        let mut ignored_transforms = 0usize;

        let mut section = Section::None;
        let mut saw_known_section = false;
        let mut style_cols: Option<StyleCols> = None;
        let mut event_cols = EventCols::default_v4_plus();

        for (line_idx, raw_line) in normalized.split('\n').enumerate() {
            if line_idx >= MAX_TOTAL_LINES {
                return Err(SceneError::TooManyEvents);
            }
            if raw_line.len() > MAX_RAW_LINE_BYTES {
                return Err(SceneError::LineTooLarge);
            }
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with(';') {
                continue;
            }
            if let Some(next_sec) = parse_section_header(line) {
                section = next_sec;
                if matches!(section, Section::ScriptInfo | Section::V4PlusStyles | Section::V4Styles | Section::Events)
                {
                    saw_known_section = true;
                }
                if matches!(section, Section::V4PlusStyles | Section::V4Styles) {
                    style_cols = None;
                }
                continue;
            }
            match section {
                Section::ScriptInfo => {
                    if let Some(val) = strip_prefix_ignore_ascii_case(line, "PlayResX:") {
                        if let Ok(n) = val.trim().parse::<u32>()
                            && n > 0
                        {
                            play_res_x = n.min(MAX_PLAY_RES);
                        }
                    } else if let Some(val) = strip_prefix_ignore_ascii_case(line, "PlayResY:") {
                        if let Ok(n) = val.trim().parse::<u32>()
                            && n > 0
                        {
                            play_res_y = n.min(MAX_PLAY_RES);
                        }
                    } else if let Some(val) = strip_prefix_ignore_ascii_case(line, "Collisions:")
                        && val.trim().eq_ignore_ascii_case("Reverse")
                    {
                        collisions = CollisionsMode::Reverse;
                    }
                }
                Section::V4PlusStyles | Section::V4Styles => {
                    if let Some(rest) = strip_prefix_ignore_ascii_case(line, "Format:") {
                        style_cols = Some(parse_style_cols(rest));
                    } else if let Some(rest) = strip_prefix_ignore_ascii_case(line, "Style:") {
                        let Some(cols) = style_cols.as_ref() else { continue };
                        if styles.len() >= MAX_STYLES {
                            return Err(SceneError::TooManyStyles);
                        }
                        if let Some((name, st)) = parse_style(rest, cols, section == Section::V4Styles) {
                            styles.insert(name, st);
                        }
                    }
                }
                Section::Events => {
                    if let Some(rest) = strip_prefix_ignore_ascii_case(line, "Format:") {
                        event_cols = parse_event_cols(rest);
                    } else if let Some(rest) = strip_prefix_ignore_ascii_case(line, "Dialogue:") {
                        processed_events += 1;
                        if processed_events > MAX_EVENTS {
                            return Err(SceneError::TooManyEvents);
                        }
                        let rest = rest.strip_prefix(' ').unwrap_or(rest);
                        // Un événement fautif (horodatage, durée nulle/trop longue, texte ou spans hors bornes) est
                        // ignoré sans faire échouer le script ; les plafonds globaux restent fatals.
                        match parse_event(
                            rest,
                            &event_cols,
                            &styles,
                            events.len(),
                            &mut tag_count,
                            &mut ignored_transforms,
                        ) {
                            Ok(Some(ev)) => events.push(ev),
                            Ok(None) => {}
                            Err(
                                err @ (SceneError::BraceNestingTooDeep
                                | SceneError::TransformNestingTooDeep
                                | SceneError::TooManyDrawingPoints
                                | SceneError::TooManyTags),
                            ) => return Err(err),
                            Err(_) => {}
                        }
                    }
                }
                Section::None | Section::Ignored => {}
            }
        }

        if !saw_known_section {
            return Err(SceneError::InvalidFormat);
        }

        Ok(Self { play_res_x, play_res_y, collisions, styles, events, ignored_transforms })
    }

    /// Construit la scène résolue à l'instant `time_ms` pour une vidéo `video_width x video_height`
    /// (critères 16.1, 16.2).
    pub fn scene_at(&self, time_ms: u64, video_width: u32, video_height: u32) -> AssScene {
        let vw = video_width.max(1) as f32;
        let vh = video_height.max(1) as f32;
        let sx = vw / (self.play_res_x.max(1) as f32);
        let sy = vh / (self.play_res_y.max(1) as f32);

        let mut active: Vec<&ParsedEvent> =
            self.events.iter().filter(|e| e.start_ms <= time_ms && time_ms < e.end_ms).collect();

        // Ordre des couches (Layer croissant, puis ordre d'apparition) AVANT troncature à MAX_SCENE_ITEMS.
        active.sort_by_key(|e| (e.layer, e.index));
        active.truncate(MAX_SCENE_ITEMS);

        let mut items: Vec<SceneItem> = Vec::with_capacity(active.len());
        for ev in active {
            let duration_ms = ev.end_ms.saturating_sub(ev.start_ms).max(1);
            let rel_ms = time_ms.saturating_sub(ev.start_ms);
            let opacity = eval_fade(&ev.fade, rel_ms, duration_ms);

            let (x, y, explicit_position) = match ev.position {
                PositionSpec::Pos(px, py) => (scale_coord(px, sx), scale_coord(py, sy), true),
                PositionSpec::Move { x1, y1, x2, y2, t1, t2 } => {
                    let start_t = t1.unwrap_or(0);
                    let end_t = t2.unwrap_or(duration_ms).max(start_t);
                    let p = if end_t == start_t {
                        if rel_ms >= end_t { 1.0 } else { 0.0 }
                    } else {
                        ((rel_ms.saturating_sub(start_t)) as f32 / (end_t - start_t) as f32).clamp(0.0, 1.0)
                    };
                    (scale_coord(x1 + (x2 - x1) * p, sx), scale_coord(y1 + (y2 - y1) * p, sy), true)
                }
                PositionSpec::Auto => {
                    let (ax, ay) = auto_anchor(
                        ev.alignment,
                        scale_coord(ev.margin_l, sx),
                        scale_coord(ev.margin_r, sx),
                        scale_coord(ev.margin_v, sy),
                        vw,
                        vh,
                    );
                    (ax, ay, false)
                }
            };

            let mut max_font_px: f32 = 16.0 * sy;
            let mut resolved_lines = Vec::with_capacity(ev.lines.len());
            for line in &ev.lines {
                let mut resolved_spans = Vec::with_capacity(line.spans.len());
                for sp in &line.spans {
                    let mut st = (*sp.style).clone();
                    for tr in sp.transforms.iter() {
                        apply_transform(&mut st, tr, rel_ms, duration_ms);
                    }
                    // Mise à l'échelle PlayRes -> vidéo et plafonds de sécurité.
                    st.font_size = (st.font_size * sy).clamp(1.0, vh);
                    st.outline = (st.outline * sy).clamp(0.0, MAX_BORDER);
                    st.blur = (st.blur * sy).clamp(0.0, MAX_BLUR);
                    st.scale_x = st.scale_x.clamp(0.0, MAX_SCALE_PERCENT);
                    st.scale_y = st.scale_y.clamp(0.0, MAX_SCALE_PERCENT);
                    if st.font_size > max_font_px {
                        max_font_px = st.font_size;
                    }
                    let karaoke = sp.karaoke.map(|(k_start, k_dur)| {
                        let progress = if k_dur == 0 {
                            if rel_ms >= k_start { 1.0 } else { 0.0 }
                        } else if rel_ms <= k_start {
                            0.0
                        } else {
                            ((rel_ms - k_start) as f32 / k_dur as f32).clamp(0.0, 1.0)
                        };
                        KaraokeState { start_rel_ms: k_start, duration_ms: k_dur, progress }
                    });
                    let drawing = sp
                        .drawing
                        .iter()
                        .map(|cmd| match *cmd {
                            DrawingCommand::MoveTo(dx, dy) => {
                                DrawingCommand::MoveTo(scale_coord(dx, sx), scale_coord(dy, sy))
                            }
                            DrawingCommand::LineTo(dx, dy) => {
                                DrawingCommand::LineTo(scale_coord(dx, sx), scale_coord(dy, sy))
                            }
                            DrawingCommand::CubicTo(x1, y1, x2, y2, x3, y3) => DrawingCommand::CubicTo(
                                scale_coord(x1, sx),
                                scale_coord(y1, sy),
                                scale_coord(x2, sx),
                                scale_coord(y2, sy),
                                scale_coord(x3, sx),
                                scale_coord(y3, sy),
                            ),
                        })
                        .collect();
                    resolved_spans.push(SceneSpan { text: sp.text.clone(), style: st, karaoke, drawing });
                }
                resolved_lines.push(SceneLine { spans: resolved_spans });
            }

            let est_height = (resolved_lines.len().max(1) as f32) * max_font_px * 1.2;
            let (box_top, box_bottom) = vertical_bounds(y, est_height, ev.alignment);

            items.push(SceneItem {
                layer: ev.layer,
                event_index: ev.index,
                alignment: ev.alignment,
                x,
                y,
                explicit_position,
                opacity,
                box_top,
                box_bottom,
                lines: resolved_lines,
            });
        }

        resolve_collisions(&mut items, self.collisions, vh);

        AssScene { time_ms, video_width, video_height, items }
    }
}

fn vertical_bounds(y: f32, height: f32, alignment: Alignment) -> (f32, f32) {
    match alignment as u8 {
        7..=9 => (y, y + height),
        4..=6 => (y - height * 0.5, y + height * 0.5),
        _ => (y - height, y),
    }
}

fn auto_anchor(alignment: Alignment, ml: f32, mr: f32, mv: f32, vw: f32, vh: f32) -> (f32, f32) {
    let x = match alignment as u8 {
        1 | 4 | 7 => ml,
        3 | 6 | 9 => (vw - mr).max(0.0),
        _ => (ml + (vw - mr)) * 0.5,
    };
    let y = match alignment as u8 {
        7..=9 => mv,
        4..=6 => vh * 0.5,
        _ => (vh - mv).max(0.0),
    };
    (x, y)
}

/// Empilement automatique des événements sans `\pos`/`\move` qui se recouvrent (critère 16.2).
fn resolve_collisions(items: &mut [SceneItem], mode: CollisionsMode, vh: f32) {
    let mut placed: Vec<(i32, f32, f32)> = Vec::new(); // (layer, top, bottom)
    let order: Vec<usize> = match mode {
        CollisionsMode::Normal => (0..items.len()).collect(),
        CollisionsMode::Reverse => (0..items.len()).rev().collect(),
    };

    for idx in order {
        let item = &mut items[idx];
        if item.explicit_position {
            continue;
        }
        let height = (item.box_bottom - item.box_top).max(1.0);
        let push_down = item.alignment.is_top() || (4..=6).contains(&(item.alignment as u8));
        // Décale jusqu'à ne plus recouvrir aucun élément déjà placé sur la même couche (borné à 64 essais).
        for _ in 0..MAX_SCENE_ITEMS {
            let mut collided = false;
            for &(other_layer, o_top, o_bot) in &placed {
                if other_layer != item.layer {
                    continue;
                }
                if item.box_top < o_bot && item.box_bottom > o_top {
                    if push_down {
                        let shift = o_bot - item.box_top;
                        item.y = (item.y + shift).min(vh);
                        item.box_top += shift;
                        item.box_bottom += shift;
                    } else {
                        let shift = item.box_bottom - o_top;
                        item.y = (item.y - shift).max(height);
                        item.box_top -= shift;
                        item.box_bottom -= shift;
                    }
                    collided = true;
                    break;
                }
            }
            if !collided {
                break;
            }
        }
        placed.push((item.layer, item.box_top, item.box_bottom));
    }
}

fn eval_fade(fade: &Option<FadeSpec>, rel_ms: u64, duration_ms: u64) -> f32 {
    match fade {
        None => 1.0,
        Some(FadeSpec::Simple { in_ms, out_ms }) => {
            let mut op = 1.0f32;
            if *in_ms > 0 && rel_ms < *in_ms {
                op = op.min(rel_ms as f32 / *in_ms as f32);
            }
            let rem = duration_ms.saturating_sub(rel_ms);
            if *out_ms > 0 && rem < *out_ms {
                op = op.min(rem as f32 / *out_ms as f32);
            }
            op.clamp(0.0, 1.0)
        }
        Some(FadeSpec::Complex { a1, a2, a3, t1, t2, t3, t4 }) => {
            // En ASS alpha=0 est opaque, alpha=255 est transparent -> opacité = 1 - alpha/255.
            let alpha = if rel_ms <= *t1 {
                f32::from(*a1)
            } else if rel_ms < *t2 && *t2 > *t1 {
                let p = (rel_ms - *t1) as f32 / (*t2 - *t1) as f32;
                f32::from(*a1) + (f32::from(*a2) - f32::from(*a1)) * p
            } else if rel_ms <= *t3 {
                f32::from(*a2)
            } else if rel_ms < *t4 && *t4 > *t3 {
                let p = (rel_ms - *t3) as f32 / (*t4 - *t3) as f32;
                f32::from(*a2) + (f32::from(*a3) - f32::from(*a2)) * p
            } else {
                f32::from(*a3)
            };
            (1.0 - alpha / 255.0).clamp(0.0, 1.0)
        }
    }
}

fn apply_transform(st: &mut SceneStyle, tr: &TransformSpec, rel_ms: u64, duration_ms: u64) {
    let t1 = tr.t1_ms.unwrap_or(0);
    let t2 = tr.t2_ms.unwrap_or(duration_ms).max(t1);
    let raw_p = if t2 == t1 {
        if rel_ms >= t2 { 1.0 } else { 0.0 }
    } else if rel_ms <= t1 {
        0.0
    } else if rel_ms >= t2 {
        1.0
    } else {
        (rel_ms - t1) as f32 / (t2 - t1) as f32
    };
    let p = if (tr.accel - 1.0).abs() < f32::EPSILON { raw_p } else { raw_p.powf(tr.accel.clamp(0.01, 100.0)) };
    if p <= 0.0 {
        return;
    }
    if let Some(fs) = tr.target.font_size {
        st.font_size += (fs - st.font_size) * p;
    }
    if let Some(sx) = tr.target.scale_x {
        st.scale_x += (sx - st.scale_x) * p;
    }
    if let Some(sy) = tr.target.scale_y {
        st.scale_y += (sy - st.scale_y) * p;
    }
    if let Some(b) = tr.target.blur {
        st.blur += (b - st.blur) * p;
    }
    if let Some(o) = tr.target.outline {
        st.outline += (o - st.outline) * p;
    }
    if let Some(c) = tr.target.primary_color {
        st.primary_color = st.primary_color.lerp(c, p);
    }
    if let Some(a) = tr.target.alpha {
        let target_a = 255u8.saturating_sub(a);
        let cur_a = f32::from(st.primary_color.a);
        st.primary_color.a = (cur_a + (f32::from(target_a) - cur_a) * p).round().clamp(0.0, 255.0) as u8;
    }
}

// --- Analyse syntaxique des styles, événements et balises (réutilise ass.rs et text.rs) ---

fn clamp_coord(v: f32) -> f32 {
    if v.is_finite() { v.clamp(-MAX_COORD, MAX_COORD) } else { 0.0 }
}

fn scale_coord(v: f32, factor: f32) -> f32 {
    let scaled = clamp_coord(v) * factor;
    if scaled.is_finite() { scaled.clamp(-MAX_COORD, MAX_COORD) } else { 0.0 }
}

fn sanitize_font_name(raw: &str) -> String {
    let cleaned = sanitize_segment(raw.trim());
    let end = cleaned.floor_char_boundary(MAX_FONT_NAME_BYTES.min(cleaned.len()));
    cleaned[..end].to_owned()
}

#[derive(Default)]
struct StyleCols {
    count: usize,
    name: Option<usize>,
    font_name: Option<usize>,
    font_size: Option<usize>,
    primary: Option<usize>,
    secondary: Option<usize>,
    outline_color: Option<usize>,
    bold: Option<usize>,
    italic: Option<usize>,
    underline: Option<usize>,
    scale_x: Option<usize>,
    scale_y: Option<usize>,
    outline: Option<usize>,
    shadow: Option<usize>,
    alignment: Option<usize>,
    margin_l: Option<usize>,
    margin_r: Option<usize>,
    margin_v: Option<usize>,
}

fn parse_style_cols(rest: &str) -> StyleCols {
    let mut c = StyleCols::default();
    for (i, raw) in rest.split(',').enumerate() {
        c.count = i + 1;
        let k = raw.trim();
        if k.eq_ignore_ascii_case("Name") {
            c.name = Some(i);
        } else if k.eq_ignore_ascii_case("Fontname") {
            c.font_name = Some(i);
        } else if k.eq_ignore_ascii_case("Fontsize") {
            c.font_size = Some(i);
        } else if k.eq_ignore_ascii_case("PrimaryColour") {
            c.primary = Some(i);
        } else if k.eq_ignore_ascii_case("SecondaryColour") {
            c.secondary = Some(i);
        } else if k.eq_ignore_ascii_case("OutlineColour") {
            c.outline_color = Some(i);
        } else if k.eq_ignore_ascii_case("Bold") {
            c.bold = Some(i);
        } else if k.eq_ignore_ascii_case("Italic") {
            c.italic = Some(i);
        } else if k.eq_ignore_ascii_case("Underline") {
            c.underline = Some(i);
        } else if k.eq_ignore_ascii_case("ScaleX") {
            c.scale_x = Some(i);
        } else if k.eq_ignore_ascii_case("ScaleY") {
            c.scale_y = Some(i);
        } else if k.eq_ignore_ascii_case("Outline") {
            c.outline = Some(i);
        } else if k.eq_ignore_ascii_case("Shadow") {
            c.shadow = Some(i);
        } else if k.eq_ignore_ascii_case("Alignment") {
            c.alignment = Some(i);
        } else if k.eq_ignore_ascii_case("MarginL") {
            c.margin_l = Some(i);
        } else if k.eq_ignore_ascii_case("MarginR") {
            c.margin_r = Some(i);
        } else if k.eq_ignore_ascii_case("MarginV") {
            c.margin_v = Some(i);
        }
    }
    c
}

fn parse_style(rest: &str, cols: &StyleCols, legacy_v4: bool) -> Option<(String, SceneStyle)> {
    if cols.count == 0 {
        return None;
    }
    let f: Vec<&str> = rest.splitn(cols.count, ',').collect();
    let name = f.get(cols.name?)?.trim();
    if name.is_empty() {
        return None;
    }
    let mut st = SceneStyle::default();
    if let Some(v) = cols.font_name.and_then(|i| f.get(i)) {
        let s = sanitize_font_name(v);
        if !s.is_empty() {
            st.font_name = s;
        }
    }
    if let Some(v) = cols.font_size.and_then(|i| f.get(i)).and_then(|s| s.trim().parse::<f32>().ok())
        && v.is_finite()
        && v > 0.0
    {
        st.font_size = v.min(1_000.0);
    }
    if let Some(c) = cols.primary.and_then(|i| f.get(i)).and_then(|s| parse_rgba(s)) {
        st.primary_color = c;
    }
    if let Some(c) = cols.secondary.and_then(|i| f.get(i)).and_then(|s| parse_rgba(s)) {
        st.secondary_color = c;
    }
    if let Some(c) = cols.outline_color.and_then(|i| f.get(i)).and_then(|s| parse_rgba(s)) {
        st.outline_color = c;
    }
    st.bold = cols.bold.and_then(|i| f.get(i)).is_some_and(|v| matches!(v.trim(), "-1" | "1"));
    st.italic = cols.italic.and_then(|i| f.get(i)).is_some_and(|v| matches!(v.trim(), "-1" | "1"));
    st.underline = cols.underline.and_then(|i| f.get(i)).is_some_and(|v| matches!(v.trim(), "-1" | "1"));
    if let Some(v) = cols.scale_x.and_then(|i| f.get(i)).and_then(|s| s.trim().parse::<f32>().ok())
        && v.is_finite()
    {
        st.scale_x = v.clamp(0.0, MAX_SCALE_PERCENT);
    }
    if let Some(v) = cols.scale_y.and_then(|i| f.get(i)).and_then(|s| s.trim().parse::<f32>().ok())
        && v.is_finite()
    {
        st.scale_y = v.clamp(0.0, MAX_SCALE_PERCENT);
    }
    if let Some(v) = cols.outline.and_then(|i| f.get(i)).and_then(|s| s.trim().parse::<f32>().ok())
        && v.is_finite()
    {
        st.outline = v.clamp(0.0, MAX_BORDER);
    }
    if let Some(v) = cols.shadow.and_then(|i| f.get(i)).and_then(|s| s.trim().parse::<f32>().ok())
        && v.is_finite()
    {
        st.shadow = v.clamp(0.0, MAX_BORDER);
    }
    if let Some(n) = cols.alignment.and_then(|i| f.get(i)).and_then(|s| s.trim().parse::<u8>().ok())
        && let Some(a) = if legacy_v4 { map_legacy_ssa_alignment(n) } else { Alignment::from_ass_an(n) }
    {
        st.alignment = a;
    }
    if let Some(v) = cols.margin_l.and_then(|i| f.get(i)).and_then(|s| s.trim().parse::<f32>().ok())
        && v.is_finite()
    {
        st.margin_l = v.clamp(0.0, MAX_PLAY_RES as f32);
    }
    if let Some(v) = cols.margin_r.and_then(|i| f.get(i)).and_then(|s| s.trim().parse::<f32>().ok())
        && v.is_finite()
    {
        st.margin_r = v.clamp(0.0, MAX_PLAY_RES as f32);
    }
    if let Some(v) = cols.margin_v.and_then(|i| f.get(i)).and_then(|s| s.trim().parse::<f32>().ok())
        && v.is_finite()
    {
        st.margin_v = v.clamp(0.0, MAX_PLAY_RES as f32);
    }
    Some((name.to_owned(), st))
}

struct EventCols {
    count: usize,
    layer: Option<usize>,
    start: Option<usize>,
    end: Option<usize>,
    style: Option<usize>,
    margin_l: Option<usize>,
    margin_r: Option<usize>,
    margin_v: Option<usize>,
    text: Option<usize>,
}

impl EventCols {
    fn default_v4_plus() -> Self {
        Self {
            count: 10,
            layer: Some(0),
            start: Some(1),
            end: Some(2),
            style: Some(3),
            margin_l: Some(5),
            margin_r: Some(6),
            margin_v: Some(7),
            text: Some(9),
        }
    }
}

fn parse_event_cols(rest: &str) -> EventCols {
    let mut c = EventCols {
        count: 0,
        layer: None,
        start: None,
        end: None,
        style: None,
        margin_l: None,
        margin_r: None,
        margin_v: None,
        text: None,
    };
    for (i, raw) in rest.split(',').enumerate() {
        c.count = i + 1;
        let k = raw.trim();
        if k.eq_ignore_ascii_case("Layer") {
            c.layer = Some(i);
        } else if k.eq_ignore_ascii_case("Start") {
            c.start = Some(i);
        } else if k.eq_ignore_ascii_case("End") {
            c.end = Some(i);
        } else if k.eq_ignore_ascii_case("Style") {
            c.style = Some(i);
        } else if k.eq_ignore_ascii_case("MarginL") {
            c.margin_l = Some(i);
        } else if k.eq_ignore_ascii_case("MarginR") {
            c.margin_r = Some(i);
        } else if k.eq_ignore_ascii_case("MarginV") {
            c.margin_v = Some(i);
        } else if k.eq_ignore_ascii_case("Text") {
            c.text = Some(i);
        }
    }
    c
}

fn map_timestamp_err(err: AssError) -> SceneError {
    match err {
        AssError::NegativeTimestamp => SceneError::NegativeTimestamp,
        AssError::TimestampOutOfRange => SceneError::TimestampOutOfRange,
        _ => SceneError::InvalidTimestamp,
    }
}

fn parse_event(
    rest: &str,
    cols: &EventCols,
    styles: &HashMap<String, SceneStyle>,
    index: usize,
    tag_count: &mut usize,
    ignored_transforms: &mut usize,
) -> Result<Option<ParsedEvent>, SceneError> {
    if cols.count == 0 {
        return Ok(None);
    }
    let f: Vec<&str> = rest.splitn(cols.count, ',').collect();
    let (Some(si), Some(ei), Some(ti)) = (cols.start, cols.end, cols.text) else { return Ok(None) };
    let (Some(&s_str), Some(&e_str), Some(&text)) = (f.get(si), f.get(ei), f.get(ti)) else { return Ok(None) };

    let start_ms = parse_ass_timestamp(s_str.trim()).map_err(map_timestamp_err)?;
    let end_ms = parse_ass_timestamp(e_str.trim()).map_err(map_timestamp_err)?;
    if end_ms <= start_ms {
        return Err(SceneError::InvalidTimingOrder);
    }
    if end_ms - start_ms > MAX_EVENT_DURATION_MS {
        return Err(SceneError::EventTooLong);
    }
    let layer = cols.layer.and_then(|i| f.get(i)).and_then(|v| v.trim().parse::<i32>().ok()).unwrap_or(0);
    let style_name = cols.style.and_then(|i| f.get(i)).map_or("Default", |v| v.trim().trim_start_matches('*'));
    let base_style = styles.get(style_name).or_else(|| styles.get("Default")).cloned().unwrap_or_default();

    let override_margin = |opt_idx: Option<usize>, fallback: f32| -> f32 {
        match opt_idx.and_then(|i| f.get(i)).and_then(|v| v.trim().parse::<f32>().ok()) {
            Some(v) if v.is_finite() && v > 0.0 => v.min(MAX_PLAY_RES as f32),
            _ => fallback,
        }
    };
    let margin_l = override_margin(cols.margin_l, base_style.margin_l);
    let margin_r = override_margin(cols.margin_r, base_style.margin_r);
    let margin_v = override_margin(cols.margin_v, base_style.margin_v);

    parse_event_body(
        index,
        layer,
        start_ms,
        end_ms,
        margin_l,
        margin_r,
        margin_v,
        base_style,
        styles,
        text,
        tag_count,
        ignored_transforms,
    )
}

#[allow(clippy::too_many_arguments)]
fn parse_event_body(
    index: usize,
    layer: i32,
    start_ms: u64,
    end_ms: u64,
    margin_l: f32,
    margin_r: f32,
    margin_v: f32,
    base_style: SceneStyle,
    styles: &HashMap<String, SceneStyle>,
    text: &str,
    tag_count: &mut usize,
    ignored_transforms: &mut usize,
) -> Result<Option<ParsedEvent>, SceneError> {
    let mut state = base_style.clone();
    let mut shared_style = Rc::new(state.clone());
    let mut alignment = base_style.alignment;
    let mut align_set = false;
    let mut position = PositionSpec::Auto;
    let mut fade: Option<FadeSpec> = None;
    let mut transforms: Vec<TransformSpec> = Vec::new();
    let mut shared_transforms = Rc::new(Vec::new());
    let mut drawing_scale: u8 = 0;
    let mut drawing_points: usize = 0;
    let mut karaoke_cursor_ms: u64 = 0;
    let mut pending_karaoke: Option<(u64, u64)> = None;
    let mut total_text_bytes: usize = 0;
    let mut span_count: usize = 0;

    let mut lines: Vec<ParsedLine> = vec![ParsedLine::default()];
    let mut brace_depth: usize = 0;
    let bytes = text.as_bytes();
    let mut idx = 0usize;

    while idx < text.len() {
        if bytes[idx] == b'{' {
            brace_depth += 1;
            if brace_depth > MAX_BRACE_DEPTH {
                return Err(SceneError::BraceNestingTooDeep);
            }
            let start = idx + 1;
            idx += 1;
            // Ferme au premier `}` (comportement libass / ST.3), en bornant les `{` imbriquées sans fermeture.
            let mut closed = false;
            while idx < text.len() {
                match bytes[idx] {
                    b'{' => {
                        brace_depth += 1;
                        if brace_depth > MAX_BRACE_DEPTH {
                            return Err(SceneError::BraceNestingTooDeep);
                        }
                    }
                    b'}' => {
                        brace_depth = 0;
                        closed = true;
                        idx += 1;
                        break;
                    }
                    _ => {}
                }
                idx += 1;
            }
            let end = if closed { idx - 1 } else { idx };
            let block = &text[start..end];
            let prev_transforms_len = transforms.len();
            parse_override_block(
                block,
                0,
                &base_style,
                styles,
                &mut state,
                &mut alignment,
                &mut align_set,
                &mut position,
                &mut fade,
                &mut transforms,
                &mut drawing_scale,
                &mut karaoke_cursor_ms,
                &mut pending_karaoke,
                tag_count,
                ignored_transforms,
            )?;
            if *shared_style != state {
                shared_style = Rc::new(state.clone());
            }
            if transforms.len() != prev_transforms_len {
                shared_transforms = Rc::new(transforms.clone());
            }
            continue;
        }
        if bytes[idx] == b'}' {
            idx += 1;
            continue;
        }
        let next = text[idx..].find(['{', '}']).map_or(text.len(), |r| idx + r);
        let segment = &text[idx..next];
        idx = next;

        if drawing_scale > 0 {
            let cmds = parse_drawing_commands(segment, drawing_scale, &mut drawing_points)?;
            if !cmds.is_empty()
                && let Some(line) = lines.last_mut()
            {
                if span_count >= MAX_SPANS_PER_EVENT {
                    return Err(SceneError::LineTooLarge);
                }
                span_count += 1;
                line.spans.push(ParsedSpan {
                    text: String::new(),
                    style: Rc::clone(&shared_style),
                    transforms: Rc::clone(&shared_transforms),
                    karaoke: None,
                    drawing: cmds,
                });
            }
            continue;
        }

        let mut s_idx = 0usize;
        let sb = segment.as_bytes();
        let mut buf = String::new();
        while s_idx < segment.len() {
            if sb[s_idx] == b'\\' && s_idx + 1 < segment.len() {
                match sb[s_idx + 1] {
                    b'N' => {
                        push_parsed_span(
                            &mut lines,
                            &mut total_text_bytes,
                            &mut span_count,
                            &buf,
                            &shared_style,
                            &shared_transforms,
                            pending_karaoke.take(),
                        )?;
                        buf.clear();
                        if lines.len() >= MAX_EVENT_LINES {
                            return Err(SceneError::LineTooLarge);
                        }
                        lines.push(ParsedLine::default());
                        s_idx += 2;
                        continue;
                    }
                    b'n' | b'h' => {
                        buf.push(' ');
                        s_idx += 2;
                        continue;
                    }
                    _ => {}
                }
            }
            let ch = segment[s_idx..].chars().next().unwrap_or('\0');
            buf.push(ch);
            s_idx += ch.len_utf8();
        }
        push_parsed_span(
            &mut lines,
            &mut total_text_bytes,
            &mut span_count,
            &buf,
            &shared_style,
            &shared_transforms,
            pending_karaoke.take(),
        )?;
    }

    lines.retain(|l| !l.spans.is_empty());
    if lines.is_empty() {
        return Ok(None);
    }

    Ok(Some(ParsedEvent {
        index,
        layer,
        start_ms,
        end_ms,
        alignment,
        margin_l,
        margin_r,
        margin_v,
        position,
        fade,
        lines,
    }))
}

fn push_parsed_span(
    lines: &mut [ParsedLine],
    total_text_bytes: &mut usize,
    span_count: &mut usize,
    raw_text: &str,
    style: &Rc<SceneStyle>,
    transforms: &Rc<Vec<TransformSpec>>,
    karaoke: Option<(u64, u64)>,
) -> Result<(), SceneError> {
    let cleaned = sanitize_segment(raw_text);
    if cleaned.is_empty() {
        return Ok(());
    }
    if total_text_bytes.saturating_add(cleaned.len()) > MAX_CUE_TEXT_BYTES {
        return Err(SceneError::LineTooLarge);
    }
    *total_text_bytes += cleaned.len();
    if let Some(line) = lines.last_mut() {
        // Fusionne les fragments adjacents de même style/transformations (sans karaoké ni dessin) :
        // évite l'explosion de spans sur `a{}a{}a{}...`.
        if karaoke.is_none()
            && let Some(last) = line.spans.last_mut()
            && last.drawing.is_empty()
            && last.karaoke.is_none()
            && Rc::ptr_eq(&last.style, style)
            && Rc::ptr_eq(&last.transforms, transforms)
        {
            last.text.push_str(&cleaned);
            return Ok(());
        }
        if *span_count >= MAX_SPANS_PER_EVENT {
            return Err(SceneError::LineTooLarge);
        }
        *span_count += 1;
        line.spans.push(ParsedSpan {
            text: cleaned,
            style: Rc::clone(style),
            transforms: Rc::clone(transforms),
            karaoke,
            drawing: Vec::new(),
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn parse_override_block(
    block: &str,
    transform_depth: usize,
    base_style: &SceneStyle,
    styles: &HashMap<String, SceneStyle>,
    state: &mut SceneStyle,
    alignment: &mut Alignment,
    align_set: &mut bool,
    position: &mut PositionSpec,
    fade: &mut Option<FadeSpec>,
    transforms: &mut Vec<TransformSpec>,
    drawing_scale: &mut u8,
    karaoke_cursor_ms: &mut u64,
    pending_karaoke: &mut Option<(u64, u64)>,
    tag_count: &mut usize,
    ignored_transforms: &mut usize,
) -> Result<(), SceneError> {
    let bytes = block.as_bytes();
    let mut i = 0usize;
    while i < block.len() {
        let Some(rel) = block[i..].find('\\') else { break };
        i += rel + 1;
        *tag_count = tag_count.saturating_add(1);
        if *tag_count > MAX_TAGS_PER_FILE {
            return Err(SceneError::TooManyTags);
        }
        let start = i;
        let mut paren_depth = 0usize;
        while i < block.len() {
            match bytes[i] {
                b'(' => paren_depth += 1,
                b')' => paren_depth = paren_depth.saturating_sub(1),
                b'\\' | b'{' if paren_depth == 0 => break,
                _ => {}
            }
            i += 1;
        }
        let tag = block[start..i].trim();
        if tag.is_empty() {
            continue;
        }
        // Transformation \t(...) : vérifie la profondeur d'imbrication (critère 16.3).
        // Au-delà de MAX_TRANSFORMS_PER_EVENT, les \t supplémentaires sont ignorées et comptées.
        if let Some(inner) = strip_paren_tag(tag, "t") {
            let next_depth = transform_depth + 1;
            if next_depth > MAX_TRANSFORM_DEPTH {
                return Err(SceneError::TransformNestingTooDeep);
            }
            let spec = parse_transform_spec(inner, next_depth, tag_count)?;
            if transforms.len() < MAX_TRANSFORMS_PER_EVENT {
                transforms.push(spec);
            } else {
                *ignored_transforms = ignored_transforms.saturating_add(1);
            }
            continue;
        }
        if let Some(inner) = strip_paren_tag(tag, "pos") {
            let nums = parse_f32_list(inner);
            if nums.len() >= 2 && matches!(*position, PositionSpec::Auto) {
                *position = PositionSpec::Pos(clamp_coord(nums[0]), clamp_coord(nums[1]));
            }
            continue;
        }
        if let Some(inner) = strip_paren_tag(tag, "move") {
            let nums = parse_f32_list(inner);
            if nums.len() >= 4 && matches!(*position, PositionSpec::Auto) {
                let t1 = nums.get(4).map(|&v| v.clamp(0.0, MAX_EVENT_DURATION_MS as f32) as u64);
                let t2 = nums.get(5).map(|&v| v.clamp(0.0, MAX_EVENT_DURATION_MS as f32) as u64);
                *position = PositionSpec::Move {
                    x1: clamp_coord(nums[0]),
                    y1: clamp_coord(nums[1]),
                    x2: clamp_coord(nums[2]),
                    y2: clamp_coord(nums[3]),
                    t1,
                    t2,
                };
            }
            continue;
        }
        if let Some(inner) = strip_paren_tag(tag, "fad") {
            let nums = parse_f32_list(inner);
            if nums.len() >= 2 && fade.is_none() {
                *fade = Some(FadeSpec::Simple { in_ms: nums[0].max(0.0) as u64, out_ms: nums[1].max(0.0) as u64 });
            }
            continue;
        }
        if let Some(inner) = strip_paren_tag(tag, "fade") {
            let nums = parse_f32_list(inner);
            if nums.len() >= 7 && fade.is_none() {
                *fade = Some(FadeSpec::Complex {
                    a1: nums[0].clamp(0.0, 255.0) as u8,
                    a2: nums[1].clamp(0.0, 255.0) as u8,
                    a3: nums[2].clamp(0.0, 255.0) as u8,
                    t1: nums[3].max(0.0) as u64,
                    t2: nums[4].max(0.0) as u64,
                    t3: nums[5].max(0.0) as u64,
                    t4: nums[6].max(0.0) as u64,
                });
            }
            continue;
        }
        if let Some(rest) = tag.strip_prefix("an") {
            if !*align_set
                && let Ok(n) = rest.trim().parse::<u8>()
                && let Some(a) = Alignment::from_ass_an(n)
            {
                *alignment = a;
                *align_set = true;
            }
            continue;
        }
        if let Some(rest) = tag.strip_prefix("blur") {
            if let Ok(v) = rest.trim().parse::<f32>()
                && v.is_finite()
            {
                state.blur = v.clamp(0.0, MAX_BLUR);
            }
            continue;
        }
        if let Some(rest) = tag.strip_prefix("bord") {
            if let Ok(v) = rest.trim().parse::<f32>()
                && v.is_finite()
            {
                state.outline = v.clamp(0.0, MAX_BORDER);
            }
            continue;
        }
        if let Some(rest) = tag.strip_prefix("fscx") {
            if let Ok(v) = rest.trim().parse::<f32>()
                && v.is_finite()
            {
                state.scale_x = v.clamp(0.0, MAX_SCALE_PERCENT);
            }
            continue;
        }
        if let Some(rest) = tag.strip_prefix("fscy") {
            if let Ok(v) = rest.trim().parse::<f32>()
                && v.is_finite()
            {
                state.scale_y = v.clamp(0.0, MAX_SCALE_PERCENT);
            }
            continue;
        }
        if let Some(rest) = tag.strip_prefix("fs") {
            if let Ok(v) = rest.trim().parse::<f32>()
                && v.is_finite()
                && v > 0.0
            {
                state.font_size = v.min(1_000.0);
            }
            continue;
        }
        if let Some(rest) = tag.strip_prefix("fn") {
            let s = sanitize_font_name(rest);
            state.font_name = if s.is_empty() { base_style.font_name.clone() } else { s };
            continue;
        }
        if let Some(rest) = tag.strip_prefix("alpha").or_else(|| tag.strip_prefix("1a")) {
            if let Some(a) = parse_ass_alpha(rest) {
                state.primary_color.a = 255u8.saturating_sub(a);
            }
            continue;
        }
        if let Some(rest) = tag.strip_prefix("1c") {
            if let Some(c) = parse_rgba(rest) {
                state.primary_color = Rgba { a: state.primary_color.a, ..c };
            }
            continue;
        }
        if let Some(rest) = tag.strip_prefix('c')
            && (rest.is_empty() || rest.starts_with('&'))
        {
            if let Some(c) = parse_rgba(rest) {
                state.primary_color = Rgba { a: state.primary_color.a, ..c };
            }
            continue;
        }
        if let Some(rest) = tag
            .strip_prefix("kf")
            .or_else(|| tag.strip_prefix("ko"))
            .or_else(|| tag.strip_prefix('K'))
            .or_else(|| tag.strip_prefix('k'))
            && !rest.is_empty()
            && rest.bytes().all(|b| b.is_ascii_digit())
            && let Ok(cs) = rest.parse::<u64>()
        {
            let dur_ms = cs.saturating_mul(10).min(MAX_EVENT_DURATION_MS);
            let start_rel = *karaoke_cursor_ms;
            *karaoke_cursor_ms = karaoke_cursor_ms.saturating_add(dur_ms);
            *pending_karaoke = Some((start_rel, dur_ms));
            continue;
        }
        if let Some(rest) = tag.strip_prefix('b')
            && (rest.is_empty() || rest.bytes().all(|b| b.is_ascii_digit()))
        {
            state.bold = if rest.is_empty() { base_style.bold } else { rest.parse::<u32>().is_ok_and(|n| n > 0) };
            continue;
        }
        if let Some(rest) = tag.strip_prefix('i')
            && (rest.is_empty() || rest.bytes().all(|b| b.is_ascii_digit()))
        {
            state.italic = if rest.is_empty() { base_style.italic } else { rest != "0" };
            continue;
        }
        if let Some(rest) = tag.strip_prefix('u')
            && (rest.is_empty() || rest.bytes().all(|b| b.is_ascii_digit()))
        {
            state.underline = if rest.is_empty() { base_style.underline } else { rest != "0" };
            continue;
        }
        if let Some(rest) = tag.strip_prefix('p')
            && !rest.is_empty()
            && rest.bytes().all(|b| b.is_ascii_digit())
        {
            *drawing_scale = rest.parse::<u32>().unwrap_or(8).min(8) as u8;
            continue;
        }
        if let Some(rest) = tag.strip_prefix('r') {
            let target = rest.trim();
            *state = if target.is_empty() {
                base_style.clone()
            } else {
                styles.get(target).cloned().unwrap_or_else(|| base_style.clone())
            };
        }
    }
    Ok(())
}

fn strip_paren_tag<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let rest = tag.strip_prefix(name)?;
    let inner = rest.strip_prefix('(')?.strip_suffix(')')?;
    Some(inner)
}

fn parse_transform_spec(inner: &str, depth: usize, tag_count: &mut usize) -> Result<TransformSpec, SceneError> {
    if depth > MAX_TRANSFORM_DEPTH {
        return Err(SceneError::TransformNestingTooDeep);
    }
    // Syntaxe ASS : \t([t1, t2, [accel,]] \tags...)
    let mut parts: Vec<&str> = Vec::new();
    let mut paren = 0usize;
    let mut start = 0usize;
    for (i, b) in inner.bytes().enumerate() {
        match b {
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b',' if paren == 0 => {
                parts.push(inner[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(inner[start..].trim());

    let (t1_ms, t2_ms, accel, tags_str) = match parts.as_slice() {
        [tags] => (None, None, 1.0f32, *tags),
        [accel_s, tags] => (None, None, accel_s.parse::<f32>().unwrap_or(1.0), *tags),
        [t1_s, t2_s, tags] => (t1_s.parse::<u64>().ok(), t2_s.parse::<u64>().ok(), 1.0f32, *tags),
        [t1_s, t2_s, accel_s, tags, ..] => {
            (t1_s.parse::<u64>().ok(), t2_s.parse::<u64>().ok(), accel_s.parse::<f32>().unwrap_or(1.0), *tags)
        }
        [] => (None, None, 1.0f32, ""),
    };

    let mut target = TransformTarget::default();
    let tb = tags_str.as_bytes();
    let mut i = 0usize;
    while i < tags_str.len() {
        let Some(rel) = tags_str[i..].find('\\') else { break };
        i += rel + 1;
        *tag_count = tag_count.saturating_add(1);
        if *tag_count > MAX_TAGS_PER_FILE {
            return Err(SceneError::TooManyTags);
        }
        let s = i;
        let mut p = 0usize;
        while i < tags_str.len() {
            match tb[i] {
                b'(' => p += 1,
                b')' => p = p.saturating_sub(1),
                b'\\' if p == 0 => break,
                _ => {}
            }
            i += 1;
        }
        let sub = tags_str[s..i].trim();
        if let Some(nested) = strip_paren_tag(sub, "t") {
            // Vérifie la profondeur des \t imbriqués (critère 16.3).
            let _ = parse_transform_spec(nested, depth + 1, tag_count)?;
            continue;
        }
        if let Some(r) = sub.strip_prefix("blur")
            && let Ok(v) = r.trim().parse::<f32>()
            && v.is_finite()
        {
            target.blur = Some(v.clamp(0.0, MAX_BLUR));
        } else if let Some(r) = sub.strip_prefix("bord")
            && let Ok(v) = r.trim().parse::<f32>()
            && v.is_finite()
        {
            target.outline = Some(v.clamp(0.0, MAX_BORDER));
        } else if let Some(r) = sub.strip_prefix("fscx")
            && let Ok(v) = r.trim().parse::<f32>()
            && v.is_finite()
        {
            target.scale_x = Some(v.clamp(0.0, MAX_SCALE_PERCENT));
        } else if let Some(r) = sub.strip_prefix("fscy")
            && let Ok(v) = r.trim().parse::<f32>()
            && v.is_finite()
        {
            target.scale_y = Some(v.clamp(0.0, MAX_SCALE_PERCENT));
        } else if let Some(r) = sub.strip_prefix("fs")
            && let Ok(v) = r.trim().parse::<f32>()
            && v.is_finite()
            && v > 0.0
        {
            target.font_size = Some(v.min(1_000.0));
        } else if let Some(r) = sub.strip_prefix("1c").or_else(|| sub.strip_prefix('c'))
            && let Some(c) = parse_rgba(r)
        {
            target.primary_color = Some(c);
        } else if let Some(r) = sub.strip_prefix("alpha").or_else(|| sub.strip_prefix("1a"))
            && let Some(a) = parse_ass_alpha(r)
        {
            target.alpha = Some(a);
        }
    }

    Ok(TransformSpec { t1_ms, t2_ms, accel: if accel.is_finite() { accel } else { 1.0 }, target })
}

/// Analyse les commandes vectorielles d'un dessin `\p1`..`\p8` (`m`, `l`, `b`), cumulées et bornées à
/// [`MAX_DRAWING_POINTS`] sur l'ensemble de l'événement.
fn parse_drawing_commands(raw: &str, scale_level: u8, points: &mut usize) -> Result<Vec<DrawingCommand>, SceneError> {
    let divisor = f32::from(1u16 << scale_level.saturating_sub(1).min(7));
    let mut cmds = Vec::new();
    let mut tokens = raw.split_whitespace().peekable();
    let mut current_op = b'm';

    while let Some(tok) = tokens.next() {
        if tok.len() == 1 && matches!(tok.as_bytes()[0], b'm' | b'n' | b'l' | b'b' | b's' | b'p' | b'c') {
            current_op = tok.as_bytes()[0];
            continue;
        }
        let Ok(x1) = tok.parse::<f32>() else { continue };
        let Some(y1_tok) = tokens.next() else { break };
        let Ok(y1) = y1_tok.parse::<f32>() else { continue };
        if !x1.is_finite() || !y1.is_finite() {
            continue;
        }
        let x1 = clamp_coord(x1 / divisor);
        let y1 = clamp_coord(y1 / divisor);
        match current_op {
            b'm' | b'n' => {
                *points = points.saturating_add(1);
                if *points > MAX_DRAWING_POINTS {
                    return Err(SceneError::TooManyDrawingPoints);
                }
                cmds.push(DrawingCommand::MoveTo(x1, y1));
            }
            b'l' => {
                *points = points.saturating_add(1);
                if *points > MAX_DRAWING_POINTS {
                    return Err(SceneError::TooManyDrawingPoints);
                }
                cmds.push(DrawingCommand::LineTo(x1, y1));
            }
            b'b' => {
                let (Some(t2), Some(t3), Some(t4), Some(t5)) =
                    (tokens.next(), tokens.next(), tokens.next(), tokens.next())
                else {
                    break;
                };
                if let (Ok(x2), Ok(y2), Ok(x3), Ok(y3)) =
                    (t2.parse::<f32>(), t3.parse::<f32>(), t4.parse::<f32>(), t5.parse::<f32>())
                    && x2.is_finite()
                    && y2.is_finite()
                    && x3.is_finite()
                    && y3.is_finite()
                {
                    *points = points.saturating_add(3);
                    if *points > MAX_DRAWING_POINTS {
                        return Err(SceneError::TooManyDrawingPoints);
                    }
                    cmds.push(DrawingCommand::CubicTo(
                        x1,
                        y1,
                        clamp_coord(x2 / divisor),
                        clamp_coord(y2 / divisor),
                        clamp_coord(x3 / divisor),
                        clamp_coord(y3 / divisor),
                    ));
                }
            }
            _ => {}
        }
    }
    Ok(cmds)
}

fn parse_f32_list(s: &str) -> Vec<f32> {
    s.split(',').filter_map(|p| p.trim().parse::<f32>().ok()).filter(|v| v.is_finite()).collect()
}

fn parse_rgba(raw: &str) -> Option<Rgba> {
    let color: Color = parse_ass_color(raw)?;
    let trimmed = raw.trim().trim_end_matches('&');
    let hex = trimmed.strip_prefix("&H").or_else(|| trimmed.strip_prefix("&h"))?;
    let val = u32::from_str_radix(hex, 16).ok()?;
    let ass_alpha = if hex.len() > 6 { ((val >> 24) & 0xFF) as u8 } else { 0 };
    Some(Rgba::from_ass_color(color, 255u8.saturating_sub(ass_alpha)))
}

fn parse_ass_alpha(raw: &str) -> Option<u8> {
    let trimmed = raw.trim().trim_end_matches('&');
    let hex = trimmed.strip_prefix("&H").or_else(|| trimmed.strip_prefix("&h"))?;
    if hex.is_empty() || hex.len() > 2 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u8::from_str_radix(hex, 16).ok()
}
