//! Lot M.0 : le menu contextuel (clic droit, touche Menu, Maj+F10) et ses quatre entrées, lus sur la table d'actions
//! et le modèle, sans fenêtre. Critères M0.1 à M0.9 de la maquette 8.1 ; la fenêtre elle-même est éprouvée par
//! `utsushi-app` (spike de la fenêtre possédée).

use std::time::Duration;

use utsushi_ui::menu::{ContextMenu, MenuPress, MenuStep};
use utsushi_ui::{ActionId, ActionTable, Effect, Gesture, Input, KeyCode, Model, Modifiers, PlaylistState, Screen};

fn model() -> Model {
    Model::new(ActionTable::standard().expect("table"))
}

fn with_folder() -> Model {
    let mut m = model();
    m.playlist_mut().load(
        "ZZ-TEST-serie",
        vec!["ZZ-TEST-S01E01.mkv".into(), "ZZ-TEST-S01E02.mkv".into(), "ZZ-TEST-S01E03.mkv".into()],
        0,
        false,
    );
    m
}

fn menu_of(m: &Model) -> ContextMenu {
    ContextMenu::open(m.playlist(), m.table())
}

fn actions(menu: &ContextMenu) -> Vec<ActionId> {
    menu.items()
        .iter()
        .filter_map(|item| match item.target {
            utsushi_ui::menu::MenuTarget::Action(a) => Some(a),
            _ => None,
        })
        .collect()
}

/// M0.1 : l'écran d'accueil montre les quatre entrées, dans l'ordre, avec leurs touches lues dans la table.
#[test]
fn given_the_home_screen_when_the_menu_opens_then_it_has_the_six_entries_with_their_shortcuts() {
    let m = model();
    assert_eq!(*m.screen(), Screen::Empty);
    let menu = menu_of(&m);
    assert_eq!(
        actions(&menu),
        [
            ActionId::Open,
            ActionId::OpenFolder,
            ActionId::TogglePlaylist,
            ActionId::Equalizer,
            ActionId::Properties,
            ActionId::Shortcuts,
        ]
    );
    let shortcuts: Vec<&str> = menu.items().iter().map(|item| item.shortcut.as_str()).collect();
    assert_eq!(shortcuts, ["Ctrl+O", "Ctrl+Maj+O", "Ctrl+Maj+P", "Ctrl+Maj+E", "Ctrl+P", "F1"]);
}

/// M0.1 : « Ouvrir un dossier... » appelle l'action existante, donc le même sélecteur que le bouton.
#[test]
fn given_the_home_menu_when_open_folder_is_chosen_then_the_same_dialog_effect_as_the_button_comes() {
    let mut m = model();
    let mut menu = menu_of(&m);
    assert_eq!(menu.on_key(MenuPress::Down), MenuStep::Select(1));
    let MenuStep::Perform(action) = menu.on_key(MenuPress::Activate) else { panic!("une action était attendue") };
    assert_eq!(action, ActionId::OpenFolder);
    assert_eq!(m.perform(action), [Effect::OpenFolderDialog]);
    // Même effet que Ctrl+Maj+O.
    let by_key =
        m.handle(Input::Key(KeyCode::Char('o'), Modifiers { ctrl: true, alt: false, shift: true }), Duration::ZERO);
    assert_eq!(by_key, [Effect::OpenFolderDialog]);
}

/// M0.2 : liste ouverte, la case est cochée, Entrée la décoche et replie le panneau.
#[test]
fn given_an_open_playlist_when_the_menu_opens_then_the_box_is_checked_and_enter_collapses_the_panel() {
    let mut m = with_folder();
    assert!(m.playlist().is_open());
    let mut menu = menu_of(&m);
    let toggle = menu.items()[2].clone();
    assert_eq!(toggle.target, utsushi_ui::menu::MenuTarget::Action(ActionId::TogglePlaylist));
    assert!(toggle.checked && !toggle.unavailable);
    assert_eq!(toggle.shortcut, "Ctrl+Maj+P");
    menu.on_key(MenuPress::Down);
    menu.on_key(MenuPress::Down);
    let MenuStep::Perform(action) = menu.on_key(MenuPress::Activate) else { panic!("une action était attendue") };
    m.perform(action);
    assert!(!m.playlist().is_open(), "le panneau est replié");
    assert!(!menu_of(&m).items()[2].checked, "la case est décochée à la réouverture");
}

/// M0.3 : sans liste, la case est barrée, atteignable au clavier, et Entrée ne fait rien.
#[test]
fn given_a_single_file_when_the_menu_opens_then_the_playlist_entry_is_struck_reachable_and_inert() {
    let m = model();
    assert_eq!(m.playlist().len(), 0);
    let mut menu = menu_of(&m);
    let toggle = &menu.items()[2];
    assert!(toggle.unavailable && !toggle.checked);
    assert_eq!(menu.on_key(MenuPress::Down), MenuStep::Select(1));
    assert_eq!(menu.on_key(MenuPress::Down), MenuStep::Select(2), "la ligne barrée reste atteignable");
    assert_eq!(menu.selected(), 2);
    assert_eq!(menu.on_key(MenuPress::Activate), MenuStep::Stay, "Entrée ne fait rien et le menu reste ouvert");
    assert_eq!(menu.on_key(MenuPress::Close), MenuStep::Close);
}

/// M0.4 : la touche Menu et Maj+F10 ouvrent le menu, au même titre que le clic droit ; aucun effet de lecture.
#[test]
fn given_the_menu_key_shift_f10_or_the_right_click_when_resolved_then_only_the_menu_opens() {
    let mut m = model();
    for input in [
        Input::key(KeyCode::Menu),
        Input::Key(KeyCode::F(10), Modifiers { ctrl: false, alt: false, shift: true }),
        Input::gesture(Gesture::RightClick),
    ] {
        assert!(m.is_bound(input), "{input} doit être liée");
        assert_eq!(m.handle(input, Duration::ZERO), [Effect::OpenContextMenu], "{input}");
    }
    // Ni pause, ni plein écran : le geste est distinct du clic gauche.
    assert_ne!(m.handle(Input::gesture(Gesture::Click), Duration::ZERO), [Effect::OpenContextMenu]);
}

/// M0.6 : le clic droit sur un écran d'erreur ou pendant l'ouverture ouvre le menu sans rien bloquer.
#[test]
fn given_an_opening_or_an_error_screen_when_the_menu_action_runs_then_it_opens_and_changes_nothing_else() {
    let mut m = model();
    m.opening();
    assert_eq!(m.perform(ActionId::OpenContextMenu), [Effect::OpenContextMenu]);
    assert_eq!(*m.screen(), Screen::Opening);
}

/// M0.7 : une liaison déplacée dans la table change la touche affichée (rien n'est écrit à la main).
#[test]
fn given_a_moved_binding_when_the_menu_opens_then_the_new_key_is_shown() {
    let table = ActionTable::new(&[
        ("Ctrl+L", utsushi_ui::Context::Always, "open"),
        ("Ctrl+Shift+D", utsushi_ui::Context::Always, "open-folder"),
        ("Alt+P", utsushi_ui::Context::Always, "toggle-playlist"),
        ("F3", utsushi_ui::Context::Always, "equalizer"),
        ("Ctrl+I", utsushi_ui::Context::Always, "properties"),
        ("F2", utsushi_ui::Context::Always, "shortcuts"),
    ])
    .expect("table d'essai");
    let menu = ContextMenu::open(&PlaylistState::new(), &table);
    let shortcuts: Vec<&str> = menu.items().iter().map(|item| item.shortcut.as_str()).collect();
    assert_eq!(shortcuts, ["Ctrl+L", "Ctrl+Maj+D", "Alt+P", "F3", "Ctrl+I", "F2"]);
}

/// Une action sans touche liée : la ligne n'affiche aucun raccourci, sans plantage.
#[test]
fn given_an_action_without_any_key_when_the_menu_opens_then_its_shortcut_is_empty() {
    let table = ActionTable::new(&[("Ctrl+O", utsushi_ui::Context::Always, "open")]).expect("table d'essai");
    let menu = ContextMenu::open(&PlaylistState::new(), &table);
    assert_eq!(menu.items()[0].shortcut, "Ctrl+O");
    assert_eq!(menu.items()[1].shortcut, "");
}

/// Navigation clavier (M0.9) : Haut et Bas bouclent, Début et Fin vont aux extrémités, Échap ferme.
#[test]
fn given_the_open_menu_when_the_arrows_home_end_and_escape_are_used_then_the_selection_follows() {
    let m = with_folder();
    let mut menu = menu_of(&m);
    assert_eq!(menu.selected(), 0, "la première entrée est sélectionnée à l'ouverture");
    assert_eq!(menu.on_key(MenuPress::Up), MenuStep::Select(5), "Haut depuis la première boucle sur la dernière");
    assert_eq!(menu.on_key(MenuPress::Down), MenuStep::Select(0), "Bas depuis la dernière boucle sur la première");
    assert_eq!(menu.on_key(MenuPress::Last), MenuStep::Select(5));
    assert_eq!(menu.on_key(MenuPress::First), MenuStep::Select(0));
    assert_eq!(menu.on_key(MenuPress::Other), MenuStep::Stay);
    assert_eq!(menu.on_key(MenuPress::Close), MenuStep::Close);
}

/// M0.5, M0.8 : le menu ne duplique aucune ouverture : « Ouvrir un fichier... » est l'action `open` ; elle donne
/// le même effet que Ctrl+O, quel que soit l'écran (plein écran et vue minimale compris).
#[test]
fn given_any_state_when_open_is_chosen_from_the_menu_then_the_effect_is_the_one_of_ctrl_o() {
    for fullscreen in [false, true] {
        let mut m = with_folder();
        if fullscreen {
            m.handle(Input::key(KeyCode::F(11)), Duration::ZERO);
        }
        let mut menu = menu_of(&m);
        let MenuStep::Perform(action) = menu.on_key(MenuPress::Activate) else { panic!("une action était attendue") };
        assert_eq!(action, ActionId::Open);
        let via_menu = m.perform(action);
        let via_key = m.handle(Input::Key(KeyCode::Char('o'), Modifiers::CTRL), Duration::ZERO);
        assert_eq!(via_menu, via_key);
        assert_eq!(via_menu, [Effect::OpenDialog]);
    }
}

/// M0.9 : le clavier du menu : Haut, Bas, Début, Fin, Entrée, Espace, Échap, et Menu ou Maj+F10 pour refermer.
#[test]
fn given_the_keys_of_the_menu_when_reduced_then_each_maps_to_its_press_and_the_rest_does_nothing() {
    let key = |code| MenuPress::from_input(Input::key(code));
    assert_eq!(key(KeyCode::Up), MenuPress::Up);
    assert_eq!(key(KeyCode::Down), MenuPress::Down);
    assert_eq!(key(KeyCode::Left), MenuPress::Left);
    assert_eq!(key(KeyCode::Right), MenuPress::Right);
    assert_eq!(key(KeyCode::Home), MenuPress::First);
    assert_eq!(key(KeyCode::End), MenuPress::Last);
    assert_eq!(key(KeyCode::Enter), MenuPress::Activate);
    assert_eq!(key(KeyCode::Space), MenuPress::Activate);
    assert_eq!(key(KeyCode::Escape), MenuPress::Close);
    assert_eq!(key(KeyCode::Menu), MenuPress::Close);
    assert_eq!(
        MenuPress::from_input(Input::Key(KeyCode::F(10), Modifiers { ctrl: false, alt: false, shift: true })),
        MenuPress::Close
    );
    assert_eq!(key(KeyCode::Char('m')), MenuPress::Other, "M ne coupe pas le son pendant que le menu a le clavier");
    assert_eq!(MenuPress::from_input(Input::Key(KeyCode::Enter, Modifiers::CTRL)), MenuPress::Other);
    assert_eq!(
        MenuPress::from_input(Input::Key(KeyCode::Right, Modifiers::CTRL)),
        MenuPress::Other,
        "Ctrl+Droite (image suivante) ne navigue pas dans le menu"
    );
}

/// T2 : Ctrl+P ouvre les Propriétés, Ctrl+Maj+P garde la liste de lecture, et l'entrée du menu appelle la même action.
#[test]
fn given_ctrl_p_and_ctrl_shift_p_when_resolved_then_properties_and_playlist_stay_distinct() {
    let mut m = with_folder();
    let ctrl_p = Input::Key(KeyCode::Char('p'), Modifiers::CTRL);
    let ctrl_shift_p = Input::Key(KeyCode::Char('p'), Modifiers { ctrl: true, alt: false, shift: true });

    assert_eq!(m.handle(ctrl_p, Duration::ZERO), [Effect::OpenProperties]);
    assert!(m.playlist().is_open(), "Ctrl+P ne ferme pas la liste de lecture");

    let playlist_was_open = m.playlist().is_open();
    let _ = m.handle(ctrl_shift_p, Duration::ZERO);
    assert_eq!(m.playlist().is_open(), !playlist_was_open, "Ctrl+Maj+P bascule toujours la liste de lecture");

    let mut menu = menu_of(&m);
    menu.select(4);
    let MenuStep::Perform(action) = menu.on_key(MenuPress::Activate) else { panic!("une action était attendue") };
    assert_eq!(action, ActionId::Properties);
    assert_eq!(m.perform(action), [Effect::OpenProperties]);
}
