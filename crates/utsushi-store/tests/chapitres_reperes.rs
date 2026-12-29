//! Tests du réglage `show_chapter_markers` (#76, lot Navigation L1, critère 5).

use utsushi_store::prefs::{self, Preferences, PrefsFault};

#[test]
fn given_default_preferences_when_read_then_chapter_markers_are_enabled() {
    assert!(Preferences::default().show_chapter_markers);
}

#[test]
fn given_old_prefs_without_show_chapter_markers_when_parsed_then_it_defaults_to_true() {
    let old = "# Preferences\n\
version = 4\n\
language = \"auto\"\n\
theme = \"dark\"\n\
color_matrix = \"auto\"\n\
resume = true\n\
recents = true\n\
volume = 80\n\
private_mode = false\n\
always_on_top = false\n\
start_fullscreen = false\n\
magnetic_edges = true\n";
    let parsed = prefs::parse(old.as_bytes()).expect("ancien preferences.toml sans show_chapter_markers reste valide");
    assert!(parsed.show_chapter_markers);
}

#[test]
fn given_disabled_chapter_markers_when_rendered_and_parsed_then_value_is_retained_and_bad_type_rejected() {
    // Par défaut (true), la clé est omise pour préserver la compatibilité en retour arrière (v4).
    let default_rendered = prefs::render(&Preferences::default());
    assert!(!default_rendered.contains("show_chapter_markers"), "{default_rendered}");

    let disabled = Preferences { show_chapter_markers: false, ..Preferences::default() };
    let rendered = prefs::render(&disabled);
    assert!(rendered.contains("show_chapter_markers = false\n"), "{rendered}");
    let reparsed = prefs::parse(rendered.as_bytes()).expect("relecture valide");
    assert!(!reparsed.show_chapter_markers);

    let bad = rendered.replace("show_chapter_markers = false", "show_chapter_markers = \"yes\"");
    assert_eq!(prefs::parse(bad.as_bytes()), Err(PrefsFault::OutOfRange));
}
