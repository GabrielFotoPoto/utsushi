//! Lot Son : les cinq réglages audio facultatifs dans `preferences.toml` (v4, sans montée de version).

use utsushi_store::prefs::{self, NightStrength, SubtitleBackColor, SubtitleFill, SubtitlePosition, SubtitleTextColor};
use utsushi_store::{
    ColorChoice, Language, Preferences, SubtitleChoice, SubtitleKind, SubtitleLanguage, SubtitleStyle, Theme,
    WindowPlacement,
};

#[test]
fn given_a_v4_file_without_the_audio_keys_when_read_then_other_prefs_are_kept_and_the_five_default() {
    let text = r#"version = 4
language = "fr"
theme = "high-contrast"
color_matrix = "bt709"
resume = false
recents = false
volume = 55
private_mode = false
always_on_top = true
start_fullscreen = true
magnetic_edges = false
window_x = -120
window_y = 40
window_w = 1280
window_h = 720
subtitle_size = 70
subtitle_margin = 12
subtitle_color = "yellow"
subtitle_background = "opaque"
subtitle_background_color = "navy"
subtitle_position = "top"
subtitle_respect_file_style = true
subtitle_language = "eng"
subtitle_remember = false
subtitle_kind = "forced"
subtitle_shown = true
audio_language = "eng"
audio_remember = false
"#;
    let expected = Preferences {
        language: Language::French,
        theme: Theme::HighContrast,
        color_matrix: ColorChoice::Bt709,
        resume: false,
        recents: false,
        volume: 55,
        private_mode: false,
        always_on_top: true,
        start_fullscreen: true,
        magnetic_edges: false,
        show_chapter_markers: true,
        window: Some(WindowPlacement { x: -120, y: 40, width: 1280, height: 720 }),
        subtitle: SubtitleStyle {
            size: 70,
            color: SubtitleTextColor::Yellow,
            fill: SubtitleFill::Opaque,
            back: SubtitleBackColor::Navy,
            position: SubtitlePosition::Top,
            margin: 12,
            respect_file_style: true,
        },
        subtitle_language: Some(SubtitleLanguage::ENGLISH),
        remember_subtitles: false,
        subtitle_choice: Some(SubtitleChoice { kind: SubtitleKind::Forced, shown: true }),
        audio_language: Some(SubtitleLanguage::ENGLISH),
        remember_audio: false,
        capture_dir: None,
        audio_clear_voices: false,
        audio_clear_voices_db: 4,
        audio_night_mode: false,
        audio_night_strength: NightStrength::Medium,
        audio_equalizer: Default::default(),
        audio_delay_step_ms: 50,
        audio_normalize: true,
        audio_normalize_target: -18,
    };
    assert_eq!(prefs::parse(text.as_bytes()), Ok(expected));
}

fn with_lines(extra: &str) -> Preferences {
    let text = format!("version = 4\nvolume = 55\ntheme = \"light\"\n{extra}");
    prefs::parse(text.as_bytes()).expect("une valeur audio invalide ne refuse pas le fichier")
}

#[test]
fn given_invalid_audio_values_when_read_then_only_that_key_falls_back_to_default() {
    let p = with_lines("audio_clear_voices = 1\naudio_clear_voices_db = 9\n");
    assert!(!p.audio_clear_voices);
    assert_eq!(p.audio_clear_voices_db, 9);
    assert_eq!((p.volume, p.theme), (55, Theme::Light));

    let p = with_lines("audio_clear_voices = \"true\"\naudio_night_mode = true\n");
    assert!(!p.audio_clear_voices);
    assert!(p.audio_night_mode);
    assert_eq!(p.volume, 55);

    let p = with_lines("audio_clear_voices_db = 40\naudio_clear_voices = true\n");
    assert_eq!(p.audio_clear_voices_db, 4);
    assert!(p.audio_clear_voices);

    let p = with_lines("audio_clear_voices_db = \"8\"\naudio_night_mode = true\n");
    assert_eq!(p.audio_clear_voices_db, 4);
    assert!(p.audio_night_mode);

    let p = with_lines("audio_night_strength = \"extreme\"\naudio_night_mode = true\n");
    assert_eq!(p.audio_night_strength, NightStrength::Medium);
    assert!(p.audio_night_mode);

    let p = with_lines("audio_night_strength = 3\naudio_delay_step_ms = 100\n");
    assert_eq!(p.audio_night_strength, NightStrength::Medium);
    assert_eq!(p.audio_delay_step_ms, 100);

    let p = with_lines("audio_delay_step_ms = 30\naudio_clear_voices_db = 9\n");
    assert_eq!(p.audio_delay_step_ms, 50);
    assert_eq!(p.audio_clear_voices_db, 9);

    let p = with_lines("audio_delay_step_ms = \"30\"\naudio_night_mode = true\n");
    assert_eq!(p.audio_delay_step_ms, 50);
    assert!(p.audio_night_mode);

    let p = with_lines("audio_delay_step_ms = -10\naudio_clear_voices = true\n");
    assert_eq!(p.audio_delay_step_ms, 50);
    assert!(p.audio_clear_voices);
}

#[test]
fn given_audio_settings_written_when_reread_then_identical_and_defaults_stay_out_of_the_v4_file() {
    let default_text = prefs::render(&Preferences::default());
    assert!(default_text.contains("\nversion = 4\n"), "{default_text}");
    for key in [
        "audio_clear_voices =",
        "audio_clear_voices_db =",
        "audio_night_mode =",
        "audio_night_strength =",
        "audio_delay_step_ms =",
    ] {
        assert!(!default_text.contains(key), "{key} écrit au défaut : {default_text}");
    }
    assert!(!default_text.contains("audio_delay_ms"), "le décalage lui-même n'est jamais écrit");
    assert_eq!(prefs::parse(default_text.as_bytes()), Ok(Preferences::default()));

    let wanted = Preferences {
        volume: 55,
        theme: Theme::Light,
        audio_clear_voices: true,
        audio_clear_voices_db: 9,
        audio_night_mode: true,
        audio_night_strength: NightStrength::Strong,
        audio_delay_step_ms: 100,
        ..Preferences::default()
    };
    let text = prefs::render(&wanted);
    assert!(text.contains("\nversion = 4\n"), "{text}");
    assert!(text.contains("audio_clear_voices = true\n"), "{text}");
    assert!(text.contains("audio_clear_voices_db = 9\n"), "{text}");
    assert!(text.contains("audio_night_mode = true\n"), "{text}");
    assert!(text.contains("audio_night_strength = \"strong\"\n"), "{text}");
    assert!(text.contains("audio_delay_step_ms = 100\n"), "{text}");
    assert_eq!(prefs::parse(text.as_bytes()), Ok(wanted));

    for strength in [NightStrength::Light, NightStrength::Medium, NightStrength::Strong] {
        for db in 1..=9 {
            for step in [10, 25, 50, 100] {
                let p = Preferences {
                    audio_clear_voices: true,
                    audio_clear_voices_db: db,
                    audio_night_mode: true,
                    audio_night_strength: strength,
                    audio_delay_step_ms: step,
                    ..Preferences::default()
                };
                assert_eq!(prefs::parse(prefs::render(&p).as_bytes()), Ok(p));
            }
        }
    }
}

#[test]
fn given_normalize_defaults_when_rendered_then_absent_and_version_4_kept() {
    let defaults = Preferences::default();
    assert!(defaults.audio_normalize);
    assert_eq!(defaults.audio_normalize_target, -18);
    let text = prefs::render(&defaults);
    assert!(text.contains("\nversion = 4\n"), "{text}");
    assert!(!text.contains("audio_normalize ="), "{text}");
    assert!(!text.contains("audio_normalize_target ="), "{text}");
    assert_eq!(prefs::parse(text.as_bytes()), Ok(defaults));
}

#[test]
fn given_normalize_changed_when_rendered_and_reread_then_preserved_in_version_4() {
    for target in -23i8..=-16 {
        let p = Preferences { audio_normalize: false, audio_normalize_target: target, ..Preferences::default() };
        let text = prefs::render(&p);
        assert!(text.contains("\nversion = 4\n"), "{text}");
        assert!(text.contains("audio_normalize = false\n"), "{text}");
        if target == -18 {
            assert!(!text.contains("audio_normalize_target ="), "{text}");
        } else {
            assert!(text.contains(&format!("audio_normalize_target = {target}\n")), "{text}");
        }
        assert_eq!(prefs::parse(text.as_bytes()), Ok(p));
    }
}

#[test]
fn given_invalid_normalize_values_when_read_then_only_that_key_falls_back_to_default() {
    let p = with_lines("audio_normalize = \"false\"\naudio_normalize_target = -20\n");
    assert!(p.audio_normalize);
    assert_eq!(p.audio_normalize_target, -20);

    let p = with_lines("audio_normalize = 0\naudio_normalize_target = -16\n");
    assert!(p.audio_normalize);
    assert_eq!(p.audio_normalize_target, -16);

    for bad in ["-24", "-15", "0", "18", "\"-18\"", "true"] {
        let p = with_lines(&format!("audio_normalize = false\naudio_normalize_target = {bad}\n"));
        assert!(!p.audio_normalize, "valeur {bad}");
        assert_eq!(p.audio_normalize_target, -18, "valeur {bad}");
    }
}
