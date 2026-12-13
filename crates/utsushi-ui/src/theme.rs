//! Thèmes intégrés (D8, C22) : trois fichiers de jetons TOML compilés dans le binaire (sombre, clair, contraste
//! élevé). Un thème est **une donnée** : jetons typés, bornés, validés, jamais de code exécutable. Le chargement
//! d'un thème fourni par l'utilisateur est hors lot 1.
//!
//! Le lecteur est un sous-ensemble strict de TOML (tables `[colors]` et `[sizes]`, clés `nom = "texte"` ou
//! `nom = entier`, commentaires de ligne entière) écrit à la main : zéro dépendance de plus, et la surface
//! d'analyse reste minimale. Tout ce qui n'est pas dans le schéma est refusé (clé inconnue, doublon, table
//! inconnue, valeur hors bornes, ligne illisible).

use std::fmt;

/// Taille maximale d'un fichier de thème : au-delà, refus avant toute analyse (comme S3).
pub const MAX_BYTES: usize = 16 * 1024;
/// Version du schéma lue par ce programme.
pub const SCHEMA: u32 = 1;

/// Contraste minimal du texte et de son fond (C22).
pub const MIN_TEXT_CONTRAST: f32 = 4.5;
/// Contraste minimal d'un élément graphique (anneau de focus, accent, bordure) et de son fond (C22).
pub const MIN_GRAPHIC_CONTRAST: f32 = 3.0;

/// Couleur RVB 8 bits, opaque (la transparence fausserait le contraste).
pub type Rgb = [u8; 3];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ThemeId {
    #[default]
    Dark,
    Light,
    HighContrast,
}

impl ThemeId {
    pub const ALL: [ThemeId; 3] = [ThemeId::Dark, ThemeId::Light, ThemeId::HighContrast];

    fn source(self) -> &'static str {
        match self {
            ThemeId::Dark => include_str!("../themes/sombre.toml"),
            ThemeId::Light => include_str!("../themes/clair.toml"),
            ThemeId::HighContrast => include_str!("../themes/contraste-eleve.toml"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Colors {
    pub background: Rgb,
    pub surface: Rgb,
    pub surface_raised: Rgb,
    pub text: Rgb,
    pub text_muted: Rgb,
    pub accent: Rgb,
    pub on_accent: Rgb,
    pub focus: Rgb,
    pub border: Rgb,
    pub error: Rgb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sizes {
    pub font_size: u32,
    pub radius: u32,
    pub spacing: u32,
    pub control_height: u32,
    pub focus_width: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    pub name: String,
    pub colors: Colors,
    pub sizes: Sizes,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ThemeError {
    TooLarge,
    Unreadable { line: usize },
    UnknownTable { line: usize },
    UnknownKey { line: usize },
    DuplicateKey { line: usize },
    BadValue { key: &'static str },
    OutOfBounds { key: &'static str },
    Missing(&'static str),
    Schema(u32),
    Contrast { pair: &'static str, ratio: f32, required: f32 },
}

impl fmt::Display for ThemeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ThemeError::TooLarge => write!(f, "le fichier de thème dépasse {MAX_BYTES} octets"),
            ThemeError::Unreadable { line } => write!(f, "ligne {line} illisible"),
            ThemeError::UnknownTable { line } => write!(f, "ligne {line} : table inconnue"),
            ThemeError::UnknownKey { line } => write!(f, "ligne {line} : clé inconnue"),
            ThemeError::DuplicateKey { line } => write!(f, "ligne {line} : clé répétée"),
            ThemeError::BadValue { key } => write!(f, "valeur invalide pour « {key} »"),
            ThemeError::OutOfBounds { key } => write!(f, "valeur hors bornes pour « {key} »"),
            ThemeError::Missing(key) => write!(f, "clé manquante : « {key} »"),
            ThemeError::Schema(version) => write!(f, "schéma {version} non pris en charge (attendu {SCHEMA})"),
            ThemeError::Contrast { pair, ratio, required } => {
                write!(f, "contraste insuffisant pour {pair} : {ratio:.2} pour 1 (au moins {required:.1})")
            }
        }
    }
}

impl std::error::Error for ThemeError {}

impl Theme {
    /// Le thème intégré, lu **et** validé (schéma, bornes, contrastes). Le programme refuse de démarrer si l'un
    /// des trois échoue (C22) : voir [`Theme::validate_builtin`].
    pub fn builtin(id: ThemeId) -> Result<Theme, ThemeError> {
        let theme = Theme::parse(id.source())?;
        theme.check_contrast()?;
        Ok(theme)
    }

    /// Vérifie les trois thèmes intégrés : à appeler au démarrage, avant d'ouvrir une fenêtre.
    pub fn validate_builtin() -> Result<(), (ThemeId, ThemeError)> {
        ThemeId::ALL.into_iter().try_for_each(|id| Theme::builtin(id).map(|_| ()).map_err(|e| (id, e)))
    }

    /// Lit un fichier de thème (sans le contrôle de contraste : voir [`Theme::check_contrast`]).
    pub fn parse(text: &str) -> Result<Theme, ThemeError> {
        if text.len() > MAX_BYTES {
            return Err(ThemeError::TooLarge);
        }
        let mut raw = Raw::default();
        let mut table = Table::Root;
        for (index, line) in text.lines().enumerate() {
            let number = index + 1;
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(name) = line.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
                table = match name.trim() {
                    "colors" => Table::Colors,
                    "sizes" => Table::Sizes,
                    _ => return Err(ThemeError::UnknownTable { line: number }),
                };
                continue;
            }
            let (key, value) = line.split_once('=').ok_or(ThemeError::Unreadable { line: number })?;
            raw.set(table, key.trim(), value.trim(), number)?;
        }
        raw.finish()
    }

    /// Contrastes exigés par C22 : 4,5 pour 1 pour le texte, 3 pour 1 pour le focus, l'accent et la bordure.
    pub fn check_contrast(&self) -> Result<(), ThemeError> {
        let c = &self.colors;
        let pairs: [(&'static str, Rgb, Rgb, f32); 11] = [
            ("texte sur fond", c.text, c.background, MIN_TEXT_CONTRAST),
            ("texte sur surface", c.text, c.surface, MIN_TEXT_CONTRAST),
            ("texte sur surface survolée", c.text, c.surface_raised, MIN_TEXT_CONTRAST),
            ("texte atténué sur fond", c.text_muted, c.background, MIN_TEXT_CONTRAST),
            ("texte atténué sur surface", c.text_muted, c.surface, MIN_TEXT_CONTRAST),
            ("texte du bouton principal", c.on_accent, c.accent, MIN_TEXT_CONTRAST),
            ("erreur sur surface", c.error, c.surface, MIN_TEXT_CONTRAST),
            ("accent sur fond", c.accent, c.background, MIN_GRAPHIC_CONTRAST),
            ("anneau de focus sur fond", c.focus, c.background, MIN_GRAPHIC_CONTRAST),
            ("anneau de focus sur surface", c.focus, c.surface, MIN_GRAPHIC_CONTRAST),
            ("bordure sur fond", c.border, c.background, MIN_GRAPHIC_CONTRAST),
        ];
        for (pair, a, b, required) in pairs {
            let ratio = contrast(a, b);
            if ratio < required {
                return Err(ThemeError::Contrast { pair, ratio, required });
            }
        }
        // Le focus doit se distinguer du texte comme de l'accent : jeton distinct (C22).
        if c.focus == c.text || c.focus == c.accent || c.focus == c.border {
            return Err(ThemeError::Contrast {
                pair: "jeton de focus distinct",
                ratio: 1.0,
                required: MIN_GRAPHIC_CONTRAST,
            });
        }
        Ok(())
    }
}

/// Rapport de contraste WCAG 2.x entre deux couleurs (de 1 à 21).
pub fn contrast(a: Rgb, b: Rgb) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

fn luminance(color: Rgb) -> f32 {
    let channel = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * channel(color[0]) + 0.7152 * channel(color[1]) + 0.0722 * channel(color[2])
}

/// `#RRGGBB` seulement.
pub fn parse_color(text: &str) -> Option<Rgb> {
    let hex = text.strip_prefix('#').filter(|h| h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit()))?;
    let byte = |i: usize| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

#[derive(Clone, Copy)]
enum Table {
    Root,
    Colors,
    Sizes,
}

#[derive(Default)]
struct Raw {
    schema: Option<u32>,
    name: Option<String>,
    colors: [Option<Rgb>; 10],
    sizes: [Option<u32>; 5],
}

const COLOR_KEYS: [&str; 10] = [
    "background",
    "surface",
    "surface_raised",
    "text",
    "text_muted",
    "accent",
    "on_accent",
    "focus",
    "border",
    "error",
];
const SIZE_KEYS: [(&str, u32, u32); 5] =
    [("font_size", 10, 40), ("radius", 0, 32), ("spacing", 0, 48), ("control_height", 24, 96), ("focus_width", 1, 8)];

impl Raw {
    fn set(&mut self, table: Table, key: &str, value: &str, line: usize) -> Result<(), ThemeError> {
        match table {
            Table::Root => match key {
                "schema" => {
                    let version = value.parse::<u32>().map_err(|_| ThemeError::BadValue { key: "schema" })?;
                    store(&mut self.schema, version, line)
                }
                "name" => {
                    let name = quoted(value).filter(|n| !n.is_empty() && n.chars().count() <= 40);
                    store(&mut self.name, name.ok_or(ThemeError::BadValue { key: "name" })?.to_owned(), line)
                }
                _ => Err(ThemeError::UnknownKey { line }),
            },
            Table::Colors => {
                let index = COLOR_KEYS.iter().position(|k| *k == key).ok_or(ThemeError::UnknownKey { line })?;
                let color =
                    quoted(value).and_then(parse_color).ok_or(ThemeError::BadValue { key: COLOR_KEYS[index] })?;
                store(&mut self.colors[index], color, line)
            }
            Table::Sizes => {
                let index = SIZE_KEYS.iter().position(|(k, ..)| *k == key).ok_or(ThemeError::UnknownKey { line })?;
                let (name, min, max) = SIZE_KEYS[index];
                let number = value.parse::<u32>().map_err(|_| ThemeError::BadValue { key: name })?;
                if !(min..=max).contains(&number) {
                    return Err(ThemeError::OutOfBounds { key: name });
                }
                store(&mut self.sizes[index], number, line)
            }
        }
    }

    fn finish(self) -> Result<Theme, ThemeError> {
        let schema = self.schema.ok_or(ThemeError::Missing("schema"))?;
        if schema != SCHEMA {
            return Err(ThemeError::Schema(schema));
        }
        let name = self.name.ok_or(ThemeError::Missing("name"))?;
        let color = |i: usize| self.colors[i].ok_or(ThemeError::Missing(COLOR_KEYS[i]));
        let size = |i: usize| self.sizes[i].ok_or(ThemeError::Missing(SIZE_KEYS[i].0));
        Ok(Theme {
            name,
            colors: Colors {
                background: color(0)?,
                surface: color(1)?,
                surface_raised: color(2)?,
                text: color(3)?,
                text_muted: color(4)?,
                accent: color(5)?,
                on_accent: color(6)?,
                focus: color(7)?,
                border: color(8)?,
                error: color(9)?,
            },
            sizes: Sizes {
                font_size: size(0)?,
                radius: size(1)?,
                spacing: size(2)?,
                control_height: size(3)?,
                focus_width: size(4)?,
            },
        })
    }
}

fn store<T>(slot: &mut Option<T>, value: T, line: usize) -> Result<(), ThemeError> {
    if slot.replace(value).is_some() { Err(ThemeError::DuplicateKey { line }) } else { Ok(()) }
}

/// Texte entre guillemets, sans guillemet ni barre oblique inverse à l'intérieur (pas d'échappement à lire).
fn quoted(value: &str) -> Option<&str> {
    let inner = value.strip_prefix('"')?.strip_suffix('"')?;
    (!inner.contains(['"', '\\'])).then_some(inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Le fichier du thème sombre, fins de ligne normalisées (le dépôt peut être extrait en CRLF).
    fn dark() -> String {
        ThemeId::Dark.source().replace("\r\n", "\n")
    }

    #[test]
    fn given_the_three_builtin_themes_when_read_then_they_are_valid_and_named() {
        let names: Vec<_> = ThemeId::ALL.iter().map(|id| Theme::builtin(*id).expect("thème intégré").name).collect();
        assert_eq!(names, ["Sumi Prune sombre", "Sumi Prune clair", "Contraste élevé"]);
        assert!(Theme::validate_builtin().is_ok());
    }

    #[test]
    fn given_the_builtin_themes_when_contrasts_are_computed_then_text_reaches_4_5_and_focus_3() {
        for id in ThemeId::ALL {
            let theme = Theme::builtin(id).unwrap();
            let c = &theme.colors;
            for (a, b) in
                [(c.text, c.background), (c.text, c.surface), (c.text_muted, c.surface), (c.on_accent, c.accent)]
            {
                assert!(contrast(a, b) >= 4.5, "{id:?} {a:?} sur {b:?} : {}", contrast(a, b));
            }
            for (a, b) in [(c.focus, c.background), (c.focus, c.surface), (c.border, c.background)] {
                assert!(contrast(a, b) >= 3.0, "{id:?} {a:?} sur {b:?} : {}", contrast(a, b));
            }
            assert!(c.focus != c.text && c.focus != c.accent, "{id:?} : jeton de focus non distinct");
        }
    }

    /// Direction artistique 2B Prune (papier, encre, indigo) : chaque paire de C22 est vérifiée sur les valeurs du
    /// fichier, texte à 4,5 pour 1 au moins, accent, focus et bordure à 3 pour 1 au moins.
    #[test]
    fn given_the_sumi_prune_themes_when_contrasts_are_computed_then_each_pair_reaches_its_threshold() {
        for id in [ThemeId::Dark, ThemeId::Light] {
            let theme = Theme::builtin(id).unwrap();
            let c = &theme.colors;
            let text = [
                ("texte sur fond", c.text, c.background),
                ("texte sur surface", c.text, c.surface),
                ("texte sur surface relevée", c.text, c.surface_raised),
                ("texte atténué sur fond", c.text_muted, c.background),
                ("texte atténué sur surface", c.text_muted, c.surface),
                ("texte du bouton principal", c.on_accent, c.accent),
                ("erreur sur fond", c.error, c.background),
                ("erreur sur surface", c.error, c.surface),
                ("accent en texte (badge du mode privé) sur fond", c.accent, c.background),
            ];
            for (pair, a, b) in text {
                assert!(contrast(a, b) >= MIN_TEXT_CONTRAST, "{id:?} {pair} : {:.2}", contrast(a, b));
            }
            let graphic = [
                ("accent sur fond", c.accent, c.background),
                ("focus sur fond", c.focus, c.background),
                ("focus sur surface", c.focus, c.surface),
                ("bordure sur fond", c.border, c.background),
            ];
            for (pair, a, b) in graphic {
                assert!(contrast(a, b) >= MIN_GRAPHIC_CONTRAST, "{id:?} {pair} : {:.2}", contrast(a, b));
            }
            assert!(theme.check_contrast().is_ok(), "{id:?}");
        }
    }

    /// Les valeurs par défaut de `ui/theme.slint` (aperçu et tests Slint, avant que le programme pose un thème) sont
    /// celles du thème sombre intégré : ce test dit quand l'un des deux fichiers est retouché sans l'autre.
    #[test]
    fn given_the_slint_defaults_when_compared_to_the_dark_theme_then_every_token_matches() {
        let slint = include_str!("../ui/theme.slint").replace("\r\n", "\n");
        let dark = Theme::builtin(ThemeId::Dark).unwrap();
        let c = &dark.colors;
        let colors = [
            ("background", c.background),
            ("surface", c.surface),
            ("surface-raised", c.surface_raised),
            ("text", c.text),
            ("text-muted", c.text_muted),
            ("accent", c.accent),
            ("on-accent", c.on_accent),
            ("focus", c.focus),
            ("border", c.border),
            ("error", c.error),
        ];
        for (name, rgb) in colors {
            let line = slint
                .lines()
                .find(|l| l.contains(&format!("property <color> {name}:")))
                .unwrap_or_else(|| panic!("jeton {name} absent de theme.slint"));
            let value = line.rsplit(':').next().unwrap_or("").trim().trim_end_matches(';');
            assert_eq!(parse_color(value), Some(rgb), "{name} : theme.slint dit {value}");
        }
        let sizes = [
            ("font-size", dark.sizes.font_size),
            ("radius", dark.sizes.radius),
            ("spacing", dark.sizes.spacing),
            ("control-height", dark.sizes.control_height),
            ("focus-width", dark.sizes.focus_width),
        ];
        for (name, px) in sizes {
            assert!(
                slint.contains(&format!("property <length> {name}: {px}px;")),
                "{name} : theme.slint ne dit pas {px}px"
            );
        }
    }

    #[test]
    fn given_the_high_contrast_theme_when_read_then_it_has_full_borders_and_a_thicker_focus() {
        let hc = Theme::builtin(ThemeId::HighContrast).unwrap();
        let dark = Theme::builtin(ThemeId::Dark).unwrap();
        assert!(contrast(hc.colors.border, hc.colors.background) >= 7.0);
        assert!(hc.sizes.focus_width > dark.sizes.focus_width);
        assert!(hc.sizes.font_size > dark.sizes.font_size);
    }

    #[test]
    fn given_known_pairs_when_contrast_is_computed_then_the_wcag_values_are_found() {
        assert!((contrast([0, 0, 0], [255, 255, 255]) - 21.0).abs() < 0.01);
        assert!((contrast([255, 255, 255], [255, 255, 255]) - 1.0).abs() < 0.001);
        // Symétrique.
        assert!((contrast([10, 20, 30], [200, 210, 220]) - contrast([200, 210, 220], [10, 20, 30])).abs() < 0.001);
    }

    #[test]
    fn given_a_theme_with_low_contrast_when_checked_then_it_is_refused_with_the_pair() {
        let weak = dark().replace("text = \"#f2ecdf\"", "text = \"#2a3139\"");
        let theme = Theme::parse(&weak).unwrap();
        let error = theme.check_contrast().unwrap_err();
        assert!(matches!(error, ThemeError::Contrast { pair: "texte sur fond", .. }), "{error}");
        assert!(error.to_string().contains("contraste insuffisant"), "{error}");
    }

    #[test]
    fn given_a_focus_token_equal_to_the_text_when_checked_then_it_is_refused() {
        let same = dark().replace("focus = \"#ffcf5c\"", "focus = \"#f2ecdf\"");
        let error = Theme::parse(&same).unwrap().check_contrast().unwrap_err();
        assert!(matches!(error, ThemeError::Contrast { pair: "jeton de focus distinct", .. }), "{error}");
    }

    #[test]
    fn given_a_hostile_theme_file_when_parsed_then_each_defect_is_refused() {
        let cases: [(&str, String); 11] = [
            ("trop gros", format!("{}\n# {}", dark(), "x".repeat(MAX_BYTES))),
            ("clé inconnue", dark().replace("radius = 2", "radius = 2\nscript = \"x\"")),
            ("table inconnue", format!("{}\n[exec]\nrun = \"x\"", dark())),
            ("clé répétée", dark().replace("radius = 2", "radius = 2\nradius = 7")),
            ("couleur illisible", dark().replace("#15120f", "rouge")),
            ("couleur transparente", dark().replace("#15120f", "#15120f00")),
            ("taille hors bornes", dark().replace("font_size = 16", "font_size = 400")),
            ("taille négative", dark().replace("radius = 2", "radius = -2")),
            ("schéma futur", dark().replace("schema = 1", "schema = 2")),
            ("clé manquante", dark().replace("border = \"#85796a\"\n", "")),
            ("ligne sans égal", format!("{}\nn'importe quoi", dark())),
        ];
        for (label, text) in cases {
            assert!(Theme::parse(&text).is_err(), "{label} accepté");
        }
        assert_eq!(Theme::parse(&format!("{}\n# {}", dark(), "x".repeat(MAX_BYTES))), Err(ThemeError::TooLarge));
        assert_eq!(Theme::parse(&dark().replace("schema = 1", "schema = 2")), Err(ThemeError::Schema(2)));
    }

    #[test]
    fn given_the_error_of_a_theme_when_displayed_then_it_names_the_key_or_line() {
        let text = dark().replace("font_size = 16", "font_size = 400");
        let message = Theme::parse(&text).unwrap_err().to_string();
        assert!(message.contains("font_size"), "{message}");
    }

    #[test]
    fn given_colors_when_parsed_then_only_opaque_six_digit_hex_is_accepted() {
        assert_eq!(parse_color("#0a1B2c"), Some([10, 27, 44]));
        for bad in ["", "#fff", "0a1b2c", "#0a1b2c0", "#gggggg", "#0a1b2", "# 0a1b2c"] {
            assert_eq!(parse_color(bad), None, "{bad}");
        }
    }
}
