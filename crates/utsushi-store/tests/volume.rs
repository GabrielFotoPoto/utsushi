//! Mémorisation du volume : préférences v2 (`volume`), valeur absente ou invalide, écriture sobre, mode privé.
#![cfg(any(windows, target_os = "macos"))]

mod commun;

use commun::{NOW, TempDir};
use utsushi_store::{Preferences, Store, Theme};

#[test]
fn given_volume_40_when_store_reopens_then_volume_is_kept_and_muted_is_not_written() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    assert_eq!(store.preferences().volume, 100, "volume par défaut");
    store.acknowledge_first_use().expect("« Compris »");
    assert_eq!(store.remember_volume(40), Ok(true));
    drop(store);

    let reopened = Store::open(dir.path(), NOW);
    assert_eq!(reopened.preferences().volume, 40);
    let text = String::from_utf8(dir.read("preferences.toml")).expect("texte");
    assert!(text.contains("volume = 40\n"), "{text}");
    assert!(!text.contains("muted"), "le muet n'est pas enregistré : {text}");
}

#[test]
fn given_old_or_invalid_volume_when_store_opens_then_default_or_clamp_without_fault() {
    let cases = [
        ("v2 sans volume", "version = 2\ntheme = \"light\"\n", 100),
        ("v1 sans volume", "version = 1\ntheme = \"light\"\n", 100),
        ("négatif", "version = 2\ntheme = \"light\"\nvolume = -5\n", 0),
        ("trop grand", "version = 2\ntheme = \"light\"\nvolume = 250\n", 100),
        ("texte quoted", "version = 2\ntheme = \"light\"\nvolume = \"du texte\"\n", 100),
        ("texte brut", "version = 2\ntheme = \"light\"\nvolume = du texte\n", 100),
        ("booléen", "version = 2\ntheme = \"light\"\nvolume = true\n", 100),
        ("zéro valide", "version = 2\ntheme = \"light\"\nvolume = 0\n", 0),
    ];
    for (label, text, expected) in cases {
        let dir = TempDir::new();
        dir.put("preferences.toml", text.as_bytes());
        let store = Store::open(dir.path(), NOW);
        assert_eq!(store.prefs_fault(), None, "{label} : aucune erreur bloquante");
        assert_eq!(store.preferences().volume, expected, "{label}");
        assert_eq!(store.preferences().theme, Theme::Light, "{label} : les autres réglages restent lus");
    }
}

#[test]
fn given_unchanged_volume_when_remembered_again_then_nothing_is_rewritten() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    store.acknowledge_first_use().expect("« Compris »");
    assert_eq!(store.remember_volume(40), Ok(true));
    let before = dir.read("preferences.toml");
    assert_eq!(store.remember_volume(40), Ok(false), "même valeur : pas de nouvelle écriture");
    assert_eq!(dir.read("preferences.toml"), before);

    let mut prefs = store.preferences().clone();
    prefs.theme = Theme::Light;
    assert_eq!(store.set_preferences(prefs), Ok(utsushi_store::SaveOutcome::Written));
    assert_eq!(store.remember_volume(45), Ok(true));
    let text = String::from_utf8(dir.read("preferences.toml")).expect("texte");
    assert!(text.contains("volume = 45\n") && text.contains("theme = \"light\"\n"), "{text}");
}

#[test]
fn given_private_mode_or_faulty_file_when_volume_changes_then_file_is_untouched() {
    let dir = TempDir::new();
    let original = b"version = 2\nvolume = 40\nprivate_mode = true\n";
    dir.put("preferences.toml", original);
    let mut store = Store::open(dir.path(), NOW);
    assert!(store.is_private());
    assert_eq!(store.remember_volume(55), Ok(false));
    assert_eq!(store.preferences().volume, 55, "appliqué à la session");
    assert_eq!(dir.read("preferences.toml"), original, "mode privé : fichier inchangé");
    assert_eq!(Store::open(dir.path(), NOW).preferences().volume, 40);

    let faulty = TempDir::new();
    let hostile = b"version = 99\n";
    faulty.put("preferences.toml", hostile);
    let mut store = Store::open(faulty.path(), NOW);
    assert_eq!(store.remember_volume(30), Ok(false));
    assert_eq!(faulty.read("preferences.toml"), hostile, "fichier refusé jamais écrasé");
}

#[test]
fn given_default_preferences_when_rendered_then_volume_100_is_present() {
    let text = utsushi_store::prefs::render(&Preferences::default());
    assert!(text.contains("volume = 100\n"), "{text}");
}
