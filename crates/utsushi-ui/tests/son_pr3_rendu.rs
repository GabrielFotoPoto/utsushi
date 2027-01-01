//! Rendu hors écran des écrans du lot Son PR 3 (menu Audio + Préférences) en français et en anglais.
//! Écrit les images BMP dans le dossier donné par `UTSUSHI_RENDU` (rien n'est écrit sinon).
//! Données fictives `ZZ-TEST-*` uniquement ; ne touche jamais à `%LOCALAPPDATA%\Utsushi`.

use std::cell::RefCell;
use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::{ComponentHandle, PhysicalSize};
use utsushi_ui::actions::ActionTable;
use utsushi_ui::menu::{AudioMenuEntry, AudioProcessingMenu, ContextMenu, MenuNightStrength, MenuPress};
use utsushi_ui::model::Model;
use utsushi_ui::theme::{Theme, ThemeId};
use utsushi_ui::{
    Language, MainWindow, MenuRow, MenuWindow, SubtitleStyleView, apply_theme_to_main, apply_theme_to_menu,
    set_menu_rows,
};

type Stash = Rc<RefCell<Option<Rc<MinimalSoftwareWindow>>>>;

struct Headless(Stash);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        *self.0.borrow_mut() = Some(window.clone());
        Ok(window)
    }
}

fn render_window(
    stash: &Stash,
    window: &slint::Window,
    size: (u32, u32),
    name: Option<&str>,
) -> Vec<PremultipliedRgbaColor> {
    window.set_size(PhysicalSize::new(size.0, size.1));
    window.request_redraw();
    let software = stash.borrow().clone().expect("fenêtre créée");
    let (width, height) = size;
    let mut pixels = vec![PremultipliedRgbaColor { red: 0, green: 0, blue: 0, alpha: 255 }; (width * height) as usize];
    software.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, width as usize);
    });
    if let (Some(name), Ok(folder)) = (name, std::env::var("UTSUSHI_RENDU")) {
        let dir = std::path::Path::new(&folder);
        std::fs::create_dir_all(dir).expect("création dossier de captures");
        let stride = (width * 3).div_ceil(4) * 4;
        let mut bmp = b"BM".to_vec();
        for value in [54 + stride * height, 0, 54, 40, width, height] {
            bmp.extend_from_slice(&value.to_le_bytes());
        }
        bmp.extend_from_slice(&1u16.to_le_bytes());
        bmp.extend_from_slice(&24u16.to_le_bytes());
        for value in [0, stride * height, 2835, 2835, 0, 0] {
            bmp.extend_from_slice(&u32::to_le_bytes(value));
        }
        for y in (0..height).rev() {
            let start = bmp.len();
            for x in 0..width {
                let pixel = pixels[(y * width + x) as usize];
                bmp.extend_from_slice(&[pixel.blue, pixel.green, pixel.red]);
            }
            bmp.resize(start + stride as usize, 0);
        }
        std::fs::write(dir.join(name), bmp).expect("écriture de l'image");
    }
    pixels
}

fn menu_rows_of(menu: &ContextMenu) -> Vec<MenuRow> {
    menu.items()
        .iter()
        .map(|item| MenuRow {
            kind: item.kind().into(),
            shortcut: item.shortcut.as_str().into(),
            checked: item.checked,
            unavailable: item.unavailable,
            label: item.label.as_str().into(),
            reason: item.reason.map(|r| r.id()).unwrap_or("").into(),
            detail: item.detail.as_str().into(),
            badge_default: item.badges.default,
            badge_forced: item.badges.forced,
            badge_sdh: item.badges.hearing_impaired,
            badge_preferred: item.badges.preferred,
            adapted: item.adapted,
        })
        .collect()
}

#[test]
fn given_son_pr3_screens_when_rendered_in_fr_and_en_then_menu_and_preferences_differ_by_language_and_settings() {
    let stash: Stash = Rc::default();
    slint::platform::set_platform(Box::new(Headless(Rc::clone(&stash)))).expect("plate-forme hors écran");
    let dark = Theme::builtin(ThemeId::Dark).expect("thème sombre");

    // 1. Panneau Préférences (FR puis EN) avec tous les réglages Son PR 3.
    let main = MainWindow::new().expect("fenêtre principale");
    apply_theme_to_main(&main, &dark);
    main.set_prefs_open(true);
    main.set_pref_subtitle_remember_available(true);
    main.set_pref_audio_remember(true);
    main.set_pref_audio_clear_voices(true);
    main.set_pref_audio_clear_voices_db(4);
    main.set_pref_audio_night_mode(true);
    main.set_pref_audio_night_strength(1);
    main.set_pref_audio_delay_step(50);
    main.set_pref_audio_normalize(true);
    main.set_pref_audio_normalize_target(-18);
    main.set_pref_subtitle(SubtitleStyleView {
        size: 50,
        color: 0,
        fill: 1,
        back: 0,
        position: 1,
        margin: 6,
        respect: false,
        language: 0,
        other_language: "".into(),
        remember: true,
        last_choice: 0,
        readable: true,
        contrast_white: 57,
        contrast_black: 57,
    });

    let prefs_size = (1120, 1960);
    Language::French.apply().expect("FR");
    let prefs_fr = render_window(&stash, main.window(), prefs_size, Some("preferences-son-fr.bmp"));
    Language::English.apply().expect("EN");
    let prefs_en = render_window(&stash, main.window(), prefs_size, Some("preferences-son-en.bmp"));
    let diff_prefs_lang = prefs_fr
        .iter()
        .zip(prefs_en.iter())
        .filter(|(a, b)| (a.red, a.green, a.blue) != (b.red, b.green, b.blue))
        .count();
    assert!(diff_prefs_lang > 500, "le rendu Préférences doit différer entre FR et EN ({diff_prefs_lang} px)");

    // Sur macOS (remember_available == false), aucun réglage son n'est affiché avant PR 6.
    main.set_pref_subtitle_remember_available(false);
    let prefs_macos = render_window(&stash, main.window(), prefs_size, None);
    let diff_macos = prefs_en
        .iter()
        .zip(prefs_macos.iter())
        .filter(|(a, b)| (a.red, a.green, a.blue) != (b.red, b.green, b.blue))
        .count();
    assert!(diff_macos > 500, "le groupe Audio doit disparaître quand remember-available == false");

    // 2. Menu Audio (FR puis EN) : piste stéréo ZZ-TEST avec mention « sans effet sur ce fichier » + Mode nuit.
    let model = Model::new(ActionTable::standard().expect("table"));
    let entries = vec![
        AudioMenuEntry {
            track_id: Some(1),
            label: "ZZ-TEST-vf (AAC 2.0)".into(),
            active: true,
            reason: None,
            codec: "AAC".into(),
        },
        AudioMenuEntry {
            track_id: Some(2),
            label: "ZZ-TEST-vo (AC-3 5.1)".into(),
            active: false,
            reason: None,
            codec: "AC-3".into(),
        },
    ];
    let mut menu = ContextMenu::open_with_audio(model.playlist(), model.table(), entries)
        .with_audio_delay(0, 50)
        .with_audio_processing(AudioProcessingMenu {
            clear_voices: true,
            clear_voices_db: 4,
            multichannel: false,
            night_mode: true,
            night_strength: MenuNightStrength::Medium,
            normalize: true,
            normalize_status: utsushi_ui::menu::MenuNormalizationStatus::Applied(6),
        });
    menu.on_key(MenuPress::Last);
    menu.on_key(MenuPress::Right);

    let menu_win = MenuWindow::new().expect("fenêtre menu");
    apply_theme_to_menu(&menu_win, &dark);
    menu_win.set_with_badges(true);
    set_menu_rows(&menu_win, menu_rows_of(&menu));
    menu_win.set_selected(3);

    let menu_size = (640, 320);
    Language::French.apply().expect("FR");
    let menu_fr = render_window(&stash, menu_win.window(), menu_size, Some("menu-audio-fr.bmp"));
    Language::English.apply().expect("EN");
    let menu_en = render_window(&stash, menu_win.window(), menu_size, Some("menu-audio-en.bmp"));
    let diff_menu_lang = menu_fr
        .iter()
        .zip(menu_en.iter())
        .filter(|(a, b)| (a.red, a.green, a.blue) != (b.red, b.green, b.blue))
        .count();
    assert!(diff_menu_lang > 200, "le rendu Menu Audio doit différer entre FR et EN ({diff_menu_lang} px)");
}
