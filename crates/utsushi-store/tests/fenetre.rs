//! Sous-lot 2.6 : fenêtre (position, taille, toujours au-dessus, plein écran au démarrage) dans les préférences v2.
//! C87 (rien d'écrit en mode privé), C91 (migration v1 vers v2), C105 (aucune clé de zoom). Données fictives.
#![cfg(any(windows, target_os = "macos"))]

mod commun;

use commun::{NOW, TempDir};
use utsushi_store::prefs::{self, Schema};
use utsushi_store::{Preferences, PrefsFault, Store, WindowPlacement};

fn placement() -> WindowPlacement {
    WindowPlacement { x: -1920, y: 40, width: 1280, height: 720 }
}

// ----- C91 : migration v1 vers v2 -----

#[test]
fn c91_un_fichier_v1_est_lu_sans_perte_par_le_lecteur_v2() {
    let v1 = b"version = 1\nlanguage = \"en\"\ntheme = \"light\"\ncolor_matrix = \"bt709\"\nresume = false\nrecents = true\nprivate_mode = false\n";
    let parsed = prefs::parse(v1).expect("v1 lisible");
    assert_eq!(parsed.language, utsushi_store::Language::English);
    assert_eq!(parsed.theme, utsushi_store::Theme::Light);
    assert_eq!(parsed.color_matrix, utsushi_store::ColorChoice::Bt709);
    assert!(!parsed.resume && parsed.recents && !parsed.private_mode);
    assert!(!parsed.always_on_top && !parsed.start_fullscreen, "les réglages nouveaux prennent leur valeur par défaut");
    assert!(parsed.magnetic_edges, "bords magnétiques activés par défaut lors de la migration v1");
    assert_eq!(parsed.window, None, "aucune position connue : le système place la fenêtre");
}

#[test]
fn c91_le_fichier_v1_n_est_pas_reecrit_avant_un_changement_puis_il_devient_v3() {
    let dir = TempDir::new();
    let v1 = b"version = 1\ntheme = \"light\"\n".to_vec();
    dir.put("preferences.toml", &v1);
    let mut store = Store::open(dir.path(), NOW);
    assert_eq!(store.prefs_fault(), None);
    assert_eq!(dir.read("preferences.toml"), v1, "ouvrir ne réécrit rien");
    assert_eq!(store.remember_window(placement()), Ok(true));
    let text = String::from_utf8(dir.read("preferences.toml")).expect("texte");
    assert!(text.contains("version = 4\n") && text.contains("theme = \"light\"\n"), "{text}");
}

#[test]
fn c91_un_fichier_v2_est_refuse_par_un_lecteur_v1() {
    let v2 = prefs::render(&Preferences::default());
    let v1_reader = Schema { current: 1, oldest: 1, migrations: &[] };
    assert_eq!(prefs::parse_with(v2.as_bytes(), &v1_reader), Err(PrefsFault::VersionOther));
}

#[test]
fn c91_la_version_ecrite_est_la_trois_et_la_plus_ancienne_connue_la_un() {
    assert_eq!((prefs::CURRENT_VERSION, prefs::OLDEST_VERSION), (4, 1));
    assert!(prefs::render(&Preferences::default()).contains("\nversion = 4\n"));
}

// ----- Aller-retour : position négative, deux écrans -----

#[test]
fn la_position_la_taille_et_les_deux_cases_font_l_aller_retour_y_compris_negatives() {
    for (x, y) in [(-1920, 40), (0, 0), (2560, -300), (-1, -1), (i32::from(i16::MAX), i32::from(i16::MIN))] {
        let wanted = Preferences {
            always_on_top: true,
            start_fullscreen: true,
            window: Some(WindowPlacement { x, y, width: 640, height: 420 }),
            ..Preferences::default()
        };
        assert_eq!(prefs::parse(prefs::render(&wanted).as_bytes()), Ok(wanted), "({x}, {y})");
    }
}

#[test]
fn sans_position_retenue_le_fichier_n_ecrit_aucune_cle_de_fenetre() {
    let text = prefs::render(&Preferences::default());
    assert!(!text.contains("window_"), "{text}");
    assert!(
        text.contains("always_on_top = false\n")
            && text.contains("start_fullscreen = false\n")
            && text.contains("magnetic_edges = true\n"),
        "{text}"
    );
}

// ----- Fichiers hostiles ou incomplets (cas d'erreur) -----

fn v2(extra: &str) -> Vec<u8> {
    format!("version = 2\n{extra}").into_bytes()
}

#[test]
fn des_valeurs_de_fenetre_hors_bornes_ou_incompletes_refusent_tout_le_fichier() {
    let full = "window_x = 10\nwindow_y = 10\nwindow_w = 800\nwindow_h = 600\n";
    assert!(prefs::parse(&v2(full)).is_ok(), "le jeu complet est valide");
    let cases: [(&str, String, PrefsFault); 9] = [
        ("largeur seule", "window_w = 800\n".into(), PrefsFault::OutOfRange),
        ("position sans taille", "window_x = 1\nwindow_y = 1\n".into(), PrefsFault::OutOfRange),
        ("largeur nulle", full.replace("window_w = 800", "window_w = 0"), PrefsFault::OutOfRange),
        ("hauteur énorme", full.replace("window_h = 600", "window_h = 4000000000"), PrefsFault::OutOfRange),
        ("x hors bornes", full.replace("window_x = 10", "window_x = 99999999"), PrefsFault::OutOfRange),
        ("y négatif hors bornes", full.replace("window_y = 10", "window_y = -99999999"), PrefsFault::OutOfRange),
        ("taille négative", full.replace("window_w = 800", "window_w = -800"), PrefsFault::OutOfRange),
        ("signe seul", full.replace("window_x = 10", "window_x = -"), PrefsFault::Malformed),
        ("booléen en texte", "always_on_top = \"yes\"\n".into(), PrefsFault::OutOfRange),
    ];
    for (label, extra, fault) in cases {
        assert_eq!(prefs::parse(&v2(&extra)), Err(fault), "{label}");
    }
}

#[test]
fn un_signe_moins_n_ouvre_pas_les_autres_reglages_a_des_valeurs_negatives() {
    assert_eq!(
        prefs::parse(&v2("window_x = -5\nwindow_y = 0\nwindow_w = 800\nwindow_h = 600\ntheme = -1\n")),
        Err(PrefsFault::OutOfRange)
    );
}

// ----- C105 : aucune clé de zoom -----

#[test]
fn c105_aucune_cle_de_zoom_n_existe_dans_les_preferences_v2() {
    for key in ["zoom", "window_zoom", "zoom_level", "pan_x", "window_pan"] {
        assert_eq!(prefs::parse(&v2(&format!("{key} = 150\n"))), Err(PrefsFault::UnknownKey), "{key}");
    }
    let text = prefs::render(&Preferences { window: Some(placement()), ..Preferences::default() });
    assert!(!text.contains("zoom"), "{text}");
}

// ----- C87 : rien n'est écrit en mode privé, ni avant la première utilisation acquittée -----

#[test]
fn c87_en_mode_prive_la_fenetre_deplacee_puis_fermee_n_ecrit_rien() {
    let dir = TempDir::new();
    let original = v2("private_mode = true\n");
    dir.put("preferences.toml", &original);
    let mut store = Store::open(dir.path(), NOW);
    assert!(store.is_private());
    assert_eq!(store.remember_window(placement()), Ok(false));
    assert_eq!(dir.read("preferences.toml"), original, "fichier inchangé");
    assert_eq!(dir.names(), ["preferences.toml"], "aucun autre fichier");
}

#[test]
fn c87_en_mode_prive_sans_fichier_le_dossier_reste_vide() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    store.set_preferences(Preferences { private_mode: true, ..Preferences::default() }).expect("mode privé");
    assert_eq!(store.remember_window(placement()), Ok(false));
    assert!(dir.names().is_empty(), "{:?}", dir.names());
}

#[test]
fn c87_un_fichier_refuse_attend_la_decision_de_l_utilisateur_et_n_est_pas_ecrase() {
    let dir = TempDir::new();
    let hostile = v2("on_start = \"calc\"\n");
    dir.put("preferences.toml", &hostile);
    let mut store = Store::open(dir.path(), NOW);
    assert!(store.prefs_fault().is_some());
    assert_eq!(store.remember_window(placement()), Ok(false));
    assert_eq!(dir.read("preferences.toml"), hostile);
}

#[test]
fn la_premiere_utilisation_non_acquittee_n_ecrit_pas_et_le_message_reste_a_montrer() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    assert!(store.first_use_pending());
    assert_eq!(store.remember_window(placement()), Ok(false));
    assert!(store.first_use_pending(), "fermer la fenêtre n'acquitte pas le message");
    assert!(dir.names().is_empty(), "{:?}", dir.names());
    assert_eq!(store.preferences().window, Some(placement()), "retenue pour la session");
}

#[test]
fn hors_mode_prive_la_fenetre_est_retrouvee_au_redemarrage() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    store.acknowledge_first_use().expect("acquittement");
    assert_eq!(store.remember_window(placement()), Ok(true));
    drop(store);
    let reopened = Store::open(dir.path(), NOW);
    assert_eq!(reopened.preferences().window, Some(placement()));
    assert_eq!(dir.names(), ["preferences.toml"], "aucun fichier temporaire ne reste");
}

#[test]
fn reinitialiser_les_reglages_oublie_la_fenetre() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    store.acknowledge_first_use().expect("acquittement");
    store.remember_window(placement()).expect("écriture");
    store.reset_preferences(NOW).expect("réinitialisation");
    assert_eq!(store.preferences().window, None);
    assert!(!dir.exists("preferences.toml"));
}

#[test]
fn le_fichier_ecrit_ne_contient_ni_chemin_ni_identifiant_d_ecran() {
    let text = prefs::render(&Preferences { window: Some(placement()), ..Preferences::default() });
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let key = line.split('=').next().unwrap_or("").trim();
        assert!(
            [
                "version",
                "language",
                "theme",
                "color_matrix",
                "resume",
                "recents",
                "volume",
                "private_mode",
                "always_on_top",
                "start_fullscreen",
                "magnetic_edges",
                "show_chapter_markers",
                "window_x",
                "window_y",
                "window_w",
                "window_h"
            ]
            .contains(&key),
            "clé inattendue : {key}"
        );
    }
}

#[test]
fn given_v2_prefs_without_magnetic_edges_when_parsed_then_it_defaults_to_true() {
    let old_v2 = b"version = 2\nlanguage = \"fr\"\ntheme = \"dark\"\nalways_on_top = false\nstart_fullscreen = false\n";
    let parsed = prefs::parse(old_v2).expect("v2 sans magnetic_edges reste valide");
    assert!(parsed.magnetic_edges, "migration propre : cochee par defaut");

    let disabled = Preferences { magnetic_edges: false, ..Preferences::default() };
    let rendered = prefs::render(&disabled);
    assert!(rendered.contains("magnetic_edges = false\n"), "{rendered}");
    assert_eq!(prefs::parse(rendered.as_bytes()), Ok(disabled));

    assert_eq!(prefs::parse(&v2("magnetic_edges = \"yes\"\n")), Err(PrefsFault::OutOfRange));
}
