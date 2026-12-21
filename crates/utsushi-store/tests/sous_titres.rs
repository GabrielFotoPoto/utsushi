//! Préférences v3 (lot ST.12) : style des sous-titres et langue préférée. Critères 12.1 (mémorisation, mode privé), 12.2
//! (CT25 à CT27 : écriture explicite seulement, valeur mal formée), 12.4 (fichier hostile) et 12.5 (migration depuis v2,
//! en mémoire, sans toucher au fichier). Données fictives uniquement.
#![cfg(any(windows, target_os = "macos"))]

mod commun;

use commun::{NOW, TempDir};
use utsushi_store::prefs::{
    self, DEFAULT_SUBTITLE_MARGIN, DEFAULT_SUBTITLE_SIZE, MAX_SUBTITLE_MARGIN, MAX_SUBTITLE_SIZE, MIN_SUBTITLE_SIZE,
    SubtitleBackColor, SubtitleFill, SubtitleLanguage, SubtitlePosition, SubtitleStyle, SubtitleTextColor,
};
use utsushi_store::{Preferences, Store, Theme};

fn v3(extra: &str) -> Vec<u8> {
    format!("version = 3\n{extra}").into_bytes()
}

fn custom_style() -> SubtitleStyle {
    SubtitleStyle {
        size: 75,
        color: SubtitleTextColor::Yellow,
        fill: SubtitleFill::Opaque,
        back: SubtitleBackColor::Navy,
        position: SubtitlePosition::Top,
        margin: 12,
        respect_file_style: true,
    }
}

/// 12.1 GIVEN un style réglé WHEN le lecteur est relancé THEN le même style s'applique ; le fichier relu est identique.
#[test]
fn given_a_custom_style_when_rendered_and_parsed_then_every_field_is_kept() {
    let wanted = Preferences {
        subtitle: custom_style(),
        subtitle_language: Some(SubtitleLanguage::Japanese),
        ..Preferences::default()
    };
    let text = prefs::render(&wanted);
    assert!(text.contains("version = 3\n"), "{text}");
    for line in [
        "subtitle_size = 75\n",
        "subtitle_color = \"yellow\"\n",
        "subtitle_background = \"opaque\"\n",
        "subtitle_background_color = \"navy\"\n",
        "subtitle_position = \"top\"\n",
        "subtitle_margin = 12\n",
        "subtitle_respect_file_style = true\n",
        "subtitle_language = \"jpn\"\n",
    ] {
        assert!(text.contains(line), "{line} absent de :\n{text}");
    }
    assert_eq!(prefs::parse(text.as_bytes()), Ok(wanted));
}

/// Un fichier qui n'a rien changé au style reste sobre : aucune clé de sous-titres (et aucune langue) n'est écrite.
#[test]
fn given_the_default_style_when_rendered_then_no_subtitle_key_is_written() {
    let text = prefs::render(&Preferences::default());
    assert!(!text.contains("subtitle_"), "{text}");
    assert_eq!(prefs::CURRENT_VERSION, 3);
    assert_eq!(prefs::parse(text.as_bytes()), Ok(Preferences::default()));
    let defaults = SubtitleStyle::default();
    assert_eq!((defaults.size, defaults.margin), (DEFAULT_SUBTITLE_SIZE, DEFAULT_SUBTITLE_MARGIN));
    assert_eq!(
        (defaults.color, defaults.fill, defaults.back, defaults.position, defaults.respect_file_style),
        (
            SubtitleTextColor::White,
            SubtitleFill::Translucent,
            SubtitleBackColor::Black,
            SubtitlePosition::Bottom,
            false
        )
    );
}

/// 12.5 GIVEN un fichier v2 WHEN lu THEN migré en mémoire vers v3 (style par défaut, aucune langue), sans toucher au
/// fichier ; un fichier v1 aussi.
#[test]
fn given_v1_and_v2_files_when_the_store_opens_then_they_are_migrated_in_memory_only() {
    for (label, text) in
        [("v2", "version = 2\ntheme = \"light\"\nvolume = 40\n"), ("v1", "version = 1\ntheme = \"light\"\n")]
    {
        let dir = TempDir::new();
        dir.put("preferences.toml", text.as_bytes());
        let store = Store::open(dir.path(), NOW);
        assert_eq!(store.prefs_fault(), None, "{label}");
        assert_eq!(store.preferences().theme, Theme::Light, "{label} : les autres réglages restent lus");
        assert_eq!(store.preferences().subtitle, SubtitleStyle::default(), "{label}");
        assert_eq!(store.preferences().subtitle_language, None, "{label}");
        drop(store);
        assert_eq!(
            dir.read("preferences.toml"),
            text.as_bytes(),
            "{label} : le fichier n'est pas réécrit à la lecture"
        );
    }
}

/// 12.4 / CT27 GIVEN des valeurs hostiles pour les clés de sous-titres WHEN le lecteur démarre THEN la valeur par défaut
/// de chaque clé fautive s'applique, les autres réglages restent lus, aucun plantage et le fichier n'est pas réécrit.
#[test]
fn given_hostile_subtitle_values_when_the_store_opens_then_each_falls_back_to_its_default() {
    let long = "a".repeat(4_000);
    let cases: Vec<(&str, String)> = vec![
        ("taille énorme", "subtitle_size = 9999\n".into()),
        ("taille trop petite", "subtitle_size = 3\n".into()),
        ("taille négative", "subtitle_size = -50\n".into()),
        ("taille texte", "subtitle_size = \"grand\"\n".into()),
        ("taille 11 chiffres", "subtitle_size = 99999999999\n".into()),
        ("couleur hexadécimale", "subtitle_color = #GGGGGG\n".into()),
        ("couleur entre guillemets", "subtitle_color = \"#GGGGGG\"\n".into()),
        ("couleur inconnue", "subtitle_color = \"magenta\"\n".into()),
        ("fond inconnu", "subtitle_background = \"glass\"\nsubtitle_background_color = \"pink\"\n".into()),
        ("position inconnue", "subtitle_position = \"middle\"\n".into()),
        ("marge énorme", "subtitle_margin = 31\n".into()),
        ("respect en texte", "subtitle_respect_file_style = \"oui\"\n".into()),
        ("langue en majuscules", "subtitle_language = \"FR\"\n".into()),
        ("langue avec région", "subtitle_language = \"fr-FR\"\n".into()),
        ("langue inconnue", "subtitle_language = \"xyz\"\n".into()),
        ("langue de 4 000 caractères", format!("subtitle_language = \"{long}\"\n")),
        ("langue avec surcharge BiDi", "subtitle_language = \"\u{202e}\"\n".into()),
        ("langue numérique", "subtitle_language = 42\n".into()),
        ("langue booléenne", "subtitle_language = true\n".into()),
    ];
    for (label, extra) in cases {
        let dir = TempDir::new();
        let text = format!("version = 3\ntheme = \"light\"\nvolume = 40\n{extra}");
        dir.put("preferences.toml", text.as_bytes());
        let store = Store::open(dir.path(), NOW);
        assert_eq!(store.prefs_fault(), None, "{label} : aucune erreur bloquante");
        assert_eq!(store.preferences().subtitle, SubtitleStyle::default(), "{label}");
        assert_eq!(store.preferences().subtitle_language, None, "{label}");
        assert_eq!(store.preferences().theme, Theme::Light, "{label} : les autres réglages restent lus");
        assert_eq!(store.preferences().volume, 40, "{label}");
        drop(store);
        assert_eq!(dir.read("preferences.toml"), text.as_bytes(), "{label} : fichier non réécrit");
    }
}

/// Les bornes valides sont acceptées telles quelles ; une seule clé fautive ne touche pas les autres.
#[test]
fn given_boundary_values_when_parsed_then_they_are_kept_and_a_bad_key_spares_the_others() {
    let parsed = prefs::parse(&v3(&format!(
        "subtitle_size = {MIN_SUBTITLE_SIZE}\nsubtitle_margin = {MAX_SUBTITLE_MARGIN}\nsubtitle_language = \"deu\"\n"
    )))
    .expect("bornes valides");
    assert_eq!((parsed.subtitle.size, parsed.subtitle.margin), (MIN_SUBTITLE_SIZE, MAX_SUBTITLE_MARGIN));
    assert_eq!(parsed.subtitle_language, Some(SubtitleLanguage::German));
    let parsed =
        prefs::parse(&v3(&format!("subtitle_size = {MAX_SUBTITLE_SIZE}\nsubtitle_margin = 0\n"))).expect("bornes");
    assert_eq!((parsed.subtitle.size, parsed.subtitle.margin), (MAX_SUBTITLE_SIZE, 0));

    let mixed = prefs::parse(&v3("subtitle_size = 9999\nsubtitle_color = \"cyan\"\nsubtitle_language = \"eng\"\n"))
        .expect("une clé fautive");
    assert_eq!(mixed.subtitle.size, DEFAULT_SUBTITLE_SIZE);
    assert_eq!(mixed.subtitle.color, SubtitleTextColor::Cyan);
    assert_eq!(mixed.subtitle_language, Some(SubtitleLanguage::English));
}

/// Les six langues proposées et leur code de trois lettres ; rien d'autre.
#[test]
fn given_the_six_languages_when_coded_then_codes_round_trip_and_others_are_refused() {
    for (language, code) in [
        (SubtitleLanguage::French, "fra"),
        (SubtitleLanguage::English, "eng"),
        (SubtitleLanguage::Japanese, "jpn"),
        (SubtitleLanguage::German, "deu"),
        (SubtitleLanguage::Spanish, "spa"),
        (SubtitleLanguage::Italian, "ita"),
    ] {
        assert_eq!(language.code(), code);
        assert_eq!(SubtitleLanguage::from_code(code), Some(language));
    }
    for bad in ["", "fr", "FRA", "fra ", "fre", "zho", "fra\n", "\u{202e}fra"] {
        assert_eq!(SubtitleLanguage::from_code(bad), None, "{bad:?}");
    }
}

/// 12.1 / CT10 / CT25 : un style réglé est écrit hors mode privé, avec le seul changement voulu ; en mode privé, rien.
#[test]
fn given_a_style_change_when_saved_then_it_is_written_only_outside_private_mode() {
    let dir = TempDir::new();
    dir.put("preferences.toml", b"version = 2\ntheme = \"light\"\nvolume = 40\n");
    let mut store = Store::open(dir.path(), NOW);
    let mut prefs = *store.preferences();
    prefs.subtitle_language = Some(SubtitleLanguage::English);
    store.set_preferences(prefs).expect("écriture");
    let text = String::from_utf8(dir.read("preferences.toml")).expect("texte");
    assert!(text.contains("subtitle_language = \"eng\"\n") && text.contains("theme = \"light\"\n"), "{text}");
    assert!(text.contains("volume = 40\n") && text.contains("version = 3\n"), "{text}");
    assert!(!text.contains("subtitle_size") && !text.contains("subtitle_color"), "aucun autre champ ajouté : {text}");
    drop(store);

    let private_dir = TempDir::new();
    private_dir.put("preferences.toml", b"version = 3\nprivate_mode = true\n");
    let before = private_dir.read("preferences.toml");
    let mut store = Store::open(private_dir.path(), NOW);
    let mut prefs = *store.preferences();
    prefs.subtitle = custom_style();
    prefs.subtitle_language = Some(SubtitleLanguage::Spanish);
    let outcome = store.set_preferences(prefs).expect("accepté");
    assert_eq!(outcome, utsushi_store::SaveOutcome::NotWritten(utsushi_store::NotWritten::PrivateMode));
    assert_eq!(store.preferences().subtitle, custom_style(), "appliqué à la session");
    drop(store);
    assert_eq!(private_dir.read("preferences.toml"), before, "mode privé : rien n'est écrit");
}

/// Un fichier de version future (99) est refusé en entier : valeurs par défaut, fichier intact (règle existante).
#[test]
fn given_a_future_version_when_the_store_opens_then_defaults_apply_and_the_file_is_untouched() {
    let dir = TempDir::new();
    let text = "version = 99\nsubtitle_size = 80\n";
    dir.put("preferences.toml", text.as_bytes());
    let store = Store::open(dir.path(), NOW);
    assert!(store.prefs_fault().is_some());
    assert_eq!(store.preferences().subtitle, SubtitleStyle::default());
    drop(store);
    assert_eq!(dir.read("preferences.toml"), text.as_bytes());
}

/// Une clé `subtitle_*` inconnue refuse le fichier en entier comme toute clé inconnue (schéma fermé) : seules les valeurs
/// des clés connues retombent sur leur défaut.
#[test]
fn given_an_unknown_subtitle_key_when_parsed_then_the_whole_file_is_refused() {
    use utsushi_store::PrefsFault;
    for extra in [
        "subtitle_font = \"serif\"
",
        "subtitle_colour = \"white\"
",
        "subtitle_size_px = 20
",
        "subtitle_ = true
",
        "subtitle_language_2 = \"fra\"
",
    ] {
        assert_eq!(prefs::parse(&v3(extra)), Err(PrefsFault::UnknownKey), "{extra}");
        // Même avec des réglages valides à côté : jamais d'application partielle.
        assert_eq!(
            prefs::parse(&v3(&format!(
                "theme = \"light\"
{extra}"
            ))),
            Err(PrefsFault::UnknownKey),
            "{extra}"
        );
    }
    // Une clé inconnue dont la valeur est invalide n'est pas lue plus loin : le refus reste « clé inconnue ».
    assert_eq!(
        prefs::parse(&v3("subtitle_font = #GGGGGG
")),
        Err(PrefsFault::UnknownKey)
    );

    let dir = TempDir::new();
    let text = "version = 3
theme = \"light\"
subtitle_font = \"serif\"
";
    dir.put("preferences.toml", text.as_bytes());
    let store = Store::open(dir.path(), NOW);
    assert_eq!(store.prefs_fault(), Some(PrefsFault::UnknownKey));
    assert_eq!(*store.preferences(), Preferences::default(), "fichier refusé : valeurs par défaut");
    drop(store);
    assert_eq!(dir.read("preferences.toml"), text.as_bytes(), "le fichier refusé n'est pas réécrit");
}
