//! Lot E3 de l'égaliseur : raccourci, menu et fenêtre (rendue hors écran). Données fictives `ZZ-TEST-*` uniquement ;
//! ne touche jamais à `%LOCALAPPDATA%\Utsushi`. Écrit des images BMP dans `UTSUSHI_RENDU` s'il est défini.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Key, Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, Model as _, PhysicalSize, SharedString};
use utsushi_ui::actions::{ContextState, equalizer_step, input_from_slint};
use utsushi_ui::menu::ContextMenu;
use utsushi_ui::theme::{Theme, ThemeId};
use utsushi_ui::{
    ActionId, ActionTable, Effect, EqualizerWindow, Input, KeyCode, Language, Model, Modifiers,
    apply_theme_to_equalizer,
};

const T0: Duration = Duration::ZERO;
const SHIFT_CTRL: Modifiers = Modifiers { ctrl: true, alt: false, shift: true };

fn playing_model() -> Model {
    let mut m = Model::new(ActionTable::standard().expect("table"));
    m.opening();
    m.started(90_000_000);
    m
}

#[test]
fn given_a_playing_video_when_ctrl_shift_e_then_the_window_opens_and_playback_continues() {
    let mut m = playing_model();
    let open = m.handle(Input::Key(KeyCode::Char('e'), SHIFT_CTRL), T0);
    assert_eq!(open, [Effect::SetEqualizerOpen(true)]);
    assert!(m.equalizer_open() && m.is_playing());
    let close = m.handle(Input::Key(KeyCode::Escape, Modifiers::NONE), T0);
    assert_eq!(close, [Effect::SetEqualizerOpen(false)]);
    assert!(!m.equalizer_open() && m.is_playing());
}

#[test]
fn given_the_context_menu_when_opened_then_it_offers_the_equalizer_with_its_shortcut() {
    let m = playing_model();
    let menu = ContextMenu::open(m.playlist(), m.table());
    let row = menu.items().iter().find(|item| item.kind() == ActionId::Equalizer.name()).expect("ligne Égaliseur");
    assert_eq!(row.shortcut, "Ctrl+Maj+E");
}

type Stash = Rc<RefCell<Option<Rc<MinimalSoftwareWindow>>>>;

struct Headless(Stash);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        *self.0.borrow_mut() = Some(window.clone());
        Ok(window)
    }
}

fn render(stash: &Stash, window: &slint::Window, (width, height): (u32, u32), name: Option<&str>) {
    window.set_size(PhysicalSize::new(width, height));
    window.request_redraw();
    let software = stash.borrow().clone().expect("fenêtre créée");
    let mut pixels = vec![PremultipliedRgbaColor { red: 0, green: 0, blue: 0, alpha: 255 }; (width * height) as usize];
    software.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, width as usize);
    });
    if let (Some(name), Ok(folder)) = (name, std::env::var("UTSUSHI_RENDU")) {
        std::fs::create_dir_all(&folder).expect("dossier de captures");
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
        std::fs::write(std::path::Path::new(&folder).join(name), bmp).expect("image");
    }
}

fn press(window: &slint::Window, key: impl Into<SharedString>) {
    let text = key.into();
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
}

#[test]
fn given_the_equalizer_window_when_driven_by_keyboard_then_bands_move_and_the_focus_stays_visible() {
    let stash: Stash = Rc::default();
    slint::platform::set_platform(Box::new(Headless(Rc::clone(&stash)))).expect("plate-forme hors écran");
    let window = EqualizerWindow::new().expect("fenêtre");
    apply_theme_to_equalizer(&window, &Theme::builtin(ThemeId::Dark).expect("thème sombre"));
    window.set_gains(slint::ModelRc::new(slint::VecModel::from(vec![-3, -2, 2, 3, 0])));
    window.set_preset("voice".into());
    window.set_margin_db(3);
    window.set_neutral(false);

    let bands: Rc<RefCell<Vec<(i32, i32)>>> = Rc::default();
    let unhandled: Rc<RefCell<Vec<String>>> = Rc::default();
    window.on_band_changed({
        let bands = Rc::clone(&bands);
        move |band, db| bands.borrow_mut().push((band, db))
    });
    window.on_key_event({
        let (unhandled, bands, weak) = (Rc::clone(&unhandled), Rc::clone(&bands), window.as_weak());
        let table = ActionTable::standard().expect("table");
        move |text, ctrl, alt, shift| {
            // Comme le lecteur : la table décide, la bande focalisée reçoit le pas.
            let band = weak.unwrap().get_focused_band();
            let context = ContextState {
                equalizer_shown: true,
                equalizer_band_focused: band >= 0,
                control_focused: true,
                ..ContextState::default()
            };
            let gain = usize::try_from(band).ok().and_then(|band| weak.unwrap().get_gains().row_data(band));
            let step = input_from_slint(&text, Modifiers { ctrl, alt, shift })
                .and_then(|input| table.resolve(input, context))
                .and_then(|action| equalizer_step(action, gain?));
            match step {
                Some(db) => bands.borrow_mut().push((band, db)),
                None => unhandled.borrow_mut().push(text.to_string()),
            }
            step.is_some()
        }
    });
    window.show().expect("affichage");

    Language::French.apply().expect("FR");
    render(&stash, window.window(), (600, 520), Some("egaliseur-fr.bmp"));
    window.invoke_take_focus();
    render(&stash, window.window(), (600, 520), None);
    slint::platform::update_timers_and_animations();
    assert_eq!(window.get_focused_control(), "preset-voice", "focus sur le préréglage actif");

    // Haut règle la bande qui a le focus, et la touche ne remonte pas (le volume ne bouge pas).
    window.invoke_focus_band(2);
    press(window.window(), Key::UpArrow);
    press(window.window(), Key::DownArrow);
    press(window.window(), Key::PageUp);
    press(window.window(), Key::Delete);
    assert_eq!(*bands.borrow(), [(2, 3), (2, 1), (2, 5), (2, 0)]);
    assert!(unhandled.borrow().is_empty(), "{:?}", unhandled.borrow());
    // Gauche et Droite restent au lecteur.
    press(window.window(), Key::RightArrow);
    assert_eq!(unhandled.borrow().len(), 1);

    Language::English.apply().expect("EN");
    render(&stash, window.window(), (600, 520), Some("egaliseur-en.bmp"));
    Language::French.apply().expect("FR");

    // Fichier sans son : message, rien ne plante.
    assert_eq!(window.get_notice(), "");
    window.set_no_audio(true);
    render(&stash, window.window(), (600, 520), Some("egaliseur-sans-son.bmp"));
    assert!(window.get_notice().contains("pas de son"), "{}", window.get_notice());

    // 640 × 420 : la fenêtre défile et le contrôle focalisé reste visible.
    render(&stash, window.window(), (600, 340), None);
    window.invoke_take_focus();
    for _ in 0..40 {
        press(window.window(), Key::Tab);
        render(&stash, window.window(), (600, 340), None);
        slint::platform::update_timers_and_animations();
        let (top, bottom) = (window.get_focused_top(), window.get_focused_bottom());
        assert!(top >= 0.0 && bottom <= 340.0, "{} hors de la fenêtre : {top}..{bottom}", window.get_focused_control());
        if window.get_focused_control() == "eq-reset" {
            render(&stash, window.window(), (600, 340), Some("egaliseur-640x420.bmp"));
            return;
        }
    }
    panic!("« Remettre à plat » jamais atteint au clavier");
}

/// Glisser à la souris : le curseur suit le pointeur, une demande par nouvelle valeur, bornée à ±12 dB. Aux deux
/// tailles : la petite fenêtre défile, et le défilement ne doit pas voler le glissement.
#[test]
fn given_the_equalizer_window_when_a_band_is_dragged_with_the_mouse_then_it_follows_the_pointer() {
    let stash: Stash = Rc::default();
    slint::platform::set_platform(Box::new(Headless(Rc::clone(&stash)))).expect("plate-forme hors écran");
    let window = EqualizerWindow::new().expect("fenêtre");
    let bands: Rc<RefCell<Vec<(i32, i32)>>> = Rc::default();
    window.on_band_changed({
        let (bands, weak) = (Rc::clone(&bands), window.as_weak());
        move |band, db| {
            bands.borrow_mut().push((band, db));
            // Comme le lecteur : le gain demandé revient dans la fenêtre.
            let gains = (0..5).map(|i| if i == band { db } else { 0 }).collect::<Vec<i32>>();
            weak.unwrap().set_gains(slint::ModelRc::new(slint::VecModel::from(gains)));
        }
    });
    window.show().expect("affichage");

    for height in [520, 340] {
        bands.borrow_mut().clear();
        window.set_gains(slint::ModelRc::new(slint::VecModel::from(vec![0; 5])));
        let size = (600, height);
        render(&stash, window.window(), size, None);
        window.invoke_focus_band(2);
        render(&stash, window.window(), size, None);
        slint::platform::update_timers_and_animations();
        // Le curseur focalisé est au centre de la fenêtre ; sa hauteur est publiée.
        let (top, bottom) = (window.get_focused_top(), window.get_focused_bottom());
        let at = |part: f32| slint::LogicalPosition::new(296.0, top + (bottom - top) * part);

        let button = PointerEventButton::Left;
        window.window().dispatch_event(WindowEvent::PointerMoved { position: at(0.5) });
        window.window().dispatch_event(WindowEvent::PointerPressed { position: at(0.5), button });
        for part in [0.4, 0.3, 0.25, 0.1, -0.5] {
            std::thread::sleep(Duration::from_millis(60));
            slint::platform::update_timers_and_animations();
            window.window().dispatch_event(WindowEvent::PointerMoved { position: at(part) });
            render(&stash, window.window(), size, None);
        }
        window.window().dispatch_event(WindowEvent::PointerReleased { position: at(-0.5), button });

        let seen = bands.borrow().clone();
        assert!(seen.len() >= 3, "{height} : le glissement n'est pas suivi : {seen:?}");
        assert!(seen.iter().all(|(band, db)| *band == 2 && (-12..=12).contains(db)), "{height} : {seen:?}");
        assert!(seen.windows(2).all(|pair| pair[0] != pair[1]), "{height} : demandes répétées : {seen:?}");
        assert_eq!(seen.last(), Some(&(2, 12)), "{height} : borné en haut");
    }
}
