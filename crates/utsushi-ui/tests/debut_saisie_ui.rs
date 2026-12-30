//! Lot début du dossier : la boîte de saisie réutilise le composant de « Aller à un temps » dans la vraie fenêtre
//! du lecteur, sans écran : focus sur le champ, préremplissage, touches de saisie qui ne déclenchent aucun raccourci
//! de lecture, Échap qui rend le focus à la vidéo.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PlatformError, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, PhysicalSize, SharedString};
use utsushi_ui::actions::{ActionId, ActionTable, Modifiers, input_from_slint};
use utsushi_ui::model::Model;
use utsushi_ui::view::Focus;
use utsushi_ui::{Language, MainWindow, Texts};

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

fn press(window: &slint::Window, key: impl Into<SharedString>) {
    let text = key.into();
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
}

fn settle() {
    slint::platform::update_timers_and_animations();
}

fn focused_main(main: &MainWindow) -> String {
    settle();
    main.global::<Focus>().get_current().to_string()
}

fn reveal(main: &MainWindow) {
    main.window().dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(1.0, 1.0) });
}

#[test]
fn given_the_intro_input_box_when_driven_by_keys_then_it_prefills_validates_and_consumes_playback_keys() {
    slint::platform::set_platform(Box::new(Headless)).expect("plateforme sans écran");
    let main = MainWindow::new().expect("fenêtre du lecteur");
    main.window().set_size(PhysicalSize::new(1000, 640));
    main.show().expect("show");
    main.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
    Language::French.apply().expect("francais");
    main.set_screen(2);
    settle();

    let model = Rc::new(RefCell::new(Model::new(ActionTable::standard().expect("table"))));
    {
        let mut m = model.borrow_mut();
        m.opening();
        m.started(600_000_000);
    }
    let received = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let model = Rc::clone(&model);
        let received = Rc::clone(&received);
        let weak = main.as_weak();
        main.on_key_event(move |text, ctrl, alt, shift, repeat| {
            received.borrow_mut().push(text.to_string());
            let Some(input) = input_from_slint(&text, Modifiers { ctrl, alt, shift }) else { return false };
            if let Some(window) = weak.upgrade() {
                model.borrow_mut().set_control_focused(window.get_arrows_owned_by_control());
            }
            let bound = model.borrow().is_bound(input);
            if bound {
                model.borrow_mut().handle_key(input, repeat, Duration::ZERO);
            }
            bound
        });
    }
    let submitted = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let submitted = Rc::clone(&submitted);
        main.on_goto_submit(move |text| submitted.borrow_mut().push(text.to_string()));
    }
    // 1. Boîte ouverte avec un début retenu : champ prérempli, focus à l'ouverture, Entrée envoie ce début.
    model.borrow_mut().open_intro_input(Some(42));
    main.set_goto_intro(true);
    main.set_goto_prefill(model.borrow().goto_prefill().into());
    main.set_goto_open(true);
    reveal(&main);
    assert_eq!(focused_main(&main), "goto-field", "le champ prend le focus");
    press(main.window(), Key::Return);
    assert_eq!(*submitted.borrow(), ["00:42"]);
    main.set_goto_open(false);
    model.borrow_mut().perform(ActionId::CloseGoto);
    reveal(&main);
    settle();

    // 2. Chiffres, flèches et Espace restent dans le champ : aucun raccourci de lecture ne part.
    model.borrow_mut().open_intro_input(None);
    main.set_goto_intro(true);
    main.set_goto_prefill("".into());
    main.set_goto_open(true);
    reveal(&main);
    assert_eq!(focused_main(&main), "goto-field");
    received.borrow_mut().clear();
    let (position_before, volume_before) = (model.borrow().position_us(), model.borrow().volume());
    for key in [
        SharedString::from("2"),
        SharedString::from(Key::LeftArrow),
        SharedString::from(Key::RightArrow),
        SharedString::from(Key::UpArrow),
        SharedString::from(Key::DownArrow),
        SharedString::from(Key::Space),
    ] {
        press(main.window(), key);
    }
    assert!(received.borrow().is_empty(), "la saisie ne doit pas arriver à la table : {:?}", received.borrow());
    assert!(model.borrow().is_playing(), "Espace ne met pas la lecture en pause");
    assert_eq!(model.borrow().volume(), volume_before, "les flèches ne règlent pas le volume");
    assert_eq!(model.borrow().position_us(), position_before, "les flèches ne déplacent pas la vidéo");
    press(main.window(), Key::Return);
    assert_eq!(submitted.borrow().len(), 2);
    assert_eq!(submitted.borrow()[1].trim(), "2");
    main.set_goto_open(false);
    model.borrow_mut().perform(ActionId::CloseGoto);
    reveal(&main);
    settle();

    // 3. Échap remonte à la table, ferme la boîte sans rien envoyer et rend le focus à la vidéo.
    model.borrow_mut().open_intro_input(Some(42));
    main.set_goto_intro(true);
    main.set_goto_prefill("00:42".into());
    main.set_goto_open(true);
    reveal(&main);
    assert_eq!(focused_main(&main), "goto-field");
    received.borrow_mut().clear();
    press(main.window(), Key::Escape);
    assert!(!received.borrow().is_empty(), "Échap doit arriver à la table : {:?}", received.borrow());
    assert!(!model.borrow().goto_open(), "Échap ferme la boîte");
    assert_eq!(submitted.borrow().len(), 2, "Échap n'envoie rien");
    main.set_goto_open(false);
    assert_eq!(focused_main(&main), "position", "le focus revient à la vidéo");
    reveal(&main);
    settle();

    // 4. Bascule entre les deux modes sans fermer la boîte : chaque boîte renaît avec son champ et le focus.
    let sync_box = |model: &Rc<RefCell<Model>>, main: &MainWindow| {
        let m = model.borrow();
        main.set_goto_intro(m.goto_is_intro());
        main.set_goto_prefill(m.goto_prefill().into());
        main.set_goto_open(m.goto_open());
    };
    // Aller à un temps -> Choisir le début... : l'ancienne saisie ne reste pas sous le nouveau titre.
    model.borrow_mut().perform(ActionId::GotoTime);
    sync_box(&model, &main);
    reveal(&main);
    assert_eq!(focused_main(&main), "goto-field");
    press(main.window(), SharedString::from("1"));
    press(main.window(), SharedString::from("2"));
    model.borrow_mut().open_intro_input(Some(42));
    sync_box(&model, &main);
    reveal(&main);
    assert_eq!(focused_main(&main), "goto-field", "le champ du début prend le focus à la bascule");
    press(main.window(), Key::Return);
    assert_eq!(
        submitted.borrow().last().map(String::as_str),
        Some("00:42"),
        "le champ vaut exactement le préremplissage"
    );
    // Choisir le début... -> Aller à un temps : le champ redevient vide, sans garder le préremplissage.
    model.borrow_mut().perform(ActionId::GotoTime);
    sync_box(&model, &main);
    reveal(&main);
    assert_eq!(focused_main(&main), "goto-field", "le champ de « Aller à un temps » reprend le focus à la bascule");
    press(main.window(), Key::Return);
    assert_eq!(submitted.borrow().last().map(String::as_str), Some(""), "le champ de « Aller à un temps » est vide");

    // Les textes de la boîte sont traduits.
    let texts = main.global::<Texts>();
    assert_eq!(texts.get_menu_intro_choose(), "Choisir le début...");
    assert_eq!(texts.get_menu_intro_input_hint(), "de 0:01 à 5:00");
    assert_eq!(texts.get_validate(), "Valider");
    for code in [1, 2] {
        let message = texts.invoke_menu_intro_error(code, "5:01".into());
        assert!(!message.trim().is_empty() && message.contains("5:01") && !message.contains("{}"), "{message}");
    }
}
