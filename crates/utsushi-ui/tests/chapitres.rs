//! Tests du lot « Chapitres » (#76) : raccourcis PageDown/PageUp et Alt+Droite/Alt+Gauche,
//! navigation suivant/précédent (seuil 3 s), fichier sans chapitre, et OSD « Chap. 2/3 : titre ».

use std::time::Duration;

use utsushi_ui::osd::OsdMessage;
use utsushi_ui::{
    ActionId, ActionTable, CHAPTER_PREV_THRESHOLD_US, Chapter, ContextState, Effect, Input, KeyCode, Model, Modifiers,
};

const T0: Duration = Duration::ZERO;

fn key(code: KeyCode) -> Input {
    Input::Key(code, Modifiers::default())
}

fn alt(code: KeyCode) -> Input {
    Input::Key(code, Modifiers { alt: true, ..Modifiers::default() })
}

fn model_with_three_chapters() -> Model {
    let mut model = Model::new(ActionTable::standard().expect("table"));
    model.opening();
    model.started(90_000_000);
    model.set_chapters(vec![
        Chapter { start_us: 0, title: "Intro".into() },
        Chapter { start_us: 30_000_000, title: "Acte 1".into() },
        Chapter { start_us: 60_000_000, title: "Final".into() },
    ]);
    model
}

#[test]
fn given_three_chapters_when_pagedown_twice_then_seeks_to_30s_then_60s_with_osd() {
    let mut model = model_with_three_chapters();

    let first = model.handle(key(KeyCode::PageDown), T0);
    assert!(matches!(first.first(), Some(Effect::Seek { target_us: 30_000_000, .. })), "{first:?}");
    assert_eq!(first.get(1), Some(&Effect::Osd(OsdMessage::Chapter { index: 2, total: 3, title: "Acte 1".into() })));

    let second = model.handle(key(KeyCode::PageDown), T0);
    assert!(matches!(second.first(), Some(Effect::Seek { target_us: 60_000_000, .. })), "{second:?}");
    assert_eq!(second.get(1), Some(&Effect::Osd(OsdMessage::Chapter { index: 3, total: 3, title: "Final".into() })));

    // Déjà au dernier chapitre : rien ne se passe.
    assert!(model.handle(key(KeyCode::PageDown), T0).is_empty());
}

#[test]
fn given_position_45s_when_pageup_then_returns_to_start_of_current_chapter_and_under_threshold_goes_previous() {
    let mut model = model_with_three_chapters();
    assert_eq!(CHAPTER_PREV_THRESHOLD_US, 3_000_000);

    // Position à 45 s (15 s après le début du chapitre 2 à 30 s, au-delà du seuil 3 s) -> revient à 30 s.
    let _ = model.position(45_000_000, 1);
    let back = model.handle(key(KeyCode::PageUp), T0);
    assert!(matches!(back.first(), Some(Effect::Seek { target_us: 30_000_000, .. })), "{back:?}");
    assert_eq!(back.get(1), Some(&Effect::Osd(OsdMessage::Chapter { index: 2, total: 3, title: "Acte 1".into() })));

    // Position à 31 s (1 s après 30 s, sous le seuil 3 s) -> recule au chapitre 1 (0 s).
    let _ = model.position(31_000_000, 2);
    let prev = model.handle(key(KeyCode::PageUp), T0);
    assert!(matches!(prev.first(), Some(Effect::Seek { target_us: 0, .. })), "{prev:?}");
    assert_eq!(prev.get(1), Some(&Effect::Osd(OsdMessage::Chapter { index: 1, total: 3, title: "Intro".into() })));
}

#[test]
fn given_alt_arrows_when_resolved_and_performed_then_identical_to_page_keys() {
    let table = ActionTable::standard().expect("table");
    let ctx = ContextState::default();
    assert_eq!(table.resolve(key(KeyCode::PageDown), ctx), Some(ActionId::NextChapter));
    assert_eq!(table.resolve(alt(KeyCode::Right), ctx), Some(ActionId::NextChapter));
    assert_eq!(table.resolve(key(KeyCode::PageUp), ctx), Some(ActionId::PreviousChapter));
    assert_eq!(table.resolve(alt(KeyCode::Left), ctx), Some(ActionId::PreviousChapter));

    let mut model = model_with_three_chapters();
    let e1 = model.handle(alt(KeyCode::Right), T0);
    assert!(matches!(e1.first(), Some(Effect::Seek { target_us: 30_000_000, .. })), "{e1:?}");
    let _ = model.position(45_000_000, 2);
    let e2 = model.handle(alt(KeyCode::Left), T0);
    assert!(matches!(e2.first(), Some(Effect::Seek { target_us: 30_000_000, .. })), "{e2:?}");
}

#[test]
fn given_file_without_chapters_when_chapter_keys_pressed_then_noop_without_error() {
    let mut model = Model::new(ActionTable::standard().expect("table"));
    model.opening();
    model.started(60_000_000);
    for input in [key(KeyCode::PageDown), key(KeyCode::PageUp), alt(KeyCode::Right), alt(KeyCode::Left)] {
        assert!(model.handle(input, T0).is_empty());
    }
    assert!(model.error().is_none());
}

#[test]
fn given_chapter_osd_message_when_inspected_then_kind_amount_total_and_title_match() {
    let msg = OsdMessage::Chapter { index: 2, total: 3, title: "Acte 1".into() };
    assert_eq!(msg.kind(), "chapter");
    assert_eq!(msg.amount(), 2);
    assert_eq!(msg.requested(), 3);
    assert_eq!(msg.detail(), "Acte 1");
}

#[test]
fn given_duplicate_chapter_timestamps_when_pageup_then_deduped_and_not_stuck() {
    let mut model = Model::new(ActionTable::standard().expect("table"));
    model.opening();
    model.started(90_000_000);
    model.set_chapters(vec![
        Chapter { start_us: 0, title: "Intro".into() },
        Chapter { start_us: 30_000_000, title: "Acte 1a".into() },
        Chapter { start_us: 30_000_000, title: "Acte 1b".into() },
        Chapter { start_us: 60_000_000, title: "Final".into() },
    ]);
    assert_eq!(model.chapters().len(), 3);
    // À 30 s, PageUp et Alt+Left reculent bien à 0 s sans rester bloqués sur le doublon.
    let _ = model.position(30_000_000, 1);
    let back = model.handle(key(KeyCode::PageUp), T0);
    assert!(matches!(back.first(), Some(Effect::Seek { target_us: 0, .. })), "{back:?}");
    let _ = model.position(30_000_000, 2);
    let back_alt = model.handle(alt(KeyCode::Left), T0);
    assert!(matches!(back_alt.first(), Some(Effect::Seek { target_us: 0, .. })), "{back_alt:?}");
}

#[test]
fn given_position_before_first_chapter_when_pageup_then_noop_without_jumping_forward() {
    let mut model = Model::new(ActionTable::standard().expect("table"));
    model.opening();
    model.started(90_000_000);
    model.set_chapters(vec![
        Chapter { start_us: 10_000_000, title: "Chap 1".into() },
        Chapter { start_us: 40_000_000, title: "Chap 2".into() },
    ]);
    let _ = model.position(5_000_000, 1);
    assert!(model.handle(key(KeyCode::PageUp), T0).is_empty());
    assert!(model.handle(alt(KeyCode::Left), T0).is_empty());
}

#[test]
fn given_chapter_and_osd_when_formatted_with_debug_then_title_is_redacted() {
    let secret = "ZZ-TEST-TITRE-CONFIDENTIEL";
    let chapter = Chapter { start_us: 30_000_000, title: secret.into() };
    let osd = OsdMessage::Chapter { index: 1, total: 2, title: secret.into() };
    let dbg_chapter = format!("{chapter:?}");
    let dbg_osd = format!("{osd:?}");
    assert!(!dbg_chapter.contains(secret), "fuite Debug sur Chapter: {dbg_chapter}");
    assert!(!dbg_osd.contains(secret), "fuite Debug sur OsdMessage::Chapter: {dbg_osd}");
}
