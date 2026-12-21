//! Le mode de développement par chemin ne doit pas exister dans le binaire livré : `cargo build
//! --workspace --release` (CI) ne construit pas le binaire sans la fonctionnalité `dev-cli`.

const CARGO_TOML: &str = include_str!("../Cargo.toml");

#[test]
fn given_le_manifeste_when_on_lit_la_cible_binaire_then_elle_exige_la_fonctionnalite_dev_cli() {
    let bin = CARGO_TOML.split("[[bin]]").nth(1).expect("une cible [[bin]] explicite");
    let bin = bin.split("\n[").next().unwrap();
    assert!(bin.contains("required-features = [\"dev-cli\"]"), "{bin}");
}

#[test]
fn given_le_manifeste_when_on_lit_les_fonctionnalites_par_defaut_then_dev_cli_et_corpus_n_y_sont_pas() {
    assert!(!CARGO_TOML.contains("default ="), "aucune fonctionnalité par défaut : rien ne s'active seul");
}

#[test]
fn given_le_manifeste_when_on_lit_le_binaire_du_fils_then_il_est_livre_sans_fonctionnalite_et_n_utilise_pas_le_mode_par_chemin()
 {
    let bin = CARGO_TOML.split("[[bin]]").nth(2).expect("une seconde cible [[bin]] : le fils d'analyse");
    let bin = bin.split("\n[").next().unwrap();
    assert!(bin.contains("name = \"utsushi-analyze-child\""), "{bin}");
    assert!(!bin.contains("required-features"), "le fils livré se construit sans fonctionnalité : {bin}");
    let source = include_str!("../src/child_main.rs");
    assert!(!source.contains("File::open") && !source.contains("OpenOptions"), "pas d'ouverture par chemin");
}

#[test]
fn given_le_manifeste_when_on_lit_le_fils_de_test_mov_then_il_exige_test_child_et_aucune_dependance_normale_ne_l_active()
 {
    let bin = CARGO_TOML.split("[[bin]]").nth(3).expect("une troisième cible [[bin]] : le fils de test MOV");
    let bin = bin.split("\n[").next().unwrap();
    assert!(bin.contains("name = \"mov-demux-test-child\""), "{bin}");
    assert!(
        bin.contains("required-features = [\"test-child\"]"),
        "le fils de test doit exiger test-child (et non corpus) : {bin}"
    );

    let crates_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("dossier crates/");
    for entry in std::fs::read_dir(crates_dir).expect("lecture de crates/") {
        let manifest = entry.expect("entrée crates/").path().join("Cargo.toml");
        if !manifest.is_file() {
            continue;
        }
        let content = std::fs::read_to_string(&manifest).expect("lecture Cargo.toml");
        let mut in_normal_deps = false;
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('[') {
                in_normal_deps = trimmed.ends_with("dependencies]") && !trimmed.contains("dev-dependencies");
                continue;
            }
            if in_normal_deps && trimmed.starts_with("utsushi-analyze") {
                assert!(
                    !trimmed.contains("test-child") && !trimmed.contains("dev-cli"),
                    "{} active une fonctionnalité dev/test dans ses dépendances normales : {trimmed}",
                    manifest.display()
                );
            }
        }
    }
}

#[test]
fn given_le_manifeste_when_on_lit_le_faucheur_de_test_macos_then_il_exige_test_child() {
    let bin = CARGO_TOML.split("[[bin]]").nth(4).expect("une quatrième cible [[bin]] : le faucheur de test macOS");
    let bin = bin.split("\n[").next().unwrap();
    assert!(bin.contains("name = \"reaper-test-macos\""), "{bin}");
    assert!(bin.contains("required-features = [\"test-child\"]"), "{bin}");
}
