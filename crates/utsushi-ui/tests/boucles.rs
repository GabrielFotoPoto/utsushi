//! Sous-lot 2.5, boucle A-B, boucle du fichier et action de fin (C57 à C60) : par le modèle et la table d'actions,
//! sans fenêtre. La reprise à A sans image antérieure et la stabilité des poignées sur 1 000 boucles sont mesurées
//! avec le vrai moteur dans `crates/utsushi-app/tests/boucles_moteur.rs` (GPU, hors écran).

use std::time::Duration;

use utsushi_ui::actions::{ActionId, ActionTable, Input, KeyCode, Modifiers};
use utsushi_ui::model::{END_GUARD_US, Effect, EndAction, MarkerErrorKind, Model};

const DURATION: i64 = 60_000_000;
const A: i64 = 10_000_000;
const B: i64 = 20_000_000;
const CTRL: Modifiers = Modifiers::CTRL;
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

fn at(m: &mut Model, position_us: i64) -> Vec<Effect> {
    m.position(position_us, m.seek_serial())
}

/// A à 10 s, B à 20 s, posés par les touches de D15.
fn ab_looped() -> Model {
    let mut m = playing(DURATION);
    at(&mut m, A);
    assert!(press(&mut m, KeyCode::Char('b'), CTRL).is_empty());
    at(&mut m, B);
    assert!(press(&mut m, KeyCode::Char('b'), CTRL_SHIFT).is_empty());
    m
}

// --- C57 : la lecture reprend à A quand elle atteint B ---

#[test]
fn given_a_at_10_and_b_at_20_when_the_position_reaches_b_then_playback_seeks_back_to_a() {
    let mut m = ab_looped();
    let serial_before = m.seek_serial();
    let effects = at(&mut m, B);
    assert_eq!(seeks(&effects), [A], "reprise à A");
    assert!(m.seek_serial() > serial_before, "C3 : le seek de boucle est une nouvelle demande");
    assert_eq!(m.position_us(), A);
    assert!(m.is_playing(), "la lecture continue");
}

#[test]
fn given_the_ab_loop_when_the_position_stays_before_b_then_nothing_happens() {
    let mut m = ab_looped();
    assert!(at(&mut m, B - 1).is_empty());
    assert_eq!(m.position_us(), B - 1);
}

#[test]
fn given_the_ab_loop_when_it_runs_twice_then_every_return_is_to_a_and_stale_positions_are_ignored() {
    let mut m = ab_looped();
    let first = at(&mut m, B);
    let stale_serial = m.seek_serial() - 1;
    // Une image de l'ancienne époque (avant le seek) ne ramène pas la position en arrière.
    assert!(m.position(B - 5_000_000, stale_serial).is_empty());
    assert_eq!(m.position_us(), A);
    let second = at(&mut m, B);
    assert_eq!((seeks(&first), seeks(&second)), (vec![A], vec![A]));
    assert!(seeks(&first).iter().chain(seeks(&second).iter()).all(|target| *target >= A), "aucune image avant A");
}

#[test]
fn given_the_ab_loop_when_the_user_seeks_past_b_then_the_position_coming_back_loops_to_a() {
    let mut m = ab_looped();
    m.seek_absolute(30_000_000);
    let effects = at(&mut m, 30_000_000);
    assert_eq!(seeks(&effects), [A]);
}

#[test]
fn given_the_preferences_panel_when_the_position_reaches_b_then_the_loop_does_not_fire() {
    let mut m = ab_looped();
    m.perform(ActionId::Preferences);
    assert!(at(&mut m, B).is_empty());
}

#[test]
fn given_only_a_when_the_position_passes_it_then_no_loop() {
    let mut m = playing(DURATION);
    at(&mut m, A);
    press(&mut m, KeyCode::Char('b'), CTRL);
    assert!(at(&mut m, B).is_empty(), "sans B, pas de boucle");
}

// --- C58 : B refusé, repères inchangés ---

#[test]
fn given_a_at_10_when_b_is_set_at_8_then_it_is_refused_with_a_message_and_the_markers_stay() {
    let mut m = playing(DURATION);
    m.set_marker_a_at(A);
    let effects = m.set_marker_b_at(8_000_000);
    assert!(effects.is_empty(), "aucun seek ni effet");
    let error = m.marker_error().expect("un message");
    assert_eq!(error.kind, MarkerErrorKind::BeforeA);
    assert_eq!((error.b_us, error.ref_us), (8_000_000, A));
    assert_eq!((m.marker_a_us(), m.marker_b_us()), (Some(A), None), "repères inchangés");
}

#[test]
fn given_a_at_10_when_b_is_set_at_10_then_it_is_refused() {
    let mut m = playing(DURATION);
    m.set_marker_a_at(A);
    m.set_marker_b_at(A);
    assert_eq!(m.marker_error().map(|e| e.kind), Some(MarkerErrorKind::BeforeA));
    assert_eq!(m.marker_b_us(), None);
}

#[test]
fn given_b_past_the_duration_when_set_then_it_is_refused_with_a_message() {
    let mut m = playing(DURATION);
    m.set_marker_a_at(A);
    m.set_marker_b_at(DURATION + 1);
    let error = m.marker_error().expect("un message");
    assert_eq!(error.kind, MarkerErrorKind::AfterDuration);
    assert_eq!((error.b_us, error.ref_us), (DURATION + 1, DURATION));
    assert_eq!(m.marker_b_us(), None);
}

#[test]
fn given_a_refused_b_when_a_is_set_again_then_the_message_is_cleared() {
    let mut m = playing(DURATION);
    m.set_marker_a_at(A);
    m.set_marker_b_at(8_000_000);
    m.set_marker_a_at(5_000_000);
    assert!(m.marker_error().is_none());
}

#[test]
fn given_b_before_a_by_key_when_pressed_then_the_message_is_shown_and_b_stays_unset() {
    let mut m = playing(DURATION);
    at(&mut m, A);
    press(&mut m, KeyCode::Char('b'), CTRL);
    at(&mut m, 8_000_000);
    press(&mut m, KeyCode::Char('b'), CTRL_SHIFT);
    assert_eq!(m.marker_error().map(|e| e.kind), Some(MarkerErrorKind::BeforeA));
    assert_eq!((m.marker_a_us(), m.marker_b_us()), (Some(A), None));
}

#[test]
fn given_no_video_when_a_or_b_is_set_then_nothing_happens() {
    let mut m = Model::new(ActionTable::standard().expect("table"));
    assert!(m.set_marker_a_at(A).is_empty());
    assert!(m.set_marker_b_at(B).is_empty());
    assert_eq!((m.marker_a_us(), m.marker_b_us()), (None, None));
}

#[test]
fn given_b_alone_when_a_is_set_before_it_then_the_loop_is_active() {
    let mut m = playing(DURATION);
    m.set_marker_b_at(B);
    assert_eq!(m.marker_a_us(), None);
    m.set_marker_a_at(A);
    assert_eq!(seeks(&at(&mut m, B)), [A]);
}

#[test]
fn given_a_and_b_when_a_is_set_at_or_after_b_then_b_is_cleared() {
    let mut m = ab_looped();
    m.set_marker_a_at(B);
    assert_eq!((m.marker_a_us(), m.marker_b_us()), (Some(B), None), "la plage ne peut pas s'inverser");
    assert!(at(&mut m, B + 1_000_000).is_empty(), "plus de boucle sans B");
}

#[test]
fn given_markers_when_clear_markers_is_pressed_then_both_and_the_message_are_gone() {
    let mut m = ab_looped();
    m.set_marker_b_at(8_000_000);
    let effects = press(&mut m, KeyCode::Backspace, CTRL);
    assert!(effects.is_empty());
    assert_eq!((m.marker_a_us(), m.marker_b_us(), m.marker_error().is_some()), (None, None, false));
    assert!(at(&mut m, B).is_empty());
}

// --- C59 : boucle du fichier ---

#[test]
fn given_the_file_loop_when_the_end_is_reached_then_playback_restarts_at_zero() {
    let mut m = playing(DURATION);
    press(&mut m, KeyCode::Char('l'), CTRL);
    assert!(m.file_loop());
    let effects = m.ended();
    assert_eq!(seeks(&effects), [0]);
    assert!(effects.contains(&Effect::Resume));
    assert!(!m.is_ended());
    assert!(m.is_playing());
}

#[test]
fn given_the_file_loop_when_paused_at_the_end_then_it_restarts_at_zero_without_resuming() {
    let mut m = playing(DURATION);
    press(&mut m, KeyCode::Char('l'), CTRL);
    m.perform(ActionId::PlayPause);
    let effects = m.ended();
    assert_eq!(seeks(&effects), [0]);
    assert!(!effects.contains(&Effect::Resume), "la pause est gardée");
    assert!(!m.is_playing());
}

#[test]
fn given_the_file_loop_when_the_end_comes_1000_times_then_every_restart_is_at_zero() {
    let mut m = playing(DURATION);
    press(&mut m, KeyCode::Char('l'), CTRL);
    for _ in 0..1000 {
        let effects = m.ended();
        assert_eq!(seeks(&effects), [0]);
        assert!(!m.is_ended());
    }
}

#[test]
fn given_no_file_loop_when_the_end_is_reached_then_playback_stays_ended() {
    let mut m = playing(DURATION);
    assert!(m.ended().is_empty());
    assert!(m.is_ended());
    assert_eq!(m.position_us(), DURATION);
}

#[test]
fn given_the_file_loop_when_toggled_twice_then_it_is_off() {
    let mut m = playing(DURATION);
    press(&mut m, KeyCode::Char('l'), CTRL);
    press(&mut m, KeyCode::Char('l'), CTRL);
    assert!(!m.file_loop());
    assert!(m.ended().is_empty());
}

// --- C60 : action de fin ---

#[test]
fn given_the_end_action_cycle_when_pressed_then_it_walks_nothing_next_close_quit_and_back() {
    let mut m = playing(DURATION);
    assert_eq!(m.end_action(), EndAction::Nothing);
    let mut seen = Vec::new();
    for _ in 0..4 {
        press(&mut m, KeyCode::Char('l'), CTRL_SHIFT);
        seen.push(m.end_action());
    }
    assert_eq!(seen, [EndAction::NextFile, EndAction::CloseFile, EndAction::Quit, EndAction::Nothing]);
}

#[test]
fn given_the_end_action_next_file_when_the_end_is_reached_then_the_next_file_is_asked() {
    let mut m = playing(DURATION);
    m.pick_end_choice(1);
    let effects = m.ended();
    assert_eq!(effects, vec![Effect::NextFile]);
    assert!(m.is_ended(), "la fin est acquise : sans suivant, la lecture s'arrête sans erreur");
}

#[test]
fn given_the_end_action_close_when_the_end_is_reached_then_the_file_is_closed() {
    let mut m = playing(DURATION);
    m.pick_end_choice(2);
    assert_eq!(m.ended(), vec![Effect::CloseFile]);
}

#[test]
fn given_the_end_action_quit_when_the_end_is_reached_then_the_player_asks_to_quit() {
    let mut m = playing(DURATION);
    m.pick_end_choice(3);
    assert_eq!(m.ended(), vec![Effect::Quit]);
}

#[test]
fn given_the_file_loop_and_an_end_action_when_the_end_is_reached_then_the_loop_wins() {
    let mut m = playing(DURATION);
    press(&mut m, KeyCode::Char('l'), CTRL);
    m.pick_end_choice(1);
    assert_eq!(seeks(&m.ended()), [0], "boucler ne quitte jamais le fichier");
}

// --- Le choix en ligne sous la barre (maquette 3d) ---

#[test]
fn given_the_end_choice_when_opened_then_it_starts_on_the_current_action() {
    let mut m = playing(DURATION);
    m.pick_end_choice(2);
    m.perform(ActionId::OpenEndChoice);
    assert!(m.end_choice_open());
    assert_eq!(m.end_choice_index(), 2);
}

#[test]
fn given_the_end_choice_when_left_and_right_are_pressed_then_the_selection_wraps() {
    let mut m = playing(DURATION);
    m.perform(ActionId::OpenEndChoice);
    press(&mut m, KeyCode::Left, Modifiers::NONE);
    assert_eq!(m.end_choice_index(), 3);
    press(&mut m, KeyCode::Right, Modifiers::NONE);
    assert_eq!(m.end_choice_index(), 0);
    press(&mut m, KeyCode::Right, Modifiers::NONE);
    assert_eq!(m.end_choice_index(), 1);
}

#[test]
fn given_the_end_choice_when_enter_is_pressed_then_the_selection_applies_and_the_row_closes() {
    let mut m = playing(DURATION);
    m.perform(ActionId::OpenEndChoice);
    press(&mut m, KeyCode::Right, Modifiers::NONE);
    press(&mut m, KeyCode::Enter, Modifiers::NONE);
    assert_eq!(m.end_action(), EndAction::NextFile);
    assert!(!m.end_choice_open());
}

#[test]
fn given_the_end_choice_when_escape_is_pressed_then_it_closes_without_changing_the_action() {
    let mut m = playing(DURATION);
    m.perform(ActionId::OpenEndChoice);
    press(&mut m, KeyCode::Right, Modifiers::NONE);
    press(&mut m, KeyCode::Escape, Modifiers::NONE);
    assert!(!m.end_choice_open());
    assert_eq!(m.end_action(), EndAction::Nothing);
}

#[test]
fn given_the_end_choice_when_an_option_is_clicked_then_it_applies_and_closes() {
    let mut m = playing(DURATION);
    m.perform(ActionId::OpenEndChoice);
    m.pick_end_choice(3);
    assert_eq!(m.end_action(), EndAction::Quit);
    assert!(!m.end_choice_open());
}

#[test]
fn given_the_goto_box_when_the_end_choice_opens_then_the_box_closes_and_vice_versa() {
    let mut m = playing(DURATION);
    m.perform(ActionId::GotoTime);
    m.perform(ActionId::OpenEndChoice);
    assert!(!m.goto_open());
    m.perform(ActionId::GotoTime);
    assert!(!m.end_choice_open());
}

#[test]
fn given_fullscreen_or_no_video_when_the_end_choice_is_asked_then_it_does_not_open() {
    let mut m = playing(DURATION);
    m.perform(ActionId::ToggleFullscreen);
    m.perform(ActionId::OpenEndChoice);
    assert!(!m.end_choice_open());
    let mut empty = Model::new(ActionTable::standard().expect("table"));
    empty.perform(ActionId::OpenEndChoice);
    assert!(!empty.end_choice_open());
}

#[test]
fn given_the_end_choice_open_when_fullscreen_is_entered_then_it_closes() {
    let mut m = playing(DURATION);
    m.perform(ActionId::OpenEndChoice);
    m.perform(ActionId::ToggleFullscreen);
    assert!(!m.end_choice_open());
}

// --- Session et fichier : rien n'est enregistré, les repères sont au fichier ---

#[test]
fn given_markers_and_the_loop_when_another_file_starts_then_markers_are_gone_but_the_session_settings_stay() {
    let mut m = ab_looped();
    press(&mut m, KeyCode::Char('l'), CTRL);
    m.pick_end_choice(3);
    m.perform(ActionId::OpenEndChoice);
    m.opening();
    m.started(DURATION);
    assert_eq!((m.marker_a_us(), m.marker_b_us()), (None, None));
    assert!(m.marker_error().is_none());
    assert!(!m.end_choice_open());
    assert!(m.file_loop(), "la boucle du fichier est un réglage de session");
    assert_eq!(m.end_action(), EndAction::Quit);
}

#[test]
fn given_the_end_choice_open_when_an_error_is_reported_then_it_closes() {
    let mut m = playing(DURATION);
    m.perform(ActionId::OpenEndChoice);
    m.report(utsushi_ui::UserError::new(utsushi_ui::ErrorKind::FolderUnreadable));
    assert!(!m.end_choice_open());
}

// --- Touches (D15) et chemin unique ---

#[test]
fn given_the_keys_of_d15_when_resolved_then_markers_loop_and_end_action_are_bound() {
    let table = ActionTable::standard().expect("table");
    let none = utsushi_ui::actions::ContextState::default();
    let key = |code, modifiers| Input::Key(code, modifiers);
    assert_eq!(table.resolve(key(KeyCode::Char('b'), CTRL), none), Some(ActionId::SetMarkerA));
    assert_eq!(table.resolve(key(KeyCode::Char('b'), CTRL_SHIFT), none), Some(ActionId::SetMarkerB));
    assert_eq!(table.resolve(key(KeyCode::Char('l'), CTRL), none), Some(ActionId::ToggleFileLoop));
    assert_eq!(table.resolve(key(KeyCode::Char('l'), CTRL_SHIFT), none), Some(ActionId::CycleEndAction));
    assert_eq!(table.resolve(key(KeyCode::Backspace, CTRL), none), Some(ActionId::ClearMarkers));
}

#[test]
fn given_the_clear_markers_key_when_read_then_it_never_uses_ctrl_alt() {
    // Décision : Ctrl+Alt équivaut à AltGr sur beaucoup de claviers, il est exclu.
    let table = ActionTable::standard().expect("table");
    for input in table.inputs_of(ActionId::ClearMarkers) {
        let Input::Key(_, modifiers) = input else { panic!("une touche est attendue") };
        assert!(!(modifiers.ctrl && modifiers.alt), "Ctrl+Alt interdit : {input}");
    }
}

#[test]
fn given_backspace_when_written_and_read_back_then_the_table_round_trips() {
    let input = Input::Key(KeyCode::Backspace, CTRL);
    assert_eq!(input.to_string(), "Ctrl+Backspace");
    assert_eq!(Input::parse("Ctrl+Backspace"), Some(input));
}

#[test]
fn given_the_end_choice_shown_when_escape_is_pressed_then_closing_it_wins_over_fullscreen() {
    let table = ActionTable::standard().expect("table");
    let state = utsushi_ui::actions::ContextState { end_choice_shown: true, fullscreen: true, ..Default::default() };
    assert_eq!(table.resolve(Input::key(KeyCode::Escape), state), Some(ActionId::CloseEndChoice));
    assert_eq!(table.resolve(Input::key(KeyCode::Left), state), Some(ActionId::EndChoiceLeft));
}

#[test]
fn given_the_marker_and_loop_buttons_when_performed_then_they_take_the_same_path_as_the_keys() {
    let by_key = {
        let mut m = playing(DURATION);
        at(&mut m, A);
        press(&mut m, KeyCode::Char('b'), CTRL);
        (m.marker_a_us(), m.file_loop())
    };
    let by_action = {
        let mut m = playing(DURATION);
        at(&mut m, A);
        m.perform(ActionId::SetMarkerA);
        (m.marker_a_us(), m.file_loop())
    };
    assert_eq!(by_key, by_action);
}

// --- C57 en fin de flux : le moteur peut atteindre Eos sans annoncer une position >= B ---

fn ended_with_markers(a: i64, b: i64) -> Model {
    let mut m = playing(DURATION);
    at(&mut m, a);
    press(&mut m, KeyCode::Char('b'), CTRL);
    at(&mut m, b);
    assert!(press(&mut m, KeyCode::Char('b'), CTRL_SHIFT).is_empty());
    assert_eq!(m.marker_b_us(), Some(b), "B posé");
    m
}

#[test]
fn given_b_in_the_last_250_ms_when_the_stream_ends_then_the_ab_loop_goes_back_to_a() {
    let mut m = ended_with_markers(A, DURATION - 100_000);
    let effects = m.ended();
    assert_eq!(seeks(&effects), [A], "la fin de flux vaut l'atteinte de B");
    assert!(!effects.contains(&Effect::NextFile), "pas d'action de fin");
    assert!(!m.is_ended(), "la lecture n'est pas terminée");
    assert_eq!(m.position_us(), A);
}

#[test]
fn given_b_at_the_duration_when_the_stream_ends_then_the_ab_loop_goes_back_to_a_and_resumes() {
    let mut m = ended_with_markers(A, DURATION);
    let effects = m.ended();
    assert_eq!(seeks(&effects), [A]);
    assert!(effects.contains(&Effect::Resume), "le moteur reprend après Eos");
}

#[test]
fn given_the_ab_loop_and_an_end_action_when_the_stream_ends_then_no_end_action_runs() {
    for action in [EndAction::NextFile, EndAction::CloseFile, EndAction::Quit] {
        let mut m = ended_with_markers(A, DURATION);
        while m.end_action() != action {
            press(&mut m, KeyCode::Char('l'), CTRL_SHIFT);
        }
        let effects = m.ended();
        assert!(
            !effects.iter().any(|e| matches!(e, Effect::NextFile | Effect::CloseFile | Effect::Quit)),
            "{action:?} : la boucle A-B l'emporte"
        );
    }
}

#[test]
fn given_the_ab_loop_when_the_stream_ends_while_paused_then_it_restarts_at_a_without_resuming() {
    let mut m = ended_with_markers(A, DURATION);
    press(&mut m, KeyCode::Space, Modifiers::NONE);
    assert!(!m.is_playing(), "mis en pause");
    let effects = m.ended();
    assert_eq!(seeks(&effects), [A]);
    assert!(!effects.contains(&Effect::Resume));
}

#[test]
fn given_only_a_when_the_stream_ends_then_the_end_action_runs_as_before() {
    let mut m = playing(DURATION);
    at(&mut m, A);
    press(&mut m, KeyCode::Char('b'), CTRL);
    assert!(seeks(&m.ended()).is_empty());
    assert!(m.is_ended());
}

// --- A trop près de la fin : le seek de boucle est borné à `durée - END_GUARD_US` ---

#[test]
fn given_a_closer_than_the_end_guard_to_the_end_when_set_then_it_is_refused_with_a_message() {
    let mut m = playing(DURATION);
    at(&mut m, DURATION - END_GUARD_US + 1);
    assert!(press(&mut m, KeyCode::Char('b'), CTRL).is_empty());
    let error = m.marker_error().expect("un message");
    assert_eq!(error.kind, MarkerErrorKind::TooCloseToEnd);
    assert_eq!((error.b_us, error.ref_us), (DURATION - END_GUARD_US + 1, DURATION));
    assert_eq!(m.marker_a_us(), None, "repères inchangés");
}

#[test]
fn given_a_refused_a_when_the_previous_markers_exist_then_they_stay_unchanged() {
    let mut m = ended_with_markers(A, DURATION);
    at(&mut m, DURATION - 50_000);
    press(&mut m, KeyCode::Char('b'), CTRL);
    assert_eq!((m.marker_a_us(), m.marker_b_us()), (Some(A), Some(DURATION)));
    assert!(m.marker_error().is_some());
}

#[test]
fn given_a_exactly_at_the_last_seekable_time_when_set_then_the_loop_returns_exactly_to_a() {
    let last = DURATION - END_GUARD_US;
    let mut m = playing(DURATION);
    at(&mut m, last);
    press(&mut m, KeyCode::Char('b'), CTRL);
    assert_eq!(m.marker_a_us(), Some(last));
    at(&mut m, DURATION);
    press(&mut m, KeyCode::Char('b'), CTRL_SHIFT);
    assert_eq!(seeks(&m.ended()), [last], "la cible n'est pas rabattue sous A");
}
