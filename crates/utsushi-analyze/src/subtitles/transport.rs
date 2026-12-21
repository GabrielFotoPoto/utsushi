//! Du côté du processus d'analyse : les cues des analyseurs en messages du contrat IPC v8 (lot T.2a / ST.1).
//!
//! Les bornes de l'analyseur et celles du contrat sont les mêmes (10 lignes, 2 048 octets, 50 000 cues), sauf le
//! nombre de fragments de style par cue, que le contrat plafonne à `MAX_CUE_SPANS` : un excédent est fusionné dans le
//! dernier fragment gardé (le texte reste entier, seul le style de la fin se perd). Dans ST.1, `transport.rs` continue
//! d'émettre `color: None`, `alignment: 0` et `truncated: false` (le branchement complet vient avec ST.9). Le principal
//! revalide tout.

use utsushi_ipc::limits::MAX_CUE_SPANS;
use utsushi_ipc::subtitle::pack_cues;
use utsushi_ipc::{Message, SubtitleCue, SubtitleLine, SubtitleSpan};

use super::cue::Cue;

/// Les messages à envoyer au principal pour ces cues, dans l'ordre, le dernier portant `last`.
pub fn cue_messages(cues: &[Cue]) -> Vec<Message> {
    let wire: Vec<SubtitleCue> = cues.iter().map(to_wire).collect();
    pack_cues(&wire)
}

fn to_wire(cue: &Cue) -> SubtitleCue {
    let mut spans_left = MAX_CUE_SPANS;
    let mut lines: Vec<SubtitleLine> = Vec::new();
    for line in &cue.lines {
        let mut spans: Vec<SubtitleSpan> = Vec::new();
        for span in line.spans.iter().filter(|span| !span.text.is_empty()) {
            if spans_left == 0 {
                // Plus de place : le texte s'ajoute au dernier fragment gardé, quelle que soit sa ligne.
                if let Some(last) = spans.last_mut().or_else(|| lines.last_mut().and_then(|l| l.spans.last_mut())) {
                    last.text.push_str(&span.text);
                }
                continue;
            }
            spans_left -= 1;
            spans.push(SubtitleSpan {
                text: span.text.clone(),
                bold: span.bold,
                italic: span.italic,
                underline: span.underline,
                color: None,
            });
        }
        if !spans.is_empty() {
            lines.push(SubtitleLine { spans });
        }
    }
    SubtitleCue::new(signed(cue.start_ms), signed(cue.end_ms), lines)
}

fn signed(ms: u64) -> i64 {
    i64::try_from(ms).unwrap_or(i64::MAX)
}
