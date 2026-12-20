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

/// Version du fichier de préférences écrite par ce programme.
pub const CURRENT_VERSION: u32 = 2;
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

/// Réglages de l'utilisateur. Aucun chemin ni nom de fichier (C31).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    /// Position et taille retenues à la fermeture, sans case à cocher (D18) ; `None` : le système place la fenêtre.
    /// Le zoom n'est jamais retenu (C105).
    pub window: Option<WindowPlacement>,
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
            window: None,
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

/// Schéma du programme : version 2, une migration (de la version 1).
pub const SCHEMA: Schema<'static> =
    Schema { current: CURRENT_VERSION, oldest: OLDEST_VERSION, migrations: &[migrate_v1_to_v2] };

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
        let parsed = match read_value(value.trim()) {
            Ok(value) => value,
            // Un volume corrompu ne refuse pas tout le fichier : il prend sa valeur par défaut.
            Err(_) if key == "volume" => Value::Text(String::new()),
            Err(fault) => return Err(fault),
        };
        raw.pairs.push((key.to_owned(), parsed));
    }
    Ok(raw)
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
            // Position et taille : lues ensemble après la boucle (les quatre ou aucune).
            ("window_x" | "window_y" | "window_w" | "window_h", _) => {}
            (
                "version" | "language" | "theme" | "color_matrix" | "resume" | "recents" | "private_mode"
                | "always_on_top" | "start_fullscreen" | "magnetic_edges",
                _,
            ) => {
                return Err(PrefsFault::OutOfRange);
            }
            _ => return Err(PrefsFault::UnknownKey),
        }
    }
    prefs.window = window_of(raw)?;
    Ok(prefs)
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
    let window = prefs.window.filter(|w| w.in_bounds()).map_or_else(String::new, |w| {
        format!("window_x = {}\nwindow_y = {}\nwindow_w = {}\nwindow_h = {}\n", w.x, w.y, w.width, w.height)
    });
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
         {window}",
        prefs.resume,
        prefs.recents,
        prefs.volume,
        prefs.private_mode,
        prefs.always_on_top,
        prefs.start_fullscreen,
        prefs.magnetic_edges
    )
}
