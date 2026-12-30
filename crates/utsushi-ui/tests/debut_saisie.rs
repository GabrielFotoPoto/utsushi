//! Lot début du dossier : la saisie directe du début, côté modèle (sans fenêtre). Les formats de temps sont
//! ceux de « Aller à un temps », plus les secondes seules (« 2 » vaut 2 s), bornes 0:01 à 5:00.

use std::time::Duration;

use utsushi_ui::Input;
use utsushi_ui::actions::{ActionId, ActionTable, KeyCode, Modifiers};
use utsushi_ui::model::{Effect, Model};
use utsushi_ui::temps::{INTRO_MAX_SECS, INTRO_MIN_SECS, TimeError, parse_intro_seconds};

const SECOND: i64 = 1_000_000;
const DURATION: i64 = 600 * SECOND;

fn playing() -> Model {
    let mut m = Model::new(ActionTable::standard().expect("table"));
    m.opening();
    m.started(DURATION);
    m
}

fn at(m: &mut Model, position_us: i64) {
    m.position(position_us, m.seek_serial());
}

fn open_intro(m: &mut Model, retained: Option<u32>) {
    let effects = m.open_intro_input(retained);
    assert!(effects.is_empty(), "ouvrir la saisie ne déplace pas la vidéo : {effects:?}");
    assert!(m.goto_open() && m.goto_is_intro());
}

fn press(m: &mut Model, code: KeyCode, modifiers: Modifiers) -> Vec<Effect> {
    m.handle(Input::Key(code, modifiers), Duration::ZERO)
}

/// GIVEN une vidéo ouverte à n'importe quelle position WHEN on saisit « 2 » ou « 0:02 » et on valide THEN le début
/// vaut 2 s et la vidéo en cours ne bouge pas.
#[test]
fn given_a_video_open_at_any_position_when_2_or_0_02_is_validated_then_2s_is_retained_without_moving_the_video() {
    for text in ["2", "0:02"] {
        let mut m = playing();
        at(&mut m, 42 * SECOND);
        open_intro(&mut m, None);
        let effects = m.submit_goto(text);
        assert_eq!(effects, [Effect::SetIntro(2)], "{text}");
        assert!(!m.goto_open(), "{text} : la boîte se ferme");
        assert!(m.goto_error().is_none(), "{text}");
        assert_eq!(m.position_us(), 42 * SECOND, "{text} : la vidéo ne bouge pas");
        assert!(!effects.iter().any(|e| matches!(e, Effect::Seek { .. } | Effect::Pause | Effect::Resume)));
    }
}

/// GIVEN un début retenu WHEN la saisie s'ouvre THEN le champ propose ce début sous la forme d'un temps.
#[test]
fn given_a_retained_intro_when_the_input_opens_then_it_is_prefilled_and_the_goto_box_keeps_its_own_mode() {
    let mut m = playing();
    open_intro(&mut m, Some(42));
    assert_eq!(m.goto_prefill(), "00:42");
    m.perform(ActionId::CloseGoto);
    m.perform(ActionId::GotoTime);
    assert!(m.goto_open() && !m.goto_is_intro());
    assert_eq!(m.goto_prefill(), "");
}

/// GIVEN « 0 », « 5:01 », « abc » ou un champ vide WHEN on valide THEN une erreur s'affiche et rien n'est retenu.
#[test]
fn given_an_invalid_intro_entry_when_validated_then_an_error_is_shown_and_nothing_is_retained() {
    for (text, kind) in [
        ("0", TimeError::OutOfRange),
        ("5:01", TimeError::OutOfRange),
        ("abc", TimeError::NotATime),
        ("", TimeError::NotATime),
    ] {
        let mut m = playing();
        at(&mut m, 42 * SECOND);
        open_intro(&mut m, Some(42));
        let effects = m.submit_goto(text);
        assert!(effects.is_empty(), "{text:?} : rien n'est enregistré ni cherché : {effects:?}");
        assert!(m.goto_open(), "{text:?} : la boîte reste ouverte");
        let error = m.goto_error().expect("message dans la boîte");
        assert_eq!(error.kind, kind, "{text:?}");
        assert_eq!(error.input, text.trim(), "{text:?}");
        assert_eq!(m.position_us(), 42 * SECOND, "{text:?} : la vidéo ne bouge pas");
    }
}

/// GIVEN le début du dossier WHEN on lit les bornes THEN 0:01 et 5:00 sont acceptés, hors bornes refusé.
#[test]
fn given_the_intro_range_when_parsed_then_only_1_to_300_seconds_are_accepted() {
    assert_eq!((INTRO_MIN_SECS, INTRO_MAX_SECS), (1, 300));
    for (text, secs) in [("2", 2), ("0:02", 2), ("0:01", 1), ("1", 1), ("5:00", 300), ("300", 300)] {
        assert_eq!(parse_intro_seconds(text), Ok(secs), "{text}");
    }
    for (text, kind) in [
        ("0", TimeError::OutOfRange),
        ("5:01", TimeError::OutOfRange),
        ("301", TimeError::OutOfRange),
        ("abc", TimeError::NotATime),
        ("", TimeError::NotATime),
    ] {
        assert_eq!(parse_intro_seconds(text), Err(kind), "{text}");
    }
}

/// GIVEN la boîte ouverte WHEN Échap THEN rien ne change et elle se ferme.
#[test]
fn given_the_intro_box_open_when_escape_then_the_box_closes_and_nothing_is_changed() {
    let mut m = playing();
    at(&mut m, 42 * SECOND);
    open_intro(&mut m, Some(42));
    let effects = press(&mut m, KeyCode::Escape, Modifiers::NONE);
    assert!(effects.is_empty(), "{effects:?}");
    assert!(!m.goto_open());
    assert!(m.goto_error().is_none());
    assert_eq!(m.position_us(), 42 * SECOND);
}

/// GIVEN la boîte ouverte WHEN un autre fichier s'ouvre THEN elle se ferme sans rien enregistrer.
#[test]
fn given_the_intro_box_open_when_another_file_opens_then_it_closes_without_retaining_anything() {
    let mut m = playing();
    at(&mut m, 42 * SECOND);
    open_intro(&mut m, Some(42));
    let effects = m.opening();
    assert!(!m.goto_open());
    assert!(!m.goto_is_intro());
    assert!(!effects.iter().any(|e| matches!(e, Effect::SetIntro(_))), "{effects:?}");
}

/// GIVEN le plein écran WHEN on choisit « Choisir le début... » THEN le plein écran est quitté, la boîte du début
/// s'ouvre préremplie et la lecture continue sans pause.
#[test]
fn given_fullscreen_when_the_intro_choice_is_made_then_fullscreen_is_left_and_the_intro_box_opens_prefilled() {
    let mut m = playing();
    at(&mut m, 42 * SECOND);
    let effects = m.perform(ActionId::ToggleFullscreen);
    assert_eq!(effects, [Effect::SetFullscreen(true)]);
    assert!(m.is_fullscreen());
    let effects = m.open_intro_input(Some(42));
    assert_eq!(effects, [Effect::SetFullscreen(false)]);
    assert!(!m.is_fullscreen(), "le plein écran est quitté");
    assert!(m.goto_open() && m.goto_is_intro(), "la boîte du début est ouverte");
    assert_eq!(m.goto_prefill(), "00:42", "la boîte est préremplie du début retenu");
    assert!(m.is_playing(), "la lecture continue sans pause");
    assert_eq!(m.position_us(), 42 * SECOND, "la vidéo ne bouge pas");
}
