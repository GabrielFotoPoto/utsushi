//! Lot D-b1 : début des vidéos d'un dossier (`intro.dat`), critères D9 à D13 côté stockage. Données fictives.
#![cfg(any(windows, target_os = "macos"))]

mod commun;

use commun::{DAY, FILE_A, FILE_B, NOW, TempDir, contains_ci};
use std::path::Path;
use utsushi_store::intro::{self, IntroCache};
use utsushi_store::{CacheKind, JOURNAL_FILE_NAME, Preferences, Store, StoreError};

const FILE: &str = "intro.dat";

fn a() -> &'static Path {
    Path::new(FILE_A)
}

/// Autre vidéo du même dossier que `FILE_A`.
fn neighbour() -> String {
    FILE_A.replace("film-secret", "episode-2")
}

fn private(store: &mut Store, on: bool) {
    let prefs = Preferences { private_mode: on, ..store.preferences().clone() };
    store.set_preferences(prefs).expect("préférences");
}

/// Un stockage avec 0:42 retenu pour le dossier de `FILE_A`.
fn with_intro(dir: &TempDir) -> Store {
    let mut store = Store::open(dir.path(), NOW);
    assert_eq!(store.set_intro(a(), 42, NOW), Ok(true));
    store
}

#[test]
fn d4_le_debut_vaut_pour_le_dossier_meme_apres_redemarrage_sans_aucun_nom_en_clair() {
    let dir = TempDir::new();
    drop(with_intro(&dir));
    let store = Store::open(dir.path(), NOW + DAY);
    assert_eq!(store.intro_start(Path::new(&neighbour())), Some(42));
    let bytes = dir.read(FILE);
    assert!(bytes.starts_with(b"utsushi-intro 1\n"));
    for word in ["ZZ-TEST", "Videos", "secret"] {
        assert!(!contains_ci(&bytes, word), "{word} en clair");
    }
    assert!(!dir.exists("preferences.toml"), "les préférences ne changent pas");
}

#[test]
fn d13_un_autre_dossier_ou_un_sous_dossier_demarre_a_zero() {
    let dir = TempDir::new();
    let store = with_intro(&dir);
    let below = a().parent().expect("dossier").join("saison").join("ZZ-TEST-e.mkv");
    let above = a().parent().and_then(Path::parent).expect("parent").join("ZZ-TEST-f.mkv");
    assert_eq!(store.intro_start(&below), None);
    assert_eq!(store.intro_start(&above), None);
    assert_eq!(store.intro_start(Path::new(FILE_B)), None);
}

#[test]
fn d8_hors_de_5_a_300_secondes_la_valeur_est_refusee() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    for secs in [0, 4, 301] {
        assert_eq!(store.set_intro(a(), secs, NOW), Err(StoreError::OutOfRange), "{secs}");
    }
    assert!(!dir.exists(FILE));
    for secs in [5, 300] {
        assert_eq!(store.set_intro(a(), secs, NOW), Ok(true));
        assert_eq!(store.intro_start(a()), Some(secs));
    }
}

#[test]
fn d9_ne_plus_passer_retire_l_entree_et_le_fichier_vide() {
    let dir = TempDir::new();
    let mut store = with_intro(&dir);
    assert_eq!(store.set_intro(Path::new(FILE_B), 60, NOW), Ok(true));
    assert_eq!(store.clear_intro(a()), Ok(true));
    assert_eq!(store.intro_start(a()), None);
    assert_eq!(Store::open(dir.path(), NOW).intro_start(Path::new(FILE_B)), Some(60));
    assert_eq!(store.clear_intro(Path::new(FILE_B)), Ok(true));
    assert!(!dir.exists(FILE));
}

#[test]
fn d10_en_mode_prive_la_valeur_disque_n_est_ni_appliquee_ni_modifiee() {
    let dir = TempDir::new();
    let mut store = with_intro(&dir);
    let before = dir.read(FILE);
    private(&mut store, true);
    assert_eq!(store.intro_start(a()), None, "rien d'annoncé, « Ne plus passer » inactif");

    assert_eq!(store.set_intro(a(), 65, NOW + 3 * DAY), Ok(false));
    assert_eq!(store.intro_start(Path::new(&neighbour())), Some(65));
    store.note_intro_used(a(), NOW + 3 * DAY).expect("usage");
    assert_eq!(store.clear_intro(a()), Ok(false));
    assert_eq!(store.intro_start(a()), None);
    assert_eq!(dir.read(FILE), before, "identique octet pour octet");

    private(&mut store, false);
    assert_eq!(store.intro_start(a()), Some(42), "la valeur disque est restée");
}

#[test]
fn d10_reprise_coupee_ou_preferences_refusees_session_seule_et_rien_sur_disque() {
    for text in ["version = 1\nresume = false\n", "version = 99\n"] {
        let dir = TempDir::new();
        dir.put("preferences.toml", text.as_bytes());
        let mut store = Store::open(dir.path(), NOW);
        assert_eq!(store.set_intro(a(), 42, NOW), Ok(false), "{text}");
        assert_eq!(store.intro_start(a()), Some(42), "{text}");
        assert!(!dir.exists(FILE) && !dir.exists("resume.key"), "{text}");
    }
}

#[test]
fn d10_dossier_exclu_ou_liste_illisible_session_seule() {
    let dir = TempDir::new();
    let videos = TempDir::new();
    videos.put("ZZ-TEST-serie.mkv", b"x");
    let file = videos.file("ZZ-TEST-serie.mkv");
    let mut store = Store::open(dir.path(), NOW);
    assert_eq!(store.set_intro(&file, 42, NOW), Ok(true));
    let before = dir.read(FILE);

    store.add_exclusion(&videos.path()).expect("exclusion");
    assert_eq!(store.intro_start(&file), None);
    assert_eq!(store.set_intro(&file, 65, NOW), Ok(false));
    assert_eq!(store.intro_start(&file), Some(65));
    assert_eq!(store.clear_intro(&file), Ok(false));
    assert_eq!(dir.read(FILE), before);

    dir.put("exclusions.dat", b"abime");
    let mut store = Store::open(dir.path(), NOW);
    assert_eq!(store.intro_start(&file), None);
    assert_eq!(store.set_intro(&file, 65, NOW), Ok(false));
    assert_eq!(dir.read(FILE), before);
}

type Erase = fn(&mut Store) -> Result<(), StoreError>;

#[test]
fn d11_tout_effacement_de_la_reprise_efface_les_debuts_disque_et_session() {
    let cases: [(&str, Erase); 4] = [
        ("effacer la reprise", Store::clear_resume),
        ("effacer l'historique", Store::erase_playback_data),
        ("réinitialiser", |s| s.reset_preferences(NOW)),
        ("reprise coupée", |s| {
            let prefs = Preferences { resume: false, ..s.preferences().clone() };
            s.set_preferences(prefs).map(drop)
        }),
    ];
    for (label, erase) in cases {
        let dir = TempDir::new();
        let mut store = with_intro(&dir);
        private(&mut store, true);
        assert_eq!(store.set_intro(Path::new(FILE_B), 65, NOW), Ok(false));
        erase(&mut store).expect(label);
        assert!(!dir.exists(FILE), "{label}");
        assert_eq!(store.intro_start(Path::new(FILE_B)), None, "{label} : session");
        assert_eq!(Store::open(dir.path(), NOW).intro_start(a()), None, "{label}");
    }
}

#[test]
fn d11_reprise_coupee_a_la_main_le_fichier_est_efface_au_demarrage() {
    let dir = TempDir::new();
    drop(with_intro(&dir));
    dir.put("preferences.toml", b"version = 1\nresume = false\n");
    let store = Store::open(dir.path(), NOW);
    assert!(!dir.exists(FILE));
    assert_eq!(store.intro_start(a()), None);
}

#[test]
fn d11_erase_everything_supprime_le_fichier_et_son_temporaire() {
    let dir = TempDir::new();
    let store = with_intro(&dir);
    dir.put("intro.dat.tmp", b"reste");
    store.erase_everything().expect("effacement");
    assert!(dir.names().is_empty(), "{:?}", dir.names());
}

#[test]
fn d12_un_fichier_abime_ou_forge_est_jete_et_journalise_sans_chemin() {
    let id = "ab".repeat(32);
    let cases = [
        "n'importe quoi".to_owned(),
        format!("utsushi-intro 1\n{id} 301 {NOW}\n"),
        format!("utsushi-intro 1\n{id} 4 {NOW}\n"),
        format!("utsushi-intro 1\n{id} 42 {NOW}\n{id} 43 {NOW}\n"),
        format!("utsushi-intro 1\n{id} 42 {NOW} de-trop\n"),
        format!("utsushi-intro 1\n{}", "x".repeat(intro::MAX_FILE_BYTES)),
    ];
    for text in cases {
        let dir = TempDir::new();
        dir.put("resume.key", &[7; 32]);
        dir.put(FILE, text.as_bytes());
        let store = Store::open(dir.path(), NOW);
        let label = &text[..text.len().min(80)];
        assert_eq!(store.discarded(), [CacheKind::Intro], "{label}");
        assert!(!dir.exists(FILE), "{label}");
        assert_eq!(dir.read(JOURNAL_FILE_NAME), format!("{NOW} intro-discarded\n").into_bytes());
        assert_eq!(store.intro_start(a()), None);
    }
}

#[test]
fn d12_sans_la_cle_le_fichier_est_jete() {
    let dir = TempDir::new();
    drop(with_intro(&dir));
    std::fs::remove_file(dir.file("resume.key")).expect("retrait");
    let store = Store::open(dir.path(), NOW);
    assert_eq!(store.discarded(), [CacheKind::Intro]);
    assert!(!dir.exists(FILE));
}

#[test]
fn purge_apres_365_jours_sans_usage_et_une_ecriture_par_jour_au_plus() {
    let dir = TempDir::new();
    let mut store = with_intro(&dir);
    let before = dir.read(FILE);
    store.note_intro_used(a(), NOW + DAY - 1).expect("usage");
    assert_eq!(dir.read(FILE), before, "moins d'un jour : rien n'est réécrit");
    store.note_intro_used(a(), NOW + 300 * DAY).expect("usage");
    assert_ne!(dir.read(FILE), before);
    drop(store);
    assert_eq!(Store::open(dir.path(), NOW + 665 * DAY).intro_start(a()), Some(42), "365 jours pile");
    assert_eq!(Store::open(dir.path(), NOW + 665 * DAY + 1).intro_start(a()), None);
    assert!(!dir.exists(FILE));
}

#[test]
fn au_dela_de_mille_dossiers_le_moins_recemment_utilise_part() {
    let mut text = String::from("utsushi-intro 1\n");
    for i in 0..intro::MAX_ENTRIES {
        text.push_str(&format!("{i:064x} 42 {}\n", NOW - 2000 + i as u64));
    }
    let dir = TempDir::new();
    dir.put("resume.key", &[7; 32]);
    dir.put(FILE, text.as_bytes());
    let mut store = Store::open(dir.path(), NOW);
    assert_eq!(store.set_intro(a(), 42, NOW), Ok(true));
    let written = dir.read(FILE);
    let cache = IntroCache::parse(&written).expect("relu");
    assert_eq!(cache.len(), intro::MAX_ENTRIES);
    assert!(!contains_ci(&written, &"0".repeat(64)), "la plus ancienne est partie");
}

#[test]
fn d12_un_intro_dat_abime_laisse_la_reprise_identique() {
    let dir = TempDir::new();
    let mut store = with_intro(&dir);
    assert_eq!(store.save_position(a(), 754, NOW), Ok(true));
    drop(store);
    let resume = dir.read("resume.dat");
    dir.put(FILE, b"abime");
    let store = Store::open(dir.path(), NOW);
    assert_eq!(store.discarded(), [CacheKind::Intro]);
    assert_eq!(dir.read("resume.dat"), resume);
    assert_eq!(store.resume_position(a()), Some(754));
}

#[test]
fn purge_d_une_date_a_plus_d_un_jour_dans_le_futur() {
    for (ahead, kept) in [(DAY, Some(42)), (DAY + 1, None)] {
        let dir = TempDir::new();
        let mut store = Store::open(dir.path(), NOW + ahead);
        assert_eq!(store.set_intro(a(), 42, NOW + ahead), Ok(true));
        drop(store);
        assert_eq!(Store::open(dir.path(), NOW).intro_start(a()), kept, "{ahead}");
        assert_eq!(dir.exists(FILE), kept.is_some(), "{ahead}");
    }
}

#[test]
fn reinitialiser_va_au_bout_meme_si_intro_dat_ne_peut_pas_etre_supprime() {
    let dir = TempDir::new();
    let mut store = with_intro(&dir);
    store.set_preferences(Preferences { volume: 40, ..store.preferences().clone() }).expect("préférences");
    // Un dossier à la place du fichier : aucune suppression de fichier ne le retire.
    std::fs::remove_file(dir.file(FILE)).expect("retrait");
    std::fs::create_dir(dir.file(FILE)).expect("dossier");

    assert!(store.reset_preferences(NOW).is_err());
    assert_eq!(*store.preferences(), Preferences::default());
    assert!(store.first_use_pending());
    assert_eq!(store.intro_start(a()), None);
    assert!(!dir.exists("preferences.toml"));
    assert_eq!(*Store::open(dir.path(), NOW).preferences(), Preferences::default());
}
