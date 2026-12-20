//! Tests TDD du mode aleatoire de la liste de lecture et de l'action de fin par defaut sur dossier.
//! Donnees fictives `DEMO-*` uniquement, graines fixes pour un comportement deterministe.

use std::collections::HashSet;
use std::time::Duration;

use utsushi_ui::osd::OsdMessage;
use utsushi_ui::shortcuts::{ShortcutGroup, entries_from_table};
use utsushi_ui::{
    ActionId, ActionTable, Effect, EndAction, Input, KeyCode, MAX_CONSECUTIVE_FAILURES, Model, Modifiers, PlaylistState,
};

const CTRL_SHIFT: Modifiers = Modifiers { ctrl: true, alt: false, shift: true };
const FIXED_SEED: u64 = 0x5EED_CAFE_1234_5678;

fn demo_series(count: usize) -> Vec<String> {
    (1..=count).map(|i| format!("DEMO-Serie.S01E{i:03}.mkv")).collect()
}

fn model_with_folder(count: usize) -> Model {
    let table = ActionTable::standard().expect("table standard");
    let mut model = Model::new(table);
    model.load_playlist("DEMO-Serie", demo_series(count), 0, false);
    model.opening();
    model.started(120_000_000);
    model
}

#[test]
fn critere_1_given_e002_playing_when_shuffle_toggled_then_continues_without_cut_at_pos_0_with_osd() {
    let mut model = model_with_folder(6);
    model.playlist_mut().set_current(1); // E002
    let serial = model.seek_serial();
    let _ = model.position(35_000_000, serial);

    // Activation via raccourci Ctrl+Maj+S : meme action que le bouton.
    let effects = model.handle(Input::Key(KeyCode::Char('s'), CTRL_SHIFT), Duration::ZERO);
    assert_eq!(effects, vec![Effect::Osd(OsdMessage::PlaylistShuffle { enabled: true })]);
    assert!(model.playlist().is_shuffled());
    assert_eq!(model.playlist().current_index(), 1, "E002 reste en cours");
    assert_eq!(model.playlist().shuffle_position(), Some(0), "E002 en position 0 de la permutation");
    assert_eq!(model.playlist().shuffle_order().first().copied(), Some(1));
    assert!(model.is_playing(), "la lecture continue sans coupure");
    assert_eq!(model.position_us(), 35_000_000, "la position ne change pas");

    // Desactivation : OSD Ordre : Sequentiel, lecture intacte.
    let off = model.perform(ActionId::TogglePlaylistShuffle);
    assert_eq!(off, vec![Effect::Osd(OsdMessage::PlaylistShuffle { enabled: false })]);
    assert!(!model.playlist().is_shuffled());
    assert_eq!(model.playlist().current_index(), 1);
    assert!(model.is_playing());
}

#[test]
fn critere_2_given_5_files_shuffled_and_end_next_when_ended_5_times_then_each_played_once_then_stops() {
    let mut model = model_with_folder(5);
    assert_eq!(model.end_action(), EndAction::NextFile);
    let effects = model.toggle_playlist_shuffle_with_seed(FIXED_SEED);
    assert_eq!(effects, vec![Effect::Osd(OsdMessage::PlaylistShuffle { enabled: true })]);

    let mut played = vec![model.playlist().current_index()];
    for step in 0..5 {
        let ended_effects = model.ended();
        assert_eq!(ended_effects, vec![Effect::NextFile], "etape {step}");
        if let Some(next_idx) = model.playlist().next_index() {
            model.playlist_mut().set_current(next_idx);
            model.opening();
            model.started(120_000_000);
            model.playlist_mut().mark_started(next_idx);
            played.push(next_idx);
        } else {
            // 5e fin : plus de fichier suivant, arret propre.
            assert_eq!(step, 4, "arret exactement a la 5e fin");
            assert!(model.is_ended());
        }
    }

    assert_eq!(played.len(), 5, "exactement 5 lectures : {played:?}");
    let unique: HashSet<usize> = played.iter().copied().collect();
    assert_eq!(unique.len(), 5, "zero doublon : {played:?}");
    assert_eq!(model.playlist().next_index(), None, "fin de permutation");
}

#[test]
fn critere_3_given_shuffled_playlist_at_pos_1_when_next_then_previous_then_follows_permutation() {
    let mut pl = PlaylistState::new();
    pl.load("DEMO-Serie", demo_series(5), 0, false);
    pl.set_current(1);
    assert!(pl.set_shuffle_with_seed(true, FIXED_SEED));
    let order = pl.shuffle_order().to_vec();
    assert_eq!(order.len(), 5);
    assert_eq!(order[0], 1);

    // On se place en pos 1 de la permutation.
    let pos1_idx = order[1];
    let pos2_idx = order[2];
    pl.set_current(pos1_idx);
    assert_eq!(pl.shuffle_position(), Some(1));

    // NextFile (clavier ou SMTC) -> pos 2.
    assert_eq!(pl.next_index(), Some(pos2_idx));
    pl.set_current(pos2_idx);
    assert_eq!(pl.shuffle_position(), Some(2));

    // PreviousFile (clavier ou SMTC) -> retour sur pos 1.
    assert_eq!(pl.previous_index(), Some(pos1_idx));
    pl.set_current(pos1_idx);
    assert_eq!(pl.shuffle_position(), Some(1));
}

#[test]
fn critere_4_given_file_loop_and_end_next_and_shuffle_when_ended_then_loops_and_next_file_advances() {
    let mut model = model_with_folder(5);
    assert_eq!(model.end_action(), EndAction::NextFile);
    let _ = model.perform(ActionId::ToggleFileLoop);
    assert!(model.file_loop());
    let _ = model.toggle_playlist_shuffle_with_seed(FIXED_SEED);
    assert!(model.playlist().is_shuffled());

    let expected_next = model.playlist().next_index().expect("suivant dans la permutation");

    // Fin de fichier avec Boucle active : reprend a 00:00 (prioritaire sur Fin : Fichier suivant).
    let ended = model.ended();
    assert!(ended.iter().any(|e| matches!(e, Effect::Seek { target_us: 0, .. })), "reprise a 0 : {ended:?}");
    assert!(ended.contains(&Effect::Resume));
    assert!(!ended.contains(&Effect::NextFile));

    // NextFile manuel passe bien au suivant de la permutation.
    let next_effects = model.perform(ActionId::NextFile);
    assert_eq!(next_effects, vec![Effect::NextFile]);
    assert_eq!(model.playlist().next_index(), Some(expected_next));
}

#[test]
fn critere_5_given_unreadable_next_in_shuffle_when_auto_advancing_then_skips_and_stops_after_5_failures() {
    let mut pl = PlaylistState::new();
    pl.load("DEMO-Serie", demo_series(4), 0, false);
    assert!(pl.set_shuffle_with_seed(true, FIXED_SEED));
    let order = pl.shuffle_order().to_vec();

    // Le suivant dans la permutation echoue : marque Illisible et saute au valide suivant.
    let failing = order[1];
    let after_failing = order[2];
    let jumped = pl.mark_unreadable(failing, true);
    assert!(pl.entry(failing).unwrap().unreadable);
    assert_eq!(jumped, Some(after_failing));
    assert_eq!(pl.current_index(), after_failing);
    assert_eq!(pl.shuffle_position(), Some(2));

    // Garde-fou MAX_CONSECUTIVE_FAILURES (5 echecs consecutifs) en mode aleatoire.
    let mut pl_many = PlaylistState::new();
    pl_many.load("DEMO-Serie", demo_series(8), 0, false);
    assert!(pl_many.set_shuffle_with_seed(true, FIXED_SEED));
    let order_many = pl_many.shuffle_order().to_vec();
    for step in 0..MAX_CONSECUTIVE_FAILURES {
        let cur = order_many[step];
        let next = pl_many.mark_unreadable(cur, true);
        if step + 1 < MAX_CONSECUTIVE_FAILURES {
            assert_eq!(next, Some(order_many[step + 1]));
            assert!(!pl_many.stopped_after_failures());
        } else {
            assert_eq!(next, None);
            assert!(pl_many.stopped_after_failures());
        }
    }
}

#[test]
fn critere_6_given_single_file_or_no_folder_when_shuffle_or_next_then_no_crash_and_next_is_none() {
    // Cas 1 : aucun dossier charge.
    let table = ActionTable::standard().expect("table standard");
    let mut empty = Model::new(table);
    empty.opening();
    empty.started(60_000_000);
    assert!(empty.handle(Input::Key(KeyCode::Char('s'), CTRL_SHIFT), Duration::ZERO).is_empty());
    assert!(!empty.playlist().is_shuffled());
    assert_eq!(empty.playlist().next_index(), None);
    assert_eq!(empty.playlist().previous_index(), None);

    // Cas 2 : dossier d'un seul fichier DEMO-Solo.mkv.
    let table = ActionTable::standard().expect("table standard");
    let mut solo = Model::new(table);
    solo.load_playlist("DEMO-Solo", vec!["DEMO-Solo.mkv".to_owned()], 0, false);
    solo.opening();
    solo.started(60_000_000);
    let effects = solo.handle(Input::Key(KeyCode::Char('s'), CTRL_SHIFT), Duration::ZERO);
    assert_eq!(effects, vec![Effect::Osd(OsdMessage::PlaylistShuffle { enabled: true })]);
    assert!(solo.playlist().is_shuffled());
    assert_eq!(solo.playlist().next_index(), None);
    assert_eq!(solo.playlist().previous_index(), None);
    assert_eq!(solo.perform(ActionId::NextFile), vec![Effect::NextFile]);
}

#[test]
fn critere_7_given_end_nothing_when_folder_opened_then_next_file_active_and_single_file_leaves_unchanged() {
    let table = ActionTable::standard().expect("table standard");
    let mut model = Model::new(table);
    assert_eq!(model.end_action(), EndAction::Nothing);

    // Ouverture d'un fichier seul : Fin reste inchange (Rien).
    model.opening();
    model.started(60_000_000);
    assert_eq!(model.end_action(), EndAction::Nothing);

    // Ouverture d'un dossier : Fin passe d'office a Fichier suivant.
    model.load_playlist("DEMO-Serie", demo_series(4), 0, false);
    assert_eq!(model.end_action(), EndAction::NextFile);

    // Reste modifiable manuellement (ex. retour a Rien).
    model.pick_end_choice(0);
    assert_eq!(model.end_action(), EndAction::Nothing);

    // Un fichier seul apres un dossier ne modifie pas Fin non plus.
    model.pick_end_choice(2); // Fermer
    model.playlist_mut().clear();
    model.opening();
    model.started(60_000_000);
    assert_eq!(model.end_action(), EndAction::CloseFile);
}

#[test]
fn shortcuts_screen_lists_toggle_playlist_shuffle_under_files_with_ctrl_shift_s() {
    let table = ActionTable::standard().expect("table standard");
    let entries = entries_from_table(&table);
    let entry = entries
        .iter()
        .find(|e| e.action == ActionId::TogglePlaylistShuffle)
        .expect("TogglePlaylistShuffle present dans l'ecran F1");
    assert_eq!(entry.group, ShortcutGroup::Files);
    assert_eq!(entry.keys, "Ctrl+Maj+S");
}

#[test]
fn given_10_files_and_fixed_seeds_when_shuffled_then_order_differs_from_sequential_and_varies_by_seed() {
    let sequential: Vec<usize> = (0..10).collect();

    let mut pl_a = PlaylistState::new();
    pl_a.load("DEMO-Serie", demo_series(10), 0, false);
    assert!(pl_a.set_shuffle_with_seed(true, FIXED_SEED));
    let order_a = pl_a.shuffle_order().to_vec();

    let mut pl_b = PlaylistState::new();
    pl_b.load("DEMO-Serie", demo_series(10), 0, false);
    assert!(pl_b.set_shuffle_with_seed(true, FIXED_SEED ^ 0xA5A5_5A5A_F0F0_0F0F));
    let order_b = pl_b.shuffle_order().to_vec();

    assert_ne!(order_a, sequential, "la permutation doit differer de l'ordre sequentiel");
    assert_ne!(order_b, sequential, "la seconde permutation doit aussi differer de l'ordre sequentiel");
    assert_ne!(order_a, order_b, "deux graines differentes doivent donner deux ordres differents");

    for (label, order) in [("graine A", &order_a), ("graine B", &order_b)] {
        assert_eq!(order.len(), 10, "{label} : 10 entrees attendues");
        assert_eq!(order[0], 0, "{label} : l'entree en cours reste en position 0");
        let mut sorted = order.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, sequential, "{label} : chaque index 0..10 doit apparaitre exactement une fois");
    }
}
