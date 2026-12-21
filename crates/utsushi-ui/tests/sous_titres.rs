//! Lot T.2b, côté interface : la cue courante d'une piste de sous-titres, le menu (« Ouvrir un fichier de sous-titres... » et
//! la piste externe) et l'action, sans fenêtre. Critères CT2, CT4 et CT5. Données fictives `ZZ-TEST`.

use utsushi_ui::menu::{ContextMenu, MenuPress, MenuStep, MenuTarget, SubtitleMenuEntry};
use utsushi_ui::subtitles::{SubtitleTrack, TimedText};
use utsushi_ui::{ActionId, ActionTable, Effect, ErrorKind, Model};

fn cue(start_ms: i64, end_ms: i64, lignes: &[&str]) -> TimedText {
    TimedText {
        start_ms,
        end_ms,
        text: lignes.join(
            "
",
        ),
    }
}

fn piste() -> SubtitleTrack {
    SubtitleTrack::new(
        "ZZ-TEST-film.fr.srt",
        vec![
            cue(1_000, 2_500, &["premiere"]),
            cue(3_000, 4_000, &["seconde", "ligne"]),
            cue(3_500, 5_000, &["chevauche"]),
        ],
    )
}

fn model() -> Model {
    Model::new(ActionTable::standard().expect("table"))
}

/// CT2 : début inclus, fin exclue, rien en dehors.
#[test]
fn given_une_cue_when_on_lit_a_son_debut_a_sa_fin_et_apres_then_inclus_exclue_et_rien_dehors() {
    let piste = piste();
    assert_eq!(piste.text_at(999), None);
    assert_eq!(piste.text_at(1_000).as_deref(), Some("premiere"));
    assert_eq!(piste.text_at(2_499).as_deref(), Some("premiere"));
    assert_eq!(piste.text_at(2_500), None, "la fin est exclue");
    assert_eq!(piste.text_at(2_900), None);
    assert_eq!(piste.text_at(-5), None);
    assert_eq!(piste.text_at(1_000_000), None);
}

/// CT5 : la cue affichée ne dépend que de la position : un saut en avant ou en arrière donne tout de suite la bonne.
#[test]
fn given_des_sauts_dans_le_temps_when_on_lit_then_la_cue_correspond_toujours_a_la_position() {
    let piste = piste();
    assert_eq!(piste.text_at(3_200).as_deref(), Some("seconde\nligne"));
    assert_eq!(piste.text_at(1_500).as_deref(), Some("premiere"), "retour en arrière");
    assert_eq!(piste.text_at(4_200).as_deref(), Some("chevauche"), "saut en avant, la première a fini");
    assert_eq!(piste.text_at(3_200).as_deref(), Some("seconde\nligne"), "même position, même texte");
}

#[test]
fn given_des_cues_qui_se_chevauchent_when_on_lit_then_elles_sont_toutes_montrees_dans_l_ordre_de_debut() {
    assert_eq!(piste().text_at(3_700).as_deref(), Some("seconde\nligne\nchevauche"));
}

#[test]
fn given_plus_de_seize_cues_simultanees_when_on_lit_then_le_texte_reste_borne() {
    let cues: Vec<TimedText> = (0..200).map(|i| cue(0, 10_000 + i, &["ligne de dialogue assez longue"])).collect();
    let piste = SubtitleTrack::new("ZZ-TEST", cues);
    let texte = piste.text_at(5_000).expect("du texte");
    assert!(texte.lines().count() <= 16 * 10, "{}", texte.lines().count());
}

#[test]
fn given_des_cues_desordonnees_when_la_piste_est_construite_then_elle_est_triee() {
    let piste = SubtitleTrack::new(
        "ZZ-TEST",
        vec![cue(5_000, 6_000, &["c"]), cue(1_000, 2_000, &["a"]), cue(3_000, 4_000, &["b"])],
    );
    assert_eq!(piste.text_at(1_500).as_deref(), Some("a"));
    assert_eq!(piste.text_at(3_500).as_deref(), Some("b"));
    assert_eq!(piste.text_at(5_500).as_deref(), Some("c"));
}

#[test]
fn given_un_fichier_when_la_piste_est_nommee_then_le_nom_est_assaini_et_tronque_sans_chemin() {
    let piste = SubtitleTrack::new(&format!("C:\\Users\\ZZ-TEST\\{}\u{202E}.srt", "a".repeat(100)), Vec::new());
    assert!(!piste.label().contains('\\') && !piste.label().contains('\u{202E}'), "{}", piste.label());
    assert!(piste.label().chars().count() <= 40);
    assert!(piste.label().ends_with("..."), "{}", piste.label());
}

#[test]
fn given_une_piste_when_formatee_en_debug_then_ni_texte_ni_nom_n_apparaissent() {
    let texte = format!("{:?}", piste());
    assert!(!texte.contains("premiere") && !texte.contains("ZZ-TEST"), "{texte}");
}

// ---- Action et menu -------------------------------------------------------------------------------------

/// Sans vidéo, l'action ne fait rien ; avec une vidéo, elle ouvre le sélecteur.
#[test]
fn given_l_action_open_subtitles_when_executee_then_le_selecteur_ne_s_ouvre_que_sur_une_video() {
    let mut m = model();
    assert_eq!(m.perform(ActionId::OpenSubtitles), []);
    m.started(60_000_000);
    assert_eq!(m.perform(ActionId::OpenSubtitles), [Effect::OpenSubtitleDialog]);
}

#[test]
fn given_open_subtitles_when_son_nom_est_lu_then_il_est_stable_et_sans_touche_par_defaut() {
    assert_eq!(ActionId::OpenSubtitles.name(), "open-subtitles");
    assert_eq!(ActionId::from_name("open-subtitles"), Some(ActionId::OpenSubtitles));
    let table = ActionTable::standard().unwrap();
    assert!(table.inputs_of(ActionId::OpenSubtitles).is_empty(), "aucun nouveau raccourci dans ce lot");
}

fn menu(has_video: bool, track: Option<SubtitleMenuEntry>) -> ContextMenu {
    let m = model();
    ContextMenu::open(m.playlist(), m.table()).with_subtitles(has_video, track)
}

fn position_of(menu: &ContextMenu, target: MenuTarget) -> usize {
    menu.items().iter().position(|i| i.target == target).expect("ligne présente")
}

#[test]
fn given_une_video_when_le_menu_s_ouvre_then_l_entree_ouvrir_des_sous_titres_suit_ouvrir_un_dossier() {
    let m = menu(true, None);
    let open = position_of(&m, MenuTarget::Action(ActionId::Open));
    assert_eq!(position_of(&m, MenuTarget::Action(ActionId::OpenFolder)), open + 1);
    assert_eq!(position_of(&m, MenuTarget::Action(ActionId::OpenSubtitles)), open + 2);
    assert!(!m.items()[open + 2].unavailable);
}

/// Sans vidéo, l'entrée est barrée mais atteignable au clavier, Entrée ne fait rien.
#[test]
fn given_aucune_video_when_le_menu_s_ouvre_then_l_entree_est_barree_atteignable_et_inerte() {
    let mut m = menu(false, None);
    let row = position_of(&m, MenuTarget::Action(ActionId::OpenSubtitles));
    assert!(m.items()[row].unavailable);
    m.select(row);
    assert_eq!(m.on_key(MenuPress::Activate), MenuStep::Stay);
}

#[test]
fn given_l_entree_sous_titres_when_activee_then_l_action_est_executee() {
    let mut m = menu(true, None);
    let row = position_of(&m, MenuTarget::Action(ActionId::OpenSubtitles));
    m.select(row);
    assert_eq!(m.on_key(MenuPress::Activate), MenuStep::Perform(ActionId::OpenSubtitles));
}

/// CT2 : la piste figure dans le menu comme « externe » (cochée quand elle s'affiche) ; CT4 : la choisir la désactive.
#[test]
fn given_une_piste_externe_when_le_menu_s_ouvre_then_elle_est_cochee_et_la_choisir_demande_de_la_basculer() {
    let entree = SubtitleMenuEntry { label: "ZZ-TEST-film.fr.srt".into(), enabled: true };
    let mut m = menu(true, Some(entree));
    let row = position_of(&m, MenuTarget::SubtitleTrack);
    assert!(m.items()[row].checked);
    assert_eq!(m.items()[row].label, "ZZ-TEST-film.fr.srt");
    assert_eq!(m.items()[row].kind(), "subtitles-track");
    m.select(row);
    assert_eq!(m.on_key(MenuPress::Activate), MenuStep::ToggleSubtitles);
}

#[test]
fn given_une_piste_desactivee_when_le_menu_s_ouvre_then_elle_est_decochee() {
    let entree = SubtitleMenuEntry { label: "ZZ-TEST.srt".into(), enabled: false };
    let m = menu(true, Some(entree));
    assert!(!m.items()[position_of(&m, MenuTarget::SubtitleTrack)].checked);
}

#[test]
fn given_aucune_piste_externe_when_le_menu_s_ouvre_then_pas_de_ligne_de_piste() {
    let m = menu(true, None);
    assert!(m.items().iter().all(|i| i.target != MenuTarget::SubtitleTrack));
}

/// CT11, A3 : les avis de sous-titres existent, traduits, sans chemin ni texte du fichier.
#[test]
fn given_les_avis_de_sous_titres_when_listes_then_ils_ont_un_texte_sans_chemin() {
    for kind in [
        ErrorKind::SubtitlesUnreadable,
        ErrorKind::SubtitlesNetwork,
        ErrorKind::SubtitlesTooLarge,
        ErrorKind::SubtitlesInvalid,
        ErrorKind::SubtitlesFailed,
        ErrorKind::SubtitlesUnsupported,
    ] {
        let (title, detail) = kind.texts();
        assert!(!title.is_empty() && !detail.is_empty());
        for texte in [title, detail] {
            assert!(!texte.contains('\\') && !texte.contains(".srt"), "{kind:?} : {texte}");
        }
        assert!(kind.id().starts_with("subtitles-"), "{}", kind.id());
    }
}
