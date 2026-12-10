//! Traductions intégrées de Slint : lit les propriétés traduites sans afficher de fenêtre.
include!(concat!(env!("OUT_DIR"), "/tr_compare.rs"));

fn main() {
    let ui = TrCompare::new().unwrap();
    println!(
        "langue source (aucune sélection) : {} | {}",
        ui.get_simple(),
        ui.get_plural()
    );
    for lang in ["fr", "ar"] {
        println!(
            "select_bundled_translation({lang}) -> {:?}",
            slint::select_bundled_translation(lang)
        );
        let ui = TrCompare::new().unwrap();
        for n in [0, 1, 2, 3, 11, 100] {
            ui.set_n(n);
            println!("  n={n:<3} {} | {}", ui.get_plural(), ui.get_with_arg());
        }
        println!("  simple : {}", ui.get_simple());
    }
}
