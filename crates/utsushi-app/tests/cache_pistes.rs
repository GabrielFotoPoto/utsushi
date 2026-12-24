//! Lot S-a : les pistes gardées en mémoire du fichier ouvert (S17, S21). Données fictives.
#![cfg(windows)]

use utsushi_app::piste_soustitres::{MAX_CACHE_BYTES, TrackCache};

/// S17 : GIVEN une piste gardée WHEN on la rechoisit THEN elle est rendue sans rien relire.
#[test]
fn given_a_kept_track_when_chosen_again_then_it_comes_from_memory() {
    let mut cache = TrackCache::default();
    cache.insert(cache.generation(), 3, "ZZ-TEST", 7);
    assert_eq!(cache.get(3), Some(&"ZZ-TEST"));
    assert_eq!(cache.get(4), None);
}

/// S21 : GIVEN des pistes en mémoire et une lecture en cours WHEN on change de fichier THEN aucune réplique ne survit,
/// même arrivée en retard de l'ancien fichier.
#[test]
fn given_a_file_change_when_late_tracks_arrive_then_nothing_survives() {
    let mut cache = TrackCache::default();
    let old = cache.generation();
    cache.insert(old, 2, "ZZ-TEST ancien", 14);
    cache.clear();
    cache.insert(old, 3, "ZZ-TEST en retard", 17);
    assert_eq!(cache.get(2), None);
    assert_eq!(cache.get(3), None);
}

/// GIVEN des pistes demandées une à une WHEN leur total dépasse le plafond THEN celle de trop n'est pas gardée (elle sera
/// relue), et un changement de fichier rend toute la place.
#[test]
fn given_more_tracks_than_the_budget_when_inserted_then_the_extra_one_is_not_kept() {
    let mut cache = TrackCache::default();
    cache.insert(cache.generation(), 1, "ZZ-TEST", MAX_CACHE_BYTES - 1);
    cache.insert(cache.generation(), 1, "ZZ-TEST", 1);
    cache.insert(cache.generation(), 2, "ZZ-TEST", 2);
    cache.insert(cache.generation(), 3, "ZZ-TEST", 1);
    assert_eq!((cache.get(2), cache.get(3)), (None, Some(&"ZZ-TEST")), "le doublon n'est pas compté deux fois");
    cache.clear();
    cache.insert(cache.generation(), 2, "ZZ-TEST", MAX_CACHE_BYTES);
    assert!(cache.get(2).is_some());
}
