//! Langues de l'interface (sous-lot 1.8, C23, D7). Les textes sont dans `ui/texts.slint` (`@tr`), les traductions
//! dans `translations/<langue>/LC_MESSAGES/utsushi-ui.po`, embarquées à la compilation. Ce module décide **quelle**
//! langue : la langue du système (français ou anglais), l'anglais pour toute autre, et la bascule à chaud.
//!
//! Le français est la langue source des textes : un identifiant sans traduction affiche donc son texte français,
//! jamais un texte vide. Le choix « langue du système » ou « une langue fixe » est un réglage (sous-lot 1.9) ;
//! ici une langue est toujours résolue.

use std::fmt;

/// Une langue de l'interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Language {
    #[default]
    French,
    English,
}

impl Language {
    pub const ALL: [Language; 2] = [Language::French, Language::English];

    /// Le code du dossier de traduction (`translations/<code>/`).
    pub fn code(self) -> &'static str {
        match self {
            Language::French => "fr",
            Language::English => "en",
        }
    }

    /// Le nom de la langue, écrit dans cette langue (sélecteur de langue du sous-lot 1.9).
    pub fn native_name(self) -> &'static str {
        match self {
            Language::French => "Français",
            Language::English => "English",
        }
    }

    /// Lit un code court ou une étiquette de langue (`fr`, `fr-FR`, `en_US`, `FR`) : français ou anglais ;
    /// **toute autre langue, ou une étiquette illisible, donne l'anglais** (C23).
    pub fn from_tag(tag: &str) -> Language {
        let primary = tag.split(['-', '_']).next().unwrap_or("");
        if primary.eq_ignore_ascii_case("fr") { Language::French } else { Language::English }
    }

    /// Lit l'identifiant de langue de Windows (`LANGID`, ex. 0x040C pour fr-FR) : la langue primaire est dans
    /// les dix bits de poids faible (0x0C : français, 0x09 : anglais). Toute autre donne l'anglais (C23).
    pub fn from_langid(langid: u16) -> Language {
        const PRIMARY_MASK: u16 = 0x03ff;
        const PRIMARY_FRENCH: u16 = 0x0c;
        if langid & PRIMARY_MASK == PRIMARY_FRENCH { Language::French } else { Language::English }
    }

    /// Choisit la langue de l'interface : le réglage de l'utilisateur s'il y en a un, sinon celle du système.
    pub fn resolve(setting: Option<Language>, system: Language) -> Language {
        setting.unwrap_or(system)
    }

    /// Bascule les textes de **toutes** les fenêtres de ce fil, sans redémarrage. À appeler après la création de la
    /// première fenêtre (exigence de Slint).
    pub fn apply(self) -> Result<(), LanguageError> {
        slint::select_bundled_translation(self.code()).map_err(|e| LanguageError(e.to_string()))
    }
}

impl fmt::Display for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.native_name())
    }
}

/// La langue n'a pas pu être appliquée (traductions absentes du programme).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageError(String);

impl fmt::Display for LanguageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "langue impossible : {}", self.0)
    }
}

impl std::error::Error for LanguageError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_french_or_english_tags_when_read_then_the_language_is_found_whatever_the_case_and_separator() {
        for tag in ["fr", "FR", "fr-FR", "fr_CA", "Fr-be"] {
            assert_eq!(Language::from_tag(tag), Language::French, "{tag}");
        }
        for tag in ["en", "EN", "en-US", "en_GB"] {
            assert_eq!(Language::from_tag(tag), Language::English, "{tag}");
        }
    }

    #[test]
    fn given_another_or_unreadable_language_when_read_then_english_is_the_fallback() {
        for tag in ["de-DE", "ja", "zh-Hans-CN", "fra", "f", "", "-", "_fr", "français", "\u{0}", "fr\u{0}"] {
            assert_eq!(Language::from_tag(tag), Language::English, "{tag:?}");
        }
        // Un nom de région « fr » ne fait pas une langue française : seule la langue primaire compte.
        assert_eq!(Language::from_tag("de-FR"), Language::English);
    }

    #[test]
    fn given_windows_language_ids_when_read_then_french_variants_are_french_and_the_rest_english() {
        for langid in [0x040c, 0x080c, 0x0c0c, 0x100c, 0x140c, 0x180c, 0x000c] {
            assert_eq!(Language::from_langid(langid), Language::French, "{langid:#06x}");
        }
        for langid in [0x0409, 0x0809, 0x0407, 0x0411, 0x0000, 0xffff, 0x0c00] {
            assert_eq!(Language::from_langid(langid), Language::English, "{langid:#06x}");
        }
    }

    #[test]
    fn given_a_setting_or_not_when_resolved_then_the_setting_wins_and_the_system_is_the_default() {
        assert_eq!(Language::resolve(None, Language::French), Language::French);
        assert_eq!(Language::resolve(None, Language::English), Language::English);
        assert_eq!(Language::resolve(Some(Language::English), Language::French), Language::English);
        assert_eq!(Language::resolve(Some(Language::French), Language::English), Language::French);
    }

    #[test]
    fn given_the_languages_when_listed_then_codes_and_names_are_distinct_and_match_the_translation_folders() {
        let codes: Vec<_> = Language::ALL.iter().map(|l| l.code()).collect();
        assert_eq!(codes, ["fr", "en"]);
        assert_ne!(Language::French.native_name(), Language::English.native_name());
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("translations");
        for language in Language::ALL {
            assert!(folder.join(language.code()).join("LC_MESSAGES/utsushi-ui.po").is_file(), "{language:?}");
        }
    }
}
