fn main() {
    let style = || slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/player.slint", style())
        .expect("compilation de l'interface Slint");
    // Exemple de comparaison des traductions intégrées de Slint (sans effet sur le lecteur factice).
    slint_build::compile_with_config(
        "ui/tr_compare.slint",
        style().with_bundled_translations("translations"),
    )
    .expect("compilation de la comparaison @tr");
}
