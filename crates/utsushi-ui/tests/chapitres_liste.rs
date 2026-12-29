//! Tests TDD du lot Navigation L2 : liste interactive des chapitres (#76, critères 1 à 8).

use std::time::Duration;

use utsushi_ui::actions::{ActionId, ActionTable, ContextState, Input, KeyCode, Modifiers};
use utsushi_ui::idle::{IDLE_DELAY, IdleTimer};
use utsushi_ui::menu::ContextMenu;
use utsushi_ui::model::{Chapter, Effect, Model};
use utsushi_ui::playlist::PlaylistState;
use utsushi_ui::temps::sanitize_chapter_title;

fn table() -> ActionTable {
    ActionTable::standard().expect("table standard valide")
}

fn open_with_chapters(model: &mut Model, chapters: Vec<Chapter>, duration_us: i64) {
    model.started(duration_us);
    model.set_chapters(chapters);
}

#[test]
fn l2_c1_ctrl_shift_c_is_bound_and_noop_without_chapters_or_video() {
    let t = table();
    let key = Input::Key(KeyCode::Char('c'), Modifiers { ctrl: true, alt: false, shift: true });
    assert_eq!(t.resolve(key, ContextState::default()), Some(ActionId::ToggleChapters));

    let mac = ActionTable::new(&utsushi_ui::actions::MACOS_BINDINGS).expect("table macOS valide");
    assert_eq!(mac.resolve(key, ContextState::default()), Some(ActionId::ToggleChapters));

    // Sans vidéo : sans effet, sans erreur.
    let mut model = Model::new(t.clone());
    let effects = model.handle_key(key, false, Duration::ZERO);
    assert!(!model.chapters_open());
    assert!(effects.is_empty());

    // Avec vidéo sans chapitre : sans effet, sans erreur, entrée de menu grisée.
    open_with_chapters(&mut model, Vec::new(), 600_000_000);
    let effects = model.handle_key(key, false, Duration::ZERO);
    assert!(!model.chapters_open());
    assert!(effects.is_empty());

    let menu = ContextMenu::open(&PlaylistState::new(), &t).with_chapters(false, true);
    let entry = menu.items().iter().find(|it| it.kind() == "toggle-chapters").expect("entrée Chapitres");
    assert!(entry.unavailable, "entrée grisée sans chapitre");
}

#[test]
fn l2_c2_toggle_and_escape_close_list_without_exiting_fullscreen() {
    let t = table();
    let mut model = Model::new(t);
    open_with_chapters(
        &mut model,
        vec![
            Chapter { start_us: 0, title: "ZZ-TEST-Un".into() },
            Chapter { start_us: 120_000_000, title: "ZZ-TEST-Deux".into() },
        ],
        600_000_000,
    );
    model.perform(ActionId::ToggleFullscreen);
    assert!(model.is_fullscreen());
    let toggle = Input::Key(KeyCode::Char('c'), Modifiers { ctrl: true, alt: false, shift: true });
    model.handle_key(toggle, false, Duration::ZERO);
    assert!(model.chapters_open());

    // Répétition ignorée.
    model.handle_key(toggle, true, Duration::ZERO);
    assert!(model.chapters_open());

    // Échap ferme la liste SANS quitter le plein écran.
    let esc = Input::Key(KeyCode::Escape, Modifiers::NONE);
    model.handle_key(esc, false, Duration::ZERO);
    assert!(!model.chapters_open());
    assert!(model.is_fullscreen(), "Échap ne doit pas quitter le plein écran en fermant la liste");

    // Rouvre puis referme avec la même touche.
    model.handle_key(toggle, false, Duration::ZERO);
    assert!(model.chapters_open());
    model.handle_key(toggle, false, Duration::ZERO);
    assert!(!model.chapters_open());
}

#[test]
fn l2_c3_c5_current_chapter_tracks_playback_and_titles_are_sanitized() {
    let mut model = Model::new(table());
    let chapters = vec![
        Chapter { start_us: 0, title: "".into() },
        Chapter {
            start_us: 60_000_000,
            title: "ZZ-TEST-\u{0007}\u{2066}Titre tres tres long depassant la largeur normale de la fenetre".into(),
        },
    ];
    open_with_chapters(&mut model, chapters, 600_000_000);
    model.position(10_000_000, 0);
    assert_eq!(model.current_chapter_index(), Some(0));
    model.position(75_000_000, 0);
    assert_eq!(model.current_chapter_index(), Some(1));

    // Même fonction que la bulle.
    assert_eq!(sanitize_chapter_title("", 1, "Chapitre"), "Chapitre 1");
    let clean = sanitize_chapter_title(
        "ZZ-TEST-\u{0007}\u{2066}Titre tres tres long depassant la largeur normale de la fenetre",
        2,
        "Chapitre",
    );
    assert!(!clean.contains('\u{0007}') && !clean.contains('\u{2066}'));
    assert!(clean.ends_with("..."));
}

#[test]
fn l2_c4_keyboard_navigation_jumps_and_does_not_change_volume() {
    let mut model = Model::new(table());
    open_with_chapters(
        &mut model,
        vec![
            Chapter { start_us: 0, title: "ZZ-TEST-A".into() },
            Chapter { start_us: 100_000_000, title: "ZZ-TEST-B".into() },
            Chapter { start_us: 200_000_000, title: "ZZ-TEST-C".into() },
        ],
        600_000_000,
    );
    model.restore_volume(50);
    model.position(0, 0);
    model.handle_key(
        Input::Key(KeyCode::Char('c'), Modifiers { ctrl: true, alt: false, shift: true }),
        false,
        Duration::ZERO,
    );
    assert!(model.chapters_open());
    model.set_chapters_focused(true);

    let down = Input::Key(KeyCode::Down, Modifiers::NONE);
    let up = Input::Key(KeyCode::Up, Modifiers::NONE);
    let enter = Input::Key(KeyCode::Enter, Modifiers::NONE);

    model.handle_key(down, false, Duration::ZERO);
    model.handle_key(down, false, Duration::ZERO);
    assert_eq!(model.chapters_focused_index(), 2);
    assert_eq!(model.volume(), 50, "Bas ne doit pas changer le volume");

    model.handle_key(up, false, Duration::ZERO);
    assert_eq!(model.chapters_focused_index(), 1);
    assert_eq!(model.volume(), 50, "Haut ne doit pas changer le volume");

    let effects = model.handle_key(enter, false, Duration::ZERO);
    assert!(effects.iter().any(|e| matches!(e, Effect::Seek { target_us: 100_000_000, .. })));

    // Choix souris direct.
    let effects = model.pick_chapter_index(2);
    assert!(effects.iter().any(|e| matches!(e, Effect::Seek { target_us: 200_000_000, .. })));
}

#[test]
fn l2_c6_128_chapters_navigation_stays_in_bounds() {
    let mut model = Model::new(table());
    let many: Vec<Chapter> =
        (0..128).map(|i| Chapter { start_us: i * 5_000_000, title: format!("ZZ-TEST-{i}") }).collect();
    open_with_chapters(&mut model, many, 1_000_000_000);
    model.handle_key(
        Input::Key(KeyCode::Char('c'), Modifiers { ctrl: true, alt: false, shift: true }),
        false,
        Duration::ZERO,
    );
    model.set_chapters_focused(true);
    model.handle_key(Input::Key(KeyCode::End, Modifiers::NONE), false, Duration::ZERO);
    assert_eq!(model.chapters_focused_index(), 127);
    model.handle_key(Input::Key(KeyCode::Home, Modifiers::NONE), false, Duration::ZERO);
    assert_eq!(model.chapters_focused_index(), 0);
}

#[test]
fn l2_c7_opening_new_file_replaces_chapters_or_closes_list() {
    let mut model = Model::new(table());
    open_with_chapters(&mut model, vec![Chapter { start_us: 0, title: "ZZ-TEST-Old".into() }], 300_000_000);
    model.handle_key(
        Input::Key(KeyCode::Char('c'), Modifiers { ctrl: true, alt: false, shift: true }),
        false,
        Duration::ZERO,
    );
    assert!(model.chapters_open());

    // Nouveau fichier avec chapitres : la liste reste ouverte avec les nouveaux chapitres.
    open_with_chapters(
        &mut model,
        vec![
            Chapter { start_us: 0, title: "ZZ-TEST-New1".into() },
            Chapter { start_us: 50_000_000, title: "ZZ-TEST-New2".into() },
        ],
        300_000_000,
    );
    assert!(model.chapters_open());
    assert_eq!(model.chapters().len(), 2);
    assert_eq!(model.chapters()[0].title, "ZZ-TEST-New1");

    // Nouveau fichier sans chapitres : la liste se ferme.
    open_with_chapters(&mut model, Vec::new(), 300_000_000);
    assert!(!model.chapters_open());
    assert!(model.chapters().is_empty());
}

#[test]
fn l2_c8_fullscreen_bar_stays_visible_while_chapter_list_open() {
    let mut timer = IdleTimer::new(IDLE_DELAY, Duration::ZERO);
    let mut model = Model::new(table());
    open_with_chapters(&mut model, vec![Chapter { start_us: 0, title: "ZZ-TEST-FS".into() }], 300_000_000);
    model.perform(ActionId::ToggleFullscreen);
    model.handle_key(
        Input::Key(KeyCode::Char('c'), Modifiers { ctrl: true, alt: false, shift: true }),
        false,
        Duration::ZERO,
    );
    assert!(model.chapters_open());

    let hidden = timer.poll(Duration::from_secs(10), model.chapters_open());
    assert!(!hidden && !timer.is_hidden());
}
