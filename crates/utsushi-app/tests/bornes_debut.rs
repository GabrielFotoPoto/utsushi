//! Bornes du début des vidéos d'un dossier : le magasin (`utsushi-store`) et l'interface (`utsushi-ui`)
//! doivent garder exactement les mêmes valeurs.

#[test]
fn given_the_intro_bounds_of_the_store_and_the_ui_when_compared_then_they_are_equal() {
    assert_eq!(
        (utsushi_store::intro::MIN_SECS, utsushi_store::intro::MAX_SECS),
        (utsushi_ui::temps::INTRO_MIN_SECS, utsushi_ui::temps::INTRO_MAX_SECS)
    );
}
