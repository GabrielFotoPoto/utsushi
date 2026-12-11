fn main() {
    // Style « fluent » comme les spikes S3, S4 et C37 ; le moteur de rendu est choisi à l'exécution (logiciel).
    // Traductions embarquées (C23, D7) : `translations/<langue>/LC_MESSAGES/utsushi-ui.po` ; la langue source est le
    // français, `fr` et `en` sont des fichiers de plus. Rien n'est lu sur le disque à l'exécution.
    let config =
        slint_build::CompilerConfiguration::new().with_style("fluent".into()).with_bundled_translations("translations");
    slint_build::compile_with_config("ui/lecteur.slint", config).expect("compilation de l'interface Slint");
}
