//! Tests de l'écran « Raccourcis clavier » : génération depuis la table d'actions (chaque action liée apparaît
//! exactement une fois), ouverture (F1, Maj+?, menu contextuel), fermeture (Échap, F1), lecture continue sans pause.

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::time::Duration;

use utsushi_ui::menu::{ContextMenu, MenuPress, MenuStep};
use utsushi_ui::shortcuts::{ShortcutGroup, ShortcutsPress, entries_from_table, is_listed};
use utsushi_ui::{ActionId, ActionTable, ContextState, Effect, Input, KeyCode, Model, Modifiers};

const T0: Duration = Duration::ZERO;

fn key(code: KeyCode) -> Input {
    Input::Key(code, Modifiers::NONE)
}

fn shift_key(code: KeyCode) -> Input {
    Input::Key(code, Modifiers { ctrl: false, alt: false, shift: true })
}

fn playing_model() -> Model {
    let mut m = Model::new(ActionTable::standard().expect("table"));
    m.opening();
    m.started(90_000_000);
    assert!(m.is_playing());
    m
}

#[test]
fn given_standard_table_when_shortcuts_built_then_every_bound_action_appears_once() {
    let table = ActionTable::standard().expect("table");
    let entries = entries_from_table(&table);

    let mut seen = HashSet::new();
    for entry in &entries {
        assert!(!entry.keys.is_empty(), "{} sans touche", entry.action.name());
        assert!(seen.insert(entry.action), "{} apparaît deux fois", entry.action.name());
    }
    for action in ActionId::ALL {
        if is_listed(action) && !table.inputs_of(action).is_empty() {
            assert!(seen.contains(&action), "action liée absente de l'écran raccourcis : {}", action.name());
        }
    }
    // Tous les groupes de la maquette sont présents dans l'ordre.
    let groups: Vec<ShortcutGroup> = {
        let mut g = Vec::new();
        for e in &entries {
            if g.last() != Some(&e.group) {
                g.push(e.group);
            }
        }
        g
    };
    assert_eq!(groups, ShortcutGroup::ALL);

    // Les actions de chapitres (#76/#234) apparaissent bien dans NAVIGATION avec leurs touches lues dans la table.
    let next_ch = entries.iter().find(|e| e.action == ActionId::NextChapter).expect("next-chapter présent");
    assert_eq!(next_ch.group, ShortcutGroup::Navigation);
    assert!(next_ch.keys.contains("PageDown") && next_ch.keys.contains("Alt+Right"), "{}", next_ch.keys);
    let prev_ch = entries.iter().find(|e| e.action == ActionId::PreviousChapter).expect("previous-chapter présent");
    assert_eq!(prev_ch.group, ShortcutGroup::Navigation);
    assert!(prev_ch.keys.contains("PageUp") && prev_ch.keys.contains("Alt+Left"), "{}", prev_ch.keys);
}

#[test]
fn given_texts_slint_when_checked_then_every_action_has_a_translated_label() {
    let texts = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("ui/texts.slint")).expect("texts.slint");
    for action in ActionId::ALL.into_iter().filter(|action| is_listed(*action)) {
        let needle = format!("kind == \"{}\"", action.name());
        assert!(texts.contains(&needle), "libellé manquant dans texts.slint pour {}", action.name());
    }
}

#[test]
fn given_playing_video_when_shortcuts_opened_and_closed_then_playback_continues_without_pause() {
    let mut m = playing_model();

    // Ouverture par F1 : la vidéo continue sans pause.
    let open = m.handle(key(KeyCode::F(1)), T0);
    assert_eq!(open, [Effect::SetShortcutsOpen(true)]);
    assert!(m.shortcuts_open());
    assert!(m.is_playing());
    assert!(!open.contains(&Effect::Pause));

    // Fermeture par Échap : la vidéo continue toujours.
    let close = m.handle(key(KeyCode::Escape), T0);
    assert_eq!(close, [Effect::SetShortcutsOpen(false)]);
    assert!(!m.shortcuts_open());
    assert!(m.is_playing());

    // Ouverture par Maj+?, fermeture par F1.
    assert_eq!(m.handle(shift_key(KeyCode::Char('?')), T0), [Effect::SetShortcutsOpen(true)]);
    assert!(m.shortcuts_open());
    assert_eq!(m.handle(key(KeyCode::F(1)), T0), [Effect::SetShortcutsOpen(false)]);
    assert!(!m.shortcuts_open());
    assert!(m.is_playing());
}

#[test]
fn given_fullscreen_video_when_shortcuts_opened_and_escape_pressed_then_only_shortcuts_closes() {
    let mut m = playing_model();
    assert_eq!(m.handle(key(KeyCode::F(11)), T0), [Effect::SetFullscreen(true)]);
    assert!(m.is_fullscreen());

    assert_eq!(m.handle(key(KeyCode::F(1)), T0), [Effect::SetShortcutsOpen(true)]);
    assert!(m.shortcuts_open());

    // Échap ferme d'abord les raccourcis, sans quitter le plein écran ni mettre en pause.
    let effects = m.handle(key(KeyCode::Escape), T0);
    assert_eq!(effects, [Effect::SetShortcutsOpen(false)]);
    assert!(!m.shortcuts_open());
    assert!(m.is_fullscreen());
    assert!(m.is_playing());
}

#[test]
fn given_shortcuts_window_keys_when_mapped_then_escape_and_f1_close_and_others_pass_through() {
    assert_eq!(ShortcutsPress::from_input(key(KeyCode::Escape)), ShortcutsPress::Close);
    assert_eq!(ShortcutsPress::from_input(key(KeyCode::F(1))), ShortcutsPress::Close);
    assert_eq!(ShortcutsPress::from_input(key(KeyCode::Tab)), ShortcutsPress::Other);
    assert_eq!(ShortcutsPress::from_input(key(KeyCode::Space)), ShortcutsPress::Other);
    assert_eq!(ShortcutsPress::from_input(Input::Key(KeyCode::F(1), Modifiers::CTRL)), ShortcutsPress::Other);

    // Table standard : F1 et Maj+? sont libres hors ShortcutsShown.
    let table = ActionTable::standard().expect("table");
    let default_ctx = ContextState::default();
    assert_eq!(table.resolve(key(KeyCode::F(1)), default_ctx), Some(ActionId::Shortcuts));
    assert_eq!(table.resolve(shift_key(KeyCode::Char('?')), default_ctx), Some(ActionId::Shortcuts));
}

#[test]
fn given_context_menu_when_opened_then_shortcuts_entry_is_present_and_triggers_shortcuts() {
    let m = playing_model();
    let mut menu = ContextMenu::open(m.playlist(), m.table());
    assert_eq!(menu.items().last().map(|i| i.target), Some(utsushi_ui::menu::MenuTarget::Action(ActionId::Shortcuts)));
    assert_eq!(menu.items().last().map(|i| i.shortcut.as_str()), Some("F1"));
    assert_eq!(menu.on_key(MenuPress::Last), MenuStep::Select(menu.items().len() - 1));
    assert_eq!(menu.on_key(MenuPress::Activate), MenuStep::Perform(ActionId::Shortcuts));
}
