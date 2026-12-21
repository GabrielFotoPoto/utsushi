//! Types communs de cue texte partages entre les analyseurs (SRT, WebVTT, ASS texte simple, tx3g).

/// Nombre maximal de cues d'un fichier de sous-titres.
pub const MAX_CUES: usize = 50_000;
/// Nombre maximal de lignes de texte par cue.
pub const MAX_CUE_LINES: usize = 10;
/// Taille maximale en octets UTF-8 du texte d'une cue.
pub const MAX_CUE_TEXT_BYTES: usize = 2_048;
/// Duree maximale d'une cue (une heure).
pub const MAX_CUE_DURATION_MS: u64 = 60 * 60 * 1_000;
/// Position maximale d'un horodatage (sept jours).
pub const MAX_TIME_MS: u64 = 7 * 24 * 60 * 60 * 1_000;

/// Couleur primaire RGB d'un fragment de texte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// Alignement d'une cue selon le pave numerique ASS (1 = bas-gauche a 9 = haut-droite).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Alignment {
    BottomLeft = 1,
    BottomCenter = 2,
    BottomRight = 3,
    MiddleLeft = 4,
    MiddleCenter = 5,
    MiddleRight = 6,
    TopLeft = 7,
    TopCenter = 8,
    TopRight = 9,
}

impl Alignment {
    /// Convertit un numero de pave numerique ASS (`1..=9`) en [`Alignment`].
    pub fn from_ass_an(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::BottomLeft),
            2 => Some(Self::BottomCenter),
            3 => Some(Self::BottomRight),
            4 => Some(Self::MiddleLeft),
            5 => Some(Self::MiddleCenter),
            6 => Some(Self::MiddleRight),
            7 => Some(Self::TopLeft),
            8 => Some(Self::TopCenter),
            9 => Some(Self::TopRight),
            _ => None,
        }
    }

    /// Indique si l'alignement place la cue en haut de l'image (7, 8 ou 9).
    pub fn is_top(self) -> bool {
        matches!(self, Self::TopLeft | Self::TopCenter | Self::TopRight)
    }
}

/// Fragment de texte d'une ligne de sous-titre, avec attributs de style minimaux.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CueSpan {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    /// Couleur primaire si le format la fournit ; `None` = defaut.
    pub color: Option<Color>,
}

/// Ligne de texte d'une cue.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CueLine {
    pub spans: Vec<CueSpan>,
}

impl CueLine {
    /// Texte brut de la ligne, sans balisage.
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for span in &self.spans {
            out.push_str(&span.text);
        }
        out
    }
}

/// Cue de sous-titres texte assainie.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Cue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub lines: Vec<CueLine>,
    /// Alignement demande par le fichier ; `None` = defaut.
    pub alignment: Option<Alignment>,
}

impl Cue {
    /// Texte brut de la cue, lignes jointes par un saut de ligne.
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for (index, line) in self.lines.iter().enumerate() {
            if index > 0 {
                out.push('\n');
            }
            out.push_str(&line.plain_text());
        }
        out
    }
}
