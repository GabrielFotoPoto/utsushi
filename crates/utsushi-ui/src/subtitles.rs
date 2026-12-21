//! La piste de sous-titres affichée (lot T.2b) : les cues revalidées par le principal, triées, et le texte à montrer à une
//! position donnée. Pas de fenêtre ni d'horloge : la cue courante ne dépend que de la position (début inclus, fin exclue),
//! donc un saut, une pause ou une reprise donnent toujours la bonne (CT5) sans état à resynchroniser.

use crate::menu::display_label;

/// Durée maximale d'une cue (1 heure) et cues simultanées au plus : les bornes du contrat IPC (`utsushi_ipc::limits`),
/// reprises ici parce que cette crate ne dépend pas de l'IPC. Un test de `utsushi-app` vérifie qu'elles sont égales.
pub const MAX_CUE_DURATION_MS: i64 = 60 * 60 * 1_000;
pub const MAX_SIMULTANEOUS_CUES: usize = 16;

/// Un texte brut à montrer de `start_ms` (inclus) à `end_ms` (exclu). Les lignes sont déjà jointes par des sauts de ligne.
#[derive(Clone, PartialEq, Eq)]
pub struct TimedText {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
}

impl std::fmt::Debug for TimedText {
    /// Sans le texte (C29).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TimedText({}..{}, {} octets)", self.start_ms, self.end_ms, self.text.len())
    }
}

/// Les cues d'un fichier de sous-titres externe, et son nom d'affichage (sans chemin).
#[derive(Clone, PartialEq, Eq)]
pub struct SubtitleTrack {
    label: String,
    cues: Vec<TimedText>,
}

impl SubtitleTrack {
    /// `source` est le nom ou le chemin du fichier : seul le dernier élément est gardé, sans caractère de contrôle ni
    /// d'écriture (voir [`display_label`]). Les cues sont triées par (début, fin) : l'appelant les a déjà revalidées.
    pub fn new(source: &str, mut cues: Vec<TimedText>) -> SubtitleTrack {
        cues.sort_by_key(|cue| (cue.start_ms, cue.end_ms));
        let name = source.rsplit(['\\', '/']).next().unwrap_or(source);
        SubtitleTrack { label: display_label(name), cues }
    }

    /// Le nom montré dans le menu.
    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn len(&self) -> usize {
        self.cues.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cues.is_empty()
    }

    /// Le texte à afficher à `position_ms` : toutes les cues dont `début <= position < fin`, dans l'ordre de début, leurs
    /// lignes jointes par un saut de ligne ; `None` s'il n'y en a aucune. Au plus `MAX_SIMULTANEOUS_CUES` cues comptent
    /// (la revalidation en garantit déjà autant ; la borne est reprise ici pour ne jamais dépendre d'elle).
    pub fn text_at(&self, position_ms: i64) -> Option<String> {
        // Les cues sont triées par début : toutes celles qui ont commencé sont avant `started`. Aucune cue ne dure plus d'une
        // heure, donc celles qui commencent avant `position - 1 h` sont finies : on s'arrête là.
        let started = self.cues.partition_point(|cue| cue.start_ms <= position_ms);
        let oldest_possible = position_ms.saturating_sub(MAX_CUE_DURATION_MS);
        let mut shown: Vec<&TimedText> = Vec::new();
        for cue in self.cues[..started].iter().rev() {
            if cue.start_ms < oldest_possible {
                break;
            }
            if position_ms < cue.end_ms {
                shown.push(cue);
                if shown.len() == MAX_SIMULTANEOUS_CUES {
                    break;
                }
            }
        }
        if shown.is_empty() {
            return None;
        }
        shown.reverse();
        let lines: Vec<&str> = shown.iter().map(|cue| cue.text.as_str()).collect();
        Some(lines.join("\n"))
    }
}

impl std::fmt::Debug for SubtitleTrack {
    /// Ni le nom ni le texte (C29) : seulement le nombre de cues.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SubtitleTrack({} cues)", self.cues.len())
    }
}
