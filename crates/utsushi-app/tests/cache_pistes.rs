//! Lot S-a : les pistes gardées en mémoire du fichier ouvert (S17, S21). Données fictives.
#![cfg(windows)]

use utsushi_app::piste_soustitres::TrackCache;

/// S17 : GIVEN une piste gardée WHEN on la rechoisit THEN elle est rendue sans rien relire.
#[test]
fn given_a_kept_track_when_chosen_again_then_it_comes_from_memory() {
    let mut cache = TrackCache::default();
    cache.insert(cache.generation(), 3, "ZZ-TEST");
    assert_eq!(cache.get(3), Some(&"ZZ-TEST"));
    assert_eq!(cache.get(4), None);
}

/// S21 : GIVEN des pistes en mémoire et une lecture en cours WHEN on change de fichier THEN aucune réplique ne survit,
/// même arrivée en retard de l'ancien fichier.
#[test]
fn given_a_file_change_when_late_tracks_arrive_then_nothing_survives() {
    let mut cache = TrackCache::default();
    let old = cache.generation();
    cache.insert(old, 2, "ZZ-TEST ancien");
    cache.clear();
    cache.insert(old, 3, "ZZ-TEST en retard");
    assert_eq!(cache.get(2), None);
    assert_eq!(cache.get(3), None);
}
