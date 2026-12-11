//! C39 : la table d'actions est l'unique endroit qui connaît une touche. Ces tests lisent les sources (interface
//! Rust, programme principal, fichiers Slint) et échouent si un code de touche apparaît ailleurs que dans
//! `actions.rs` ; la seule exception est l'activation du contrôle qui a le focus (Espace ou Entrée sur un bouton),
//! dans `ui/controles.slint`.

use std::fs;
use std::path::{Path, PathBuf};

fn files(dir: &Path, extension: &str, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("dossier").flatten() {
        let path = entry.path();
        if path.is_dir() {
            files(&path, extension, found);
        } else if path.extension().is_some_and(|e| e == extension) {
            found.push(path);
        }
    }
}

fn sources(extension: &str) -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut found = Vec::new();
    for dir in ["src", "ui", "../utsushi-app/src"] {
        let dir = root.join(dir);
        if dir.exists() {
            files(&dir, extension, &mut found);
        }
    }
    found
}

fn name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Motifs qui désignent une touche dans le code Rust.
const RUST_KEY_PATTERNS: [&str; 7] = ["KeyCode", "platform::Key", "Key::", "VK_", "{F70", "WM_KEYDOWN", "VIRTUAL_KEY"];

#[test]
fn given_the_rust_sources_when_scanned_then_key_codes_appear_only_in_the_action_table() {
    let all = sources("rs");
    assert!(all.len() > 10, "sources non trouvées : {all:?}");
    let mut offenders = Vec::new();
    for path in &all {
        // La table, et ce fichier de test (qui nomme les motifs), sont les seuls à les connaître.
        if matches!(name(path).as_str(), "actions.rs" | "table_unique.rs") {
            continue;
        }
        let text = fs::read_to_string(path).expect("lecture");
        // Le code d'un test unitaire qui construit une entrée pour la table peut nommer `KeyCode` : seuls les
        // fichiers de modèle et de la fenêtre l'utilisent, dans leurs tests, pour fabriquer des entrées.
        let code = text.split("#[cfg(test)]").next().unwrap_or_default();
        // Une réexportation de type (`pub use actions::{KeyCode, ...}`) ne teste aucune touche.
        let code: String = code.lines().filter(|line| !line.trim_start().starts_with("pub use ")).collect();
        for pattern in RUST_KEY_PATTERNS {
            if code.contains(pattern) {
                offenders.push(format!("{} contient {pattern}", path.display()));
            }
        }
    }
    assert!(offenders.is_empty(), "codes de touche hors de la table : {offenders:#?}");
}

#[test]
fn given_the_slint_files_when_scanned_then_only_the_activation_of_a_focused_control_reads_keys() {
    let all = sources("slint");
    assert!(all.len() >= 3, "fichiers Slint non trouvés : {all:?}");
    for path in all {
        let text = fs::read_to_string(&path).expect("lecture");
        let keys: Vec<&str> = text
            .match_indices("Key.")
            .map(|(i, _)| {
                &text[i..text[i..].find(|c: char| !c.is_alphanumeric() && c != '.').map_or(text.len(), |n| i + n)]
            })
            .collect();
        // Activation du contrôle qui a le focus : Espace et Entrée, rien d'autre. `controles.slint` : un bouton ;
        // `preferences.slint` : un choix, une case à cocher et une ligne de la liste des récents (trois contrôles).
        let controls = match name(&path).as_str() {
            "controles.slint" => Some(1),
            "preferences.slint" => Some(3),
            _ => None,
        };
        if let Some(controls) = controls {
            assert!(keys.iter().all(|k| matches!(*k, "Key.Space" | "Key.Return")), "{keys:?}");
            assert_eq!(keys.len(), 2 * controls, "{keys:?}");
        } else {
            assert!(keys.is_empty(), "{} lit des touches : {keys:?}", path.display());
        }
    }
}

#[test]
fn given_the_slint_windows_when_read_then_every_key_goes_to_the_table_through_one_callback() {
    let main = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("ui/lecteur.slint")).expect("lecture");
    // Les deux fenêtres (lecteur et barre) transmettent tout événement de touche à `key-event`.
    assert_eq!(main.matches("key-pressed(event)").count(), 2);
    assert_eq!(main.matches("root.key-event(event.text").count(), 2);
}

#[test]
fn given_the_bar_window_when_read_then_its_root_focus_counts_as_a_focused_control() {
    // C37 : le focus sur la fenêtre de la barre (Tab, clic) ne doit pas la laisser se masquer.
    let main = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("ui/lecteur.slint")).expect("lecture");
    let line = main.lines().find(|l| l.contains("out property <bool> controls-focused")).expect("propriété");
    for part in ["root-focus.has-focus", "play.has-focus", "seek.has-focus", "leave.has-focus"] {
        assert!(line.contains(part), "{part} absent : {line}");
    }
}
