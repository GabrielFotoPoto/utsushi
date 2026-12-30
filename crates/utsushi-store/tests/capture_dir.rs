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
fn capture_dir_aller_retour_accents_antislash_apostrophe_et_debug_muet() {
    let dir = PathBuf::from(r#"C:\Users\ZZ-TEST-O'Connor\Captures "Utsushi"\Été"#);
    let p = Preferences { capture_dir: Some(dir.clone()), ..Preferences::default() };

    let text = prefs::render(&p);
    assert!(text.contains("version = 4\n"), "doit rester en version 4");
    assert!(text.contains("capture_dir = "), "cle ecrite dans preferences.toml");

    let parsed = prefs::parse(text.as_bytes()).expect("aller-retour");
    assert_eq!(parsed.capture_dir, Some(dir));

    // Reinitialise : capture_dir n'est plus ecrit.
    let reset = Preferences::default();
    let reset_text = prefs::render(&reset);
    assert!(reset_text.contains("version = 4\n"));
    assert!(!reset_text.contains("capture_dir"), "capture_dir ne doit pas etre ecrit si None");

    // Critere 9 : Debug ne doit jamais exposer le chemin.
    let dbg = format!("{parsed:?}");
    assert!(!dbg.contains("ZZ-TEST-O'Connor"), "Debug ne doit pas contenir le chemin : {dbg}");
}

#[test]
fn capture_dir_accepte_chaine_litterale_toml_et_echappements_unicode() {
    let literal = "\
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
capture_dir = 'C:\\Users\\ZZ-TEST\\Captures\\Été'\n";
    let parsed_lit = prefs::parse(literal.as_bytes()).expect("chaine litterale TOML");
    assert_eq!(parsed_lit.capture_dir, Some(PathBuf::from(r"C:\Users\ZZ-TEST\Captures\Été")));

    let unicode = b"\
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
capture_dir = \"C:\\\\ZZ-TEST\\\\\\u00c9t\\u00e9\\\\\\U000000e0\"\n";
    let parsed_u = prefs::parse(unicode).expect("echappements unicode \\u et \\U");
    assert_eq!(parsed_u.capture_dir, Some(PathBuf::from("C:\\ZZ-TEST\\Été\\à")));
}

#[test]
fn capture_dir_invalide_est_refuse_clairement_jamais_efface_en_silence() {
    let base = "\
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
magnetic_edges = true\n";
    for bad in [
        "capture_dir = 12345\n",
        "capture_dir = \"\"\n",
        "capture_dir = ''\n",
        "capture_dir = \"C:\\ZZ-TEST\\invalide\"\n",
        "capture_dir = \"\\uZZZZ\"\n",
    ] {
        let mut raw = base.to_string();
        raw.push_str(bad);
        assert_eq!(
            prefs::parse(raw.as_bytes()),
            Err(prefs::PrefsFault::Malformed),
            "valeur invalide doit etre refusee : {bad}"
        );
    }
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
