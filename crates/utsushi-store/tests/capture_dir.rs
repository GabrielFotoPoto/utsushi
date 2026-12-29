use std::path::PathBuf;
use utsushi_store::prefs::{self, Preferences};
use utsushi_store::{SaveOutcome, Store};

#[test]
fn ancien_preferences_toml_sans_capture_dir_reste_lu() {
    let old = b"\
version = 4\n\
language = \"fr\"\n\
theme = \"dark\"\n\
color_matrix = \"auto\"\n\
resume = true\n\
recents = true\n\
volume = 80\n\
private_mode = false\n\
always_on_top = false\n\
start_fullscreen = false\n\
magnetic_edges = true\n";
    let parsed = prefs::parse(old).expect("ancien fichier lisible");
    assert_eq!(parsed.capture_dir, None);
    assert_eq!(parsed.volume, 80);
}

#[test]
fn capture_dir_aller_retour_avec_echappement_et_debug_muet() {
    let dir = PathBuf::from(r#"C:\Users\ZZ-TEST-User\Captures "Utsushi"\Été"#);
    let p = Preferences { capture_dir: Some(dir.clone()), ..Preferences::default() };

    let text = prefs::render(&p);
    assert!(text.contains("capture_dir = "), "cle ecrite dans preferences.toml");

    let parsed = prefs::parse(text.as_bytes()).expect("aller-retour");
    assert_eq!(parsed.capture_dir, Some(dir));

    // Critere 9 : Debug ne doit jamais exposer le chemin.
    let dbg = format!("{parsed:?}");
    assert!(!dbg.contains("ZZ-TEST-User"), "Debug ne doit pas contenir le chemin : {dbg}");
}

#[test]
fn capture_dir_invalide_retombe_a_none_sans_refuser_le_fichier() {
    let raw = b"\
version = 4\n\
language = \"fr\"\n\
theme = \"dark\"\n\
color_matrix = \"auto\"\n\
resume = true\n\
recents = true\n\
volume = 100\n\
private_mode = false\n\
always_on_top = false\n\
start_fullscreen = false\n\
magnetic_edges = true\n\
capture_dir = 12345\n";
    let parsed = prefs::parse(raw).expect("valeur capture_dir invalide ignoree");
    assert_eq!(parsed.capture_dir, None);
}

#[test]
fn remember_capture_dir_persiste_hors_mode_prive_et_pas_en_mode_prive() {
    let base = std::env::temp_dir().join(format!("ZZ-TEST-utsushi-store-cap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();

    let chosen = base.join("captures");
    let mut store = Store::open(base.clone(), 1_700_000_000);
    let _ = store.acknowledge_first_use().unwrap();
    let outcome = store.set_capture_dir(Some(chosen.clone())).unwrap();
    assert_eq!(outcome, SaveOutcome::Written);
    assert_eq!(store.preferences().capture_dir, Some(chosen.clone()));

    let reopened = Store::open(base.clone(), 1_700_000_010);
    assert_eq!(reopened.preferences().capture_dir, Some(chosen));

    // Mode prive : en memoire uniquement, rien d'ecrit.
    let mut priv_store = Store::open(base.clone(), 1_700_000_020);
    let mut p = priv_store.preferences().clone();
    p.private_mode = true;
    let _ = priv_store.set_preferences(p).unwrap();
    let other = base.join("autre");
    let outcome = priv_store.set_capture_dir(Some(other.clone())).unwrap();
    assert_ne!(outcome, SaveOutcome::Written);
    assert_eq!(priv_store.preferences().capture_dir, Some(other));

    let _ = std::fs::remove_dir_all(&base);
}
