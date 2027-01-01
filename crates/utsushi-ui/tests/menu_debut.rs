//! Lot D-b3, côté interface : le sous-menu « Début des vidéos du dossier » du menu contextuel, sans fenêtre (maquette,
//! section 7).

use utsushi_ui::menu::{ContextMenu, IntroMenu, MenuLevel, MenuPress, MenuStep, MenuTarget};
use utsushi_ui::{ActionTable, Model};

fn menu_with(intro: Option<IntroMenu>) -> ContextMenu {
    let model = Model::new(ActionTable::standard().expect("table"));
    ContextMenu::open(model.playlist(), model.table()).with_intro(intro)
}

fn open_submenu(position_secs: u32, settable: bool, retained: Option<u32>) -> ContextMenu {
    let mut menu = menu_with(Some(IntroMenu { position_secs, settable, retained }));
    let row = menu.items().iter().position(|item| item.target == MenuTarget::IntroSubmenu).expect("ligne du début");
    menu.select(row);
    assert_eq!(menu.on_key(MenuPress::Right), MenuStep::Reshape);
    assert_eq!(menu.level(), MenuLevel::Intro);
    menu
}

/// Maquette 1.2 : sans vidéo, la ligne est là, barrée avec sa raison.
#[test]
fn given_no_video_when_the_intro_row_is_activated_then_nothing_opens() {
    let mut menu = menu_with(None);
    let row = menu.items().iter().position(|item| item.target == MenuTarget::IntroSubmenu).expect("ligne du début");
    assert!(menu.items()[row].unavailable, "barrée");
    menu.select(row);
    assert_eq!(menu.on_key(MenuPress::Activate), MenuStep::Stay);
    assert_eq!(menu.on_key(MenuPress::Right), MenuStep::Stay);
    assert_eq!((menu.level(), menu.selected()), (MenuLevel::Main, row));
}

#[test]
fn given_a_video_stopped_at_0_42_when_the_submenu_opens_then_it_offers_to_start_there_and_nothing_to_forget() {
    let mut menu = open_submenu(42, true, None);
    let rows = menu.items().to_vec();
    assert_eq!(
        rows.iter().map(|row| row.target).collect::<Vec<_>>(),
        [MenuTarget::IntroSet(42), MenuTarget::IntroChoose, MenuTarget::IntroForget]
    );
    assert_eq!((rows[0].label.as_str(), rows[0].unavailable, rows[0].kind()), ("0:42", false, "intro-set"));
    assert_eq!((rows[1].label.as_str(), rows[1].unavailable, rows[1].kind()), ("", false, "intro-choose"));
    assert_eq!((rows[2].label.as_str(), rows[2].unavailable, rows[2].kind()), ("", true, "intro-forget"));
    assert_eq!(menu.on_key(MenuPress::Activate), MenuStep::SetIntro(42), "D3");
    assert_eq!(menu.on_key(MenuPress::Down), MenuStep::Select(1));
    assert_eq!(menu.on_key(MenuPress::Activate), MenuStep::ChooseIntro);
}

#[test]
fn given_a_retained_intro_when_forget_is_chosen_then_the_menu_asks_to_forget_it() {
    let mut menu = open_submenu(65, true, Some(42));
    let rows = menu.items();
    assert_eq!((rows[0].label.as_str(), rows[2].label.as_str()), ("1:05", "0:42"));
    assert_eq!(menu.on_key(MenuPress::Down), MenuStep::Select(1));
    assert_eq!(menu.on_key(MenuPress::Down), MenuStep::Select(2));
    assert_eq!(menu.on_key(MenuPress::Activate), MenuStep::ForgetIntro, "D9");
}

#[test]
fn given_a_position_out_of_range_when_enter_is_pressed_on_its_row_then_nothing_happens() {
    let mut menu = open_submenu(0, false, None);
    assert_eq!((menu.selected(), menu.items()[0].unavailable), (0, true), "D8 : atteignable");
    assert_eq!(menu.on_key(MenuPress::Activate), MenuStep::Stay);
    assert_eq!(menu.on_key(MenuPress::Down), MenuStep::Select(1));
    assert_eq!(menu.on_key(MenuPress::Down), MenuStep::Select(2));
    assert_eq!(menu.on_key(MenuPress::Activate), MenuStep::Stay, "rien à oublier");
    assert_eq!(menu.on_key(MenuPress::Close), MenuStep::Reshape);
    assert_eq!(menu.level(), MenuLevel::Main);
}

/// GIVEN une vidéo à 0:02 WHEN le sous-menu s'ouvre THEN « Commencer les vidéos de ce dossier ici (0:02) » est active.
#[test]
fn given_a_video_at_0_02_when_the_intro_menu_opens_then_starting_here_is_active() {
    let mut menu = open_submenu(2, true, None);
    let row = menu.items()[0].clone();
    assert_eq!(row.target, MenuTarget::IntroSet(2));
    assert_eq!((row.label.as_str(), row.unavailable, row.kind()), ("0:02", false, "intro-set"));
    assert_eq!(menu.on_key(MenuPress::Activate), MenuStep::SetIntro(2));
}

/// GIVEN une vidéo à 0:00 WHEN le sous-menu s'ouvre THEN la ligne est grisée et Entrée ne fait rien.
#[test]
fn given_a_video_at_0_00_when_the_intro_menu_opens_then_starting_here_is_greyed_out() {
    let mut menu = open_submenu(0, false, None);
    assert_eq!(menu.items()[0].target, MenuTarget::IntroSet(0));
    assert!(menu.items()[0].unavailable, "ligne grisée");
    assert_eq!(menu.on_key(MenuPress::Activate), MenuStep::Stay);
}

/// GIVEN aucune vidéo WHEN le menu s'ouvre THEN la ligne du début est barrée et « Choisir le début... » n'existe pas.
#[test]
fn given_no_video_when_the_menu_opens_then_the_intro_row_is_greyed_and_the_choose_row_is_absent() {
    let menu = menu_with(None);
    let rows = menu.items();
    let intro = rows.iter().find(|row| row.target == MenuTarget::IntroSubmenu).expect("ligne du début");
    assert!(intro.unavailable, "comme le reste du sous-menu");
    assert!(rows.iter().all(|row| row.target != MenuTarget::IntroChoose), "aucune ligne de saisie sans vidéo");
}
