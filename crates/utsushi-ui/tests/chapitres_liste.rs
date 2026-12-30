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

    let menu = ContextMenu::open(&PlaylistState::new(), &t).with_chapters(false, true, &t);
    let entry = menu.items().iter().find(|it| it.kind() == "toggle-chapters").expect("entrée Chapitres");
    assert!(entry.unavailable, "entrée grisée sans chapitre");
    assert_eq!(entry.shortcut, "Ctrl+Maj+C", "raccourci lu dans la table");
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
fn l2_c7_opening_new_file_closes_chapter_list() {
    let mut model = Model::new(table());
    open_with_chapters(&mut model, vec![Chapter { start_us: 0, title: "ZZ-TEST-Old".into() }], 300_000_000);
    model.handle_key(
        Input::Key(KeyCode::Char('c'), Modifiers { ctrl: true, alt: false, shift: true }),
        false,
        Duration::ZERO,
    );
    assert!(model.chapters_open());

    // Changement de fichier réel (model.opening()) : ferme systématiquement la liste.
    model.opening();
    assert!(!model.chapters_open(), "model.opening() doit fermer la liste des chapitres");

    open_with_chapters(
        &mut model,
        vec![
            Chapter { start_us: 0, title: "ZZ-TEST-New1".into() },
            Chapter { start_us: 50_000_000, title: "ZZ-TEST-New2".into() },
        ],
        300_000_000,
    );
    assert!(!model.chapters_open(), "la liste reste fermée après ouverture d'un nouveau fichier");
    assert_eq!(model.chapters().len(), 2);
    assert_eq!(model.chapters()[0].title, "ZZ-TEST-New1");

    // Nouveau fichier sans chapitres : la liste reste fermée et vide.
    model.opening();
    open_with_chapters(&mut model, Vec::new(), 300_000_000);
    assert!(!model.chapters_open());
    assert!(model.chapters().is_empty());
}

#[test]
fn l2_minimal_mode_blocks_and_closes_chapters() {
    let mut model = Model::new(table());
    open_with_chapters(&mut model, vec![Chapter { start_us: 0, title: "ZZ-TEST-Min".into() }], 300_000_000);
    model.perform(ActionId::ToggleChapters);
    assert!(model.chapters_open());

    // Entrer en vue minimale ferme la liste.
    model.perform(ActionId::ToggleMinimal);
    assert!(model.is_minimal());
    assert!(!model.chapters_open());

    // En vue minimale, ToggleChapters ne fait rien.
    model.perform(ActionId::ToggleChapters);
    assert!(!model.chapters_open());

    // Quitter la vue minimale ne fait pas surgir la liste.
    model.perform(ActionId::ToggleMinimal);
    assert!(!model.is_minimal());
    assert!(!model.chapters_open());
}

#[test]
fn l2_c8_fullscreen_bar_stays_visible_while_chapter_list_open() {
    let mut timer = IdleTimer::new(IDLE_DELAY, Duration::ZERO);
    let mut model = Model::new(table());
    open_with_chapters(&mut model, vec![Chapter { start_us: 0, title: "ZZ-TEST-FS".into() }], 300_000_000);
    model.perform(ActionId::ToggleFullscreen);
    let effects = model.handle_key(
        Input::Key(KeyCode::Char('c'), Modifiers { ctrl: true, alt: false, shift: true }),
        false,
        Duration::ZERO,
    );
    assert!(model.chapters_open());
    assert_eq!(effects, vec![Effect::FocusChapters], "l'ouverture doit émettre FocusChapters");

    let hidden = timer.poll(Duration::from_secs(10), model.chapters_open());
    assert!(!hidden && !timer.is_hidden());

    let close_effects = model.handle_key(Input::Key(KeyCode::Escape, Modifiers::NONE), false, Duration::ZERO);
    assert_eq!(close_effects, vec![Effect::FocusWindow], "la fermeture rend le focus à la fenêtre");
}

#[test]
fn l2_c4_mutual_exclusion_with_playlist() {
    let mut model = Model::new(table());
    open_with_chapters(&mut model, vec![Chapter { start_us: 0, title: "ZZ-TEST-Ch".into() }], 300_000_000);
    model.playlist_mut().load("ZZ-TEST-Dir", vec!["a.mkv".into(), "b.mkv".into()], 0, false);
    assert!(model.playlist().is_open());
    assert!(!model.chapters_open());

    assert_eq!(model.perform(ActionId::ToggleChapters), vec![Effect::FocusChapters]);
    assert!(model.chapters_open());
    assert!(!model.playlist().is_open(), "ouvrir Chapitres ferme la liste de lecture");

    assert_eq!(model.perform(ActionId::TogglePlaylist), vec![Effect::FocusPlaylist]);
    assert!(model.playlist().is_open());
    assert!(!model.chapters_open(), "ouvrir la liste de lecture ferme Chapitres");
}

#[test]
fn l2_real_window_focus_scroll_and_fullscreen_layout() {
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Platform, PlatformError, WindowAdapter};
    use slint::{ComponentHandle, ModelRc, PhysicalSize, VecModel};
    use std::cell::Cell;
    use std::rc::Rc;
    use utsushi_ui::{ChapterRow, MainWindow};

    thread_local! {
        static WIN: std::cell::RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { std::cell::RefCell::new(None) };
    }
    struct Headless;
    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            let w = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
            WIN.with(|slot| *slot.borrow_mut() = Some(w.clone()));
            Ok(w)
        }
    }
    let _ = slint::platform::set_platform(Box::new(Headless));
    let flush = || {
        slint::platform::update_timers_and_animations();
        WIN.with(|slot| {
            if let Some(w) = slot.borrow().as_ref() {
                w.draw_if_needed(|renderer| {
                    let mut buf = vec![slint::platform::software_renderer::Rgb565Pixel(0); 1000 * 600];
                    renderer.render(&mut buf, 1000);
                });
            }
        });
    };

    let main = MainWindow::new().expect("MainWindow");
    main.window().set_size(PhysicalSize::new(1000, 600));
    main.show().expect("show");
    main.window().dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(true));
    main.set_screen(2);
    main.set_fullscreen(true);

    let focused_event = Rc::new(Cell::new(false));
    let flag = focused_event.clone();
    main.on_chapters_focus_changed(move |on| flag.set(on));

    let rows: Vec<ChapterRow> = (0..128)
        .map(|i| ChapterRow {
            index: i,
            number: i + 1,
            title: format!("ZZ-TEST-{i}").into(),
            time: "00:00".into(),
            is_current: i == 79,
            is_focused: i == 79,
        })
        .collect();
    main.set_chapters_total(128);
    main.set_chapters_focused_number(80);
    main.set_fullscreen_bar_height(84.0);
    main.set_chapter_rows(ModelRc::new(VecModel::from(rows)));
    main.set_chapters_open(true);
    flush();
    assert!(
        main.get_vw() <= 681.0,
        "Point 3: vw={} recouvre le panneau (scroll_y={})",
        main.get_vw(),
        main.get_chapters_scroll_y()
    );

    // Point 1 : invoke_focus_chapters donne le focus clavier sans set_chapters_focused manuel.
    main.invoke_focus_chapters();
    flush();
    assert!(
        main.get_chapters_list_focused() || focused_event.get(),
        "la liste des chapitres doit recevoir le focus clavier (focused_prop={}, event={}, focus_current={}, scroll_y={}, vw={})",
        main.get_chapters_list_focused(),
        focused_event.get(),
        main.global::<utsushi_ui::view::Focus>().get_current(),
        main.get_chapters_scroll_y(),
        main.get_vw()
    );

    // Point 2 : ouverture sur chapitre 80/128 -> le défilement est déjà déplacé.
    assert!(main.get_chapters_scroll_y() < 0.0, "scroll_y={}", main.get_chapters_scroll_y());

    // Blocker 1 : avec BAR_HEIGHT+BAR_MARGIN (96 px) réservés et chapitre 128 sélectionné,
    // le panneau et la ligne 128 doivent être entièrement compris au-dessus de la barre.
    let bar_reserved: f32 = 96.0;
    main.set_fullscreen_bar_height(bar_reserved);
    main.set_chapters_focused_number(128);
    flush();
    let row_h = main.global::<utsushi_ui::view::Theme>().get_control_height();
    let list_top = main.get_chapters_list_top();
    let scroll_y = main.get_chapters_scroll_y();
    let row_128_top = 127.0 * row_h + scroll_y + list_top;
    let row_128_bottom = 128.0 * row_h + scroll_y + list_top;
    let panel_bottom = main.get_chapters_panel_bottom();
    let max_bottom = 600.0 - 96.0;
    assert!(
        panel_bottom <= max_bottom + 0.5,
        "panneau chapitres recouvert par la barre : panel_bottom={panel_bottom} > max_bottom={max_bottom} (bar_reserved={bar_reserved})"
    );
    assert!(
        row_128_bottom <= max_bottom + 0.5,
        "ligne 128 recouverte par la barre : bottom={row_128_bottom} > max_bottom={max_bottom} (bar_reserved={bar_reserved}, list_top={list_top}, scroll_y={scroll_y}, row_h={row_h})"
    );
    assert!(
        row_128_top >= list_top - 0.5,
        "haut ligne 128 hors zone de liste : top={row_128_top} < list_top={list_top}"
    );

    // Blocker 2 : sans chapitre, bar-chapters est désactivé donc Tab ne s'y arrête pas.
    let bar = utsushi_ui::BarWindow::new().expect("BarWindow");
    bar.window().set_size(PhysicalSize::new(900, 72));
    bar.show().expect("show");
    bar.window().dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(true));
    bar.set_has_chapters(false);
    bar.invoke_focus_first();
    for _ in 0..8 {
        bar.window()
            .dispatch_event(slint::platform::WindowEvent::KeyPressed { text: slint::platform::Key::Tab.into() });
        bar.window()
            .dispatch_event(slint::platform::WindowEvent::KeyReleased { text: slint::platform::Key::Tab.into() });
        assert_ne!(
            bar.global::<utsushi_ui::view::Focus>().get_current().as_str(),
            "bar-chapters",
            "Tab ne doit pas s'arrêter sur bar-chapters sans chapitre"
        );
    }
}
