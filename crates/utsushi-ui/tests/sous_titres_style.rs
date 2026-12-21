//! Le panneau de style des sous-titres (lot ST.12), lu sur ses sources : critère 12.3 (piste image : taille, couleurs et
//! fond inactifs avec la phrase imposée, position et marge actives) et clavier seul (aucune touche lue hors Espace et
//! Entrée, les flèches restent à la table d'actions). Sans fenêtre.

use std::fs;
use std::path::PathBuf;

fn ui(name: &str) -> String {
    fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("ui").join(name)).expect("lecture")
}

/// Les blocs `Choice { ... }` ou `Stepper { ... }` du fichier, du mot ouvrant à l'accolade qui le ferme.
fn blocks<'a>(source: &'a str, opening: &str) -> Vec<&'a str> {
    let mut found = Vec::new();
    let mut rest = source;
    while let Some(start) = rest.find(opening) {
        let tail = &rest[start..];
        let mut depth = 0usize;
        let mut end = tail.len();
        for (at, c) in tail.char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = at + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        found.push(&tail[..end]);
        rest = &tail[end..];
    }
    found
}

const INACTIVE: &str = "enabled: !root.subtitle-image-track";

/// 12.3 GIVEN une piste image WHEN le panneau est ouvert THEN taille, couleurs et fond sont inactifs ; position, marge et
/// langue restent actives.
#[test]
fn given_an_image_track_when_the_panel_is_built_then_size_colors_and_background_are_inactive_but_position_is_not() {
    let source = ui("preferences.slint");
    let mut inactive = 0;
    for block in blocks(&source, "Choice {") {
        let setting = ["sub-color", "sub-fill", "sub-back", "sub-position", "sub-language"]
            .into_iter()
            .find(|name| block.contains(&format!("root.set(\"{name}\"")));
        match setting {
            Some("sub-color" | "sub-fill" | "sub-back") => {
                assert!(block.contains(INACTIVE), "{setting:?} doit être inactif sur une piste image : {block}");
                inactive += 1;
            }
            Some(name) => assert!(!block.contains(INACTIVE), "{name} reste actif sur une piste image"),
            None => {}
        }
    }
    assert_eq!(inactive, 4 + 3 + 4, "quatre couleurs de texte, trois fonds, quatre couleurs de fond");
    let steppers = blocks(&source, "Stepper {");
    let size = steppers.iter().find(|b| b.contains("\"sub-size\"")).expect("taille");
    let margin = steppers.iter().find(|b| b.contains("\"sub-margin\"")).expect("marge");
    assert!(size.contains(INACTIVE), "la taille ne s'applique pas à une image");
    assert!(!margin.contains(INACTIVE), "la marge s'applique aussi à une image");
    assert!(
        source.contains("if root.subtitle-image-track : Rectangle"),
        "la phrase n'apparaît que pour une piste image"
    );
    assert!(source.contains("Texts.sub-image-note"));
}

/// La phrase imposée par la fiche, mot pour mot.
#[test]
fn given_the_image_note_when_read_then_it_is_the_sentence_of_the_card() {
    assert!(ui("texts.slint").contains("\"Ne s'applique pas aux sous-titres en image.\""));
}

/// Tout au clavier : le panneau n'ajoute aucune lecture de touche (seuls Espace et Entrée activent un contrôle) ; le réglage
/// de la taille et de la marge passe par deux boutons (Tab puis Espace ou Entrée).
#[test]
fn given_the_panel_when_scanned_then_every_style_control_is_reachable_by_tab_and_activated_by_space_or_enter() {
    let source = ui("preferences.slint");
    let steppers = blocks(&source, "component Stepper");
    assert_eq!(steppers.len(), 1);
    assert!(!steppers[0].contains("Key.LeftArrow") && !steppers[0].contains("Key.RightArrow"));
    // Au Tab, le défilement du panneau suit chaque bouton (Taille et Marge ne restent pas hors de la vue).
    assert_eq!(steppers[0].matches("changed has-focus").count(), 2);
    assert_eq!(steppers[0].matches("root.focused(self.absolute-position.y, self.height)").count(), 2);
    // L'encadré « piste image » prend la hauteur de son texte : aucune hauteur fixe qui le couperait.
    let note = source
        .split("if root.subtitle-image-track : Rectangle")
        .nth(1)
        .expect("encadré")
        .split("Stepper {")
        .next()
        .unwrap();
    assert!(!note.contains("height: 40px") && note.contains("VerticalLayout"), "{note}");
    assert_eq!(steppers[0].matches("Button {").count(), 2, "un bouton pour diminuer, un pour augmenter");
    // Chaque valeur modifiable passe par `set` avec un nom connu de `Change::from_panel`.
    for name in [
        "sub-size",
        "sub-color",
        "sub-fill",
        "sub-back",
        "sub-position",
        "sub-margin",
        "sub-respect",
        "sub-language",
        "sub-reset",
    ] {
        assert!(source.contains(&format!("root.set(\"{name}\"")), "{name}");
    }
}
