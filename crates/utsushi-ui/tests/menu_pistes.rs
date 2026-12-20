//! Tests TDD du lot M.2 (`docs/LOT-PISTES-AUDIO.md`) : la section Audio du menu contextuel, sans fenêtre.
use utsushi_ui::menu::{AudioMenuEntry, AudioReason, ContextMenu, MenuLevel, MenuPress, MenuStep, MenuTarget};
use utsushi_ui::{ActionId, ActionTable, Model};

fn model() -> Model {
    Model::new(ActionTable::standard().expect("table"))
}

fn entry(track_id: u32, label: &str, active: bool) -> AudioMenuEntry {
    AudioMenuEntry { track_id: Some(track_id), label: label.to_owned(), active, reason: None, codec: String::new() }
}

fn unreadable(track_id: u32, label: &str, reason: AudioReason, codec: &str) -> AudioMenuEntry {
    AudioMenuEntry {
        track_id: Some(track_id),
        label: label.to_owned(),
        active: false,
        reason: Some(reason),
        codec: codec.to_owned(),
    }
}

/// 5.1 : trois pistes, la 1 active, la 3 illisible.
fn three_tracks() -> Vec<AudioMenuEntry> {
    vec![
        entry(1, "fra - Version originale", true),
        entry(2, "eng - Commentary", false),
        unreadable(3, "fra - Doublage", AudioReason::Codec, "DTS"),
    ]
}

fn menu_with(audio: Vec<AudioMenuEntry>) -> ContextMenu {
    let m = model();
    ContextMenu::open_with_audio(m.playlist(), m.table(), audio)
}

/// 5.1 GIVEN un fichier avec trois pistes audio WHEN le menu s'ouvre THEN une entrée « Audio » suit les trois d'avant.
#[test]
fn given_audio_tracks_when_the_menu_opens_then_an_audio_entry_follows_the_three_actions() {
    let menu = menu_with(three_tracks());
    let targets: Vec<MenuTarget> = menu.items().iter().map(|i| i.target).collect();
    assert_eq!(
        targets,
        [
            MenuTarget::Action(ActionId::Open),
            MenuTarget::Action(ActionId::OpenFolder),
            MenuTarget::Action(ActionId::TogglePlaylist),
            MenuTarget::AudioSubmenu
        ]
    );
    assert_eq!(menu.level(), MenuLevel::Main);
}

/// 4.6 GIVEN aucun fichier ou aucune piste audio WHEN le menu s'ouvre THEN pas d'entrée « Audio ».
#[test]
fn given_no_audio_tracks_when_the_menu_opens_then_there_is_no_audio_entry() {
    assert_eq!(menu_with(Vec::new()).items().len(), 3);
}

/// 5.2/5.3 GIVEN le menu WHEN Droite sur « Audio » THEN le sous-menu liste les trois pistes (la piste active cochée,
/// sélectionnée) ; Gauche revient à « Audio » ; Échap au premier niveau ferme.
#[test]
fn given_the_audio_entry_when_right_then_the_submenu_opens_and_left_or_escape_goes_back() {
    let mut menu = menu_with(three_tracks());
    menu.on_key(MenuPress::Last);
    assert_eq!(menu.on_key(MenuPress::Right), MenuStep::Reshape);
    assert_eq!(menu.level(), MenuLevel::Audio);
    assert_eq!(menu.items().len(), 3);
    assert_eq!(menu.selected(), 0, "la piste active est sélectionnée");
    assert!(menu.items()[0].checked && !menu.items()[1].checked);
    assert_eq!(menu.on_key(MenuPress::Left), MenuStep::Reshape);
    assert_eq!((menu.level(), menu.selected()), (MenuLevel::Main, 3), "retour sur « Audio »");
    menu.on_key(MenuPress::Right);
    assert_eq!(menu.on_key(MenuPress::Close), MenuStep::Reshape, "Échap revient d'un niveau");
    assert_eq!(menu.on_key(MenuPress::Close), MenuStep::Close, "Échap au premier niveau ferme");
}

/// 5.2 GIVEN le sous-menu WHEN Bas / Haut THEN le focus parcourt toutes les lignes, barrées comprises, en cycle.
#[test]
fn given_the_submenu_when_up_and_down_then_every_row_is_reached_including_the_unreadable_one() {
    let mut menu = menu_with(three_tracks());
    menu.on_key(MenuPress::Last);
    menu.on_key(MenuPress::Activate);
    assert_eq!(menu.on_key(MenuPress::Down), MenuStep::Select(1));
    assert_eq!(menu.on_key(MenuPress::Down), MenuStep::Select(2));
    assert!(menu.items()[2].unavailable);
    assert_eq!(menu.on_key(MenuPress::Down), MenuStep::Select(0), "cycle");
    assert_eq!(menu.on_key(MenuPress::Up), MenuStep::Select(2));
}

/// 5.2 GIVEN le sous-menu WHEN Entrée sur la piste 2 THEN elle est sélectionnée (par son identifiant) ; sur la piste 3
/// (illisible) rien ne change, le menu reste ouvert ; sur la piste active, le menu se ferme sans rien demander.
#[test]
fn given_the_submenu_when_enter_then_a_readable_track_is_selected_and_an_unreadable_one_is_not() {
    let mut menu = menu_with(three_tracks());
    menu.on_key(MenuPress::Last);
    menu.on_key(MenuPress::Right);
    assert_eq!(menu.on_key(MenuPress::Activate), MenuStep::Close, "la piste active : rien à demander");
    menu.on_key(MenuPress::Down);
    assert_eq!(menu.on_key(MenuPress::Activate), MenuStep::SelectAudioTrack(2));
    menu.on_key(MenuPress::Down);
    assert_eq!(menu.on_key(MenuPress::Activate), MenuStep::Stay, "piste illisible : le menu reste ouvert");
    assert_eq!(menu.level(), MenuLevel::Audio);
    let row = &menu.items()[2];
    assert_eq!((row.reason, row.detail.as_str()), (Some(AudioReason::Codec), "DTS"), "la raison est affichée");
}

/// Clic de souris : comme Entrée sur la ligne ; le survol sélectionne.
#[test]
fn given_the_main_menu_when_the_audio_row_is_clicked_then_the_submenu_opens() {
    let mut menu = menu_with(three_tracks());
    assert_eq!(menu.activate(3), MenuStep::Reshape);
    assert_eq!(menu.level(), MenuLevel::Audio);
}

/// Gauche et Droite sur les autres lignes du premier niveau ne font rien.
#[test]
fn given_a_plain_row_when_left_or_right_then_nothing_happens() {
    let mut menu = menu_with(three_tracks());
    assert_eq!(menu.on_key(MenuPress::Right), MenuStep::Stay);
    assert_eq!(menu.on_key(MenuPress::Left), MenuStep::Stay);
}

/// Une piste sans identifiant de conteneur est atteignable mais non activable (raison : inconnue).
#[test]
fn given_a_track_without_container_id_when_enter_then_nothing_is_selected() {
    let mut menu = menu_with(vec![
        entry(1, "a", true),
        AudioMenuEntry { track_id: None, label: "b".to_owned(), active: false, reason: None, codec: String::new() },
    ]);
    menu.on_key(MenuPress::Last);
    menu.on_key(MenuPress::Right);
    menu.on_key(MenuPress::Down);
    assert!(menu.items()[1].unavailable);
    assert_eq!(menu.items()[1].reason, Some(AudioReason::Unknown));
    assert_eq!(menu.on_key(MenuPress::Activate), MenuStep::Stay);
}

/// 4.5 Hostile : un intitulé de 64 octets venu du moteur est montré tel quel (texte brut), jamais interprété.
#[test]
fn given_a_hostile_label_when_listed_then_it_is_kept_as_plain_text() {
    let menu = menu_with(vec![entry(1, "{\\rtf \u{202E}%s}", true)]);
    let mut menu = menu;
    menu.on_key(MenuPress::Last);
    menu.on_key(MenuPress::Right);
    assert_eq!(menu.items()[0].label, "{\\rtf \u{202E}%s}");
}

/// Revue #236 (C29) : le `Debug` du menu et de ses pistes ne recopie jamais un intitulé de piste.
#[test]
fn given_a_track_label_when_debug_printed_then_it_is_never_copied() {
    let menu = menu_with(vec![entry(1, "secret-DEMO-titre", true)]);
    let mut menu = menu;
    menu.on_key(MenuPress::Last);
    menu.on_key(MenuPress::Right);
    assert!(!format!("{menu:?}").contains("secret"));
    assert!(!format!("{:?}", entry(1, "secret-DEMO-titre", true)).contains("secret"));
}
