//! Préférences : un fichier de données seules, validé par un schéma fermé (C31, C32, C43).
//!
//! Le format est un sous-ensemble strict de TOML (`clé = valeur`, une par ligne) lu à la main : pas de
//! tables, de tableaux, d'échappements ni de commentaires en fin de ligne, donc aucun moyen d'y mettre de
//! l'exécutable (même règle que `deny_unknown_fields` du thème de S3, sans dépendance supplémentaire). Toute
//! faute refuse le fichier en entier : jamais d'application partielle.
//!
//! Ordre des contrôles : taille (16 Kio), texte UTF-8, **version** (absente, non entière, supérieure à celle
//! du programme ou inférieure à la plus ancienne connue : refus, rien d'autre n'est lu), syntaxe, doublons,
//! migration en mémoire par une fonction par saut de version, puis schéma (clé inconnue, valeur hors bornes).

use std::fmt;

/// Version du fichier de préférences écrite par ce programme. Les cinq clés audio facultatives du lot Son restent
/// en version 4 : la 0.4.0 les refuse comme clés inconnues seulement si elles sont écrites ; monter en 5 ferait
/// refuser tout fichier écrit par la 0.5.0, même sans ces réglages.
pub const CURRENT_VERSION: u32 = 4;
/// Plus ancienne version que ce programme sait migrer (la version 1 du lot 1).
pub const OLDEST_VERSION: u32 = 1;
/// Taille maximale du fichier, en octets : au-delà, refus avant toute lecture du contenu.
pub const MAX_FILE_BYTES: usize = 16 * 1024;

const MAX_KEY_LEN: usize = 32;
const MAX_STRING_LEN: usize = 32;
const MAX_INTEGER_DIGITS: usize = 10;
/// Bornes d'une position ou d'une taille de fenêtre, en pixels physiques : bien au-delà de tout bureau réel,
/// assez bas pour refuser une valeur absurde. L'ajustement à l'écran présent se fait à l'ouverture (`utsushi-app`).
pub const MAX_WINDOW_COORD: u32 = 100_000;

/// Langue de l'interface. `Auto` suit la langue du système (C23).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Language {
    #[default]
    Auto,
    French,
    English,
}

/// Thème de l'interface (C22 : trois thèmes intégrés).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Theme {
    #[default]
    Dark,
    Light,
    HighContrast,
}

/// Matrice de couleur choisie par l'utilisateur ; `Auto` laisse le flux et l'heuristique décider (C5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorChoice {
    #[default]
    Auto,
    Bt601,
    Bt709,
}

/// Force du mode nuit (lot Son), liste fermée.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NightStrength {
    Light,
    #[default]
    Medium,
    Strong,
}

impl NightStrength {
    fn name(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Medium => "medium",
            Self::Strong => "strong",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        [Self::Light, Self::Medium, Self::Strong].into_iter().find(|s| s.name() == name)
    }
}

/// Réglage de l'égaliseur, commun à tous les fichiers : un préréglage nommé, ou les cinq gains choisis en dB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EqualizerSetting {
    #[default]
    Flat,
    Voice,
    Bass,
    SoftTreble,
    SmallSpeakers,
    /// Gains des bandes 60 Hz, 250 Hz, 1 kHz, 4 kHz et 12 kHz.
    Custom([i8; 5]),
}

/// Gain maximal d'une bande de l'égaliseur, en valeur absolue (dB).
pub const MAX_EQ_GAIN_DB: i8 = 12;
/// Clés des bandes, dans l'ordre de [`EqualizerSetting::Custom`].
const EQ_BAND_KEYS: [&str; 5] = ["audio_eq_60", "audio_eq_250", "audio_eq_1000", "audio_eq_4000", "audio_eq_12000"];

impl EqualizerSetting {
    const PRESETS: [Self; 5] = [Self::Flat, Self::Voice, Self::Bass, Self::SoftTreble, Self::SmallSpeakers];

    /// Gains ramenés dans les bornes ; un réglage personnalisé à zéro partout vaut « Plat ».
    pub fn normalized(self) -> Self {
        match self {
            Self::Custom(gains) => {
                let gains = gains.map(|g| g.clamp(-MAX_EQ_GAIN_DB, MAX_EQ_GAIN_DB));
                if gains == [0; 5] { Self::Flat } else { Self::Custom(gains) }
            }
            preset => preset,
        }
    }

    /// Identifiant enregistré (« flat », « voice »… ou « custom »), aussi celui des boutons de la fenêtre.
    pub fn name(self) -> &'static str {
        match self {
            Self::Flat => "flat",
            Self::Voice => "voice",
            Self::Bass => "bass",
            Self::SoftTreble => "soft-treble",
            Self::SmallSpeakers => "small-speakers",
            Self::Custom(_) => "custom",
        }
    }
}

/// Position et taille de la fenêtre à sa fermeture, en pixels physiques (sous-lot 2.6, C86, C106) : le coin haut
/// gauche de la fenêtre (négatif à gauche ou au-dessus de l'écran principal) et la taille de sa zone intérieure.
/// Aucun identifiant d'écran : on contrôle la géométrie des écrans présents à l'ouverture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowPlacement {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl WindowPlacement {
    /// Les valeurs tiennent dans les bornes du fichier (sinon il serait refusé à la relecture).
    pub fn in_bounds(self) -> bool {
        let coord = i64::from(MAX_WINDOW_COORD);
        (1..=MAX_WINDOW_COORD).contains(&self.width)
            && (1..=MAX_WINDOW_COORD).contains(&self.height)
            && i64::from(self.x).abs() <= coord
            && i64::from(self.y).abs() <= coord
    }
}

/// Taille minimale, par défaut et maximale du texte des sous-titres, en dixièmes de pour cent de la hauteur de l'image
/// (3 % à 10 %, lot ST.12).
pub const MIN_SUBTITLE_SIZE: u8 = 30;
pub const DEFAULT_SUBTITLE_SIZE: u8 = 50;
pub const MAX_SUBTITLE_SIZE: u8 = 100;
/// Marge du sous-titre au bord de l'image, en pour cent de la hauteur (0 % à 30 %).
pub const DEFAULT_SUBTITLE_MARGIN: u8 = 6;
pub const MAX_SUBTITLE_MARGIN: u8 = 30;
/// Renfort du canal central pour les voix claires (lot Son), en dB.
pub const MIN_AUDIO_CLEAR_VOICES_DB: u8 = 1;
pub const DEFAULT_AUDIO_CLEAR_VOICES_DB: u8 = 4;
pub const MAX_AUDIO_CLEAR_VOICES_DB: u8 = 9;
/// Pas du décalage audio (lot Son), en millisecondes : liste fermée.
pub const AUDIO_DELAY_STEPS_MS: [u16; 4] = [10, 25, 50, 100];
pub const DEFAULT_AUDIO_DELAY_STEP_MS: u16 = 50;
/// Volume visé par la normalisation entre fichiers (#7), en LUFS.
pub const MIN_AUDIO_NORMALIZE_TARGET: i8 = -23;
pub const DEFAULT_AUDIO_NORMALIZE_TARGET: i8 = -18;
pub const MAX_AUDIO_NORMALIZE_TARGET: i8 = -16;

/// Couleur du texte des sous-titres : quatre choix, jamais une valeur libre (moins de valeurs à valider dans un fichier
/// que l'utilisateur peut éditer).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubtitleTextColor {
    #[default]
    White,
    Yellow,
    Cyan,
    Green,
}

impl SubtitleTextColor {
    pub const ALL: [SubtitleTextColor; 4] = [Self::White, Self::Yellow, Self::Cyan, Self::Green];

    pub fn rgb(self) -> [u8; 3] {
        match self {
            Self::White => [0xFF, 0xFF, 0xFF],
            Self::Yellow => [0xFF, 0xE1, 0x4D],
            Self::Cyan => [0x7F, 0xE3, 0xFF],
            Self::Green => [0x9D, 0xFF, 0x9D],
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::White => "white",
            Self::Yellow => "yellow",
            Self::Cyan => "cyan",
            Self::Green => "green",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.name() == name)
    }
}

/// Couleur du fond des sous-titres : quatre choix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubtitleBackColor {
    #[default]
    Black,
    Navy,
    Maroon,
    White,
}

impl SubtitleBackColor {
    pub const ALL: [SubtitleBackColor; 4] = [Self::Black, Self::Navy, Self::Maroon, Self::White];

    pub fn rgb(self) -> [u8; 3] {
        match self {
            Self::Black => [0x00, 0x00, 0x00],
            Self::Navy => [0x1A, 0x2A, 0x44],
            Self::Maroon => [0x3A, 0x10, 0x10],
            Self::White => [0xFF, 0xFF, 0xFF],
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Black => "black",
            Self::Navy => "navy",
            Self::Maroon => "maroon",
            Self::White => "white",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.name() == name)
    }
}

/// Fond des sous-titres : aucun, semi-transparent (défaut) ou opaque.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubtitleFill {
    None,
    #[default]
    Translucent,
    Opaque,
}

impl SubtitleFill {
    /// Opacité du fond, de 0 à 1.
    pub fn alpha(self) -> f32 {
        match self {
            Self::None => 0.0,
            Self::Translucent => 0.6,
            Self::Opaque => 1.0,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Translucent => "translucent",
            Self::Opaque => "opaque",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        [Self::None, Self::Translucent, Self::Opaque].into_iter().find(|f| f.name() == name)
    }
}

/// Bord de l'image où se place le sous-titre.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubtitlePosition {
    Top,
    #[default]
    Bottom,
}

/// Style des sous-titres texte (lot ST.12) : réglage global, aucune valeur libre.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubtitleStyle {
    /// En dixièmes de pour cent de la hauteur de l'image : de [`MIN_SUBTITLE_SIZE`] à [`MAX_SUBTITLE_SIZE`].
    pub size: u8,
    pub color: SubtitleTextColor,
    pub fill: SubtitleFill,
    pub back: SubtitleBackColor,
    pub position: SubtitlePosition,
    /// En pour cent de la hauteur de l'image : de 0 à [`MAX_SUBTITLE_MARGIN`].
    pub margin: u8,
    /// Reprendre couleurs, gras, italique et alignement du fichier (ASS) au lieu du style de l'utilisateur.
    pub respect_file_style: bool,
}

impl Default for SubtitleStyle {
    fn default() -> Self {
        Self {
            size: DEFAULT_SUBTITLE_SIZE,
            color: SubtitleTextColor::White,
            fill: SubtitleFill::Translucent,
            back: SubtitleBackColor::Black,
            position: SubtitlePosition::Bottom,
            margin: DEFAULT_SUBTITLE_MARGIN,
            respect_file_style: false,
        }
    }
}

impl SubtitleStyle {
    /// Contraste du texte contre le **pire fond possible** : l'image derrière est supposée toute blanche, puis toute
    /// noire, la couleur du fond étant composée avec son opacité. Rend (sur blanc, sur noir) ; chacun doit atteindre 4,5
    /// pour 1 (CT7).
    pub fn worst_case_contrast(&self) -> (f64, f64) {
        let text = relative_luminance(self.color.rgb());
        let back = self.back.rgb();
        let alpha = f64::from(self.fill.alpha());
        let over = |backdrop: f64| {
            let channel = |c: u8| f64::from(c) * alpha + backdrop * 255.0 * (1.0 - alpha);
            let mixed = back.map(|c| channel(c).round().clamp(0.0, 255.0) as u8);
            let bg = relative_luminance(mixed);
            (text.max(bg) + 0.05) / (text.min(bg) + 0.05)
        };
        (over(1.0), over(0.0))
    }

    /// Le texte reste lisible contre le pire fond possible (au moins 4,5 pour 1 des deux côtés).
    pub fn is_readable(&self) -> bool {
        let (on_white, on_black) = self.worst_case_contrast();
        on_white >= 4.5 && on_black >= 4.5
    }
}

fn relative_luminance(rgb: [u8; 3]) -> f64 {
    let linear = |c: u8| {
        let c = f64::from(c) / 255.0;
        if c <= 0.03928 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * linear(rgb[0]) + 0.7152 * linear(rgb[1]) + 0.0722 * linear(rgb[2])
}

/// Codes « bibliographiques » ISO 639-2 (les MKV les écrivent souvent) et leur équivalent « terminologique ».
const BIBLIOGRAPHIC_CODES: [(&[u8; 3], &[u8; 3]); 20] = [
    (b"alb", b"sqi"),
    (b"arm", b"hye"),
    (b"baq", b"eus"),
    (b"bur", b"mya"),
    (b"chi", b"zho"),
    (b"cze", b"ces"),
    (b"dut", b"nld"),
    (b"fre", b"fra"),
    (b"geo", b"kat"),
    (b"ger", b"deu"),
    (b"gre", b"ell"),
    (b"ice", b"isl"),
    (b"mac", b"mkd"),
    (b"mao", b"mri"),
    (b"may", b"msa"),
    (b"per", b"fas"),
    (b"rum", b"ron"),
    (b"slo", b"slk"),
    (b"tib", b"bod"),
    (b"wel", b"cym"),
];

/// Codes qui ne désignent aucune langue : indéterminée, multiple, sans contenu linguistique, non codée.
const NOT_A_LANGUAGE: [&[u8; 3]; 4] = [b"und", b"mul", b"zxx", b"mis"];

/// Langue de sous-titres : un code ISO 639-2 de trois lettres minuscules, normalisé ; jamais un texte libre.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubtitleLanguage([u8; 3]);

impl SubtitleLanguage {
    pub const FRENCH: Self = Self(*b"fra");
    pub const ENGLISH: Self = Self(*b"eng");
    pub const JAPANESE: Self = Self(*b"jpn");
    pub const GERMAN: Self = Self(*b"deu");
    pub const SPANISH: Self = Self(*b"spa");
    pub const ITALIAN: Self = Self(*b"ita");
    /// Les six langues que le panneau propose.
    pub const ALL: [SubtitleLanguage; 6] =
        [Self::FRENCH, Self::ENGLISH, Self::JAPANESE, Self::GERMAN, Self::SPANISH, Self::ITALIAN];

    /// Le code de trois lettres minuscules.
    pub fn code(&self) -> &str {
        std::str::from_utf8(&self.0).unwrap_or_default()
    }

    /// `None` pour tout ce qui n'est pas trois lettres minuscules désignant une langue ; `fre` donne `fra`.
    pub fn from_code(code: &str) -> Option<Self> {
        let bytes = <[u8; 3]>::try_from(code.as_bytes()).ok()?;
        if !bytes.iter().all(u8::is_ascii_lowercase) || NOT_A_LANGUAGE.contains(&&bytes) {
            return None;
        }
        let normalized = BIBLIOGRAPHIC_CODES.iter().find(|(from, _)| **from == bytes).map_or(bytes, |(_, to)| **to);
        Some(Self(normalized))
    }
}

/// Type de piste de sous-titres retenu, d'après les marques du conteneur.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubtitleKind {
    /// Piste complète : ni « Forcés » ni « SDH ».
    #[default]
    Full,
    Forced,
    Sdh,
}

impl SubtitleKind {
    const ALL: [SubtitleKind; 3] = [Self::Full, Self::Forced, Self::Sdh];

    fn name(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Forced => "forced",
            Self::Sdh => "sdh",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.name() == name)
    }
}

/// Dernier choix de sous-titres retenu ; la langue est [`Preferences::subtitle_language`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubtitleChoice {
    pub kind: SubtitleKind,
    /// `false` : « Désactivés » a été choisi.
    pub shown: bool,
}

/// Réglages de l'utilisateur. Aucun chemin de média ni nom de fichier vidéo (C31) ; seul le dossier choisi
/// volontairement par l'utilisateur pour ses captures d'image peut être retenu (`capture_dir`), et son `Debug`
/// ne l'expose jamais (C29).
#[derive(Clone, PartialEq, Eq)]
pub struct Preferences {
    pub language: Language,
    pub theme: Theme,
    pub color_matrix: ColorChoice,
    /// Reprise de lecture (activée par défaut, décision du 2026-12-10).
    pub resume: bool,
    /// Fichiers récents (activés par défaut, décision du 2026-12-10).
    pub recents: bool,
    /// Volume de sortie conservé d'une ouverture à l'autre, en pour cent (0 à 100). Le muet n'est pas conservé.
    pub volume: u8,
    /// Mode privé : rien n'est écrit pendant la session. Il vaut `true` au démarrage seulement si le fichier
    /// a été édité à la main : une session privée n'écrit rien, donc n'écrit jamais `true`.
    pub private_mode: bool,
    /// La fenêtre reste au-dessus des autres (sous-lot 2.6, C88).
    pub always_on_top: bool,
    /// Le lecteur s'ouvre en plein écran ; `--fullscreen` y mène aussi (C89).
    pub start_fullscreen: bool,
    /// Aimantation aux bords des écrans et des autres fenêtres lors du déplacement.
    pub magnetic_edges: bool,
    /// Repères de chapitres sur la barre de position et titre dans la bulle de survol (#76, activés par défaut).
    pub show_chapter_markers: bool,
    /// Position et taille retenues à la fermeture, sans case à cocher (D18) ; `None` : le système place la fenêtre.
    /// Le zoom n'est jamais retenu (C105).
    pub window: Option<WindowPlacement>,
    /// Style des sous-titres texte (v3, lot ST.12).
    pub subtitle: SubtitleStyle,
    /// Langue de sous-titres préférée (v3), proposée en tête du menu. `None` : aucune.
    pub subtitle_language: Option<SubtitleLanguage>,
    /// « Retenir mon choix de sous-titres d'un fichier à l'autre » (v4, coché d'office).
    pub remember_subtitles: bool,
    /// Dernier choix retenu (v4) ; `None` : rien n'est affiché d'office.
    pub subtitle_choice: Option<SubtitleChoice>,
    /// Langue audio retenue (v4) ; `None` : la règle du fichier s'applique.
    pub audio_language: Option<SubtitleLanguage>,
    /// « Retenir la langue audio d'un fichier à l'autre » (v4, coché d'office).
    pub remember_audio: bool,
    /// Voix claires (lot Son) : renfort du canal central, désactivé par défaut.
    pub audio_clear_voices: bool,
    /// Renfort des voix claires en dB, de 1 à 9 (défaut 4).
    pub audio_clear_voices_db: u8,
    /// Mode nuit actif (lot Son), désactivé par défaut.
    pub audio_night_mode: bool,
    /// Force du mode nuit, `medium` par défaut.
    pub audio_night_strength: NightStrength,
    /// Égaliseur, « Plat » par défaut.
    pub audio_equalizer: EqualizerSetting,
    /// Pas du décalage audio en ms : 10, 25, 50 ou 100 (défaut 50). Le décalage lui-même n'est jamais retenu.
    pub audio_delay_step_ms: u16,
    /// Même volume pour tous les fichiers (#7) : normalisation EBU R128, activée par défaut.
    pub audio_normalize: bool,
    /// Volume visé en LUFS pour la normalisation (#7), de -23 à -16 (défaut -18).
    pub audio_normalize_target: i8,
    /// Dossier choisi par l'utilisateur pour enregistrer les captures d'image (issue #75). `None` : demandé au premier usage.
    pub capture_dir: Option<std::path::PathBuf>,
}

impl fmt::Debug for Preferences {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Preferences")
            .field("language", &self.language)
            .field("theme", &self.theme)
            .field("color_matrix", &self.color_matrix)
            .field("resume", &self.resume)
            .field("recents", &self.recents)
            .field("volume", &self.volume)
            .field("private_mode", &self.private_mode)
            .field("always_on_top", &self.always_on_top)
            .field("start_fullscreen", &self.start_fullscreen)
            .field("magnetic_edges", &self.magnetic_edges)
            .field("window", &self.window)
            .field("subtitle", &self.subtitle)
            .field("subtitle_language", &self.subtitle_language)
            .field("remember_subtitles", &self.remember_subtitles)
            .field("subtitle_choice", &self.subtitle_choice)
            .field("audio_language", &self.audio_language)
            .field("remember_audio", &self.remember_audio)
            .field("audio_clear_voices", &self.audio_clear_voices)
            .field("audio_clear_voices_db", &self.audio_clear_voices_db)
            .field("audio_night_mode", &self.audio_night_mode)
            .field("audio_night_strength", &self.audio_night_strength)
            .field("audio_equalizer", &self.audio_equalizer)
            .field("audio_delay_step_ms", &self.audio_delay_step_ms)
            .field("audio_normalize", &self.audio_normalize)
            .field("audio_normalize_target", &self.audio_normalize_target)
            .field("has_capture_dir", &self.capture_dir.is_some())
            .finish()
    }
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            language: Language::Auto,
            theme: Theme::Dark,
            color_matrix: ColorChoice::Auto,
            resume: true,
            recents: true,
            volume: 100,
            private_mode: false,
            always_on_top: false,
            start_fullscreen: false,
            magnetic_edges: true,
            show_chapter_markers: true,
            window: None,
            subtitle: SubtitleStyle::default(),
            subtitle_language: None,
            remember_subtitles: true,
            subtitle_choice: None,
            audio_language: None,
            remember_audio: true,
            audio_clear_voices: false,
            audio_clear_voices_db: DEFAULT_AUDIO_CLEAR_VOICES_DB,
            audio_night_mode: false,
            audio_night_strength: NightStrength::Medium,
            audio_equalizer: EqualizerSetting::Flat,
            audio_delay_step_ms: DEFAULT_AUDIO_DELAY_STEP_MS,
            audio_normalize: true,
            audio_normalize_target: DEFAULT_AUDIO_NORMALIZE_TARGET,
            capture_dir: None,
        }
    }
}

/// Raison pour laquelle un fichier de préférences est refusé. Aucune variante ne porte de texte du fichier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrefsFault {
    /// Plus de 16 Kio.
    TooLarge,
    /// Le fichier existe mais n'a pas pu être lu.
    Unreadable,
    /// Pas du texte UTF-8.
    NotText,
    /// Ligne qui n'est pas `clé = valeur` simple, clé ou valeur mal formée, fichier tronqué.
    Malformed,
    /// Clé présente deux fois.
    DuplicateKey,
    /// Aucune ligne `version`.
    VersionMissing,
    /// `version` n'est pas un entier positif.
    VersionInvalid,
    /// Version supérieure à celle du programme (fichier d'une version plus récente) ou inférieure à la plus
    /// ancienne connue.
    VersionOther,
    /// Clé qui n'existe pas dans le schéma.
    UnknownKey,
    /// Valeur du mauvais type ou hors des valeurs permises.
    OutOfRange,
}

impl PrefsFault {
    /// Identifiant stable, utilisable dans un journal ou comme clé de traduction.
    pub const fn code(self) -> &'static str {
        match self {
            Self::TooLarge => "prefs-too-large",
            Self::Unreadable => "prefs-unreadable",
            Self::NotText => "prefs-not-text",
            Self::Malformed => "prefs-malformed",
            Self::DuplicateKey => "prefs-duplicate-key",
            Self::VersionMissing => "prefs-version-missing",
            Self::VersionInvalid => "prefs-version-invalid",
            Self::VersionOther => "prefs-version-other",
            Self::UnknownKey => "prefs-unknown-key",
            Self::OutOfRange => "prefs-out-of-range",
        }
    }
}

impl fmt::Display for PrefsFault {
    /// Message lisible en français, sans rien du contenu du fichier (la traduction vit dans l'interface).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooLarge => "le fichier de préférences est trop gros",
            Self::Unreadable => "le fichier de préférences n'a pas pu être lu",
            Self::NotText => "le fichier de préférences n'est pas du texte",
            Self::Malformed => "le fichier de préférences est mal formé ou tronqué",
            Self::DuplicateKey => "le fichier de préférences répète un réglage",
            Self::VersionMissing => "le fichier de préférences n'indique pas sa version",
            Self::VersionInvalid => "la version du fichier de préférences est illisible",
            Self::VersionOther => "le fichier de préférences vient d'une autre version d'Utsushi",
            Self::UnknownKey => "le fichier de préférences contient un réglage inconnu",
            Self::OutOfRange => "le fichier de préférences contient une valeur hors des bornes",
        })
    }
}

impl std::error::Error for PrefsFault {}

/// Valeur d'une ligne du fichier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Text(String),
    Integer(u64),
    /// Entier précédé de `-` (position de fenêtre à gauche ou au-dessus de l'écran principal).
    Negative(u64),
    Flag(bool),
}

/// Réglages lus mais pas encore validés : ce que reçoit une fonction de migration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawPrefs {
    pairs: Vec<(String, Value)>,
}

impl RawPrefs {
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn set(&mut self, key: &str, value: Value) {
        match self.pairs.iter_mut().find(|(k, _)| k == key) {
            Some(pair) => pair.1 = value,
            None => self.pairs.push((key.to_owned(), value)),
        }
    }

    pub fn remove(&mut self, key: &str) {
        self.pairs.retain(|(k, _)| k != key);
    }

    /// Renomme une clé si elle existe (cas courant d'une migration).
    pub fn rename(&mut self, from: &str, to: &str) {
        if let Some(pair) = self.pairs.iter_mut().find(|(k, _)| k == from) {
            pair.0 = to.to_owned();
        }
    }
}

/// Migration d'une version vers la suivante, **en mémoire** : elle ne touche jamais au fichier.
pub type Migration = fn(&mut RawPrefs);

/// Versions connues et table des migrations : `migrations[i]` fait passer de `oldest + i` à `oldest + i + 1`.
#[derive(Debug, Clone, Copy)]
pub struct Schema<'a> {
    pub current: u32,
    pub oldest: u32,
    pub migrations: &'a [Migration],
}

/// Du lot 1 au lot 2 (C91) : les réglages de fenêtre sont nouveaux et facultatifs, une clé absente prend sa valeur
/// par défaut ; rien d'un fichier v1 n'est renommé ni perdu.
fn migrate_v1_to_v2(_raw: &mut RawPrefs) {}

/// Du lot 2 au lot ST.12 : le style des sous-titres et la langue préférée sont nouveaux et facultatifs (une clé absente
/// prend sa valeur par défaut) ; rien d'un fichier v2 n'est renommé ni perdu, et le fichier n'est pas réécrit.
fn migrate_v2_to_v3(_raw: &mut RawPrefs) {}

/// Des sous-titres retenus : la case et le dernier choix sont nouveaux et facultatifs ; sans choix écrit, la langue
/// préférée d'un fichier v3 reste seulement proposée.
fn migrate_v3_to_v4(_raw: &mut RawPrefs) {}

/// Schéma du programme : version 4, trois migrations (une par version depuis la première).
pub const SCHEMA: Schema<'static> = Schema {
    current: CURRENT_VERSION,
    oldest: OLDEST_VERSION,
    migrations: &[migrate_v1_to_v2, migrate_v2_to_v3, migrate_v3_to_v4],
};

/// Lit et valide un fichier de préférences avec le schéma du programme.
pub fn parse(bytes: &[u8]) -> Result<Preferences, PrefsFault> {
    parse_with(bytes, &SCHEMA)
}

/// Comme [`parse`], avec un schéma donné : sert à éprouver le mécanisme de migration avec une version fictive.
pub fn parse_with(bytes: &[u8], schema: &Schema<'_>) -> Result<Preferences, PrefsFault> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(PrefsFault::TooLarge);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| PrefsFault::NotText)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);

    let version = read_version(text, schema)?;
    let mut raw = read_pairs(text)?;
    for from in version..schema.current {
        let index = usize::try_from(from - schema.oldest).map_err(|_| PrefsFault::VersionOther)?;
        let migrate = schema.migrations.get(index).ok_or(PrefsFault::VersionOther)?;
        migrate(&mut raw);
    }
    raw.set("version", Value::Integer(u64::from(schema.current)));
    build(&raw)
}

/// Étape 1 : la version, et rien d'autre. Un fichier d'une autre version n'est pas interprété.
fn read_version(text: &str, schema: &Schema<'_>) -> Result<u32, PrefsFault> {
    let value = text
        .lines()
        .map(str::trim)
        .find_map(|line| {
            let rest = line.strip_prefix("version")?;
            rest.trim_start().strip_prefix('=')
        })
        .ok_or(PrefsFault::VersionMissing)?;
    let digits = value.trim();
    let valid = !digits.is_empty() && digits.len() <= MAX_INTEGER_DIGITS && digits.bytes().all(|b| b.is_ascii_digit());
    if !valid {
        return Err(PrefsFault::VersionInvalid);
    }
    let version: u64 = digits.parse().map_err(|_| PrefsFault::VersionInvalid)?;
    match u32::try_from(version) {
        Ok(v) if (schema.oldest..=schema.current).contains(&v) => Ok(v),
        _ => Err(PrefsFault::VersionOther),
    }
}

/// Étape 2 : syntaxe stricte, sans interpréter les valeurs.
fn read_pairs(text: &str) -> Result<RawPrefs, PrefsFault> {
    let mut raw = RawPrefs::default();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line.split_once('=').ok_or(PrefsFault::Malformed)?;
        let key = key.trim();
        let valid_key = !key.is_empty()
            && key.len() <= MAX_KEY_LEN
            && key.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if !valid_key {
            return Err(PrefsFault::Malformed);
        }
        if raw.get(key).is_some() {
            return Err(PrefsFault::DuplicateKey);
        }
        let parsed = if key == "capture_dir" {
            read_path_value(value.trim())?
        } else {
            match read_value(value.trim()) {
                Ok(value) => value,
                // Un volume ou un réglage de sous-titres ou d'audio corrompu ne refuse pas tout le fichier : il prend sa valeur par défaut.
                Err(_) if key == "volume" || key.starts_with("subtitle_") || key.starts_with("audio_") => {
                    Value::Text(String::new())
                }
                Err(fault) => return Err(fault),
            }
        };
        raw.pairs.push((key.to_owned(), parsed));
    }
    Ok(raw)
}

/// Longueur maximale (en octets) d'un chemin `capture_dir` dans `preferences.toml`.
const MAX_CAPTURE_DIR_BYTES: usize = 4096;

/// Lit une chaine TOML basique (`"..."`, avec `\\`, `\"`, `\uXXXX`, `\UXXXXXXXX`) ou litterale (`'...'`)
/// pour `capture_dir` ; refuse clairement toute syntaxe invalide ou caractere de controle (jamais d'effacement silencieux).
fn read_path_value(text: &str) -> Result<Value, PrefsFault> {
    if let Some(inner) = text.strip_prefix('\'').and_then(|t| t.strip_suffix('\'')) {
        if inner.is_empty()
            || inner.len() > MAX_CAPTURE_DIR_BYTES
            || inner.contains('\'')
            || inner.chars().any(char::is_control)
        {
            return Err(PrefsFault::Malformed);
        }
        return Ok(Value::Text(inner.to_owned()));
    }
    let Some(inner) = text.strip_prefix('"').and_then(|t| t.strip_suffix('"')) else {
        return Err(PrefsFault::Malformed);
    };
    let mut out = String::with_capacity(inner.len().min(MAX_CAPTURE_DIR_BYTES));
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        let ch = if c == '\\' {
            match chars.next() {
                Some('\\') => '\\',
                Some('"') => '"',
                Some('u') => parse_unicode_escape(&mut chars, 4)?,
                Some('U') => parse_unicode_escape(&mut chars, 8)?,
                _ => return Err(PrefsFault::Malformed),
            }
        } else if c.is_control() {
            return Err(PrefsFault::Malformed);
        } else {
            c
        };
        if ch.is_control() {
            return Err(PrefsFault::Malformed);
        }
        out.push(ch);
        if out.len() > MAX_CAPTURE_DIR_BYTES {
            return Err(PrefsFault::Malformed);
        }
    }
    if out.is_empty() {
        return Err(PrefsFault::Malformed);
    }
    Ok(Value::Text(out))
}

fn parse_unicode_escape(chars: &mut std::str::Chars<'_>, digits: usize) -> Result<char, PrefsFault> {
    let mut code: u32 = 0;
    for _ in 0..digits {
        let hex = chars.next().ok_or(PrefsFault::Malformed)?;
        let val = hex.to_digit(16).ok_or(PrefsFault::Malformed)?;
        code = (code << 4) | val;
    }
    char::from_u32(code).ok_or(PrefsFault::Malformed)
}

fn read_value(text: &str) -> Result<Value, PrefsFault> {
    match text {
        "true" => return Ok(Value::Flag(true)),
        "false" => return Ok(Value::Flag(false)),
        _ => {}
    }
    if let Some(inner) = text.strip_prefix('"').and_then(|t| t.strip_suffix('"')) {
        let valid = inner.len() <= MAX_STRING_LEN
            && inner.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
        return if valid { Ok(Value::Text(inner.to_owned())) } else { Err(PrefsFault::Malformed) };
    }
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let valid = !digits.is_empty() && digits.len() <= MAX_INTEGER_DIGITS && digits.bytes().all(|b| b.is_ascii_digit());
    if !valid {
        return Err(PrefsFault::Malformed);
    }
    let number = digits.parse().map_err(|_| PrefsFault::Malformed)?;
    Ok(if negative { Value::Negative(number) } else { Value::Integer(number) })
}

/// Un entier signé de fenêtre : `n` ou `-n`, au plus [`MAX_WINDOW_COORD`] en valeur absolue.
fn window_coord(value: &Value) -> Result<i32, PrefsFault> {
    let (magnitude, sign) = match value {
        Value::Integer(n) => (*n, 1),
        Value::Negative(n) => (*n, -1),
        _ => return Err(PrefsFault::OutOfRange),
    };
    match i32::try_from(magnitude) {
        Ok(m) if magnitude <= u64::from(MAX_WINDOW_COORD) => Ok(sign * m),
        _ => Err(PrefsFault::OutOfRange),
    }
}

/// Une taille de fenêtre : de 1 à [`MAX_WINDOW_COORD`].
fn window_size(value: &Value) -> Result<u32, PrefsFault> {
    match value {
        Value::Integer(n) if (1..=u64::from(MAX_WINDOW_COORD)).contains(n) => {
            u32::try_from(*n).map_err(|_| PrefsFault::OutOfRange)
        }
        _ => Err(PrefsFault::OutOfRange),
    }
}

/// Position et taille : les quatre clés ensemble ou aucune.
fn window_of(raw: &RawPrefs) -> Result<Option<WindowPlacement>, PrefsFault> {
    let keys = ["window_x", "window_y", "window_w", "window_h"];
    match keys.iter().filter(|key| raw.get(key).is_some()).count() {
        0 => Ok(None),
        4 => {
            let get = |key: &str| raw.get(key).ok_or(PrefsFault::OutOfRange);
            Ok(Some(WindowPlacement {
                x: window_coord(get("window_x")?)?,
                y: window_coord(get("window_y")?)?,
                width: window_size(get("window_w")?)?,
                height: window_size(get("window_h")?)?,
            }))
        }
        _ => Err(PrefsFault::OutOfRange),
    }
}

/// Étape 3 : schéma fermé. Une clé absente prend sa valeur par défaut ; une clé inconnue refuse tout.
fn build(raw: &RawPrefs) -> Result<Preferences, PrefsFault> {
    let mut prefs = Preferences::default();
    for (key, value) in &raw.pairs {
        match (key.as_str(), value) {
            ("version", Value::Integer(_)) => {}
            ("language", Value::Text(t)) => {
                prefs.language = match t.as_str() {
                    "auto" => Language::Auto,
                    "fr" => Language::French,
                    "en" => Language::English,
                    _ => return Err(PrefsFault::OutOfRange),
                };
            }
            ("theme", Value::Text(t)) => {
                prefs.theme = match t.as_str() {
                    "dark" => Theme::Dark,
                    "light" => Theme::Light,
                    "high-contrast" => Theme::HighContrast,
                    _ => return Err(PrefsFault::OutOfRange),
                };
            }
            ("color_matrix", Value::Text(t)) => {
                prefs.color_matrix = match t.as_str() {
                    "auto" => ColorChoice::Auto,
                    "bt601" => ColorChoice::Bt601,
                    "bt709" => ColorChoice::Bt709,
                    _ => return Err(PrefsFault::OutOfRange),
                };
            }
            ("resume", Value::Flag(b)) => prefs.resume = *b,
            ("recents", Value::Flag(b)) => prefs.recents = *b,
            ("volume", Value::Integer(n)) => {
                prefs.volume = u8::try_from((*n).min(100)).unwrap_or(100);
            }
            ("volume", Value::Negative(_)) => prefs.volume = 0,
            ("volume", Value::Text(_) | Value::Flag(_)) => prefs.volume = Preferences::default().volume,
            ("private_mode", Value::Flag(b)) => prefs.private_mode = *b,
            ("always_on_top", Value::Flag(b)) => prefs.always_on_top = *b,
            ("start_fullscreen", Value::Flag(b)) => prefs.start_fullscreen = *b,
            ("magnetic_edges", Value::Flag(b)) => prefs.magnetic_edges = *b,
            ("show_chapter_markers", Value::Flag(b)) => prefs.show_chapter_markers = *b,
            // Style et langue des sous-titres : toute valeur invalide prend la valeur par défaut de sa clé (jamais de refus).
            (
                "subtitle_size"
                | "subtitle_color"
                | "subtitle_background"
                | "subtitle_background_color"
                | "subtitle_position"
                | "subtitle_margin"
                | "subtitle_respect_file_style"
                | "subtitle_language"
                | "subtitle_remember"
                | "subtitle_kind"
                | "subtitle_shown",
                value,
            ) => apply_subtitle_key(&mut prefs, key, value),
            // Réglages audio : toute valeur invalide prend la valeur par défaut de sa clé (jamais de refus).
            (
                "audio_language"
                | "audio_remember"
                | "audio_clear_voices"
                | "audio_clear_voices_db"
                | "audio_night_mode"
                | "audio_night_strength"
                | "audio_delay_step_ms"
                | "audio_normalize"
                | "audio_normalize_target",
                value,
            ) => apply_audio_key(&mut prefs, key, value),
            // Égaliseur : lu après la boucle, le préréglage et les bandes allant ensemble.
            (
                "audio_eq_preset" | "audio_eq_60" | "audio_eq_250" | "audio_eq_1000" | "audio_eq_4000"
                | "audio_eq_12000",
                _,
            ) => {}
            ("capture_dir", Value::Text(t)) if !t.is_empty() => {
                prefs.capture_dir = Some(std::path::PathBuf::from(t));
            }
            ("capture_dir", _) => return Err(PrefsFault::OutOfRange),
            // Position et taille : lues ensemble après la boucle (les quatre ou aucune).
            ("window_x" | "window_y" | "window_w" | "window_h", _) => {}
            (
                "version"
                | "language"
                | "theme"
                | "color_matrix"
                | "resume"
                | "recents"
                | "private_mode"
                | "always_on_top"
                | "start_fullscreen"
                | "magnetic_edges"
                | "show_chapter_markers",
                _,
            ) => {
                return Err(PrefsFault::OutOfRange);
            }
            _ => return Err(PrefsFault::UnknownKey),
        }
    }
    prefs.window = window_of(raw)?;
    prefs.audio_equalizer = equalizer_of(raw);
    prefs.subtitle_choice = choice_of(raw);
    Ok(prefs)
}

/// L'égaliseur : au moindre doute (préréglage inconnu ou absent, gain illisible ou hors bornes) il est « Plat ».
fn equalizer_of(raw: &RawPrefs) -> EqualizerSetting {
    let Some(Value::Text(name)) = raw.get("audio_eq_preset") else { return EqualizerSetting::Flat };
    let mut gains = [0i8; 5];
    for (gain, key) in gains.iter_mut().zip(EQ_BAND_KEYS) {
        let value = match raw.get(key) {
            None => continue,
            Some(Value::Integer(n)) => i8::try_from(*n).ok(),
            Some(Value::Negative(n)) => i8::try_from(*n).ok().map(|n| -n),
            Some(_) => None,
        };
        match value {
            Some(value) if (-MAX_EQ_GAIN_DB..=MAX_EQ_GAIN_DB).contains(&value) => *gain = value,
            _ => return EqualizerSetting::Flat,
        }
    }
    if name == "custom" {
        EqualizerSetting::Custom(gains).normalized()
    } else {
        EqualizerSetting::PRESETS.into_iter().find(|p| p.name() == name).unwrap_or_default()
    }
}

/// Le dernier choix n'existe qu'avec « affichés » ; un type absent ou invalide vaut « complète ».
fn choice_of(raw: &RawPrefs) -> Option<SubtitleChoice> {
    let Some(Value::Flag(shown)) = raw.get("subtitle_shown") else { return None };
    let kind = match raw.get("subtitle_kind") {
        Some(Value::Text(name)) => SubtitleKind::from_name(name).unwrap_or_default(),
        _ => SubtitleKind::default(),
    };
    Some(SubtitleChoice { kind, shown: *shown })
}

/// Une clé de sous-titres : sa valeur si elle est dans les choix fermés ou les bornes, sinon la valeur par défaut.
fn apply_subtitle_key(prefs: &mut Preferences, key: &str, value: &Value) {
    let text = match value {
        Value::Text(t) => Some(t.as_str()),
        _ => None,
    };
    let number = match value {
        Value::Integer(n) => Some(*n),
        _ => None,
    };
    let style = &mut prefs.subtitle;
    let defaults = SubtitleStyle::default();
    match key {
        "subtitle_size" => {
            style.size = number
                .and_then(|n| u8::try_from(n).ok())
                .filter(|n| (MIN_SUBTITLE_SIZE..=MAX_SUBTITLE_SIZE).contains(n))
                .unwrap_or(defaults.size);
        }
        "subtitle_margin" => {
            style.margin = number
                .and_then(|n| u8::try_from(n).ok())
                .filter(|n| *n <= MAX_SUBTITLE_MARGIN)
                .unwrap_or(defaults.margin);
        }
        "subtitle_color" => style.color = text.and_then(SubtitleTextColor::from_name).unwrap_or(defaults.color),
        "subtitle_background" => style.fill = text.and_then(SubtitleFill::from_name).unwrap_or(defaults.fill),
        "subtitle_background_color" => {
            style.back = text.and_then(SubtitleBackColor::from_name).unwrap_or(defaults.back);
        }
        "subtitle_position" => {
            style.position = match text {
                Some("top") => SubtitlePosition::Top,
                _ => defaults.position,
            };
        }
        "subtitle_respect_file_style" => {
            style.respect_file_style = matches!(value, Value::Flag(true));
        }
        "subtitle_language" => prefs.subtitle_language = text.and_then(SubtitleLanguage::from_code),
        "subtitle_remember" => prefs.remember_subtitles = !matches!(value, Value::Flag(false)),
        _ => {}
    }
}

/// Une clé audio : sa valeur si elle est dans les choix fermés, sinon la valeur par défaut.
fn apply_audio_key(prefs: &mut Preferences, key: &str, value: &Value) {
    match key {
        "audio_language" => {
            let text = match value {
                Value::Text(t) => Some(t.as_str()),
                _ => None,
            };
            prefs.audio_language = text.and_then(SubtitleLanguage::from_code);
        }
        "audio_remember" => prefs.remember_audio = !matches!(value, Value::Flag(false)),
        "audio_clear_voices" => prefs.audio_clear_voices = matches!(value, Value::Flag(true)),
        "audio_clear_voices_db" => {
            prefs.audio_clear_voices_db = match value {
                Value::Integer(n) => u8::try_from(*n)
                    .ok()
                    .filter(|n| (MIN_AUDIO_CLEAR_VOICES_DB..=MAX_AUDIO_CLEAR_VOICES_DB).contains(n))
                    .unwrap_or(DEFAULT_AUDIO_CLEAR_VOICES_DB),
                _ => DEFAULT_AUDIO_CLEAR_VOICES_DB,
            };
        }
        "audio_night_mode" => prefs.audio_night_mode = matches!(value, Value::Flag(true)),
        "audio_night_strength" => {
            prefs.audio_night_strength = match value {
                Value::Text(t) => NightStrength::from_name(t).unwrap_or_default(),
                _ => NightStrength::default(),
            };
        }
        "audio_delay_step_ms" => {
            prefs.audio_delay_step_ms = match value {
                Value::Integer(n) => u16::try_from(*n)
                    .ok()
                    .filter(|n| AUDIO_DELAY_STEPS_MS.contains(n))
                    .unwrap_or(DEFAULT_AUDIO_DELAY_STEP_MS),
                _ => DEFAULT_AUDIO_DELAY_STEP_MS,
            };
        }
        "audio_normalize" => prefs.audio_normalize = !matches!(value, Value::Flag(false)),
        "audio_normalize_target" => {
            prefs.audio_normalize_target = match value {
                Value::Negative(n) => i8::try_from(*n)
                    .ok()
                    .map(|n| -n)
                    .filter(|n| (MIN_AUDIO_NORMALIZE_TARGET..=MAX_AUDIO_NORMALIZE_TARGET).contains(n))
                    .unwrap_or(DEFAULT_AUDIO_NORMALIZE_TARGET),
                _ => DEFAULT_AUDIO_NORMALIZE_TARGET,
            };
        }
        _ => {}
    }
}

/// Les lignes des réglages audio qui diffèrent de leur valeur par défaut.
fn audio_lines(prefs: &Preferences) -> String {
    let mut out = String::new();
    if let Some(language) = prefs.audio_language {
        out.push_str(&format!("audio_language = \"{}\"\n", language.code()));
    }
    if !prefs.remember_audio {
        out.push_str("audio_remember = false\n");
    }
    let defaults = Preferences::default();
    if prefs.audio_clear_voices {
        out.push_str("audio_clear_voices = true\n");
    }
    if prefs.audio_clear_voices_db != defaults.audio_clear_voices_db {
        out.push_str(&format!("audio_clear_voices_db = {}\n", prefs.audio_clear_voices_db));
    }
    if prefs.audio_night_mode {
        out.push_str("audio_night_mode = true\n");
    }
    if prefs.audio_night_strength != defaults.audio_night_strength {
        out.push_str(&format!("audio_night_strength = \"{}\"\n", prefs.audio_night_strength.name()));
    }
    // Rien n'est écrit tant que l'égaliseur est plat : une version plus ancienne refuserait ces clés.
    let equalizer = prefs.audio_equalizer.normalized();
    if equalizer != EqualizerSetting::Flat {
        out.push_str(&format!("audio_eq_preset = \"{}\"\n", equalizer.name()));
        if let EqualizerSetting::Custom(gains) = equalizer {
            for (key, gain) in EQ_BAND_KEYS.iter().zip(gains) {
                out.push_str(&format!("{key} = {gain}\n"));
            }
        }
    }
    if prefs.audio_delay_step_ms != defaults.audio_delay_step_ms {
        out.push_str(&format!("audio_delay_step_ms = {}\n", prefs.audio_delay_step_ms));
    }
    if !prefs.audio_normalize {
        out.push_str("audio_normalize = false\n");
    }
    if prefs.audio_normalize_target != defaults.audio_normalize_target {
        out.push_str(&format!("audio_normalize_target = {}\n", prefs.audio_normalize_target));
    }
    out
}

/// Les lignes des réglages de sous-titres qui diffèrent de leur valeur par défaut : un fichier qui n'y a pas touché ne
/// reçoit aucune clé de plus.
fn subtitle_lines(prefs: &Preferences) -> String {
    let (style, defaults) = (prefs.subtitle, SubtitleStyle::default());
    let mut out = String::new();
    if style.size != defaults.size {
        out.push_str(&format!("subtitle_size = {}\n", style.size));
    }
    if style.color != defaults.color {
        out.push_str(&format!("subtitle_color = \"{}\"\n", style.color.name()));
    }
    if style.fill != defaults.fill {
        out.push_str(&format!("subtitle_background = \"{}\"\n", style.fill.name()));
    }
    if style.back != defaults.back {
        out.push_str(&format!("subtitle_background_color = \"{}\"\n", style.back.name()));
    }
    if style.position != defaults.position {
        out.push_str("subtitle_position = \"top\"\n");
    }
    if style.margin != defaults.margin {
        out.push_str(&format!("subtitle_margin = {}\n", style.margin));
    }
    if style.respect_file_style {
        out.push_str("subtitle_respect_file_style = true\n");
    }
    if let Some(language) = prefs.subtitle_language {
        out.push_str(&format!("subtitle_language = \"{}\"\n", language.code()));
    }
    if !prefs.remember_subtitles {
        out.push_str("subtitle_remember = false\n");
    }
    if let Some(choice) = prefs.subtitle_choice {
        out.push_str(&format!("subtitle_kind = \"{}\"\nsubtitle_shown = {}\n", choice.kind.name(), choice.shown));
    }
    out
}

/// Ligne `capture_dir = "..."` echappee si un dossier est retenu et encodable en UTF-8 sans caractere de controle.
fn capture_dir_line(prefs: &Preferences) -> String {
    let Some(dir) = prefs.capture_dir.as_ref() else {
        return String::new();
    };
    let Some(raw) = dir.to_str() else {
        return String::new();
    };
    if raw.is_empty() || raw.len() > MAX_CAPTURE_DIR_BYTES || raw.chars().any(char::is_control) {
        return String::new();
    }
    let mut escaped = String::with_capacity(raw.len());
    for c in raw.chars() {
        match c {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            other => escaped.push(other),
        }
    }
    format!("capture_dir = \"{escaped}\"\n")
}

/// Texte du fichier pour ces réglages (relisible par [`parse`]).
pub fn render(prefs: &Preferences) -> String {
    render_with(prefs, CURRENT_VERSION)
}

/// Comme [`render`], avec le numéro de version du schéma utilisé (voir [`Schema`]).
pub fn render_with(prefs: &Preferences, version: u32) -> String {
    let language = match prefs.language {
        Language::Auto => "auto",
        Language::French => "fr",
        Language::English => "en",
    };
    let theme = match prefs.theme {
        Theme::Dark => "dark",
        Theme::Light => "light",
        Theme::HighContrast => "high-contrast",
    };
    let matrix = match prefs.color_matrix {
        ColorChoice::Auto => "auto",
        ColorChoice::Bt601 => "bt601",
        ColorChoice::Bt709 => "bt709",
    };
    let subtitles = subtitle_lines(prefs);
    let audio = audio_lines(prefs);
    let capture = capture_dir_line(prefs);
    let window = prefs.window.filter(|w| w.in_bounds()).map_or_else(String::new, |w| {
        format!("window_x = {}\nwindow_y = {}\nwindow_w = {}\nwindow_h = {}\n", w.x, w.y, w.width, w.height)
    });
    let chapter_markers = if prefs.show_chapter_markers { "" } else { "show_chapter_markers = false\n" };
    format!(
        "# Preferences d'Utsushi. Ce fichier ne contient aucun chemin ni nom de fichier.\n\
         version = {version}\n\
         language = \"{language}\"\n\
         theme = \"{theme}\"\n\
         color_matrix = \"{matrix}\"\n\
         resume = {}\n\
         recents = {}\n\
         volume = {}\n\
         private_mode = {}\n\
         always_on_top = {}\n\
         start_fullscreen = {}\n\
         magnetic_edges = {}\n\
         {chapter_markers}{window}{subtitles}{audio}{capture}",
        prefs.resume,
        prefs.recents,
        prefs.volume,
        prefs.private_mode,
        prefs.always_on_top,
        prefs.start_fullscreen,
        prefs.magnetic_edges
    )
}
