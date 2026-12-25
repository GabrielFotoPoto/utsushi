//! Rendu hors ecran du panneau Preferences avec la case « Retenir la langue audio d'un fichier a l'autre ».
//! Ecrit l'image BMP dans le dossier donne par `UTSUSHI_RENDU` (rien n'est ecrit sinon).

use std::cell::RefCell;
use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::{ComponentHandle, PhysicalSize};
use utsushi_ui::theme::{Theme, ThemeId};
use utsushi_ui::{Language, MainWindow, SubtitleStyleView, apply_theme_to_main};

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
    let software = stash.borrow().clone().expect("fenetre creee");
    let (width, height) = size;
    let mut pixels = vec![PremultipliedRgbaColor { red: 0, green: 0, blue: 0, alpha: 255 }; (width * height) as usize];
    software.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, width as usize);
    });
    if let (Some(name), Ok(folder)) = (name, std::env::var("UTSUSHI_RENDU")) {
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
        std::fs::write(std::path::Path::new(&folder).join(name), bmp).expect("ecriture de l'image");
    }
    pixels
}

#[test]
fn given_preferences_panel_when_audio_remember_is_toggled_then_it_is_drawn_on_screen() {
    let stash: Stash = Rc::default();
    slint::platform::set_platform(Box::new(Headless(Rc::clone(&stash)))).expect("plate-forme hors ecran");
    let main = MainWindow::new().expect("fenetre principale");
    Language::French.apply().expect("traduction FR");
    apply_theme_to_main(&main, &Theme::builtin(ThemeId::Dark).expect("theme sombre"));
    main.set_prefs_open(true);
    main.set_pref_subtitle_remember_available(true);
    main.set_pref_audio_remember(true);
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

    let size = (1120, 1500);
    let checked = render_window(&stash, main.window(), size, Some("preferences-langue-audio.bmp"));
    main.set_pref_audio_remember(false);
    let unchecked = render_window(&stash, main.window(), size, None);
    let diff = checked
        .iter()
        .zip(unchecked.iter())
        .filter(|(a, b)| (a.red, a.green, a.blue) != (b.red, b.green, b.blue))
        .count();
    assert!(diff > 50, "la case audio-remember doit modifier le rendu ({diff} pixels differents)");
}
