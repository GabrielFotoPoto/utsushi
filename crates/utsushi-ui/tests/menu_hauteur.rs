//! La hauteur du menu contextuel suit ses lignes **dès** qu'elles changent : le programme la lit pour poser la fenêtre
//! avant de la montrer, alors qu'une fenêtre cachée n'est jamais rendue. Sans écran (plateforme logicielle sans fenêtre
//! système), sur le vrai `ui/menu.slint`.

use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::{ComponentHandle, SharedString};
use utsushi_ui::{MenuRow, MenuWindow, set_menu_rows};

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

fn rows(count: usize) -> Vec<MenuRow> {
    (0..count).map(|_| MenuRow { kind: SharedString::from("open"), ..MenuRow::default() }).collect()
}

/// GIVEN le menu fermé sur un sous-menu d'une ligne WHEN il se rouvre au premier niveau THEN sa hauteur est tout de suite
/// celle de toutes ses lignes (et de même à la première ouverture, et dans le sens sous-menu).
#[test]
fn given_the_menu_rows_change_when_the_height_is_read_at_once_then_it_is_the_height_of_the_new_rows() {
    slint::platform::set_platform(Box::new(Headless)).expect("plateforme sans écran");
    let menu = MenuWindow::new().expect("fenêtre du menu");
    menu.show().expect("affichage");
    let height = |count: usize| {
        set_menu_rows(&menu, rows(count));
        menu.get_content_height()
    };

    let six = height(6);
    let one = height(1);
    assert!(six > 5.0 * one / 2.0, "six lignes à la première ouverture : {six} contre {one} pour une ligne");
    let row = (six - one) / 5.0;
    assert!(row > 0.0, "une ligne a une hauteur : {six} contre {one}");
    for _ in 0..10 {
        assert_eq!(height(6), six, "réouverture complète après le sous-menu");
        assert_eq!(height(1), one, "sous-menu à sa taille");
    }
}
