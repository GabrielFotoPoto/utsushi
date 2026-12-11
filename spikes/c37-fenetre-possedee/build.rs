fn main() {
    let style = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/c37.slint", style).expect("compilation de l'interface Slint");
}
