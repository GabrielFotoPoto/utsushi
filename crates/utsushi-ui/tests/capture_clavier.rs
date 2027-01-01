//! L'écran de choix du dossier de capture est modal pour le clavier : rien n'agit derrière lui.

use std::time::Duration;

use utsushi_ui::actions::input_from_slint;
use utsushi_ui::{ActionId, ActionTable, Effect, Input, KeyCode, Model, Modifiers};

const CTRL: Modifiers = Modifiers { ctrl: true, alt: false, shift: false };
const CTRL_SHIFT: Modifiers = Modifiers { ctrl: true, alt: false, shift: true };

fn key(code: KeyCode, mods: Modifiers) -> Input {
    Input::Key(code, mods)
}

fn keys_behind() -> Vec<Input> {
    let plain = [
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::Home,
        KeyCode::End,
        KeyCode::Enter,
        KeyCode::Space,
        KeyCode::PageUp,
        KeyCode::PageDown,
        KeyCode::Char('m'),
    ];
    let mut inputs: Vec<Input> = plain.into_iter().map(|code| key(code, Modifiers::NONE)).collect();
    inputs.extend([
        key(KeyCode::Char('o'), CTRL),
        key(KeyCode::Char('w'), CTRL),
        key(KeyCode::Char('p'), CTRL_SHIFT),
        key(KeyCode::Char('c'), CTRL_SHIFT),
        key(KeyCode::Right, CTRL),
        key(KeyCode::Up, CTRL_SHIFT),
    ]);
    inputs
}

fn model_with_playlist(table: ActionTable) -> Model {
    let mut model = Model::new(table);
    let names: Vec<String> = (1..=4).map(|i| format!("ZZ-TEST-{i}.mkv")).collect();
    model.playlist_mut().load("ZZ-TEST", names, 1, false);
    model.opening();
    model.started(600_000_000);
    model.set_playlist_focused(true);
    assert!(model.playlist().is_list_focused());
    model
}

fn model_with_chapters(table: ActionTable) -> Model {
    let mut model = Model::new(table);
    model.opening();
    model.started(600_000_000);
    model.set_chapters(vec![
        utsushi_ui::model::Chapter { start_us: 0, title: "ZZ-TEST-A".into() },
        utsushi_ui::model::Chapter { start_us: 100_000_000, title: "ZZ-TEST-B".into() },
    ]);
    model.perform(ActionId::ToggleChapters);
    model.set_chapters_focused(true);
    model
}

fn tables() -> [ActionTable; 2] {
    [ActionTable::standard().expect("table Windows"), ActionTable::macos().expect("table macOS")]
}

fn assert_nothing_moves(model: &mut Model) {
    let selection = (model.playlist().focused_index(), model.chapters_focused_index());
    let state = (model.position_us(), model.volume(), model.is_playing(), model.is_fullscreen());
    let panels = (model.playlist().is_open(), model.chapters_open());
    for mods in [Modifiers::NONE, Modifiers { shift: true, ..Modifiers::NONE }] {
        let effects = model.handle(key(KeyCode::Tab, mods), Duration::ZERO);
        assert_eq!(effects, vec![Effect::CycleCapturePromptFocus], "Tab ne fait que changer de bouton");
    }
    for input in keys_behind() {
        assert!(!model.is_bound(input), "{input} ne doit pas être capté sous l'écran de capture");
        assert!(model.handle(input, Duration::ZERO).is_empty(), "{input} agit derrière l'écran de capture");
    }
    assert_eq!((model.playlist().focused_index(), model.chapters_focused_index()), selection);
    assert_eq!((model.position_us(), model.volume(), model.is_playing(), model.is_fullscreen()), state);
    assert_eq!((model.playlist().is_open(), model.chapters_open()), panels);
}

#[test]
fn prompt_blocks_every_key_over_the_playlist_and_escape_cancels_without_closing_it() {
    for table in tables() {
        let mut model = model_with_playlist(table);
        model.set_capture_prompt_open(true);
        assert_nothing_moves(&mut model);

        let effects = model.handle(key(KeyCode::Escape, Modifiers::NONE), Duration::ZERO);
        assert_eq!(effects, vec![Effect::CancelCapturePrompt]);
        assert!(model.playlist().is_open(), "Échap annule la capture, la liste reste ouverte");

        model.handle(key(KeyCode::Down, Modifiers::NONE), Duration::ZERO);
        assert_eq!(model.playlist().focused_index(), 1, "la liste retrouve le clavier");
    }
}

#[test]
fn prompt_blocks_every_key_over_the_chapters_and_escape_cancels_without_closing_them() {
    for table in tables() {
        let mut model = model_with_chapters(table);
        model.set_capture_prompt_open(true);
        assert_nothing_moves(&mut model);

        let effects = model.handle(key(KeyCode::Escape, Modifiers::NONE), Duration::ZERO);
        assert_eq!(effects, vec![Effect::CancelCapturePrompt]);
        assert!(model.chapters_open());

        model.handle(key(KeyCode::Down, Modifiers::NONE), Duration::ZERO);
        assert_eq!(model.chapters_focused_index(), 1, "la liste retrouve le clavier");
    }
}

#[test]
fn closing_the_prompt_gives_the_keyboard_back_to_the_list_that_had_it() {
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Platform, PlatformError, WindowAdapter, WindowEvent};
    use slint::{ComponentHandle, PhysicalSize};
    use std::cell::RefCell;
    use std::rc::Rc;
    use utsushi_ui::MainWindow;

    struct Headless(Rc<RefCell<Option<Rc<MinimalSoftwareWindow>>>>);
    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
            *self.0.borrow_mut() = Some(window.clone());
            Ok(window)
        }
    }

    let stash = Rc::new(RefCell::new(None));
    slint::platform::set_platform(Box::new(Headless(stash.clone()))).expect("plateforme");
    let main = MainWindow::new().expect("fenêtre");
    main.window().set_size(PhysicalSize::new(1000, 600));
    main.show().expect("show");
    main.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
    let window = stash.borrow().clone().expect("fenêtre créée");
    let flush = || {
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            window.draw_if_needed(|renderer| {
                let mut buffer = vec![slint::platform::software_renderer::Rgb565Pixel(0); 1000 * 600];
                renderer.render(&mut buffer, 1000);
            });
        }
    };

    main.set_screen(2);
    main.set_playlist_open(true);
    flush();
    main.invoke_focus_playlist();
    flush();
    assert!(main.get_playlist_list_focused(), "préalable : la liste de lecture a le clavier");
    for kind in [1, 2] {
        main.set_capture_prompt(kind);
        flush();
        assert!(!main.get_playlist_list_focused(), "l'écran de capture prend le clavier");
        main.set_capture_prompt(0);
        flush();
        assert!(main.get_playlist_list_focused(), "la liste de lecture retrouve le clavier");
    }

    main.set_playlist_open(false);
    main.set_chapters_open(true);
    flush();
    main.invoke_focus_chapters();
    flush();
    assert!(main.get_chapters_list_focused(), "préalable : la liste des chapitres a le clavier");
    main.set_capture_prompt(1);
    flush();
    main.set_capture_prompt(0);
    flush();
    assert!(main.get_chapters_list_focused(), "la liste des chapitres retrouve le clavier");

    // Sans liste active avant la capture, le clavier revient à la fenêtre.
    main.set_chapters_open(false);
    flush();
    main.set_capture_prompt(1);
    flush();
    main.set_capture_prompt(0);
    flush();
    assert_eq!(main.global::<utsushi_ui::view::Focus>().get_current(), "window");
}

#[test]
fn tab_stays_on_the_prompt_buttons_and_nothing_behind_is_activated() {
    use slint::platform::{Key, WindowEvent};
    use slint::{ComponentHandle, SharedString};
    use std::cell::RefCell;
    use std::rc::Rc;

    let (main, flush) = window();
    main.set_screen(2);
    main.set_playlist_open(true);
    let activated: Rc<RefCell<Vec<String>>> = Rc::default();
    let log = activated.clone();
    main.on_capture_prompt_choose(move || log.borrow_mut().push("choose".into()));
    let log = activated.clone();
    main.on_capture_prompt_cancel(move || log.borrow_mut().push("cancel".into()));
    let log = activated.clone();
    main.on_action(move |name| log.borrow_mut().push(name.into()));
    let log = activated.clone();
    main.on_playlist_pick(move |index| log.borrow_mut().push(format!("pick {index}")));

    // Comme le programme : toute touche non prise par un bouton va a la table d'actions.
    let model = Rc::new(RefCell::new(model_with_playlist(ActionTable::standard().expect("table"))));
    model.borrow_mut().set_capture_prompt_open(true);
    let weak = main.as_weak();
    main.on_key_event(move |text, ctrl, alt, shift, _| {
        let Some(input) = input_from_slint(&text, Modifiers { ctrl, alt, shift }) else { return false };
        if !model.borrow().is_bound(input) {
            return false;
        }
        let effects = model.borrow_mut().handle(input, Duration::ZERO);
        if effects.contains(&Effect::CycleCapturePromptFocus) {
            weak.unwrap().invoke_cycle_capture_prompt_focus();
        }
        true
    });

    let press = |text: SharedString| {
        main.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        main.window().dispatch_event(WindowEvent::KeyReleased { text });
        flush();
    };
    let focus = || main.global::<utsushi_ui::view::Focus>().get_current().to_string();
    const CHOOSE: &str = "capture-prompt-choose";
    const CANCEL: &str = "capture-prompt-cancel";

    for kind in [1, 2] {
        main.set_capture_prompt(kind);
        flush();
        assert_eq!(focus(), CHOOSE);
        for expected in [CANCEL, CHOOSE, CANCEL, CHOOSE, CANCEL, CHOOSE] {
            press(Key::Tab.into());
            assert_eq!(focus(), expected, "Tab boucle entre les deux boutons");
        }
        for expected in [CANCEL, CHOOSE, CANCEL, CHOOSE] {
            press(Key::Backtab.into());
            assert_eq!(focus(), expected, "Maj+Tab boucle entre les deux boutons");
        }
        press(Key::Return.into());
        press(Key::Tab.into());
        press(Key::Space.into());
        assert_eq!(activated.take(), ["choose", "cancel"]);

        // Un clic peut donner le clavier a la liste derriere : Entree et Espace n'y font rien, Tab le ramene.
        main.invoke_focus_playlist();
        flush();
        assert_eq!(focus(), "playlist-list");
        press(Key::Return.into());
        press(Key::Space.into());
        assert!(activated.borrow().is_empty());
        press(Key::Tab.into());
        assert_eq!(focus(), CHOOSE);
        main.set_capture_prompt(0);
        flush();
    }
}

#[test]
fn the_list_that_took_the_keyboard_last_gets_it_back_in_both_orders() {
    let (main, flush) = window();
    main.set_screen(2);
    main.set_playlist_open(true);
    main.set_chapters_open(true);
    flush();

    let prompt_round_trip = || {
        main.set_capture_prompt(1);
        flush();
        main.set_capture_prompt(0);
        flush();
        main.global::<utsushi_ui::view::Focus>().get_current().to_string()
    };
    use slint::ComponentHandle;
    for _ in 0..2 {
        main.invoke_focus_playlist();
        flush();
        main.invoke_focus_chapters();
        flush();
        assert_eq!(prompt_round_trip(), "chapters-list");
        main.invoke_focus_playlist();
        flush();
        assert_eq!(prompt_round_trip(), "playlist-list");
    }
}

/// Fenetre sans ecran, avec de quoi faire tourner les gestionnaires differes de Slint.
fn window() -> (utsushi_ui::MainWindow, impl Fn()) {
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Platform, PlatformError, WindowAdapter, WindowEvent};
    use slint::{ComponentHandle, PhysicalSize};
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Headless(Rc<RefCell<Option<Rc<MinimalSoftwareWindow>>>>);
    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
            *self.0.borrow_mut() = Some(window.clone());
            Ok(window)
        }
    }

    let stash = Rc::new(RefCell::new(None));
    slint::platform::set_platform(Box::new(Headless(stash.clone()))).expect("plateforme");
    let main = utsushi_ui::MainWindow::new().expect("fenêtre");
    main.window().set_size(PhysicalSize::new(1000, 600));
    main.show().expect("show");
    main.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
    let window = stash.borrow().clone().expect("fenêtre créée");
    let flush = move || {
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            window.draw_if_needed(|renderer| {
                let mut buffer = vec![slint::platform::software_renderer::Rgb565Pixel(0); 1000 * 600];
                renderer.render(&mut buffer, 1000);
            });
        }
    };
    (main, flush)
}
