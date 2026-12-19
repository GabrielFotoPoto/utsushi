//! Tests TDD de la liste de lecture d'un dossier (S.7 video, D20, criteres 1 a 11).

use std::time::Duration;

use utsushi_ui::{
    ActionId, ActionTable, Effect, EndAction, Input, KeyCode, MAX_CONSECUTIVE_FAILURES, MAX_PLAYLIST_ENTRIES, Model,
    Modifiers,
};

fn model_with_24_episodes() -> Model {
    let table = ActionTable::standard().expect("table standard");
    let mut model = Model::new(table);
    let names: Vec<String> = (1..=24).map(|i| format!("DEMO-Serie.S01E{i:03}.Titre.mkv")).collect();
    model.playlist_mut().load("DEMO-Serie", names, 2, false);
    model.opening();
    model.started(120_000_000);
    model
}

fn key(code: KeyCode, mods: Modifiers) -> Input {
    Input::Key(code, mods)
}

const CTRL_SHIFT: Modifiers = Modifiers { ctrl: true, alt: false, shift: true };

#[test]
fn critere_3_given_playlist_shown_when_clicking_e012_then_e012_plays_and_current_follows() {
    let mut model = model_with_24_episodes();
    assert_eq!(model.playlist().current_index(), 0);
    let effects = model.pick_playlist_index(11);
    assert_eq!(effects, vec![Effect::PlayPlaylistIndex(11)]);
    assert_eq!(model.playlist().current_index(), 11);
}

#[test]
fn critere_4_given_window_focus_when_ctrl_shift_p_and_arrows_then_navigates_and_plays_e003_and_escape_closes() {
    let mut model = model_with_24_episodes();
    // Ferme d'abord le panneau pour simuler le depart focus fenetre.
    model.playlist_mut().close_panel();
    assert!(!model.playlist().is_open());

    // Ctrl+Maj+P ouvre le panneau avec focus sur l'episode en cours (E001, index 0).
    let effects = model.handle(key(KeyCode::Char('p'), CTRL_SHIFT), Duration::ZERO);
    assert_eq!(effects, vec![Effect::FocusPlaylist]);
    assert!(model.playlist().is_open());
    assert!(model.playlist().is_list_focused());
    assert_eq!(model.playlist().focused_index(), 0);

    // Bas, Bas : deplace le focus sans changer la lecture (ni le volume !).
    let vol_before = model.volume();
    assert!(model.handle(key(KeyCode::Down, Modifiers::NONE), Duration::ZERO).is_empty());
    assert!(model.handle(key(KeyCode::Down, Modifiers::NONE), Duration::ZERO).is_empty());
    assert_eq!(model.playlist().focused_index(), 2);
    assert_eq!(model.playlist().current_index(), 0);
    assert_eq!(model.volume(), vol_before);

    // Entree lance E003 (index 2).
    let effects = model.handle(key(KeyCode::Enter, Modifiers::NONE), Duration::ZERO);
    assert_eq!(effects, vec![Effect::PlayPlaylistIndex(2)]);
    assert_eq!(model.playlist().current_index(), 2);

    // Debut et Fin vont aux extremites sans changer la lecture.
    assert!(model.handle(key(KeyCode::End, Modifiers::NONE), Duration::ZERO).is_empty());
    assert_eq!(model.playlist().focused_index(), 23);
    assert!(model.handle(key(KeyCode::Home, Modifiers::NONE), Duration::ZERO).is_empty());
    assert_eq!(model.playlist().focused_index(), 0);
    assert_eq!(model.playlist().current_index(), 2);

    // Echap ferme le panneau et rend le focus.
    let effects = model.handle(key(KeyCode::Escape, Modifiers::NONE), Duration::ZERO);
    assert_eq!(effects, vec![Effect::FocusWindow]);
    assert!(!model.playlist().is_open());
    assert!(!model.playlist().is_list_focused());

    // Quand la liste n'a pas le focus, Haut/Bas restent le volume.
    let effects = model.handle(key(KeyCode::Down, Modifiers::NONE), Duration::ZERO);
    assert!(effects.iter().any(|e| matches!(e, Effect::Volume(_))), "Bas regle le volume : {effects:?}");
    let effects = model.handle(key(KeyCode::Up, Modifiers::NONE), Duration::ZERO);
    assert!(effects.iter().any(|e| matches!(e, Effect::Volume(_))), "Haut regle le volume : {effects:?}");
}

#[test]
fn critere_4_given_panel_open_but_list_unfocused_when_up_down_then_volume_changes() {
    let mut model = model_with_24_episodes();
    // Panneau ouvert mais le focus clavier n'est pas dans la liste (par ex. apres Tab).
    model.set_playlist_focused(false);
    model.set_control_focused(false);
    let effects = model.handle(key(KeyCode::Down, Modifiers::NONE), Duration::ZERO);
    assert!(effects.iter().any(|e| matches!(e, Effect::Volume(95))), "volume baisse : {effects:?}");
}

#[test]
fn critere_5_given_active_playlist_and_end_action_next_when_ended_then_emits_next_file() {
    let mut model = model_with_24_episodes();
    let _ = model.perform(ActionId::CycleEndAction);
    assert_eq!(model.end_action(), EndAction::NextFile);
    let effects = model.ended();
    assert_eq!(effects, vec![Effect::NextFile]);
}

#[test]
fn critere_9_given_five_consecutive_failures_when_auto_advancing_then_stops_and_flags() {
    let mut model = model_with_24_episodes();
    for step in 0..MAX_CONSECUTIVE_FAILURES {
        let cur = model.playlist().current_index();
        let next = model.playlist_mut().mark_unreadable(cur, true);
        if step + 1 < MAX_CONSECUTIVE_FAILURES {
            assert_eq!(next, Some(step + 1));
            assert!(!model.playlist().stopped_after_failures());
        } else {
            assert_eq!(next, None);
            assert!(model.playlist().stopped_after_failures());
        }
    }
}

#[test]
fn critere_10_given_10000_entries_when_window_computed_then_bounded_and_reports_hidden_counts() {
    let table = ActionTable::standard().expect("table standard");
    let mut model = Model::new(table);
    let names: Vec<String> = (1..=MAX_PLAYLIST_ENTRIES).map(|i| format!("DEMO-E{i:05}.mkv")).collect();
    model.playlist_mut().load("DEMO-Geant", names, 0, true);
    model.playlist_mut().set_current(4_000);
    let window = model.playlist().window();
    assert!(window.rows.len() <= 31, "au plus 31 lignes dessinees : {}", window.rows.len());
    assert!(window.hidden_before > 0);
    assert!(window.hidden_after > 0);
    assert_eq!(window.hidden_before + window.rows.len() + window.hidden_after, MAX_PLAYLIST_ENTRIES);
}

#[test]
fn critere_11_given_playing_video_when_toggling_playlist_then_file_and_position_do_not_change() {
    let mut model = model_with_24_episodes();
    let serial = model.seek_serial();
    let _ = model.position(45_000_000, serial);
    assert!(model.playlist().is_open());

    // Replier le panneau ne change ni la lecture ni la position.
    let effects = model.perform(ActionId::TogglePlaylist);
    assert_eq!(effects, vec![Effect::FocusWindow]);
    assert!(!model.playlist().is_open());
    assert!(model.is_playing());
    assert_eq!(model.position_us(), 45_000_000);

    // Rouvrir le panneau non plus.
    let effects = model.perform(ActionId::TogglePlaylist);
    assert_eq!(effects, vec![Effect::FocusPlaylist]);
    assert!(model.playlist().is_open());
    assert!(model.is_playing());
    assert_eq!(model.position_us(), 45_000_000);
}

#[test]
#[ignore = "generation manuelle de capture de documentation (donnees fictives DEMO-*)"]
fn capture_panneau_liste_lecture_demo() {
    use std::cell::RefCell;
    use std::rc::Rc;

    use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
    use slint::platform::{Platform, PlatformError, WindowAdapter};
    use slint::{ComponentHandle, ModelRc, PhysicalSize, VecModel};
    use utsushi_ui::theme::{Theme, ThemeId};
    use utsushi_ui::{Language, MainWindow, PlaylistRow, PlaylistState, apply_theme_to_main};

    struct Headless(Rc<RefCell<Option<Rc<MinimalSoftwareWindow>>>>);
    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
            *self.0.borrow_mut() = Some(window.clone());
            Ok(window)
        }
    }

    let stash = Rc::new(RefCell::new(None));
    slint::platform::set_platform(Box::new(Headless(stash.clone()))).expect("plateforme");
    let _ = Language::French.apply();

    let main = MainWindow::new().expect("fenetre");
    let theme = Theme::builtin(ThemeId::Dark).expect("theme sombre");
    apply_theme_to_main(&main, &theme);

    let mut pl = PlaylistState::new();
    let names: Vec<String> = (1..=24).map(|i| format!("DEMO-Serie.S01E{i:03}.Titre.mkv")).collect();
    pl.load("DEMO-Serie", names, 2, false);
    pl.set_current(9);
    pl.mark_unreadable(10, false);
    let win = pl.window_with_half_span(2);

    main.set_screen(2);
    main.set_playing(true);
    main.set_position_seconds(724.0);
    main.set_duration_seconds(2490.0);
    main.set_position_text("12:04".into());
    main.set_duration_text("41:30".into());
    main.set_status(2);
    main.set_playlist_open(true);
    main.set_playlist_folder_name(pl.folder_name().into());
    main.set_playlist_total(24);
    main.set_playlist_current(10);
    main.set_playlist_ignored(2);
    main.set_playlist_hidden_before(i32::try_from(win.hidden_before).unwrap());
    main.set_playlist_hidden_after(i32::try_from(win.hidden_after).unwrap());
    let rows: Vec<PlaylistRow> = win
        .rows
        .into_iter()
        .map(|row| PlaylistRow {
            index: i32::try_from(row.index).unwrap(),
            number: row.number,
            name: row.name.into(),
            is_current: row.is_current,
            is_focused: row.is_focused,
            unreadable: row.unreadable,
        })
        .collect();
    main.set_playlist_rows(ModelRc::new(VecModel::from(rows)));

    let (w, h) = (1000u32, 740u32);
    main.window().set_size(PhysicalSize::new(w, h));
    main.window().request_redraw();
    let sw = stash.borrow().clone().expect("fenetre creee");
    let mut pixels = vec![PremultipliedRgbaColor { red: 0, green: 0, blue: 0, alpha: 255 }; (w * h) as usize];
    sw.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, w as usize);
    });

    // Ecrit un BMP 24 bits (sans dependance) dans le chemin demande par UTSUSHI_CAPTURE_BMP.
    if let Ok(out_path) = std::env::var("UTSUSHI_CAPTURE_BMP") {
        let row_stride = (w * 3).div_ceil(4) * 4;
        let pixel_bytes = row_stride * h;
        let file_size = 54 + pixel_bytes;
        let mut bmp = Vec::with_capacity(file_size as usize);
        bmp.extend_from_slice(b"BM");
        bmp.extend_from_slice(&file_size.to_le_bytes());
        bmp.extend_from_slice(&0u32.to_le_bytes());
        bmp.extend_from_slice(&54u32.to_le_bytes());
        bmp.extend_from_slice(&40u32.to_le_bytes());
        bmp.extend_from_slice(&(w as i32).to_le_bytes());
        bmp.extend_from_slice(&(h as i32).to_le_bytes());
        bmp.extend_from_slice(&1u16.to_le_bytes());
        bmp.extend_from_slice(&24u16.to_le_bytes());
        bmp.extend_from_slice(&0u32.to_le_bytes());
        bmp.extend_from_slice(&pixel_bytes.to_le_bytes());
        bmp.extend_from_slice(&2835u32.to_le_bytes());
        bmp.extend_from_slice(&2835u32.to_le_bytes());
        bmp.extend_from_slice(&0u32.to_le_bytes());
        bmp.extend_from_slice(&0u32.to_le_bytes());
        let pad = (row_stride - w * 3) as usize;
        for y in (0..h as usize).rev() {
            for x in 0..w as usize {
                let p = pixels[y * w as usize + x];
                bmp.push(p.blue);
                bmp.push(p.green);
                bmp.push(p.red);
            }
            bmp.resize(bmp.len() + pad, 0);
        }
        std::fs::write(&out_path, bmp).expect("ecriture BMP");
    }
}
