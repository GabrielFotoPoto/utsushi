//! Sous-lot 2.3, navigation dans le temps (C77 à C80) : les sauts de 30 s et de 5 min, la boîte « Aller à un temps »
//! et le temps restant, par le modèle et la table d'actions, sans fenêtre (les fenêtres sans écran sont dans
//! `fenetre_sans_ecran.rs`).

use std::time::Duration;

use utsushi_ui::actions::{ActionId, ActionTable, KeyCode, Modifiers};
use utsushi_ui::model::{END_GUARD_US, Effect, Model};
use utsushi_ui::temps::TimeError;
use utsushi_ui::{ErrorKind, Input, UserError};

const DURATION: i64 = 150_000_000;
const SHIFT: Modifiers = Modifiers { ctrl: false, alt: false, shift: true };
const CTRL_SHIFT: Modifiers = Modifiers { ctrl: true, alt: false, shift: true };

fn playing(duration: i64) -> Model {
    let mut m = Model::new(ActionTable::standard().expect("table"));
    m.opening();
    m.started(duration);
    m
}

fn press(m: &mut Model, code: KeyCode, modifiers: Modifiers) -> Vec<Effect> {
    m.handle(Input::Key(code, modifiers), Duration::ZERO)
}

fn seeks(effects: &[Effect]) -> Vec<i64> {
    effects
        .iter()
        .filter_map(|e| if let Effect::Seek { target_us, .. } = e { Some(*target_us) } else { None })
        .collect()
}

fn at(m: &mut Model, position_us: i64) {
    m.position(position_us, m.seek_serial());
}

// --- C77 : sauts ---

#[test]
fn given_the_playback_when_shift_right_then_the_position_advances_by_30_seconds() {
    let mut m = playing(DURATION);
    at(&mut m, 10_000_000);
    assert_eq!(seeks(&press(&mut m, KeyCode::Right, SHIFT)), [40_000_000]);
    assert_eq!(seeks(&press(&mut m, KeyCode::Left, SHIFT)), [10_000_000]);
}

#[test]
fn given_the_playback_when_ctrl_shift_arrows_then_the_position_moves_by_5_minutes() {
    let long = 3_600_000_000;
    let mut m = playing(long);
    at(&mut m, 600_000_000);
    assert_eq!(seeks(&press(&mut m, KeyCode::Right, CTRL_SHIFT)), [900_000_000]);
    assert_eq!(seeks(&press(&mut m, KeyCode::Left, CTRL_SHIFT)), [600_000_000]);
}

#[test]
fn given_a_jump_past_the_ends_when_pressed_then_the_target_stays_in_zero_to_duration_minus_100_ms() {
    let mut m = playing(DURATION);
    at(&mut m, 140_000_000);
    assert_eq!(seeks(&press(&mut m, KeyCode::Right, SHIFT)), [DURATION - END_GUARD_US], "borné à la fin");
    assert_eq!(seeks(&press(&mut m, KeyCode::Right, CTRL_SHIFT)), [DURATION - END_GUARD_US]);
    at(&mut m, 20_000_000);
    assert_eq!(seeks(&press(&mut m, KeyCode::Left, SHIFT)), [0], "borné au début");
    assert_eq!(seeks(&press(&mut m, KeyCode::Left, CTRL_SHIFT)), [0]);
}

#[test]
fn given_the_three_steps_when_pressed_in_a_row_then_each_one_adds_to_the_last_target_and_the_serial_grows() {
    let long = 3_600_000_000;
    let mut m = playing(long);
    at(&mut m, 0);
    let first = press(&mut m, KeyCode::Right, Modifiers::NONE);
    let second = press(&mut m, KeyCode::Right, SHIFT);
    let third = press(&mut m, KeyCode::Right, CTRL_SHIFT);
    assert_eq!((seeks(&first), seeks(&second), seeks(&third)), (vec![5_000_000], vec![35_000_000], vec![335_000_000]));
    let serial = |effects: &[Effect]| match effects[0] {
        Effect::Seek { serial, .. } => serial,
        _ => panic!("seek attendu"),
    };
    assert!(serial(&first) < serial(&second) && serial(&second) < serial(&third), "C3 : la dernière demande l'emporte");
}

#[test]
fn given_no_video_when_a_jump_is_pressed_then_nothing_happens() {
    let mut m = Model::new(ActionTable::standard().expect("table"));
    assert!(press(&mut m, KeyCode::Right, SHIFT).is_empty());
    assert!(press(&mut m, KeyCode::Right, CTRL_SHIFT).is_empty());
}

#[test]
fn given_the_preferences_panel_when_a_jump_is_pressed_then_nothing_happens() {
    let mut m = playing(DURATION);
    m.perform(ActionId::Preferences);
    assert!(press(&mut m, KeyCode::Right, SHIFT).is_empty());
}

#[test]
fn given_a_jump_when_triggered_by_a_button_then_it_takes_the_same_path_as_the_key() {
    let by_key = seeks(&press(&mut playing(DURATION), KeyCode::Right, SHIFT));
    let by_action = seeks(&playing(DURATION).perform(ActionId::ForwardMedium));
    assert_eq!(by_key, by_action);
}

// --- C78 : aller à un temps ---

#[test]
fn given_a_duration_of_150_seconds_when_01_30_is_entered_then_playback_resumes_at_90_seconds() {
    let mut m = playing(DURATION);
    press(&mut m, KeyCode::Char('t'), Modifiers::CTRL);
    assert!(m.goto_open(), "Ctrl+T ouvre la boîte");
    let effects = m.submit_goto("01:30");
    assert_eq!(seeks(&effects), [90_000_000]);
    assert!(!m.goto_open(), "la boîte se ferme");
    assert!(m.goto_error().is_none());
    assert!(m.is_playing(), "la lecture n'a jamais été interrompue");
    assert!(!effects.contains(&Effect::Pause));
}

#[test]
fn given_the_goto_box_when_opened_then_playback_goes_on_without_any_pause() {
    let mut m = playing(DURATION);
    let effects = press(&mut m, KeyCode::Char('t'), Modifiers::CTRL);
    assert!(!effects.contains(&Effect::Pause), "aucune pause : la boîte est dans la barre");
    assert!(m.is_playing());
}

#[test]
fn given_the_goto_box_when_the_exact_duration_is_entered_then_the_seek_stops_at_the_last_image() {
    let mut m = playing(DURATION);
    m.perform(ActionId::GotoTime);
    assert_eq!(seeks(&m.submit_goto("02:30")), [DURATION - END_GUARD_US]);
}

// --- C79 : erreurs ---

#[test]
fn given_a_duration_of_150_seconds_when_a_bad_time_is_entered_then_the_box_stays_open_with_a_message_and_playback_goes_on()
 {
    for (text, kind) in [
        ("99:00", TimeError::OutOfRange),
        ("abc", TimeError::NotATime),
        ("1:2:3:4", TimeError::NotATime),
        ("", TimeError::NotATime),
    ] {
        let mut m = playing(DURATION);
        at(&mut m, 42_000_000);
        m.perform(ActionId::GotoTime);
        let effects = m.submit_goto(text);
        assert!(effects.is_empty(), "{text:?} : aucun seek ni pause");
        assert!(m.goto_open(), "{text:?} : la boîte reste ouverte");
        let error = m.goto_error().expect("message");
        assert_eq!(error.kind, kind, "{text:?}");
        assert_eq!(error.input, text.trim());
        assert!(m.is_playing(), "{text:?} : la lecture continue");
        assert_eq!(m.position_us(), 42_000_000, "{text:?} : la position ne bouge pas");
    }
}

#[test]
fn given_an_error_when_a_valid_time_is_then_entered_then_the_message_goes_away_and_the_seek_happens() {
    let mut m = playing(DURATION);
    m.perform(ActionId::GotoTime);
    m.submit_goto("99:00");
    assert!(m.goto_error().is_some());
    assert_eq!(seeks(&m.submit_goto("01:30")), [90_000_000]);
    assert!(m.goto_error().is_none());
    assert!(!m.goto_open());
}

#[test]
fn given_a_hostile_entry_when_refused_then_the_message_keeps_a_bounded_clean_copy() {
    let mut m = playing(DURATION);
    m.perform(ActionId::GotoTime);
    let hostile = format!("{}\u{202e}\n\t", "x".repeat(500));
    m.submit_goto(&hostile);
    let error = m.goto_error().expect("message");
    assert!(error.input.chars().count() <= 33, "recopie bornée : {}", error.input.chars().count());
    assert!(error.input.chars().all(|c| !c.is_control() && c != '\u{202e}'), "aucun caractère de contrôle ni BiDi");
}

#[test]
fn given_no_box_when_a_time_is_submitted_then_nothing_happens() {
    let mut m = playing(DURATION);
    assert!(m.submit_goto("01:30").is_empty());
    assert!(m.goto_error().is_none());
}

// --- Ouverture, fermeture ---

#[test]
fn given_the_box_open_when_escape_then_it_closes_without_seeking_and_the_error_is_forgotten() {
    let mut m = playing(DURATION);
    m.perform(ActionId::GotoTime);
    m.submit_goto("abc");
    assert!(press(&mut m, KeyCode::Escape, Modifiers::NONE).is_empty());
    assert!(!m.goto_open());
    assert!(m.goto_error().is_none());
    m.perform(ActionId::GotoTime);
    assert!(m.goto_error().is_none(), "rouverte, la boîte est vide de message");
}

#[test]
fn given_the_box_closed_when_escape_then_nothing_else_is_closed() {
    let mut m = playing(DURATION);
    assert!(press(&mut m, KeyCode::Escape, Modifiers::NONE).is_empty());
}

#[test]
fn given_the_box_cannot_open_when_no_video_the_preferences_or_fullscreen_then_it_stays_closed() {
    let mut empty = Model::new(ActionTable::standard().expect("table"));
    empty.perform(ActionId::GotoTime);
    assert!(!empty.goto_open(), "sans vidéo");

    let mut prefs = playing(DURATION);
    prefs.perform(ActionId::Preferences);
    prefs.perform(ActionId::GotoTime);
    assert!(!prefs.goto_open(), "préférences ouvertes");

    let mut full = playing(DURATION);
    full.perform(ActionId::ToggleFullscreen);
    full.perform(ActionId::GotoTime);
    assert!(!full.goto_open(), "plein écran : pas de boîte (la barre du plein écran n'en a pas)");
}

#[test]
fn given_the_box_open_when_preferences_fullscreen_a_new_file_an_error_or_the_end_of_the_file_come_then_it_closes() {
    let open = || {
        let mut m = playing(DURATION);
        m.perform(ActionId::GotoTime);
        assert!(m.goto_open());
        m
    };
    let mut m = open();
    m.perform(ActionId::Preferences);
    assert!(!m.goto_open(), "préférences");
    let mut m = open();
    m.perform(ActionId::ToggleFullscreen);
    assert!(!m.goto_open(), "plein écran");
    let mut m = open();
    m.opening();
    assert!(!m.goto_open(), "autre fichier");
    let mut m = open();
    m.failed(UserError::new(ErrorKind::Corrupt));
    assert!(!m.goto_open(), "erreur");
    let mut m = open();
    m.closed();
    assert!(!m.goto_open(), "fermeture");
}

#[test]
fn given_the_box_open_when_the_file_ends_then_it_stays_open_because_the_user_may_still_go_back() {
    let mut m = playing(DURATION);
    m.perform(ActionId::GotoTime);
    m.ended();
    assert!(m.goto_open());
    assert_eq!(seeks(&m.submit_goto("00:10")), [10_000_000]);
    assert!(!m.is_ended(), "un seek relance la lecture");
}

// --- C80 : temps restant ---

#[test]
fn given_the_remaining_toggle_when_playback_advances_then_the_right_time_is_minus_and_decreases() {
    let mut m = playing(DURATION);
    assert_eq!(m.right_time_text(), "02:30");
    at(&mut m, 42_000_000);
    press(&mut m, KeyCode::Char('t'), CTRL_SHIFT);
    assert!(m.remaining());
    assert_eq!(m.right_time_text(), "-01:48");
    at(&mut m, 100_000_000);
    assert_eq!(m.right_time_text(), "-00:50");
}

#[test]
fn given_the_remaining_toggle_when_the_file_ends_then_it_reads_minus_zero_and_toggling_again_restores_the_duration() {
    let mut m = playing(DURATION);
    m.perform(ActionId::ToggleRemaining);
    m.ended();
    assert_eq!(m.right_time_text(), "-00:00");
    m.perform(ActionId::ToggleRemaining);
    assert!(!m.remaining());
    assert_eq!(m.right_time_text(), "02:30");
}

#[test]
fn given_the_remaining_toggle_when_pressed_without_a_video_then_it_is_harmless_and_the_text_is_empty_time() {
    let mut m = Model::new(ActionTable::standard().expect("table"));
    assert!(m.perform(ActionId::ToggleRemaining).is_empty(), "affichage seulement : aucun effet");
    assert_eq!(m.right_time_text(), "-00:00");
}

#[test]
fn given_the_remaining_mode_when_another_file_opens_then_the_mode_is_kept_for_the_session_but_nothing_is_stored() {
    let mut m = playing(DURATION);
    m.perform(ActionId::ToggleRemaining);
    m.opening();
    m.started(60_000_000);
    assert!(m.remaining(), "affichage de la session");
}

// --- Latence des fleches apres un grand saut ---

#[test]
fn given_a_fast_drag_burst_when_it_ends_then_only_the_last_position_is_sought() {
    let mut gate = utsushi_ui::seek::SeekGate::new();
    let mut sent = Vec::new();
    for pos_s in [15, 40, 80, 120, 140] {
        sent.extend(gate.request(pos_s * 1_000_000));
    }
    assert_eq!(sent, [15_000_000], "un seul saut en vol pendant la rafale");
    assert_eq!(gate.completed(), Some(140_000_000), "les sauts intermediaires depasses sont abandonnes");
    assert_eq!(gate.completed(), None);
}

#[test]
fn given_a_seek_in_flight_when_arrow_keys_are_pressed_then_they_stack_from_the_target_immediately() {
    let mut m = playing(DURATION);
    at(&mut m, 10_000_000);
    // Grand saut a la souris vers 100 s (encore en cours : aucune nouvelle Event::Position du moteur).
    assert_eq!(seeks(&m.seek_absolute(100_000_000)), [100_000_000]);
    // Une ancienne position tardive (avant le grand saut) ne doit pas ecraser la cible.
    m.position(10_500_000, m.seek_serial().wrapping_sub(1));
    const SHIFT: Modifiers = Modifiers { ctrl: false, alt: false, shift: true };
    // Fleche droite (+5 s), puis Maj+Fleche droite (+30 s), puis Fleche gauche (-5 s).
    assert_eq!(seeks(&press(&mut m, KeyCode::Right, Modifiers::NONE)), [105_000_000]);
    assert_eq!(seeks(&press(&mut m, KeyCode::Right, SHIFT)), [135_000_000]);
    assert_eq!(seeks(&press(&mut m, KeyCode::Left, Modifiers::NONE)), [130_000_000]);
    assert_eq!(m.position_us(), 130_000_000);
}

#[test]
fn given_a_seek_near_start_or_end_when_arrows_are_pressed_then_position_stays_within_bounds() {
    const SHIFT: Modifiers = Modifiers { ctrl: false, alt: false, shift: true };
    let mut m = playing(DURATION);
    // Pres du debut (2 s) : fleche gauche (-5 s) et Maj+gauche (-30 s) restent a 0.
    assert_eq!(seeks(&m.seek_absolute(2_000_000)), [2_000_000]);
    assert_eq!(seeks(&press(&mut m, KeyCode::Left, Modifiers::NONE)), [0]);
    assert_eq!(seeks(&press(&mut m, KeyCode::Left, SHIFT)), [0]);
    assert_eq!(m.position_us(), 0);

    // Pres de la fin (DURATION - 2 s) : fleche droite (+5 s) et Maj+droite (+30 s) restent bornes sans erreur.
    let near_end = DURATION - 2_000_000;
    assert_eq!(seeks(&m.seek_absolute(near_end)), [near_end]);
    let right1 = seeks(&press(&mut m, KeyCode::Right, Modifiers::NONE));
    let right2 = seeks(&press(&mut m, KeyCode::Right, SHIFT));
    assert_eq!(right1.len(), 1);
    assert_eq!(right2.len(), 1);
    assert!(right1[0] <= DURATION && right2[0] <= DURATION);
    assert_eq!(right1[0], right2[0], "borne haute stable");
    assert!(!m.is_ended());
}

// --- La table (C76) ---

#[test]
fn given_the_new_actions_when_the_table_is_read_then_each_has_its_keys_and_no_letter_alone() {
    let table = ActionTable::standard().expect("table");
    let expected = [
        (ActionId::ForwardMedium, "Maj+Right"),
        (ActionId::BackMedium, "Maj+Left"),
        (ActionId::ForwardLong, "Ctrl+Maj+Right"),
        (ActionId::BackLong, "Ctrl+Maj+Left"),
        (ActionId::GotoTime, "Ctrl+T"),
        (ActionId::ToggleRemaining, "Ctrl+Maj+T"),
        (ActionId::CloseGoto, "Escape"),
    ];
    for (action, keys) in expected {
        let inputs: Vec<String> = table.inputs_of(action).iter().map(ToString::to_string).collect();
        assert_eq!(inputs, [keys], "{}", action.name());
    }
}

#[test]
fn given_the_new_actions_when_named_then_the_names_are_stable() {
    let names = [
        (ActionId::ForwardMedium, "forward-medium"),
        (ActionId::BackMedium, "back-medium"),
        (ActionId::ForwardLong, "forward-long"),
        (ActionId::BackLong, "back-long"),
        (ActionId::GotoTime, "goto-time"),
        (ActionId::CloseGoto, "close-goto"),
        (ActionId::ToggleRemaining, "toggle-remaining"),
    ];
    for (action, name) in names {
        assert_eq!(action.name(), name);
        assert_eq!(ActionId::from_name(name), Some(action));
    }
}
