//! Lot ST.11, côté interface : le sous-menu « Sous-titres » du menu contextuel, sans fenêtre. Critères 11.1, 11.2, 11.4 et
//! 11.5 de la fiche (maquette 8.3 du 19/12). Données fictives `ZZ-TEST`.

use utsushi_ui::menu::{
    ContextMenu, MAX_LABEL_CHARS, MenuLevel, MenuPress, MenuStep, MenuTarget, SubtitleMenu, SubtitleMenuEntry,
    SubtitleMenuReason, SubtitleTrackMenuEntry,
};
use utsushi_ui::{ActionId, ActionTable, Effect, Model};

fn track(id: u32, label: &str) -> SubtitleTrackMenuEntry {
    SubtitleTrackMenuEntry {
        track_id: Some(id),
        label: label.to_owned(),
        active: false,
        reason: None,
        codec: "SRT".to_owned(),
        default: false,
        forced: false,
        hearing_impaired: false,
        preferred: false,
    }
}

fn three_tracks() -> SubtitleMenu {
    let mut french = track(3, "fra - ZZ-TEST");
    french.default = true;
    let mut english = track(4, "eng - ZZ-TEST");
    english.forced = true;
    english.hearing_impaired = true;
    let mut images = track(5, "fra - ZZ-TEST images");
    images.codec = "PGS".to_owned();
    images.reason = Some(SubtitleMenuReason::Image);
    SubtitleMenu { tracks: vec![french, english, images], external: None }
}

fn menu_with(subtitles: Option<SubtitleMenu>) -> ContextMenu {
    let model = Model::new(ActionTable::standard().expect("table"));
    ContextMenu::open(model.playlist(), model.table()).with_subtitles(subtitles)
}

fn open_submenu(mut menu: ContextMenu) -> ContextMenu {
    let row =
        menu.items().iter().position(|item| item.target == MenuTarget::SubtitleSubmenu).expect("ligne Sous-titres");
    menu.select(row);
    assert_eq!(menu.on_key(MenuPress::Right), MenuStep::Reshape);
    assert_eq!(menu.level(), MenuLevel::Subtitles);
    menu
}

fn targets(menu: &ContextMenu) -> Vec<MenuTarget> {
    menu.items().iter().map(|item| item.target).collect()
}

/// 11.1 GIVEN un fichier avec trois pistes WHEN le menu s'ouvre THEN « Désactivés » est cochée, les trois pistes montrent
/// langue, titre, format et pastilles « Défaut », « Forcés », « SDH », et « Ouvrir un fichier de sous-titres... » ferme la liste.
#[test]
fn given_three_tracks_when_the_submenu_opens_then_off_is_checked_and_the_tracks_carry_their_badges() {
    let menu = open_submenu(menu_with(Some(three_tracks())));
    assert_eq!(
        targets(&menu),
        [
            MenuTarget::SubtitleOff,
            MenuTarget::SubtitleEmbedded(3),
            MenuTarget::SubtitleEmbedded(4),
            MenuTarget::SubtitleEmbedded(5),
            MenuTarget::Action(ActionId::OpenSubtitles)
        ]
    );
    let items = menu.items();
    assert!(items[0].checked, "« Désactivés » est cochée : rien n'est activé d'office");
    assert!(items[1..4].iter().all(|item| !item.checked));
    assert_eq!(items[1].label, "fra - ZZ-TEST");
    assert_eq!(items[1].detail, "SRT");
    assert!(items[1].badges.default && !items[1].badges.forced && !items[1].badges.hearing_impaired);
    assert!(items[2].badges.forced && items[2].badges.hearing_impaired && !items[2].badges.default);
    assert!(!items[1].unavailable && !items[2].unavailable);
}

/// Sans vidéo, ou sans section de sous-titres : pas de ligne « Sous-titres » ni « Ouvrir un fichier de sous-titres... »
/// (maquette 8.1b).
#[test]
fn given_no_video_when_the_menu_opens_then_there_is_no_subtitles_entry() {
    let menu = menu_with(None);
    assert!(menu.items().iter().all(|item| item.target != MenuTarget::SubtitleSubmenu));
    assert!(menu.items().iter().all(|item| item.target != MenuTarget::Action(ActionId::OpenSubtitles)));
}

/// Une vidéo sans piste intégrée garde « Désactivés » (cochée) et « Ouvrir un fichier de sous-titres... ».
#[test]
fn given_a_video_without_tracks_when_the_submenu_opens_then_off_and_the_open_entry_remain() {
    let mut menu = open_submenu(menu_with(Some(SubtitleMenu::default())));
    assert_eq!(targets(&menu), [MenuTarget::SubtitleOff, MenuTarget::Action(ActionId::OpenSubtitles)]);
    menu.select(1);
    assert_eq!(menu.on_key(MenuPress::Activate), MenuStep::Perform(ActionId::OpenSubtitles));
}

/// 11.2 GIVEN une piste illisible WHEN le menu est parcouru THEN elle est barrée, atteignable aux flèches, Entrée ne fait rien,
/// sa raison est donnée par un texte.
#[test]
fn given_an_unreadable_track_when_browsed_then_it_is_barred_reachable_inert_and_has_a_reason() {
    let mut menu = open_submenu(menu_with(Some(three_tracks())));
    menu.select(2);
    assert_eq!(menu.on_key(MenuPress::Down), MenuStep::Select(3), "atteignable au clavier");
    let item = &menu.items()[3];
    assert!(item.unavailable);
    assert_eq!(item.subtitle_reason, Some(SubtitleMenuReason::Image));
    assert_eq!(item.subtitle_reason.map(SubtitleMenuReason::id), Some("image"));
    assert_eq!(menu.on_key(MenuPress::Activate), MenuStep::Stay, "Entrée ne fait rien");
    assert_eq!(menu.activate(3), MenuStep::Stay, "le clic non plus");
}

#[test]
fn given_a_track_without_container_id_when_the_menu_opens_then_it_is_barred_as_unknown() {
    let mut orphan = track(0, "ZZ-TEST");
    orphan.track_id = None;
    let menu = open_submenu(menu_with(Some(SubtitleMenu { tracks: vec![orphan], external: None })));
    assert!(menu.items()[1].unavailable);
    assert_eq!(menu.items()[1].subtitle_reason, Some(SubtitleMenuReason::Unknown));
}

/// Choisir une piste lisible demande de l'afficher ; la piste déjà affichée ferme sans rien demander ; « Désactivés » demande
/// de ne plus rien afficher.
#[test]
fn given_a_readable_track_when_activated_then_the_menu_asks_for_it_and_off_asks_to_disable() {
    let mut menu = open_submenu(menu_with(Some(three_tracks())));
    assert_eq!(menu.activate(2), MenuStep::SelectSubtitleTrack(4));
    assert_eq!(menu.activate(0), MenuStep::Close, "déjà désactivés : rien à demander");

    let mut shown = three_tracks();
    shown.tracks[0].active = true;
    let mut menu = open_submenu(menu_with(Some(shown)));
    assert!(!menu.items()[0].checked && menu.items()[1].checked);
    assert_eq!(menu.selected(), 1, "la ligne affichée est sélectionnée à l'ouverture");
    assert_eq!(menu.activate(1), MenuStep::Close, "la piste affichée : rien à demander");
    assert_eq!(menu.activate(0), MenuStep::DisableSubtitles);
}

/// Les touches du sous-menu : Gauche et Échap reviennent d'un niveau, Échap au premier niveau ferme.
#[test]
fn given_the_submenu_when_left_or_escape_then_the_menu_goes_back_one_level() {
    let mut menu = open_submenu(menu_with(Some(three_tracks())));
    assert_eq!(menu.on_key(MenuPress::Left), MenuStep::Reshape);
    assert_eq!(menu.level(), MenuLevel::Main);
    let mut menu = open_submenu(menu_with(Some(three_tracks())));
    assert_eq!(menu.on_key(MenuPress::Close), MenuStep::Reshape);
    assert_eq!(menu.on_key(MenuPress::Close), MenuStep::Close);
}

/// 11.4 GIVEN la langue préférée « fra » WHEN le menu s'ouvre THEN la piste française passe en tête avec « Langue préférée »
/// mais n'est PAS cochée (proposition seulement) ; l'ordre du fichier est gardé dans chaque groupe.
#[test]
fn given_a_preferred_language_when_the_submenu_opens_then_it_is_proposed_first_and_never_checked() {
    let mut tracks = three_tracks();
    tracks.tracks.swap(0, 1);
    tracks.tracks[1].preferred = true;
    tracks.tracks[2].preferred = true;
    let menu = open_submenu(menu_with(Some(tracks)));
    assert_eq!(
        targets(&menu)[..4],
        [
            MenuTarget::SubtitleOff,
            MenuTarget::SubtitleEmbedded(3),
            MenuTarget::SubtitleEmbedded(5),
            MenuTarget::SubtitleEmbedded(4)
        ]
    );
    assert!(menu.items()[1].badges.preferred && menu.items()[2].badges.preferred && !menu.items()[3].badges.preferred);
    assert!(menu.items()[0].checked, "« Désactivés » reste cochée : la langue préférée n'active rien");
    assert!(menu.items()[1..].iter().all(|item| !item.checked));
}

/// 11.5 GIVEN un intitulé de 4000 caractères avec contrôles et sens d'écriture WHEN le menu s'ouvre THEN il est assaini et
/// tronqué à 40 caractères.
#[test]
fn given_a_hostile_title_when_the_menu_opens_then_it_is_sanitised_and_truncated() {
    let hostile = format!("\u{202E}fra\u{0007} - {}\u{200B}", "Z".repeat(4000));
    let menu = open_submenu(menu_with(Some(SubtitleMenu { tracks: vec![track(3, &hostile)], external: None })));
    let label = &menu.items()[1].label;
    assert_eq!(label.chars().count(), MAX_LABEL_CHARS);
    assert!(label.ends_with("..."));
    assert!(!label.chars().any(|c| c.is_control() || utsushi_ui::menu::is_invisible_char(c)), "{label:?}");
}

/// Le journal de débogage ne recopie jamais l'intitulé d'une piste (C29).
#[test]
fn given_a_track_when_debug_formatted_then_the_title_is_not_copied() {
    let entry = track(3, "fra - ZZ-TEST-secret");
    assert!(!format!("{entry:?}").contains("secret"));
    let menu = menu_with(Some(SubtitleMenu { tracks: vec![entry], external: None }));
    assert!(!format!("{menu:?}").contains("secret"));
}

/// La piste externe suit les pistes intégrées : cochée quand elle s'affiche (« Désactivés » ne l'est alors pas), la choisir la
/// montre ou la cache.
#[test]
fn given_an_external_track_when_the_submenu_opens_then_it_follows_the_tracks_and_toggles() {
    let external = SubtitleMenuEntry { label: "ZZ-TEST-film.fr.srt".into(), enabled: true };
    let mut menu =
        open_submenu(menu_with(Some(SubtitleMenu { tracks: three_tracks().tracks, external: Some(external) })));
    assert_eq!(
        targets(&menu),
        [
            MenuTarget::SubtitleOff,
            MenuTarget::SubtitleEmbedded(3),
            MenuTarget::SubtitleEmbedded(4),
            MenuTarget::SubtitleEmbedded(5),
            MenuTarget::SubtitleTrack,
            MenuTarget::Action(ActionId::OpenSubtitles)
        ]
    );
    assert!(!menu.items()[0].checked && menu.items()[4].checked);
    assert_eq!(menu.activate(4), MenuStep::ToggleSubtitles);
}

/// La ligne « Sous-titres » du premier niveau : après « Audio » quand il y en a une, Droite ou Entrée l'ouvre.
#[test]
fn given_the_root_menu_when_the_subtitles_row_is_activated_then_the_submenu_opens() {
    let mut menu = menu_with(Some(three_tracks()));
    let row = menu.items().iter().position(|item| item.target == MenuTarget::SubtitleSubmenu).expect("ligne");
    assert_eq!(row, menu.items().len() - 1, "dernière ligne du premier niveau");
    assert_eq!(menu.items()[row].kind(), "subtitles-submenu");
    assert_eq!(menu.activate(row), MenuStep::Reshape);
    assert_eq!(menu.level(), MenuLevel::Subtitles);
}

/// 11.3 GIVEN l'action « piste suivante » WHEN elle est exécutée THEN elle ne produit un effet que sur une vidéo ; elle a un
/// nom stable et, tant que sa touche n'est pas tranchée, aucune touche par défaut (atteignable par le menu).
#[test]
fn given_the_next_subtitle_action_when_performed_then_it_needs_a_video_and_has_a_stable_name() {
    let mut model = Model::new(ActionTable::standard().expect("table"));
    assert_eq!(model.perform(ActionId::NextSubtitleTrack), []);
    model.started(60_000_000);
    assert_eq!(model.perform(ActionId::NextSubtitleTrack), [Effect::NextSubtitleTrack]);
    assert_eq!(ActionId::NextSubtitleTrack.name(), "next-subtitle-track");
    assert_eq!(ActionId::from_name("next-subtitle-track"), Some(ActionId::NextSubtitleTrack));
}
