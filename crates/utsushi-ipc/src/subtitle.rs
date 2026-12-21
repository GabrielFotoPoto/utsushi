//! Transport et revalidation des cues de sous-titres (lot T.2a).
//!
//! Le processus d'analyse (confiné, supposé compromettable) produit des cues déjà assainies ; [`pack_cues`] les range
//! en lots qui tiennent chacun dans une trame. Le principal ne leur fait **jamais** confiance : [`revalidate_cues`] écarte
//! les minutages invalides, retire du texte tout ce qui peut tromper l'œil ou l'affichage ([`revalider_texte_cue`]) et
//! le borne. Rien de ce texte n'est journalisé (C29).

use crate::limits::*;
use crate::message::{Message, SubtitleCue, SubtitleLine, SubtitleSpan};

/// Octets de la charge d'une cue sur le fil (minutage, nombres de lignes et de fragments, style, longueurs et texte).
pub(crate) fn cue_wire_len(cue: &SubtitleCue) -> usize {
    let lines: usize = cue
        .lines
        .iter()
        .map(|line| {
            1 + line
                .spans
                .iter()
                .map(|span| 3 + if span.color.is_some() { 3 } else { 0 } + span.text.len())
                .sum::<usize>()
        })
        .sum();
    8 + 8 + 1 + 1 + lines
}

/// Étiquette, drapeau `last` et nombre de cues d'un lot.
const BATCH_OVERHEAD: usize = 1 + 1 + 2;

/// Range `cues` en lots dont chaque trame tient dans `MAX_FRAME_LEN` et compte au plus `MAX_CUES_PER_FRAME` cues. Le
/// dernier lot porte `last`. Sans cue, un seul lot vide marque la fin. Une cue qui enfreint les bornes de forme n'est pas
/// corrigée ici : son lot sera refusé à l'encodage.
pub fn pack_cues(cues: &[SubtitleCue]) -> Vec<Message> {
    let mut batches: Vec<Vec<SubtitleCue>> = vec![Vec::new()];
    let mut size = BATCH_OVERHEAD;
    for cue in cues {
        let len = cue_wire_len(cue);
        let current = batches.last().map_or(0, Vec::len);
        if current > 0 && (size + len > MAX_FRAME_LEN || current >= MAX_CUES_PER_FRAME) {
            batches.push(Vec::new());
            size = BATCH_OVERHEAD;
        }
        size += len;
        if let Some(batch) = batches.last_mut() {
            batch.push(cue.clone());
        }
    }
    let count = batches.len();
    batches.into_iter().enumerate().map(|(i, cues)| Message::SubtitleCues { last: i + 1 == count, cues }).collect()
}

/// Caractères retirés du texte d'une cue en plus des contrôles : séparateurs de ligne et de paragraphe, formatage et
/// isolats BiDi (qui inverseraient le texte affiché), espaces et liants de largeur nulle, opérateurs invisibles et marque
/// d'ordre des octets. **Gardés** : U+200E, U+200F et U+061C, marques de direction dont l'arabe et l'hébreu ont besoin.
fn is_removed(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{2028}' | '\u{2029}' | '\u{FEFF}')
        || ('\u{200B}'..='\u{200D}').contains(&c)
        || ('\u{202A}'..='\u{202E}').contains(&c)
        || ('\u{2060}'..='\u{2064}').contains(&c)
        || ('\u{2066}'..='\u{2069}').contains(&c)
}

/// Règle du principal pour le texte d'une cue : retire les contrôles C0 et C1 (sauf le saut de ligne) et les caractères
/// de `is_removed`, garde les trois marques de direction, borne à 10 lignes et 2 048 octets (coupure sur une
/// frontière de caractère). Distincte de `Title::new`, qui retire aussi ces trois marques.
pub fn revalider_texte_cue(text: &str) -> String {
    let mut out = String::new();
    let mut lines = 1;
    for c in text.chars() {
        if c == '\n' {
            if lines == MAX_CUE_LINES {
                break;
            }
            lines += 1;
        } else if is_removed(c) {
            continue;
        }
        if out.len() + c.len_utf8() > MAX_CUE_TEXT_BYTES {
            break;
        }
        out.push(c);
    }
    out
}

/// Revalide des cues reçues d'un fils. Écarte celles dont le minutage est hors bornes (négatif, fin non postérieure au
/// début, plus d'une heure, au-delà de 7 jours) ou qui n'ont plus de texte visible après assainissement ; borne les
/// autres à 10 lignes, 64 fragments et 2 048 octets. Un saut de ligne dans un fragment devient une espace **avant** tout
/// filtre et toute borne (les lignes sont déjà séparées) ; une ligne qui ne contient que des blancs est écartée. Les
/// attributs de style sont conservés.
///
/// Défense en profondeur côté principal, indépendante de l'automate : les cues sont **triées** par (début, fin) ;
/// au plus `MAX_SIMULTANEOUS_CUES` sont affichées en même temps (une de plus à l'instant de son début est écartée, ce
/// qui borne le travail du rendu) ; le total garde les plafonds de la session (50 000 cues, 8 Mio de texte, 200 000
/// fragments), le reste est jeté.
pub fn revalidate_cues(cues: Vec<SubtitleCue>) -> Vec<SubtitleCue> {
    let mut valid: Vec<SubtitleCue> = cues.into_iter().filter_map(revalidate_cue).collect();
    valid.sort_by_key(|cue| (cue.start_ms, cue.end_ms));
    let mut kept: Vec<SubtitleCue> = Vec::new();
    let mut active_ends: Vec<i64> = Vec::new();
    let (mut bytes, mut spans) = (0usize, 0usize);
    for cue in valid {
        active_ends.retain(|end| *end > cue.start_ms);
        if active_ends.len() >= MAX_SIMULTANEOUS_CUES {
            continue;
        }
        let cue_spans = cue.lines.iter().map(|line| line.spans.len()).sum::<usize>();
        let cue_bytes: usize = cue.lines.iter().flat_map(|line| &line.spans).map(|span| span.text.len()).sum();
        if kept.len() >= MAX_SUBTITLE_CUES
            || bytes + cue_bytes > MAX_SUBTITLE_BYTES
            || spans + cue_spans > MAX_SUBTITLE_SPANS
        {
            break;
        }
        bytes += cue_bytes;
        spans += cue_spans;
        active_ends.push(cue.end_ms);
        kept.push(cue);
    }
    kept
}

fn revalidate_cue(cue: SubtitleCue) -> Option<SubtitleCue> {
    let SubtitleCue { start_ms, end_ms, alignment, truncated, lines } = cue;
    let timing_ok = (0..=MAX_TIME_MS).contains(&start_ms)
        && end_ms <= MAX_TIME_MS
        && end_ms > start_ms
        && end_ms - start_ms <= MAX_CUE_DURATION_MS;
    if !timing_ok {
        return None;
    }
    let mut bytes_left = MAX_CUE_TEXT_BYTES;
    let mut spans_left = MAX_CUE_SPANS;
    let mut kept = Vec::new();
    for line in lines.into_iter().take(MAX_CUE_LINES) {
        let mut spans = Vec::new();
        for span in line.spans {
            if bytes_left == 0 || spans_left == 0 {
                break;
            }
            let mut text = revalider_texte_cue(&span.text.replace('\n', " "));
            truncate_on_char_boundary(&mut text, bytes_left);
            if text.is_empty() {
                continue;
            }
            bytes_left -= text.len();
            spans_left -= 1;
            let color = span.color.filter(|c| *c <= 0xFF_FFFF);
            spans.push(SubtitleSpan { text, color, ..span });
        }
        if spans.iter().any(|span| !span.text.trim().is_empty()) {
            kept.push(SubtitleLine { spans });
        }
    }
    (!kept.is_empty()).then_some(SubtitleCue {
        start_ms,
        end_ms,
        alignment: if alignment <= 9 { alignment } else { 0 },
        truncated,
        lines: kept,
    })
}

fn truncate_on_char_boundary(text: &mut String, max: usize) {
    if text.len() <= max {
        return;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
}
