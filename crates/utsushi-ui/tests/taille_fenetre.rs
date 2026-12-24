//! Lot Z1 : les touches de taille de fenêtre (Alt+1 à Alt+5), lues par le caractère produit, AZERTY compris.

use std::time::Duration;

use utsushi_ui::Model;
use utsushi_ui::actions::{ActionTable, Modifiers, input_from_slint};
use utsushi_ui::model::Effect;
use utsushi_ui::shortcuts::entries_from_table;

fn playing() -> Model {
    let mut model = Model::new(ActionTable::standard().expect("table"));
    model.opening();
    model.started(90_000_000);
    model
}

fn typed(model: &mut Model, text: &str, ctrl: bool, alt: bool, shift: bool) -> Vec<Effect> {
    let Some(input) = input_from_slint(text, Modifiers { ctrl, alt, shift }) else { return Vec::new() };
    model.handle(input, Duration::ZERO)
}

#[test]
fn given_an_azerty_or_digit_row_when_alt_is_held_then_each_key_asks_for_its_size() {
    for (keys, percent) in
        [(["1", "&"], 25), (["2", "é"], 50), (["3", "\""], 100), (["4", "'"], 150), (["5", "("], 200)]
    {
        for key in keys {
            assert_eq!(typed(&mut playing(), key, false, true, false), [Effect::ScaleWindow(percent)], "Alt+{key}");
        }
    }
}

#[test]
fn given_altgr_shift_or_no_alt_when_the_same_keys_are_typed_then_no_size_is_asked() {
    // AltGr sous Windows : Slint livre Ctrl+Alt, ou retire les deux quand un autre caractère est produit.
    for (text, ctrl, alt, shift) in [
        ("&", true, true, false),
        ("é", true, true, false),
        ("#", false, false, false),
        ("{", false, false, false),
        ("[", false, false, false),
        ("~", false, false, false),
        ("\"", true, false, false),
        ("1", false, true, true),
        ("1", false, false, false),
        ("é", false, false, false),
    ] {
        let effects = typed(&mut playing(), text, ctrl, alt, shift);
        assert!(!effects.iter().any(|e| matches!(e, Effect::ScaleWindow(_))), "{text} {ctrl} {alt} {shift}");
    }
}

#[test]
fn given_no_video_when_a_size_key_is_typed_then_nothing_happens() {
    let mut model = Model::new(ActionTable::standard().expect("table"));
    assert!(typed(&mut model, "1", false, true, false).is_empty());
}

#[test]
fn given_the_window_is_not_resized_yet_when_the_shortcuts_are_listed_then_the_size_keys_are_absent() {
    for table in [ActionTable::standard().expect("table"), ActionTable::macos().expect("table")] {
        for entry in entries_from_table(&table) {
            assert!(!entry.action.name().starts_with("window-scale"), "{}", entry.action.name());
        }
    }
}
