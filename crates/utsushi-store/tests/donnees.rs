//! C25 à C29 : reprise de lecture, fichiers récents, désactivation, effacement, purge, journal. Données fictives.
#![cfg(any(windows, target_os = "macos"))]

mod commun;

use commun::{DAY, FILE_A, FILE_B, NOW, TempDir, contains_ci};
use std::path::Path;
use utsushi_store::crypto::hmac_sha256;
use utsushi_store::resume::{self, ResumeCache};
use utsushi_store::{
    CacheKind, JOURNAL_FILE_NAME, JOURNAL_MAX_BYTES, JOURNAL_ROTATED_NAME, Preferences, Store, StoreError, identify,
};

fn a() -> &'static Path {
    Path::new(FILE_A)
}

fn b() -> &'static Path {
    Path::new(FILE_B)
}

fn prefs_file(extra: &str) -> Vec<u8> {
    format!("version = 1\n{extra}").into_bytes()
}

/// Le même fichier écrit autrement : casse, et barres obliques sous Windows.
fn other_form(path: &str) -> String {
    let swapped: String =
        path.chars().map(|c| if c.is_lowercase() { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() }).collect();
    if cfg!(windows) { swapped.replace('\\', "/") } else { swapped }
}

/// Fichier fictif numéroté, à côté de `FILE_A`.
fn numbered(i: u64) -> String {
    FILE_A.replace("film-secret", &i.to_string())
}

// ----- C25 : valeurs par défaut, message de première utilisation -----

#[test]
fn c25_installation_par_defaut_la_reprise_et_le_recent_sont_enregistres() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    assert!(store.first_use_pending(), "le message de première utilisation est à montrer");

    assert_eq!(store.note_opened(a(), NOW), Ok(true));
    assert_eq!(store.save_position(a(), 754, NOW + 60), Ok(true));
    assert_eq!(store.resume_position(a()), Some(754));
    assert_eq!(store.recents().len(), 1);
    assert_eq!(store.recents()[0].path, FILE_A);

    drop(store);
    let reopened = Store::open(dir.path(), NOW + 3600);
    assert_eq!(reopened.resume_position(a()), Some(754), "retrouvée après fermeture");
    assert_eq!(reopened.recents().len(), 1);
    assert_eq!(reopened.resume_position(b()), None, "un autre fichier n'a pas de reprise");
}

#[test]
fn c25_le_message_de_premiere_utilisation_se_retire_une_fois_acquitte() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    store.note_opened(a(), NOW).expect("récent");
    assert!(store.first_use_pending(), "jouer un fichier n'acquitte pas le message");
    drop(store);
    let mut store = Store::open(dir.path(), NOW);
    assert!(store.first_use_pending(), "toujours à montrer tant qu'il n'est pas acquitté");

    store.acknowledge_first_use().expect("acquittement");
    assert!(!store.first_use_pending());
    assert!(dir.exists("preferences.toml"));
    assert!(!Store::open(dir.path(), NOW).first_use_pending());
}

#[test]
fn c25_les_recents_gardent_dix_entrees_du_plus_recent_au_plus_ancien_sans_doublon() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    for i in 0..12u64 {
        store.note_opened(Path::new(&numbered(i)), NOW + i).expect("récent");
    }
    store.note_opened(Path::new(&other_form(&numbered(5))), NOW + 100).expect("doublon");
    let paths: Vec<_> = store.recents().iter().map(|e| e.path.clone()).collect();
    assert_eq!(paths.len(), 10);
    assert_eq!(paths[0], other_form(&numbered(5)), "le doublon remonte, casse et barres ignorées");
    assert_eq!(paths.iter().filter(|p| p.to_lowercase().contains("zz-test-5")).count(), 1);
    assert_eq!(paths[1], numbered(11));
    assert!(
        !paths.iter().any(|p| p.ends_with("ZZ-TEST-0.mp4") || p.ends_with("ZZ-TEST-1.mp4")),
        "les plus anciens sont partis"
    );
    drop(store);
    assert_eq!(Store::open(dir.path(), NOW + 200).recents().len(), 10);
}

#[test]
fn c25_chemins_non_enregistrables_refuses_sans_rien_ecrire() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    let long = format!("C:\\{}", "x".repeat(2000));
    for bad in ["", "C:\\a\nb.mp4", "C:\\a\u{7}b.mp4", long.as_str()] {
        assert_eq!(store.note_opened(Path::new(bad), NOW), Err(StoreError::NotRecordable), "{bad:?}");
    }
    assert!(dir.names().is_empty());
}

#[test]
fn c25_position_hors_bornes_refusee() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    assert_eq!(store.save_position(a(), resume::MAX_POSITION_SECS + 1, NOW), Err(StoreError::OutOfRange));
    assert_eq!(store.save_position(a(), resume::MAX_POSITION_SECS, NOW), Ok(true));
}

#[test]
fn c25_clear_position_oublie_un_fichier_termine() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    store.save_position(a(), 10, NOW).expect("reprise");
    store.save_position(b(), 20, NOW).expect("reprise");
    store.clear_position(a()).expect("oubli");
    assert_eq!(store.resume_position(a()), None);
    assert_eq!(store.resume_position(b()), Some(20));
}

// ----- C26 : désactivé ou privé, aucun fichier -----

/// Aucun fichier créé ni modifié : seul le fichier de préférences posé par le test existe, intact.
fn assert_untouched(dir: &TempDir, prefs: &[u8]) {
    assert_eq!(dir.names(), ["preferences.toml"], "fichiers : {:?}", dir.names());
    assert_eq!(dir.read("preferences.toml"), prefs);
}

#[test]
fn c26_reprise_et_recents_desactives_aucun_fichier_cree() {
    let dir = TempDir::new();
    let prefs = prefs_file("resume = false\nrecents = false\n");
    dir.put("preferences.toml", &prefs);
    let mut store = Store::open(dir.path(), NOW);
    assert_eq!(store.note_opened(a(), NOW), Ok(false));
    assert_eq!(store.save_position(a(), 30, NOW), Ok(false));
    assert_eq!(store.resume_position(a()), None);
    assert!(store.recents().is_empty());
    assert_untouched(&dir, &prefs);
}

#[test]
fn c26_mode_prive_aucun_fichier_cree() {
    let dir = TempDir::new();
    let prefs = prefs_file("private_mode = true\n");
    dir.put("preferences.toml", &prefs);
    let mut store = Store::open(dir.path(), NOW);
    assert!(store.is_private());
    assert_eq!(store.note_opened(a(), NOW), Ok(false));
    assert_eq!(store.save_position(a(), 30, NOW), Ok(false));
    assert_eq!(store.clear_position(a()), Ok(()));
    assert_untouched(&dir, &prefs);
}

#[test]
fn c26_mode_prive_demarre_sans_dossier_et_n_en_cree_pas() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    store.set_preferences(Preferences { private_mode: true, ..Preferences::default() }).expect("réglage");
    store.note_opened(a(), NOW).expect("récent");
    store.save_position(a(), 30, NOW).expect("reprise");
    assert!(!dir.path().exists(), "le dossier de données n'existe même pas");
}

#[test]
fn c26_une_seule_fonction_desactivee_n_arrete_pas_l_autre() {
    let dir = TempDir::new();
    dir.put("preferences.toml", &prefs_file("resume = false\n"));
    let mut store = Store::open(dir.path(), NOW);
    assert_eq!(store.note_opened(a(), NOW), Ok(true));
    assert_eq!(store.save_position(a(), 30, NOW), Ok(false));
    assert_eq!(dir.names(), ["preferences.toml", "recent.dat"], "ni reprise ni clé");

    let dir = TempDir::new();
    dir.put("preferences.toml", &prefs_file("recents = false\n"));
    let mut store = Store::open(dir.path(), NOW);
    assert_eq!(store.note_opened(a(), NOW), Ok(false));
    assert_eq!(store.save_position(a(), 30, NOW), Ok(true));
    assert_eq!(dir.names(), ["preferences.toml", "resume.dat", "resume.key"], "pas de liste de récents");
}

#[test]
fn c26_desactiver_efface_les_donnees_existantes_a_la_desactivation_et_au_demarrage() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    store.note_opened(a(), NOW).expect("récent");
    store.save_position(a(), 30, NOW).expect("reprise");
    assert_eq!(dir.names(), ["recent.dat", "resume.dat", "resume.key"]);

    store.set_preferences(Preferences { recents: false, ..Preferences::default() }).expect("réglage");
    assert!(!dir.exists("recent.dat"), "la liste est effacée dès la désactivation");
    assert!(store.recents().is_empty());
    assert!(dir.exists("resume.dat"));

    // Le fichier réapparaît (restauré à la main) alors que l'option est coupée : effacé au démarrage.
    dir.put("recent.dat", b"utsushi-recent 1\n1 C:\\ZZ-TEST.mp4\n");
    drop(store);
    let mut store = Store::open(dir.path(), NOW);
    assert!(!dir.exists("recent.dat"));

    store.set_preferences(Preferences { recents: false, resume: false, ..Preferences::default() }).expect("réglage");
    assert!(!dir.exists("resume.dat"));
}

/// Dossier `Recent` de Windows : jamais alimenté par le lecteur (le test cherche les entrées du fichier fictif).
#[test]
fn c26_la_liste_documents_recents_de_windows_n_est_pas_alimentee() {
    let recent = std::env::var_os("APPDATA").map(|p| Path::new(&p).join(r"Microsoft\Windows\Recent"));
    let Some(recent) = recent.filter(|p| p.is_dir()) else {
        eprintln!("dossier Recent absent : contrôle ignoré");
        return;
    };
    let has_marker = |dir: &Path| commun::names_in(dir).iter().any(|n| n.to_ascii_lowercase().contains("zz-test"));
    assert!(!has_marker(&recent), "marqueur déjà présent avant le test");

    let dir = TempDir::new();
    let real = std::env::temp_dir().join(format!("ZZ-TEST-lecture-{}.mp4", std::process::id()));
    std::fs::write(&real, b"synthese").expect("fichier");
    let mut store = Store::open(dir.path(), NOW);
    store.note_opened(&real, NOW).expect("récent");
    store.save_position(&real, 3, NOW).expect("reprise");
    drop(store);
    let _ = Store::open(dir.path(), NOW + 1);
    let _ = std::fs::remove_file(&real);

    assert!(!has_marker(&recent), "le dossier Recent de Windows a reçu une entrée du lecteur");
}

// ----- C27 : aucun chemin en clair, clé locale, effacement -----

#[test]
fn c27_le_fichier_de_reprise_ne_contient_aucun_chemin_nom_ni_titre() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    store.save_position(a(), 754, NOW).expect("reprise");
    store.save_position(b(), 12, NOW).expect("reprise");

    for name in ["resume.dat", "resume.key"] {
        let bytes = dir.read(name);
        for marker in ["ZZ-TEST", "film", "secret", "videos", "serie", "autre", "mp4", "mkv", r"c:\", r"d:\"] {
            assert!(!contains_ci(&bytes, marker), "{name} contient {marker:?}");
        }
    }
    // Le dossier lui-même ne trahit rien : seuls des noms fixes.
    assert_eq!(dir.names(), ["resume.dat", "resume.key"]);
}

#[test]
fn c27_l_identifiant_est_le_hmac_sha256_de_la_cle_locale_de_32_octets() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    store.save_position(a(), 754, NOW).expect("reprise");

    let key = dir.read("resume.key");
    assert_eq!(key.len(), 32, "clé locale de 32 octets");
    let expected = hmac_sha256(&key, FILE_A.to_lowercase().as_bytes()).expect("hmac");
    let expected_hex: String = expected.iter().map(|b| format!("{b:02x}")).collect();
    let text = String::from_utf8(dir.read("resume.dat")).expect("texte");
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("utsushi-resume 1"));
    let fields: Vec<_> = lines.next().expect("entrée").split(' ').collect();
    assert_eq!(fields, [expected_hex.as_str(), "754", &NOW.to_string()]);
    assert_eq!(lines.next(), None);

    // Même fichier écrit autrement (casse, barres obliques) : même identifiant.
    let key32: [u8; 32] = key.as_slice().try_into().expect("32 octets");
    let id = identify(&key32, a()).expect("id");
    assert_eq!(identify(&key32, Path::new(&other_form(FILE_A))).expect("id"), id);
    assert_ne!(identify(&key32, b()).expect("id"), id);
}

#[test]
fn c27_la_cle_est_propre_a_l_installation() {
    let (first, second) = (TempDir::new(), TempDir::new());
    Store::open(first.path(), NOW).save_position(a(), 1, NOW).expect("reprise");
    Store::open(second.path(), NOW).save_position(a(), 1, NOW).expect("reprise");
    assert_ne!(first.read("resume.key"), second.read("resume.key"));
    assert_ne!(first.read("resume.dat"), second.read("resume.dat"), "mêmes fichiers, identifiants différents");
}

#[test]
fn c27_effacement_de_la_reprise_supprime_les_entrees_et_la_cle() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    store.note_opened(a(), NOW).expect("récent");
    store.save_position(a(), 30, NOW).expect("reprise");
    let old_key = dir.read("resume.key");

    store.clear_resume().expect("effacement");
    assert_eq!(dir.names(), ["recent.dat"], "entrées et clé supprimées, la liste reste");
    assert_eq!(store.resume_position(a()), None);

    store.save_position(a(), 30, NOW).expect("nouvelle reprise");
    assert_ne!(dir.read("resume.key"), old_key, "une nouvelle clé est tirée");
}

#[test]
fn c27_effacement_des_donnees_de_lecture_supprime_entrees_liste_et_cle() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    store.set_preferences(Preferences::default()).expect("réglages");
    store.note_opened(a(), NOW).expect("récent");
    store.save_position(a(), 30, NOW).expect("reprise");

    store.erase_playback_data().expect("effacement");
    assert_eq!(dir.names(), ["preferences.toml"], "les réglages restent");
    assert!(store.recents().is_empty());
    assert_eq!(store.resume_position(a()), None);
    assert_eq!(Store::open(dir.path(), NOW).recents().len(), 0);
}

#[test]
fn c27_effacement_complet_ne_laisse_que_les_fichiers_etrangers() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    store.set_preferences(Preferences::default()).expect("réglages");
    store.note_opened(a(), NOW).expect("récent");
    store.save_position(a(), 30, NOW).expect("reprise");
    dir.put("preferences.toml.tmp", b"reste d'un plantage");
    dir.put("utsushi.log", b"0 test\n");
    dir.put("notes-de-l-utilisateur.txt", b"a moi");

    store.erase_everything().expect("effacement complet");
    assert_eq!(dir.names(), ["notes-de-l-utilisateur.txt"], "un fichier étranger n'est jamais supprimé");

    let empty = TempDir::new();
    let mut store = Store::open(empty.path(), NOW);
    store.save_position(a(), 1, NOW).expect("reprise");
    store.erase_everything().expect("effacement complet");
    assert!(!empty.path().exists(), "le dossier vide est retiré");
}

// ----- C28 : purge -----

fn resume_lines(dir: &TempDir) -> usize {
    String::from_utf8(dir.read("resume.dat")).expect("texte").lines().count() - 1
}

#[test]
fn c28_reprise_plus_vieille_que_365_jours_purgee_au_demarrage() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW - 400 * DAY);
    let files: Vec<_> = (0..5).map(|i| format!(r"C:\Videos\ZZ-TEST-{i}.mp4")).collect();
    // Âges : 366 jours (purgée), 365 jours pile (gardée), 364 jours, 1 jour, et datée de 2 jours dans le futur (forgée).
    let saved = [NOW - 366 * DAY, NOW - 365 * DAY, NOW - 364 * DAY, NOW - DAY, NOW + 2 * DAY];
    for (file, at) in files.iter().zip(saved) {
        store.save_position(Path::new(file), 10, at).expect("reprise");
    }
    assert_eq!(resume_lines(&dir), 5);
    drop(store);

    let store = Store::open(dir.path(), NOW);
    let kept: Vec<_> = files.iter().map(|f| store.resume_position(Path::new(f))).collect();
    assert_eq!(kept, [None, Some(10), Some(10), Some(10), None]);
    assert_eq!(resume_lines(&dir), 3, "la purge est aussi écrite");
    assert_eq!(resume::RETENTION_SECS, 365 * DAY);
}

#[test]
fn c28_plus_de_dix_recents_purges_au_demarrage() {
    let dir = TempDir::new();
    let mut text = String::from("utsushi-recent 1\n");
    for i in 0..15u64 {
        text.push_str(&format!("{} C:\\Videos\\ZZ-TEST-{i}.mp4\n", NOW - 100 + i));
    }
    dir.put("recent.dat", text.as_bytes());

    let store = Store::open(dir.path(), NOW);
    let paths: Vec<_> = store.recents().iter().map(|e| e.path.clone()).collect();
    assert_eq!(paths.len(), 10);
    assert_eq!(paths[0], r"C:\Videos\ZZ-TEST-14.mp4", "les plus récents d'abord");
    assert_eq!(paths[9], r"C:\Videos\ZZ-TEST-5.mp4");
    assert_eq!(String::from_utf8(dir.read("recent.dat")).expect("texte").lines().count(), 11, "la purge est écrite");
}

#[test]
fn c28_en_mode_prive_la_purge_n_ecrit_rien() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW - 400 * DAY);
    store.save_position(a(), 10, NOW - 400 * DAY).expect("reprise");
    drop(store);
    dir.put("preferences.toml", &prefs_file("private_mode = true\n"));
    let before = dir.read("resume.dat");
    let _ = Store::open(dir.path(), NOW);
    assert_eq!(dir.read("resume.dat"), before);
}

#[test]
fn c28_le_cache_est_borne_en_nombre_d_entrees() {
    let mut cache = ResumeCache::default();
    let key = [7u8; 32];
    for i in 0..(resume::MAX_ENTRIES + 5) {
        let id = identify(&key, Path::new(&format!(r"C:\ZZ-TEST-{i}.mp4"))).expect("id");
        cache.upsert(resume::ResumeEntry { id, position_secs: 1, saved_at: i as u64, audio_track_id: None });
    }
    assert_eq!(cache.len(), resume::MAX_ENTRIES);
    let first = identify(&key, Path::new(r"C:\ZZ-TEST-0.mp4")).expect("id");
    assert!(cache.get(&first).is_none(), "la plus ancienne est partie");
}

// ----- fichiers de données hostiles -----

#[test]
fn les_caches_illisibles_sont_jetes_sans_planter() {
    let hostile: [(&str, &[u8]); 7] = [
        ("resume.dat", b"n'importe quoi"),
        ("resume.dat", b"utsushi-resume 1\nnot-hex 1 2\n"),
        (
            "resume.dat",
            b"utsushi-resume 1\n0000000000000000000000000000000000000000000000000000000000000000 99999999 1\n",
        ),
        ("resume.dat", &[0xff, 0xfe, 0xfd]),
        ("recent.dat", b"utsushi-recent 1\nabc C:\\x.mp4\n"),
        ("recent.dat", b"utsushi-recent 1\n1 \x07bad\n"),
        ("recent.dat", &[0xff, 0xfe]),
    ];
    for (name, bytes) in hostile {
        let dir = TempDir::new();
        dir.put("resume.key", &[9u8; 32]);
        dir.put(name, bytes);
        let mut store = Store::open(dir.path(), NOW);
        assert!(store.recents().is_empty(), "{name}");
        assert_eq!(store.resume_position(a()), None, "{name}");
        let kind = if name == "resume.dat" { CacheKind::Resume } else { CacheKind::Recents };
        assert_eq!(store.discarded(), [kind], "{name}");
        assert_eq!(store.save_position(a(), 4, NOW), Ok(true), "{name} : le cache se reconstruit");
        assert_eq!(store.resume_position(a()), Some(4));
    }
}

#[test]
fn une_cle_de_mauvaise_taille_est_jetee_avec_son_cache() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    store.save_position(a(), 30, NOW).expect("reprise");
    drop(store);
    dir.put("resume.key", &[1u8; 31]);

    let mut store = Store::open(dir.path(), NOW);
    assert!(store.discarded().contains(&CacheKind::Key));
    assert_eq!(store.resume_position(a()), None);
    assert_eq!(store.save_position(a(), 31, NOW), Ok(true));
    assert_eq!(dir.read("resume.key").len(), 32, "nouvelle clé de 32 octets");
    assert_eq!(store.resume_position(a()), Some(31));
}

#[test]
fn un_fichier_de_donnees_enorme_est_refuse_sans_etre_lu() {
    let dir = TempDir::new();
    dir.put("resume.key", &[9u8; 32]);
    dir.put("resume.dat", &vec![b'x'; resume::MAX_FILE_BYTES + 1]);
    dir.put("recent.dat", &vec![b'x'; 64 * 1024 + 1]);
    let store = Store::open(dir.path(), NOW);
    assert_eq!(store.discarded().len(), 2);
}

// ----- écriture atomique -----

#[test]
fn l_ecriture_est_atomique_sans_reste_temporaire() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    dir.put("recent.dat.tmp", b"reste d'un plantage precedent");
    store.note_opened(a(), NOW).expect("récent");
    assert_eq!(dir.names(), ["recent.dat"], "le temporaire périmé a été remplacé puis renommé");
    assert!(String::from_utf8(dir.read("recent.dat")).expect("texte").starts_with("utsushi-recent 1\n"));
}

#[test]
fn un_echec_d_ecriture_laisse_l_ancien_contenu_et_aucun_temporaire() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    store.note_opened(a(), NOW).expect("récent");
    let before = dir.read("recent.dat");
    // La destination devient un dossier : le renommage échoue.
    std::fs::remove_file(dir.file("recent.dat")).expect("retrait");
    std::fs::create_dir(dir.file("recent.dat")).expect("dossier piège");
    let outcome = store.note_opened(b(), NOW);
    assert!(matches!(outcome, Err(StoreError::Io(_))), "{outcome:?}");
    assert!(!dir.exists("recent.dat.tmp"));
    assert!(dir.file("recent.dat").is_dir());
    assert!(!before.is_empty());
}

// ----- C29 : journaux sans chemin, bornés -----

fn journal_bytes(dir: &TempDir) -> Vec<u8> {
    let mut all = Vec::new();
    for name in [JOURNAL_FILE_NAME, JOURNAL_ROTATED_NAME] {
        if dir.exists(name) {
            all.extend(dir.read(name));
        }
    }
    all
}

#[test]
fn c29_les_journaux_ne_contiennent_ni_chemin_ni_nom_ni_titre() {
    let dir = TempDir::new();
    // Un fichier de préférences qui contient des chemins : sa faute est journalisée, pas son contenu.
    dir.put("preferences.toml", &prefs_file("theme = \"C:\\\\Videos\\\\ZZ-TEST-film-secret.mp4\"\n"));
    let store = Store::open(dir.path(), NOW);
    assert!(store.prefs_fault().is_some());
    drop(store);
    // Des caches illisibles qui en contiennent aussi.
    dir.put("recent.dat", b"utsushi-recent 1\nxx C:\\Videos\\ZZ-TEST-film-secret.mp4\n");
    dir.put("preferences.toml", &prefs_file(""));
    let _ = Store::open(dir.path(), NOW);

    let log = journal_bytes(&dir);
    assert!(!log.is_empty(), "les fautes sont journalisées");
    for marker in ["ZZ-TEST", "film", "secret", "videos", "mp4", r"c:\", "c:/"] {
        assert!(!contains_ci(&log, marker), "journal : {marker:?}");
    }
    let text = String::from_utf8(log).expect("texte");
    for line in text.lines() {
        let (date, code) = line.split_once(' ').expect("date et identifiant");
        assert!(date.bytes().all(|b| b.is_ascii_digit()), "{line}");
        assert!(
            code.bytes().all(|b| b.is_ascii_lowercase() || b == b'-' || b == b' ' || b.is_ascii_alphabetic()),
            "{line}"
        );
    }
}

#[test]
fn c29_les_erreurs_ne_portent_aucun_chemin() {
    // Le « dossier de données » est un fichier : l'écriture échoue, le message ne dit pas où.
    let dir = TempDir::new();
    dir.put("ZZ-TEST-secret-dossier", b"je suis un fichier");
    let blocked = dir.file("ZZ-TEST-secret-dossier");
    let mut store = Store::open(blocked.clone(), NOW);
    let error = store.save_position(a(), 1, NOW).expect_err("écriture impossible");
    for text in [error.to_string(), format!("{error:?}")] {
        assert!(!contains_ci(text.as_bytes(), "ZZ-TEST") && !contains_ci(text.as_bytes(), "secret"), "{text}");
    }
    let error = store.note_opened(Path::new("C:\\ZZ-TEST-film.mp4\n"), NOW).expect_err("non enregistrable");
    assert!(!error.to_string().contains("ZZ-TEST"), "{error}");
}

#[test]
fn c29_le_journal_est_borne() {
    let dir = TempDir::new();
    dir.put("preferences.toml", b"version = 99\n");
    for i in 0..3000 {
        let _ = Store::open(dir.path(), NOW + i);
    }
    let size = |name: &str| if dir.exists(name) { dir.read(name).len() as u64 } else { 0 };
    let line_max = 64;
    assert!(size(JOURNAL_FILE_NAME) <= JOURNAL_MAX_BYTES + line_max, "journal courant : {}", size(JOURNAL_FILE_NAME));
    assert!(size(JOURNAL_ROTATED_NAME) <= JOURNAL_MAX_BYTES + line_max);
    assert!(dir.exists(JOURNAL_ROTATED_NAME), "il a bien tourné (3000 lignes dépassent 32 Kio)");
}

#[test]
fn c29_aucun_journal_en_mode_prive_ni_sans_faute() {
    let dir = TempDir::new();
    dir.put("preferences.toml", &prefs_file("private_mode = true\n"));
    dir.put("recent.dat", b"corrompu");
    let _ = Store::open(dir.path(), NOW);
    assert_eq!(dir.names(), ["preferences.toml", "recent.dat"], "mode privé : rien n'est écrit, journal compris");

    let clean = TempDir::new();
    let mut store = Store::open(clean.path(), NOW);
    store.note_opened(a(), NOW).expect("récent");
    assert!(!clean.exists(JOURNAL_FILE_NAME), "pas d'erreur, pas de journal");
}

// ----- Debug du Store : ni clé ni chemin -----

#[test]
fn le_debug_du_store_ne_montre_ni_la_cle_ni_un_chemin() {
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    store.note_opened(a(), NOW).expect("récent");
    store.save_position(a(), 754, NOW).expect("reprise");
    let key: [u8; 32] = dir.read("resume.key").as_slice().try_into().expect("32 octets");

    let shown = format!("{store:?} {store:#?}");
    assert!(!shown.contains(&format!("{key:?}")), "la clé locale apparaît dans Debug");
    for marker in ["ZZ-TEST", "film", "secret", "Videos"] {
        assert!(!contains_ci(shown.as_bytes(), marker), "Debug contient {marker:?}");
    }
    assert!(!contains_ci(shown.as_bytes(), &dir.path().to_string_lossy()), "le dossier de données apparaît");
}

// ----- CM21 : droits des fichiers sur macOS (docs/LOT-MACOS.md) -----

#[cfg(target_os = "macos")]
#[test]
fn cm21_seul_le_compte_de_l_utilisateur_lit_les_donnees() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    store.note_opened(a(), NOW).expect("récent");
    store.save_position(a(), 1, NOW).expect("reprise");
    store.set_preferences(Preferences::default()).expect("réglages");
    store.report(utsushi_store::Event::CryptoFailed);
    let mode = |path: &Path| std::fs::metadata(path).expect("droits").permissions().mode() & 0o777;
    assert_eq!(mode(&dir.path()), 0o700);
    let names = dir.names();
    assert_eq!(names.len(), 5, "{names:?}");
    for name in names {
        assert_eq!(mode(&dir.file(&name)), 0o600, "{name}");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn cm21_le_dossier_de_donnees_est_celui_des_applications_de_l_utilisateur() {
    let dir = utsushi_store::default_dir().expect("dossier");
    assert!(dir.ends_with("Library/Application Support/Utsushi") && dir.is_absolute());
}
