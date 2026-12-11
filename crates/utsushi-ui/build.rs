fn main() {
    // Style « fluent » comme les spikes S3, S4 et C37 ; le moteur de rendu est choisi à l'exécution (logiciel).
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/lecteur.slint", config).expect("compilation de l'interface Slint");
}
