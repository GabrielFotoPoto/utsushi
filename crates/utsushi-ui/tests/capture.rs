use std::time::Duration;
use utsushi_ui::actions::{ActionId, ActionTable, Input, KeyCode, Modifiers};
use utsushi_ui::menu::{ContextMenu, MenuTarget};
use utsushi_ui::model::{Effect, Model};
use utsushi_ui::playlist::PlaylistState;
use utsushi_ui::shortcuts::entries_from_table;

fn ctrl_s() -> Input {
    Input::Key(KeyCode::Char('s'), Modifiers::CTRL)
}

fn ctrl_c() -> Input {
    Input::Key(KeyCode::Char('c'), Modifiers::CTRL)
}

#[test]
fn critere_1_et_5_video_affichee_ctrl_s_et_ctrl_c_declenchent_capture_et_copie() {
    let mut model = Model::new(ActionTable::standard().unwrap());
    model.opening();
    model.started(60_000_000);

    assert_eq!(model.handle(ctrl_s(), Duration::ZERO), vec![Effect::CaptureImage]);
    assert_eq!(model.handle(ctrl_c(), Duration::ZERO), vec![Effect::CopyImage]);

    // En plein ecran aussi.
    let _ = model.perform(ActionId::ToggleFullscreen);
    assert!(model.is_fullscreen());
    assert_eq!(model.handle(ctrl_s(), Duration::ZERO), vec![Effect::CaptureImage]);
    assert_eq!(model.handle(ctrl_c(), Duration::ZERO), vec![Effect::CopyImage]);
}

#[test]
fn critere_5_champ_texte_avec_focus_laisse_ctrl_c_au_champ() {
    let mut model = Model::new(ActionTable::standard().unwrap());
    model.opening();
    model.started(60_000_000);
    // Simule l'ouverture du champ texte « Aller a un temps » (control_focused = true).
    model.set_control_focused(true);

    assert!(!model.is_bound(ctrl_c()), "Ctrl+C ne doit pas etre capte quand un champ texte a le focus");
    assert!(model.handle(ctrl_c(), Duration::ZERO).is_empty());
}

#[test]
fn critere_7_sans_video_actions_et_menu_desactives_sans_erreur() {
    let table = ActionTable::standard().unwrap();
    let mut model = Model::new(table.clone());
    // Ecran vide
    assert!(model.handle(ctrl_s(), Duration::ZERO).is_empty());
    assert!(model.handle(ctrl_c(), Duration::ZERO).is_empty());
    assert!(model.error().is_none());

    // Menu contextuel sans video : entrees marquees indisponibles.
    let menu = ContextMenu::open(&PlaylistState::default(), &table).with_capture(false, &table);
    let save_item = menu.items().iter().find(|i| i.target == MenuTarget::Action(ActionId::CaptureImage)).unwrap();
    let copy_item = menu.items().iter().find(|i| i.target == MenuTarget::Action(ActionId::CopyImage)).unwrap();
    assert!(save_item.unavailable);
    assert!(copy_item.unavailable);

    // Avec video : entrees actives.
    let menu_video = ContextMenu::open(&PlaylistState::default(), &table).with_capture(true, &table);
    let save_item = menu_video.items().iter().find(|i| i.target == MenuTarget::Action(ActionId::CaptureImage)).unwrap();
    let copy_item = menu_video.items().iter().find(|i| i.target == MenuTarget::Action(ActionId::CopyImage)).unwrap();
    assert!(!save_item.unavailable);
    assert!(!copy_item.unavailable);
}

#[test]
fn raccourcis_f1_incluent_capture_et_copie() {
    let table = ActionTable::standard().unwrap();
    let entries = entries_from_table(&table);
    assert!(entries.iter().any(|e| e.action == ActionId::CaptureImage));
    assert!(entries.iter().any(|e| e.action == ActionId::CopyImage));
}

/// Assemblage capture + chapitres : Ctrl+S, Ctrl+C et Ctrl+Maj+C restent distincts sur les deux tables.
#[test]
fn ctrl_s_ctrl_c_et_ctrl_maj_c_restent_distincts_sur_windows_et_macos() {
    let ctrl_shift_c = Input::Key(KeyCode::Char('c'), Modifiers { shift: true, ..Modifiers::CTRL });
    for table in [ActionTable::standard().unwrap(), ActionTable::macos().unwrap()] {
        for (input, expected) in [(ctrl_s(), Effect::CaptureImage), (ctrl_c(), Effect::CopyImage)] {
            let mut model = Model::new(table.clone());
            model.opening();
            model.started(60_000_000);
            assert_eq!(model.handle(input, Duration::ZERO), vec![expected]);
        }
        let mut model = Model::new(table);
        model.opening();
        model.started(60_000_000);
        let effects = model.handle(ctrl_shift_c, Duration::ZERO);
        assert!(!effects.contains(&Effect::CaptureImage) && !effects.contains(&Effect::CopyImage));
        assert!(model.is_bound(ctrl_shift_c));
    }
}
