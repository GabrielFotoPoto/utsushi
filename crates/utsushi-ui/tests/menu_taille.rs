//! Lot Z3, côté interface : le sous-menu « Taille de la fenêtre » du menu contextuel, sans fenêtre (maquette, sections
//! 1 et 3).

use utsushi_ui::actions::ActionId;
use utsushi_ui::menu::{ContextMenu, IntroMenu, MenuLevel, MenuPress, MenuStep, MenuTarget, ScaleChoice};
use utsushi_ui::{ActionTable, Model};

const SIZES: [ActionId; 5] = [
    ActionId::WindowScale25,
    ActionId::WindowScale50,
    ActionId::WindowScale100,
    ActionId::WindowScale150,
    ActionId::WindowScale200,
];

const USUAL: [ScaleChoice; 5] =
    [ScaleChoice::TooSmall, ScaleChoice::TooSmall, ScaleChoice::Fits, ScaleChoice::Adapted, ScaleChoice::Adapted];

fn menu_with(table: &ActionTable, scale: Option<[ScaleChoice; 5]>) -> ContextMenu {
    let model = Model::new(ActionTable::standard().expect("table"));
    let intro = IntroMenu { position_secs: 30, settable: true, retained: None };
    ContextMenu::open(model.playlist(), table).with_intro(Some(intro)).with_scale(scale)
}

fn scale_row(menu: &ContextMenu) -> usize {
    menu.items().iter().position(|item| item.target == MenuTarget::ScaleSubmenu).expect("ligne de la taille")
}

fn open_submenu(table: &ActionTable, scale: [ScaleChoice; 5]) -> ContextMenu {
    let mut menu = menu_with(table, Some(scale));
    let row = scale_row(&menu);
    menu.select(row);
    assert_eq!(menu.on_key(MenuPress::Right), MenuStep::Reshape);
    assert_eq!(menu.level(), MenuLevel::Scale);
    menu
}

#[test]
fn given_a_video_when_the_menu_opens_then_the_size_row_is_last_after_the_intro_row() {
    let menu = menu_with(&ActionTable::standard().expect("table"), Some(USUAL));
    let row = scale_row(&menu);
    assert_eq!(row, menu.items().len() - 1);
    assert_eq!(menu.items()[row - 1].target, MenuTarget::IntroSubmenu);
    assert_eq!((menu.items()[row].unavailable, menu.items()[row].kind()), (false, "scale-submenu"));
}

#[test]
fn given_no_video_when_the_size_row_gets_enter_or_right_then_nothing_opens() {
    let mut menu = menu_with(&ActionTable::standard().expect("table"), None);
    let row = scale_row(&menu);
    assert!(menu.items()[row].unavailable, "barrée");
    menu.select(row);
    assert_eq!(menu.on_key(MenuPress::Activate), MenuStep::Stay);
    assert_eq!(menu.on_key(MenuPress::Right), MenuStep::Stay);
    assert_eq!((menu.level(), menu.selected()), (MenuLevel::Main, row));
}

#[test]
fn given_the_submenu_when_it_opens_then_the_five_sizes_show_their_keys_and_no_check() {
    let menu = open_submenu(&ActionTable::standard().expect("table"), [ScaleChoice::Fits; 5]);
    let rows = menu.items();
    assert_eq!(rows.iter().map(|row| row.target).collect::<Vec<_>>(), SIZES.map(MenuTarget::Action));
    assert_eq!(
        rows.iter().map(|row| row.shortcut.as_str()).collect::<Vec<_>>(),
        ["Alt+1", "Alt+2", "Alt+3", "Alt+4", "Alt+5"]
    );
    assert!(rows.iter().all(|row| !row.checked && !row.unavailable && !row.adapted));
    assert_eq!(menu.selected(), 0);
}

#[test]
fn given_the_macos_table_when_the_submenu_opens_then_no_key_is_shown() {
    let menu = open_submenu(&ActionTable::macos().expect("table"), [ScaleChoice::Fits; 5]);
    assert!(menu.items().iter().all(|row| row.shortcut.is_empty()));
}

#[test]
fn given_a_refused_size_when_enter_is_pressed_on_its_row_then_nothing_happens() {
    let mut menu = open_submenu(&ActionTable::standard().expect("table"), USUAL);
    assert_eq!((menu.items()[0].unavailable, menu.items()[1].unavailable), (true, true), "atteignables");
    assert_eq!(menu.on_key(MenuPress::Activate), MenuStep::Stay);
    assert_eq!(menu.on_key(MenuPress::Down), MenuStep::Select(1));
    assert_eq!(menu.on_key(MenuPress::Activate), MenuStep::Stay);
}

#[test]
fn given_a_size_beyond_the_screen_when_listed_then_it_is_marked_adapted_and_still_applies() {
    let mut menu = open_submenu(&ActionTable::standard().expect("table"), USUAL);
    let marks: Vec<(bool, bool)> = menu.items().iter().map(|row| (row.adapted, row.unavailable)).collect();
    assert_eq!(marks, [(false, true), (false, true), (false, false), (true, false), (true, false)]);
    menu.select(4);
    assert_eq!(menu.on_key(MenuPress::Activate), MenuStep::Perform(ActionId::WindowScale200));
}

#[test]
fn given_the_submenu_when_left_is_pressed_then_the_size_row_is_selected_again() {
    let mut menu = open_submenu(&ActionTable::standard().expect("table"), USUAL);
    assert_eq!(menu.on_key(MenuPress::Left), MenuStep::Reshape);
    assert_eq!((menu.level(), menu.selected()), (MenuLevel::Main, scale_row(&menu)));
}
