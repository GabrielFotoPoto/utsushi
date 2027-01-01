//! Préférences de l'égaliseur (lot E2) : « Plat » par défaut, rien d'écrit tant que l'égaliseur est plat, et
//! toute valeur abîmée revient à « Plat » sans refuser le fichier ni toucher aux autres réglages.
#![forbid(unsafe_code)]

use utsushi_store::prefs::{self, EqualizerSetting, NightStrength, Preferences, Theme};

fn with_lines(lines: &str) -> Preferences {
    prefs::parse(format!("version = 4\ntheme = \"light\"\naudio_night_mode = true\n{lines}").as_bytes())
        .expect("fichier accepté")
}

#[test]
fn absente_vaut_plat_et_rien_de_neuf_n_est_ecrit() {
    for old in [&b"version = 1\n"[..], b"version = 4\naudio_night_mode = true\n"] {
        let p = prefs::parse(old).expect("fichier ancien");
        assert_eq!(p.audio_equalizer, EqualizerSetting::Flat);
        assert!(!prefs::render(&p).contains("audio_eq"), "{}", prefs::render(&p));
    }
    assert_eq!(Preferences::default().audio_equalizer, EqualizerSetting::Flat);
}

#[test]
fn chaque_reglage_se_relit_tel_quel() {
    for setting in [
        EqualizerSetting::Voice,
        EqualizerSetting::Bass,
        EqualizerSetting::SoftTreble,
        EqualizerSetting::SmallSpeakers,
        EqualizerSetting::Custom([-12, -1, 0, 7, 12]),
    ] {
        let p = Preferences { audio_equalizer: setting, ..Preferences::default() };
        let text = prefs::render(&p);
        assert!(text.contains("audio_eq_preset = "), "{text}");
        assert_eq!(prefs::parse(text.as_bytes()).expect("relu"), p, "{text}");
    }
}

#[test]
fn personnalise_tout_a_zero_vaut_plat_et_n_est_pas_ecrit() {
    let p = Preferences { audio_equalizer: EqualizerSetting::Custom([0; 5]), ..Preferences::default() };
    assert!(!prefs::render(&p).contains("audio_eq"));
    let lu = with_lines("audio_eq_preset = \"custom\"\n");
    assert_eq!(lu.audio_equalizer, EqualizerSetting::Flat);
}

#[test]
fn valeur_abimee_revient_a_plat_sans_perdre_les_autres_reglages() {
    for lines in [
        "audio_eq_preset = \"inconnu\"\n",
        "audio_eq_preset = 3\n",
        "audio_eq_preset = \n",
        "audio_eq_preset = \"custom\"\naudio_eq_60 = 13\n",
        "audio_eq_preset = \"custom\"\naudio_eq_60 = -13\n",
        "audio_eq_preset = \"custom\"\naudio_eq_250 = \"3\"\n",
        "audio_eq_preset = \"custom\"\naudio_eq_60 = 2\naudio_eq_1000 = abc\n",
        "audio_eq_preset = \"custom\"\naudio_eq_4000 = true\n",
        "audio_eq_preset = \"bass\"\naudio_eq_12000 = 99999999999\n",
        "audio_eq_60 = 5\n",
    ] {
        let p = with_lines(lines);
        assert_eq!(p.audio_equalizer, EqualizerSetting::Flat, "{lines}");
        assert_eq!((p.theme, p.audio_night_mode, p.audio_night_strength), (Theme::Light, true, NightStrength::Medium));
    }
}

#[test]
fn personnalise_partiel_les_bandes_absentes_valent_zero() {
    let p = with_lines("audio_eq_preset = \"custom\"\naudio_eq_250 = -4\n");
    assert_eq!(p.audio_equalizer, EqualizerSetting::Custom([0, -4, 0, 0, 0]));
}
