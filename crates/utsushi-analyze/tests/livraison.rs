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
