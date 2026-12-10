//! Thème = données seules (TOML) : jetons typés, bornés, validés, jamais de code exécutable.
use serde::Deserialize;

/// Taille maximale d'un fichier de thème : au-delà, refus avant même l'analyse.
pub const MAX_BYTES: usize = 16 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Theme {
    pub schema: u32,
    pub name: String,
    pub colors: Colors,
    pub sizes: Sizes,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Colors {
    pub background: String,
    pub surface: String,
    pub text: String,
    pub accent: String,
    pub focus_ring: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sizes {
    pub font_size: f32,
    pub radius: f32,
    pub spacing: f32,
    pub control_height: f32,
    pub focus_width: f32,
}

/// Couleur RVB 8 bits, opaque (la transparence n'est pas acceptée : elle fausserait le contraste).
pub type Rgb = [u8; 3];

pub fn parse_color(s: &str) -> Result<Rgb, String> {
    let hex = s
        .strip_prefix('#')
        .filter(|h| h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit()));
    let hex = hex.ok_or_else(|| format!("couleur invalide « {s} » (attendu #RRGGBB)"))?;
    let c = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).expect("hex validé");
    Ok([c(0), c(2), c(4)])
}

/// Rapport de contraste WCAG 2.x entre deux couleurs.
pub fn contrast(a: Rgb, b: Rgb) -> f32 {
    let lum = |c: Rgb| {
        let f = |v: u8| {
            let v = f32::from(v) / 255.0;
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2])
    };
    let (la, lb) = (lum(a), lum(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

fn in_range(name: &str, v: f32, min: f32, max: f32) -> Result<(), String> {
    if v.is_finite() && (min..=max).contains(&v) {
        Ok(())
    } else {
        Err(format!("{name} = {v} hors de [{min}, {max}]"))
    }
}

/// Analyse et valide un thème. Toute erreur le refuse en entier (pas d'application partielle).
pub fn load(text: &str) -> Result<Theme, String> {
    if text.len() > MAX_BYTES {
        return Err(format!(
            "thème trop gros ({} octets, maximum {MAX_BYTES})",
            text.len()
        ));
    }
    let t: Theme = toml::from_str(text).map_err(|e| format!("thème malformé : {}", e.message()))?;
    if t.schema != 1 {
        return Err(format!("schéma {} non pris en charge", t.schema));
    }
    if t.name.is_empty() || t.name.len() > 64 || t.name.chars().any(char::is_control) {
        return Err("nom de thème invalide".into());
    }
    let s = &t.sizes;
    in_range("font_size", s.font_size, 12.0, 48.0)?;
    in_range("radius", s.radius, 0.0, 24.0)?;
    in_range("spacing", s.spacing, 4.0, 32.0)?;
    in_range("control_height", s.control_height, 32.0, 96.0)?;
    in_range("focus_width", s.focus_width, 2.0, 8.0)?;
    let c = &t.colors;
    let [bg, surface, text, accent, ring] =
        [&c.background, &c.surface, &c.text, &c.accent, &c.focus_ring].map(|v| parse_color(v));
    let (bg, surface, text, accent, ring) = (bg?, surface?, text?, accent?, ring?);
    for (what, a, b, min) in [
        ("texte/fond", text, bg, 4.5),
        ("texte/surface", text, surface, 4.5),
        ("accent/surface", accent, surface, 3.0),
        ("focus/fond", ring, bg, 3.0),
    ] {
        let ratio = contrast(a, b);
        if ratio < min {
            return Err(format!(
                "contraste {what} insuffisant : {ratio:.2} (minimum {min})"
            ));
        }
    }
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    const OK: &str = include_str!("../themes/dark.toml");

    #[test]
    fn les_themes_fournis_sont_valides() {
        for t in [
            OK,
            include_str!("../themes/light.toml"),
            include_str!("../themes/high-contrast.toml"),
        ] {
            load(t).expect("thème fourni valide");
        }
    }

    #[test]
    fn refuse_les_themes_rejetes() {
        for (nom, texte, attendu) in [
            ("syntaxe", "name = \"x\"\n[colors\n", "malformé"),
            (
                "cle inconnue (code)",
                &format!("{OK}\nscript = \"calc.exe\"\n"),
                "unknown field",
            ),
            (
                "expression",
                &OK.replace("\"#101418\"", "\"url(javascript:1)\""),
                "couleur invalide",
            ),
            (
                "hors bornes",
                &OK.replace("font_size = 16", "font_size = 4000"),
                "hors de",
            ),
            (
                "nan",
                &OK.replace("font_size = 16", "font_size = nan"),
                "hors de",
            ),
            (
                "contraste",
                &OK.replace("\"#f2f5f8\"", "\"#222a30\""),
                "contraste",
            ),
            (
                "schema",
                &OK.replace("schema = 1", "schema = 2"),
                "non pris en charge",
            ),
            (
                "trop gros",
                &format!("{OK}\n# {}", "x".repeat(MAX_BYTES)),
                "trop gros",
            ),
        ] {
            let e = load(texte).expect_err(nom);
            assert!(e.contains(attendu), "{nom} : {e}");
        }
    }

    #[test]
    fn le_fichier_rejete_ne_modifie_rien() {
        // `load` ne renvoie qu'un Result : l'appelant n'applique que sur Ok.
        assert!(load("").is_err());
    }

    #[test]
    fn contraste_noir_blanc() {
        assert!((contrast([0, 0, 0], [255, 255, 255]) - 21.0).abs() < 0.01);
    }
}
