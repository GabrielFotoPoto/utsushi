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

/// 5.1 GIVEN un fichier avec trois pistes audio WHEN le menu s'ouvre THEN une entrée « Audio » suit les actions.
#[test]
fn given_audio_tracks_when_the_menu_opens_then_an_audio_entry_follows_the_actions() {
    let menu = menu_with(three_tracks());
    let targets: Vec<MenuTarget> = menu.items().iter().map(|i| i.target).collect();
    assert_eq!(
        targets,
        [
            MenuTarget::Action(ActionId::Open),
            MenuTarget::Action(ActionId::OpenFolder),
            MenuTarget::Action(ActionId::TogglePlaylist),
            MenuTarget::Action(ActionId::Equalizer),
            MenuTarget::Action(ActionId::Properties),
            MenuTarget::Action(ActionId::Shortcuts),
            MenuTarget::AudioSubmenu
        ]
    );
    assert_eq!(menu.level(), MenuLevel::Main);
}

/// 4.6 GIVEN aucun fichier ou aucune piste audio WHEN le menu s'ouvre THEN pas d'entrée « Audio ».
#[test]
fn given_no_audio_tracks_when_the_menu_opens_then_there_is_no_audio_entry() {
    assert_eq!(menu_with(Vec::new()).items().len(), 6);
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
    assert_eq!((menu.level(), menu.selected()), (MenuLevel::Main, 6), "retour sur « Audio »");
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
/// (illisible) rien ne change, le menu reste ouvert ; sur la piste active, `SelectAudioTrack` est émis (ex. pour retenir
/// un choix explicite).
#[test]
fn given_the_submenu_when_enter_then_a_readable_track_is_selected_and_an_unreadable_one_is_not() {
    let mut menu = menu_with(three_tracks());
    menu.on_key(MenuPress::Last);
    menu.on_key(MenuPress::Right);
    assert_eq!(
        menu.on_key(MenuPress::Activate),
        MenuStep::SelectAudioTrack(1),
        "la piste active est re-sélectionnable"
    );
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
    assert_eq!(menu.activate(6), MenuStep::Reshape);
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

/// 4.5 Hostile : le menu est une frontière d'affichage : un intitulé venu du moteur est assaini de nouveau (contrôles,
/// sens d'écriture, caractères invisibles) et tronqué à 40 caractères avec « ... ».
#[test]
fn given_a_hostile_label_when_listed_then_it_is_sanitized_and_truncated() {
    let hostile = format!("\u{202E}{}\u{7}\u{200B}\u{FEFF}{}", "a".repeat(30), "b".repeat(30));
    let mut menu = menu_with(vec![entry(1, &hostile, true), entry(2, "{\\rtf %s}\u{2067}x", false)]);
    menu.on_key(MenuPress::Last);
    menu.on_key(MenuPress::Right);
    let label = &menu.items()[0].label;
    assert_eq!(label.chars().count(), 40, "{label}");
    assert!(label.ends_with("..."), "{label}");
    assert!(!label.chars().any(|c| c.is_control() || utsushi_ui::menu::is_invisible_char(c)), "{label:?}");
    assert_eq!(menu.items()[1].label, "{\\rtf %s}x", "texte brut conservé, caractères de sens d'écriture retirés");
}

/// Un menu à une seule piste : « Audio » existe, le sous-menu a une ligne (la piste jouée, cochée), Bas et Haut
/// restent sur elle, Entrée émet `SelectAudioTrack` (l'application ferme le menu sur cette étape).
#[test]
fn given_a_single_audio_track_when_the_submenu_is_used_then_one_checked_row_and_enter_selects_audio_track() {
    let mut menu = menu_with(vec![entry(7, "fra - Seule", true)]);
    menu.on_key(MenuPress::Last);
    assert_eq!(menu.on_key(MenuPress::Right), MenuStep::Reshape);
    assert_eq!(menu.items().len(), 1);
    assert!(menu.items()[0].checked);
    assert_eq!(menu.on_key(MenuPress::Down), MenuStep::Select(0));
    assert_eq!(menu.on_key(MenuPress::Up), MenuStep::Select(0));
    assert_eq!(menu.on_key(MenuPress::Activate), MenuStep::SelectAudioTrack(7));
}

/// Chaque raison d'une piste non activable (codec, disposition, fréquence, refusée, non désignable) est portée par la
/// ligne avec son détail, a un identifiant distinct et un texte dans la fenêtre (affiché et annoncé).
#[test]
fn given_every_reason_when_listed_then_the_row_carries_it_and_the_window_has_a_text_for_it() {
    let reasons = [
        (AudioReason::Codec, "codec"),
        (AudioReason::Layout, "layout"),
        (AudioReason::Rate, "rate"),
        (AudioReason::Refused, "refused"),
        (AudioReason::Unknown, "unknown"),
    ];
    let texts = include_str!("../ui/texts.slint");
    let menu_slint = include_str!("../ui/menu.slint");
    for (reason, id) in reasons {
        assert_eq!(reason.id(), id);
        let mut menu = menu_with(vec![entry(1, "a", true), unreadable(2, "b", reason, "Opus")]);
        menu.on_key(MenuPress::Last);
        menu.on_key(MenuPress::Right);
        let row = &menu.items()[1];
        assert!(row.unavailable, "{id}");
        assert_eq!((row.reason, row.detail.as_str()), (Some(reason), "Opus"));
        if reason != AudioReason::Unknown {
            assert!(texts.contains(&format!("reason == \"{id}\"")), "pas de texte pour la raison {id}");
        }
    }
    // La raison est écrite sous la ligne et ajoutée au libellé d'accessibilité (annoncée).
    assert!(menu_slint.contains("note-of(row)"));
    assert!(
        menu_slint
            .contains("accessible-label: root.text-of(row) + root.badges-of(row) + (row.unavailable ? \", \" + root.note-of(row) : \"\")")
    );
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

/// PR #352 : GIVEN la piste audio cochee WHEN je la rechoisis THEN `SelectAudioTrack` part une fois (le menu se ferme
/// a la reception de `SelectAudioTrack`) ; GIVEN les sous-titres coches THEN rien de change (`MenuStep::Close`).
#[test]
fn given_checked_audio_track_when_reselected_then_select_audio_track_is_emitted_while_subtitles_stay_close() {
    use utsushi_ui::menu::{SubtitleMenu, SubtitleTrackMenuEntry};

    let mut audio_menu = menu_with(three_tracks());
    audio_menu.on_key(MenuPress::Last);
    audio_menu.on_key(MenuPress::Right);
    assert!(audio_menu.items()[0].checked);
    assert_eq!(audio_menu.on_key(MenuPress::Activate), MenuStep::SelectAudioTrack(1));
    assert_eq!(audio_menu.activate(0), MenuStep::SelectAudioTrack(1));

    let sub_track = SubtitleTrackMenuEntry {
        track_id: Some(4),
        label: "fra - ZZ-TEST".to_owned(),
        active: true,
        reason: None,
        codec: "SRT".to_owned(),
        default: false,
        forced: false,
        hearing_impaired: false,
        preferred: false,
    };
    let m = model();
    let mut sub_menu = ContextMenu::open(m.playlist(), m.table())
        .with_subtitles(Some(SubtitleMenu { tracks: vec![sub_track], external: None }));
    let sub_row =
        sub_menu.items().iter().position(|item| item.target == MenuTarget::SubtitleSubmenu).expect("Sous-titres");
    sub_menu.select(sub_row);
    assert_eq!(sub_menu.on_key(MenuPress::Right), MenuStep::Reshape);
    assert!(sub_menu.items()[1].checked);
    assert_eq!(sub_menu.activate(1), MenuStep::Close, "sous-titres coches : comportement inchange");
}

/// PR 4 : ligne « Decalage audio » dans le menu Audio, ouvrant le sous-menu Avancer / Retarder / 0 ms.
#[test]
fn given_audio_tracks_when_audio_delay_is_attached_then_menu_shows_value_and_opens_delay_submenu() {
    let m = model();
    let mut menu = ContextMenu::open_with_audio(m.playlist(), m.table(), three_tracks()).with_audio_delay(100, 50);
    menu.on_key(MenuPress::Last);
    assert_eq!(menu.on_key(MenuPress::Right), MenuStep::Reshape);
    assert_eq!(menu.level(), MenuLevel::Audio);
    assert_eq!(menu.items().len(), 4);
    let delay_row = &menu.items()[3];
    assert_eq!(delay_row.target, MenuTarget::AudioDelaySubmenu);
    assert_eq!(delay_row.shortcut, "+100 ms");

    menu.select(3);
    assert_eq!(menu.on_key(MenuPress::Right), MenuStep::Reshape);
    assert_eq!(menu.level(), MenuLevel::AudioDelay);
    assert_eq!(menu.items().len(), 3);
    assert_eq!(menu.items()[0].target, MenuTarget::Action(ActionId::AudioDelayMinus));
    assert_eq!(menu.items()[0].detail, "-50 ms");
    assert_eq!(menu.items()[1].target, MenuTarget::Action(ActionId::AudioDelayPlus));
    assert_eq!(menu.items()[1].detail, "+50 ms");
    assert_eq!(menu.items()[2].target, MenuTarget::Action(ActionId::AudioDelayReset));
    assert_eq!(menu.on_key(MenuPress::Activate), MenuStep::Perform(ActionId::AudioDelayMinus));

    assert_eq!(menu.on_key(MenuPress::Left), MenuStep::Reshape);
    assert_eq!((menu.level(), menu.selected()), (MenuLevel::Audio, 3));
}

/// PR 3 : Voix claires (cochable même en mono/stéréo avec mention « sans effet sur ce fichier »)
/// et Mode nuit dans le menu Audio, sans aucun raccourci clavier.
#[test]
fn given_audio_tracks_when_audio_processing_is_attached_then_clear_voices_and_night_mode_are_checkable() {
    use utsushi_ui::menu::{AudioProcessingMenu, MenuNightStrength, MenuNormalizationStatus};

    let m = model();
    // 1. Piste multicanal (5.1) : Voix claires affiche « +4 dB », Mode nuit affiche « moyenne », Même volume « +6 dB ».
    let mut menu = ContextMenu::open_with_audio(m.playlist(), m.table(), three_tracks())
        .with_audio_delay(0, 50)
        .with_audio_processing(AudioProcessingMenu {
            clear_voices: true,
            clear_voices_db: 4,
            multichannel: true,
            night_mode: false,
            night_strength: MenuNightStrength::Medium,
            normalize: true,
            normalize_status: MenuNormalizationStatus::Applied(6),
        });
    menu.on_key(MenuPress::Last);
    assert_eq!(menu.on_key(MenuPress::Right), MenuStep::Reshape);
    assert_eq!(menu.items().len(), 7);

    let voices = &menu.items()[4];
    assert_eq!(voices.target, MenuTarget::ToggleClearVoices);
    assert!(voices.checked);
    assert!(!voices.unavailable);
    assert_eq!(voices.shortcut, "+4 dB");
    assert_eq!(voices.detail, "");
    assert_eq!(menu.activate(4), MenuStep::ToggleClearVoices);

    let night = &menu.items()[5];
    assert_eq!(night.target, MenuTarget::ToggleNightMode);
    assert!(!night.checked);
    assert!(!night.unavailable);
    assert_eq!(night.detail, "medium");
    assert_eq!(menu.activate(5), MenuStep::ToggleNightMode);

    let norm = &menu.items()[6];
    assert_eq!(norm.target, MenuTarget::ToggleNormalize);
    assert!(norm.checked);
    assert!(!norm.unavailable);
    assert_eq!(norm.shortcut, "+6 dB");
    assert_eq!(norm.detail, "");
    assert_eq!(menu.activate(6), MenuStep::ToggleNormalize);

    // 2. Piste mono/stéréo (`multichannel: false`) : Voix claires reste cochable avec mention « sans effet ».
    let mut stereo_menu = ContextMenu::open_with_audio(m.playlist(), m.table(), three_tracks())
        .with_audio_delay(0, 50)
        .with_audio_processing(AudioProcessingMenu {
            clear_voices: false,
            clear_voices_db: 4,
            multichannel: false,
            night_mode: true,
            night_strength: MenuNightStrength::Strong,
            normalize: true,
            normalize_status: MenuNormalizationStatus::Analyzing,
        });
    stereo_menu.on_key(MenuPress::Last);
    stereo_menu.on_key(MenuPress::Right);
    let voices_st = &stereo_menu.items()[4];
    assert_eq!(voices_st.target, MenuTarget::ToggleClearVoices);
    assert!(!voices_st.checked);
    assert!(!voices_st.unavailable, "Voix claires doit rester cochable même en mono/stéréo");
    assert_eq!(voices_st.shortcut, "");
    assert_eq!(voices_st.detail, "no-effect");
    assert_eq!(stereo_menu.activate(4), MenuStep::ToggleClearVoices);

    let night_st = &stereo_menu.items()[5];
    assert!(night_st.checked);
    assert_eq!(night_st.detail, "strong");

    let norm_analyzing = &stereo_menu.items()[6];
    assert_eq!(norm_analyzing.target, MenuTarget::ToggleNormalize);
    assert!(norm_analyzing.checked);
    assert_eq!(norm_analyzing.shortcut, "");
    assert_eq!(norm_analyzing.detail, "analyzing");

    // 2b. Autres états de Même volume : sans effet, gain négatif, décoché.
    for (normalize, status, exp_shortcut, exp_detail) in [
        (true, MenuNormalizationStatus::NoEffect, "", "no-effect"),
        (true, MenuNormalizationStatus::Applied(0), "", "no-effect"),
        (true, MenuNormalizationStatus::Applied(-4), "-4 dB", ""),
        (false, MenuNormalizationStatus::Applied(6), "", ""),
    ] {
        let mut m2 = ContextMenu::open_with_audio(m.playlist(), m.table(), three_tracks())
            .with_audio_delay(0, 50)
            .with_audio_processing(AudioProcessingMenu {
                clear_voices: false,
                clear_voices_db: 4,
                multichannel: false,
                night_mode: false,
                night_strength: MenuNightStrength::Medium,
                normalize,
                normalize_status: status,
            });
        m2.on_key(MenuPress::Last);
        m2.on_key(MenuPress::Right);
        let row = &m2.items()[6];
        assert_eq!(row.checked, normalize);
        assert_eq!(row.shortcut, exp_shortcut, "status={status:?}");
        assert_eq!(row.detail, exp_detail, "status={status:?}");
    }

    // 3. Aucun raccourci clavier pour Voix claires ni Mode nuit.
    for action in ActionId::ALL {
        let name = action.name();
        assert!(!name.contains("clear-voices") && !name.contains("night-mode"), "raccourci interdit : {name}");
    }
}

/// PR 5 (CB1, CB4) : le menu Audio propose « Ouvrir un fichier audio... » meme sur une video sans piste audio interne,
/// et montre la piste externe cochee (nom assaini, Debug masque) avec les pistes internes conservees.
#[test]
fn given_video_with_or_without_internal_audio_when_external_audio_is_attached_then_menu_exposes_open_and_external_track()
 {
    use utsushi_ui::menu::ExternalAudioMenuEntry;

    let m = model();
    // Sans video : aucune entree Audio.
    let no_video = ContextMenu::open_with_audio(m.playlist(), m.table(), Vec::new()).with_external_audio(false, None);
    assert!(!no_video.items().iter().any(|item| item.target == MenuTarget::AudioSubmenu));

    // CB4 : video sans piste audio interne -> Audio apparait avec « Ouvrir un fichier audio... ».
    let mut silent_video =
        ContextMenu::open_with_audio(m.playlist(), m.table(), Vec::new()).with_external_audio(true, None);
    let audio_pos = silent_video
        .items()
        .iter()
        .position(|item| item.target == MenuTarget::AudioSubmenu)
        .expect("sous-menu Audio present sur video muette");
    assert_eq!(silent_video.activate(audio_pos), MenuStep::Reshape);
    assert_eq!(silent_video.level(), MenuLevel::Audio);
    assert_eq!(silent_video.items().len(), 1);
    assert_eq!(silent_video.items()[0].target, MenuTarget::Action(ActionId::OpenExternalAudio));
    assert!(silent_video.items()[0].shortcut.is_empty(), "aucun raccourci");
    assert_eq!(silent_video.activate(0), MenuStep::Perform(ActionId::OpenExternalAudio));

    // CB1 : video avec pistes internes + piste externe active (nom hostile assaini, Debug masque).
    let ext = ExternalAudioMenuEntry { label: "ZZ-TEST-\u{202E}vf.flac".into(), active: true };
    let dbg = format!("{ext:?}");
    assert!(!dbg.contains("ZZ-TEST"), "Debug masque le nom : {dbg}");
    let mut tracks = three_tracks();
    tracks[0].active = false;
    let mut with_ext = ContextMenu::open_with_audio(m.playlist(), m.table(), tracks)
        .with_external_audio(true, Some(ext))
        .with_audio_delay(150, 50);
    let audio_pos = with_ext.items().iter().position(|item| item.target == MenuTarget::AudioSubmenu).unwrap();
    assert_eq!(with_ext.activate(audio_pos), MenuStep::Reshape);
    // 3 internes + 1 externe + Ouvrir + Decalage = 6 lignes.
    assert_eq!(with_ext.items().len(), 6);
    assert_eq!(with_ext.items()[3].target, MenuTarget::ExternalAudioTrack);
    assert!(with_ext.items()[3].checked);
    assert!(!with_ext.items()[3].label.contains('\u{202E}'));
    assert_eq!(with_ext.items()[4].target, MenuTarget::Action(ActionId::OpenExternalAudio));
    assert_eq!(with_ext.items()[5].target, MenuTarget::AudioDelaySubmenu);
    // Choisir la piste externe declenche SelectExternalAudio, choisir une interne declenche SelectAudioTrack.
    assert_eq!(with_ext.activate(3), MenuStep::SelectExternalAudio);
    assert_eq!(with_ext.activate(0), MenuStep::SelectAudioTrack(1));
}
