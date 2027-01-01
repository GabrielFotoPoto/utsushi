//! C31, C32, C33, C43 : préférences, fichier hostile, réinitialisation, version. Données fictives.
#![cfg(any(windows, target_os = "macos"))]

mod commun;

use commun::{NOW, TempDir};
use std::path::Path;
use utsushi_store::prefs::{self, Migration, RawPrefs, Schema, Value};
use utsushi_store::{ColorChoice, Language, NotWritten, Preferences, PrefsFault, SaveOutcome, Store, Theme};

fn valid(extra: &str) -> Vec<u8> {
    format!("version = 1\n{extra}").into_bytes()
}

// ----- C31 : valeurs par défaut et persistance -----

#[test]
fn c31_premiere_execution_valeurs_par_defaut() {
    let dir = TempDir::new();
    let store = Store::open(dir.path(), NOW);
    let p = store.preferences();
    assert_eq!(p.language, Language::Auto, "langue du système");
    assert_eq!(p.theme, Theme::Dark);
    assert_eq!(p.color_matrix, ColorChoice::Auto);
    assert!(p.resume && p.recents, "reprise et récents activés par défaut");
    assert!(!p.private_mode);
    assert_eq!(*p, Preferences::default());
    assert!(store.first_use_pending());
    assert_eq!(store.prefs_fault(), None);
    assert!(dir.names().is_empty(), "ouvrir ne crée rien");
}

#[test]
fn c31_les_choix_sont_retrouves_au_redemarrage() {
    let dir = TempDir::new();
    let chosen = Preferences {
        language: Language::French,
        theme: Theme::HighContrast,
        color_matrix: ColorChoice::Bt709,
        resume: false,
        recents: false,
        private_mode: false,
        ..Preferences::default()
    };
    let mut store = Store::open(dir.path(), NOW);
    assert_eq!(store.set_preferences(chosen.clone()), Ok(SaveOutcome::Written));
    drop(store);
    let reopened = Store::open(dir.path(), NOW);
    assert_eq!(*reopened.preferences(), chosen);
    assert!(!reopened.first_use_pending(), "le fichier existe : plus la première exécution");
    assert_eq!(dir.names(), ["preferences.toml"], "aucun fichier temporaire ne reste");
}

#[test]
fn c31_chaque_valeur_de_chaque_choix_fait_l_aller_retour() {
    for language in [Language::Auto, Language::French, Language::English] {
        for theme in [Theme::Dark, Theme::Light, Theme::HighContrast] {
            for color_matrix in [ColorChoice::Auto, ColorChoice::Bt601, ColorChoice::Bt709] {
                let p = Preferences {
                    language,
                    theme,
                    color_matrix,
                    resume: language == Language::French,
                    recents: theme == Theme::Light,
                    private_mode: false,
                    ..Preferences::default()
                };
                assert_eq!(prefs::parse(prefs::render(&p).as_bytes()), Ok(p));
            }
        }
    }
}

#[test]
fn c31_mode_prive_aucun_reglage_n_est_ecrit() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    let private = Preferences { private_mode: true, theme: Theme::Light, ..Preferences::default() };
    assert_eq!(store.set_preferences(private), Ok(SaveOutcome::NotWritten(NotWritten::PrivateMode)));
    assert!(store.is_private());
    assert_eq!(store.preferences().theme, Theme::Light, "appliqué en mémoire");
    assert!(dir.names().is_empty(), "rien n'est écrit : {:?}", dir.names());
    assert_eq!(store.acknowledge_first_use(), Ok(SaveOutcome::NotWritten(NotWritten::PrivateMode)));
    assert!(dir.names().is_empty());
}

#[test]
fn c31_mode_prive_un_fichier_existant_n_est_pas_modifie() {
    let dir = TempDir::new();
    let original = valid("theme = \"light\"\nprivate_mode = true\n");
    dir.put("preferences.toml", &original);
    let mut store = Store::open(dir.path(), NOW);
    assert!(store.is_private());
    let changed = Preferences { theme: Theme::Dark, private_mode: true, ..store.preferences().clone() };
    assert_eq!(store.set_preferences(changed), Ok(SaveOutcome::NotWritten(NotWritten::PrivateMode)));
    assert_eq!(dir.read("preferences.toml"), original);
    assert_eq!(dir.names(), ["preferences.toml"]);
}

#[test]
fn c31_sortir_du_mode_prive_ecrit_a_nouveau() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    let private = Preferences { private_mode: true, ..Preferences::default() };
    store.set_preferences(private).expect("mode privé");
    assert_eq!(store.set_preferences(Preferences::default()), Ok(SaveOutcome::Written));
    assert_eq!(dir.names(), ["preferences.toml"]);
}

// ----- C32 : fichier hostile -----

fn hostile_cases() -> Vec<(&'static str, Vec<u8>, PrefsFault)> {
    let mut huge = valid("");
    huge.extend(std::iter::repeat_n(b'#', prefs::MAX_FILE_BYTES));
    vec![
        ("tronqué en pleine valeur", b"version = 1\nlanguage = \"f".to_vec(), PrefsFault::Malformed),
        ("tronqué en pleine clé", b"version = 1\nlang".to_vec(), PrefsFault::Malformed),
        ("plus de 16 Ko", huge, PrefsFault::TooLarge),
        ("clé inconnue (exécutable)", valid("on_start = \"calc\"\n"), PrefsFault::UnknownKey),
        ("valeur avec point (chemin ou commande)", valid("theme = \"calc.exe\"\n"), PrefsFault::Malformed),
        ("langue hors bornes", valid("language = \"zz\"\n"), PrefsFault::OutOfRange),
        ("thème hors bornes", valid("theme = \"neon\"\n"), PrefsFault::OutOfRange),
        ("matrice hors bornes", valid("color_matrix = \"bt2020\"\n"), PrefsFault::OutOfRange),
        ("booléen en texte", valid("resume = \"yes\"\n"), PrefsFault::OutOfRange),
        ("entier à la place du texte", valid("theme = 3\n"), PrefsFault::OutOfRange),
        ("clé en double", valid("theme = \"light\"\ntheme = \"dark\"\n"), PrefsFault::DuplicateKey),
        ("table TOML", valid("[theme]\nname = \"x\"\n"), PrefsFault::Malformed),
        ("commentaire en fin de ligne", valid("theme = \"dark\" # ok\n"), PrefsFault::Malformed),
        ("échappement", valid("theme = \"da\\u0072k\"\n"), PrefsFault::Malformed),
        ("tableau", valid("theme = [\"dark\"]\n"), PrefsFault::Malformed),
        ("ligne sans égal", valid("theme dark\n"), PrefsFault::Malformed),
        ("octets nuls", b"version = 1\n\0\0\0\n".to_vec(), PrefsFault::Malformed),
        ("pas de l'UTF-8", vec![b'v', b'e', 0xff, 0xfe, 0xfd], PrefsFault::NotText),
        ("fichier vide", Vec::new(), PrefsFault::VersionMissing),
    ]
}

#[test]
fn c32_fichier_hostile_valeurs_par_defaut_fichier_intact_rien_enregistre() {
    for (label, bytes, expected) in hostile_cases() {
        let dir = TempDir::new();
        dir.put("preferences.toml", &bytes);
        let mut store = Store::open(dir.path(), NOW);

        assert_eq!(store.prefs_fault(), Some(expected), "{label}");
        assert_eq!(*store.preferences(), Preferences::default(), "{label} : valeurs par défaut");
        assert!(!store.first_use_pending(), "{label} : ce n'est pas une première exécution");

        // Un réglage choisi ensuite ne remplace pas le fichier fautif.
        let wish = Preferences { theme: Theme::Light, ..Preferences::default() };
        assert_eq!(store.set_preferences(wish), Ok(SaveOutcome::NotWritten(NotWritten::FaultyFileKept)), "{label}");
        // Tant que l'utilisateur n'a pas décidé, rien n'est enregistré (comportement le plus protecteur).
        assert_eq!(store.note_opened(Path::new(commun::FILE_A), NOW), Ok(false), "{label}");
        assert_eq!(store.save_position(Path::new(commun::FILE_A), 5, NOW), Ok(false), "{label}");
        assert!(store.recents().is_empty(), "{label}");

        assert_eq!(dir.read("preferences.toml"), bytes, "{label} : fichier fautif écrasé");
        let names = dir.names();
        assert!(names.iter().all(|n| n == "preferences.toml" || n == "utsushi.log"), "{label} : {names:?}");
    }
}

#[test]
fn c32_l_utilisateur_decide_de_remplacer_le_fichier_fautif() {
    let dir = TempDir::new();
    dir.put("preferences.toml", &valid("on_start = \"calc.exe\"\n"));
    let mut store = Store::open(dir.path(), NOW);
    assert!(store.prefs_fault().is_some());
    assert_eq!(store.replace_faulty_preferences(NOW), Ok(SaveOutcome::Written));
    assert_eq!(store.prefs_fault(), None);
    assert_eq!(prefs::parse(&dir.read("preferences.toml")), Ok(Preferences::default()));
    assert_eq!(store.note_opened(Path::new(commun::FILE_A), NOW), Ok(true), "l'enregistrement reprend");
}

#[test]
fn c32_exactement_16_ko_est_accepte() {
    let dir = TempDir::new();
    let mut bytes = valid("theme = \"light\"\n");
    bytes.extend(std::iter::repeat_n(b'#', prefs::MAX_FILE_BYTES - bytes.len()));
    assert_eq!(bytes.len(), prefs::MAX_FILE_BYTES);
    dir.put("preferences.toml", &bytes);
    let store = Store::open(dir.path(), NOW);
    assert_eq!(store.prefs_fault(), None);
    assert_eq!(store.preferences().theme, Theme::Light);
}

#[test]
fn c32_un_fichier_qui_est_un_dossier_est_refuse_sans_planter() {
    let dir = TempDir::new();
    std::fs::create_dir_all(dir.file("preferences.toml")).expect("dossier piège");
    let store = Store::open(dir.path(), NOW);
    assert_eq!(store.prefs_fault(), Some(PrefsFault::Unreadable));
    assert_eq!(*store.preferences(), Preferences::default());
}

#[test]
fn c32_le_message_ne_reprend_rien_du_fichier() {
    let dir = TempDir::new();
    dir.put("preferences.toml", &valid("ZZ-TEST-secret = \"C:\\\\Users\\\\ZZ-TEST\\\\film.mp4\"\n"));
    let store = Store::open(dir.path(), NOW);
    let fault = store.prefs_fault().expect("refusé");
    for text in [fault.to_string(), format!("{fault:?}"), fault.code().to_owned()] {
        assert!(!text.contains("ZZ-TEST") && !text.contains("film"), "{text}");
    }
}

#[test]
fn c32_chaque_faute_a_un_message_et_un_code_distincts() {
    let all = [
        PrefsFault::TooLarge,
        PrefsFault::Unreadable,
        PrefsFault::NotText,
        PrefsFault::Malformed,
        PrefsFault::DuplicateKey,
        PrefsFault::VersionMissing,
        PrefsFault::VersionInvalid,
        PrefsFault::VersionOther,
        PrefsFault::UnknownKey,
        PrefsFault::OutOfRange,
    ];
    let mut codes: Vec<_> = all.iter().map(|f| f.code()).collect();
    let mut messages: Vec<_> = all.iter().map(ToString::to_string).collect();
    codes.sort_unstable();
    codes.dedup();
    messages.sort();
    messages.dedup();
    assert_eq!((codes.len(), messages.len()), (all.len(), all.len()));
}

// ----- C33 : réinitialisation -----

#[test]
fn c33_reinitialiser_supprime_le_fichier_et_rend_les_valeurs_par_defaut_sans_redemarrage() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    store
        .set_preferences(Preferences { theme: Theme::Light, language: Language::English, ..Preferences::default() })
        .expect("écriture");
    assert!(dir.exists("preferences.toml"));

    store.reset_preferences(NOW).expect("réinitialisation");

    assert_eq!(*store.preferences(), Preferences::default());
    assert!(!dir.exists("preferences.toml"));
    assert_eq!(*Store::open(dir.path(), NOW).preferences(), Preferences::default());
}

#[test]
fn c33_reinitialiser_sort_aussi_d_un_fichier_refuse() {
    let dir = TempDir::new();
    dir.put("preferences.toml", b"version = 99\n");
    let mut store = Store::open(dir.path(), NOW);
    assert!(store.prefs_fault().is_some());
    store.reset_preferences(NOW).expect("réinitialisation");
    assert_eq!(store.prefs_fault(), None);
    assert!(!dir.exists("preferences.toml"));
    assert_eq!(store.note_opened(Path::new(commun::FILE_A), NOW), Ok(true), "valeurs par défaut : récents actifs");
}

#[test]
fn c33_reinitialiser_sans_fichier_n_est_pas_une_erreur() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    assert_eq!(store.reset_preferences(NOW), Ok(()));
}

// ----- C43 : version des préférences -----

#[test]
fn c43_version_courante_lue_normalement() {
    let dir = TempDir::new();
    dir.put("preferences.toml", &valid("theme = \"light\"\n"));
    let store = Store::open(dir.path(), NOW);
    assert_eq!(store.prefs_fault(), None);
    assert_eq!(store.preferences().theme, Theme::Light);
}

#[test]
fn c43_le_fichier_ecrit_porte_la_version_courante() {
    let text = prefs::render(&Preferences::default());
    assert!(text.lines().any(|l| l == format!("version = {}", prefs::CURRENT_VERSION)), "{text}");
    assert_eq!(prefs::CURRENT_VERSION, 4);
}

#[test]
fn c43_version_absente_non_entiere_ou_inconnue_refus_propre() {
    let cases: [(&str, &[u8], PrefsFault); 11] = [
        ("absente", b"theme = \"dark\"\n", PrefsFault::VersionMissing),
        ("en texte", b"version = \"1\"\n", PrefsFault::VersionInvalid),
        ("décimale", b"version = 1.5\n", PrefsFault::VersionInvalid),
        ("négative", b"version = -1\n", PrefsFault::VersionInvalid),
        ("vide", b"version =\n", PrefsFault::VersionInvalid),
        ("trop de chiffres", b"version = 99999999999\n", PrefsFault::VersionInvalid),
        ("booléenne", b"version = true\n", PrefsFault::VersionInvalid),
        ("zéro (inférieure à la plus ancienne connue)", b"version = 0\n", PrefsFault::VersionOther),
        ("supérieure", b"version = 5\n", PrefsFault::VersionOther),
        ("très supérieure", b"version = 4000000000\n", PrefsFault::VersionOther),
        ("hors des 32 bits", b"version = 5000000000\n", PrefsFault::VersionOther),
    ];
    for (label, bytes, expected) in cases {
        let dir = TempDir::new();
        dir.put("preferences.toml", bytes);
        let mut store = Store::open(dir.path(), NOW);
        assert_eq!(store.prefs_fault(), Some(expected), "{label}");
        assert_eq!(*store.preferences(), Preferences::default(), "{label}");
        store.set_preferences(Preferences { theme: Theme::Light, ..Preferences::default() }).expect("réglage");
        assert_eq!(dir.read("preferences.toml"), bytes, "{label} : fichier écrasé");
    }
}

#[test]
fn c43_une_version_superieure_n_est_pas_lue_plus_loin() {
    // Un fichier d'une version future peut avoir une syntaxe que ce programme ne connaît pas : le refus
    // est « autre version », pas « mal formé » ni « clé inconnue » (rien d'autre n'est lu).
    let future = b"version = 5\n[ui]\ntheme = { name = 'x', accent = [1, 2] }\ncle_future = \"\xE2\x82\xAC\"\n";
    assert_eq!(prefs::parse(future), Err(PrefsFault::VersionOther));
    let message = PrefsFault::VersionOther.to_string();
    assert!(message.contains("autre version"), "{message}");
}

#[test]
fn c43_la_version_peut_suivre_des_commentaires_et_un_bom() {
    assert!(prefs::parse(b"\xEF\xBB\xBF# fichier\n\nversion = 1\n").is_ok());
}

fn legacy_rename_lang(raw: &mut RawPrefs) {
    raw.rename("lang", "language");
}

/// Version 2 -> 3 : l'ancien booléen `dark` devient le thème.
fn legacy_dark_flag(raw: &mut RawPrefs) {
    if raw.get("dark") == Some(&Value::Flag(false)) {
        raw.set("theme", Value::Text("light".to_owned()));
    }
    raw.remove("dark");
}

static MIGRATIONS: [Migration; 2] = [legacy_rename_lang, legacy_dark_flag];
const FICTIVE: Schema<'static> = Schema { current: 3, oldest: 1, migrations: &MIGRATIONS };

#[test]
fn c43_migration_par_saut_de_version_avec_une_version_fictive() {
    let v1 = b"version = 1\nlang = \"fr\"\ndark = false\n";
    let v2 = b"version = 2\nlanguage = \"en\"\ndark = false\n";
    let v3 = b"version = 3\nlanguage = \"fr\"\ntheme = \"high-contrast\"\n";
    let p1 = prefs::parse_with(v1, &FICTIVE).expect("v1 migrée deux fois");
    assert_eq!((p1.language, p1.theme), (Language::French, Theme::Light));
    let p2 = prefs::parse_with(v2, &FICTIVE).expect("v2 migrée une fois");
    assert_eq!((p2.language, p2.theme), (Language::English, Theme::Light));
    let p3 = prefs::parse_with(v3, &FICTIVE).expect("v3 lue telle quelle");
    assert_eq!((p3.language, p3.theme), (Language::French, Theme::HighContrast));
    // Au-delà de la version fictive : refus, comme pour le vrai schéma.
    assert_eq!(prefs::parse_with(b"version = 4\n", &FICTIVE), Err(PrefsFault::VersionOther));
}

#[test]
fn c43_migree_en_memoire_le_fichier_n_est_reecrit_qu_a_la_sauvegarde_voulue() {
    let dir = TempDir::new();
    let v1 = b"version = 1\nlang = \"fr\"\ndark = false\n";
    dir.put("preferences.toml", v1);

    let mut store = Store::open_with_schema(dir.path(), NOW, FICTIVE);
    assert_eq!(store.prefs_fault(), None);
    assert_eq!((store.preferences().language, store.preferences().theme), (Language::French, Theme::Light));
    assert_eq!(dir.read("preferences.toml"), v1, "ouvrir ne réécrit pas le fichier");
    assert_eq!(dir.names(), ["preferences.toml"]);

    store.set_preferences(store.preferences().clone()).expect("sauvegarde voulue");
    let rewritten = dir.read("preferences.toml");
    assert!(String::from_utf8_lossy(&rewritten).contains("version = 3"), "version écrite : celle du schéma");
    let reread = Store::open_with_schema(dir.path(), NOW, FICTIVE);
    assert_eq!(*reread.preferences(), *store.preferences());
}

#[test]
fn c43_version_du_fichier_plus_recente_que_le_schema_est_refusee_sans_ecraser() {
    let dir = TempDir::new();
    let newer = b"version = 4\nlanguage = \"fr\"\n";
    dir.put("preferences.toml", newer);
    let mut store = Store::open_with_schema(dir.path(), NOW, FICTIVE);
    assert_eq!(store.prefs_fault(), Some(PrefsFault::VersionOther));
    store.set_preferences(Preferences::default()).expect("réglage en mémoire");
    assert_eq!(dir.read("preferences.toml"), newer);
}

#[test]
fn c43_une_migration_manquante_dans_la_table_est_un_refus_pas_un_plantage() {
    let short: Schema<'static> = Schema { current: 3, oldest: 1, migrations: &[] };
    assert_eq!(prefs::parse_with(b"version = 1\n", &short), Err(PrefsFault::VersionOther));
}
