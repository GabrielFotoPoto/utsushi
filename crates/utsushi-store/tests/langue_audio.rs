//! Tests de la langue audio retenue dans les preferences (retour d'essai 0.4.0-rc.1).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use utsushi_store::prefs::{self, SubtitleLanguage};
use utsushi_store::{
    ColorChoice, Language, NotWritten, Preferences, SaveOutcome, Store, StoreError, Theme, WindowPlacement,
};

const NOW: u64 = 1_760_000_000;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("utsushi-store-audio-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dossier temporaire");
        Self(dir)
    }

    fn path(&self) -> PathBuf {
        self.0.clone()
    }

    fn put(&self, name: &str, bytes: &[u8]) {
        std::fs::write(self.0.join(name), bytes).expect("ecriture");
    }

    fn read(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.0.join(name)).expect("lecture")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// GIVEN des preferences avec langue audio et case decochee WHEN rendues et relues THEN cles fermees exactes.
#[test]
fn given_audio_language_and_remember_flag_when_rendered_then_round_trips_cleanly() {
    let default_text = prefs::render(&Preferences::default());
    assert!(!default_text.contains("audio_language"), "{default_text}");
    assert!(!default_text.contains("audio_remember"), "{default_text}");
    assert_eq!(prefs::parse(default_text.as_bytes()), Ok(Preferences::default()));

    let wanted =
        Preferences { audio_language: Some(SubtitleLanguage::ENGLISH), remember_audio: true, ..Preferences::default() };
    let text = prefs::render(&wanted);
    assert!(text.contains("audio_language = \"eng\"\n"), "{text}");
    assert!(!text.contains("audio_remember"), "{text}");
    assert_eq!(prefs::parse(text.as_bytes()), Ok(wanted));

    let unchecked = Preferences { remember_audio: false, ..Preferences::default() };
    let text = prefs::render(&unchecked);
    assert!(text.contains("audio_remember = false\n"), "{text}");
    assert_eq!(prefs::parse(text.as_bytes()), Ok(unchecked));
}

/// GIVEN fre/fra et ger/deu dans preferences.toml THEN normalises a l'identique des sous-titres.
#[test]
fn given_bibliographic_audio_language_codes_when_parsed_then_normalized_like_subtitles() {
    let fre = prefs::parse(b"version = 4\naudio_language = \"fre\"\n").expect("fre");
    let fra = prefs::parse(b"version = 4\naudio_language = \"fra\"\n").expect("fra");
    assert_eq!(fre.audio_language, Some(SubtitleLanguage::FRENCH));
    assert_eq!(fre.audio_language, fra.audio_language);

    let ger = prefs::parse(b"version = 4\naudio_language = \"ger\"\n").expect("ger");
    let deu = prefs::parse(b"version = 4\naudio_language = \"deu\"\n").expect("deu");
    assert_eq!(ger.audio_language, Some(SubtitleLanguage::GERMAN));
    assert_eq!(ger.audio_language, deu.audio_language);
}

/// GIVEN un preferences.toml de la 0.3.0 (v3), de la 0.4.0-rc.1 (v4 sans cles audio) ou abime
/// THEN aucune perte ni plantage et le fichier n'est pas reecrit.
#[test]
fn given_v3_v4_or_corrupt_audio_keys_when_opened_then_no_loss_and_no_crash() {
    // 0.3.0 (v3)
    let v3_prefs = Preferences {
        language: Language::French,
        theme: Theme::Light,
        color_matrix: ColorChoice::Bt601,
        volume: 65,
        window: Some(WindowPlacement { x: 10, y: 20, width: 900, height: 600 }),
        subtitle_language: Some(SubtitleLanguage::ENGLISH),
        ..Preferences::default()
    };
    let v3_text = prefs::render_with(&v3_prefs, 3);
    let dir_v3 = TempDir::new();
    dir_v3.put("preferences.toml", v3_text.as_bytes());
    let store_v3 = Store::open(dir_v3.path(), NOW);
    assert_eq!(store_v3.prefs_fault(), None);
    assert_eq!(store_v3.preferences().audio_language, None);
    assert!(store_v3.preferences().remember_audio);
    assert_eq!(store_v3.preferences().volume, 65);
    drop(store_v3);
    assert_eq!(dir_v3.read("preferences.toml"), v3_text.as_bytes());

    // 0.4.0-rc.1 (v4 sans cles audio)
    let v4_text = "version = 4\nlanguage = \"fr\"\nvolume = 42\nsubtitle_remember = true\n";
    let dir_v4 = TempDir::new();
    dir_v4.put("preferences.toml", v4_text.as_bytes());
    let store_v4 = Store::open(dir_v4.path(), NOW);
    assert_eq!(store_v4.prefs_fault(), None);
    assert_eq!(store_v4.preferences().volume, 42);
    assert_eq!(store_v4.preferences().audio_language, None);
    assert!(store_v4.preferences().remember_audio);
    drop(store_v4);
    assert_eq!(dir_v4.read("preferences.toml"), v4_text.as_bytes());

    // Valeurs abimees sur les cles audio : defauts appliques sans refuser le fichier.
    for extra in [
        "audio_language = \"und\"\n",
        "audio_language = \"???\"\n",
        "audio_language = \"en\"\n",
        "audio_language = 42\n",
        "audio_language = \"\u{202e}eng\"\n",
        "audio_remember = \"non\"\n",
        "audio_remember = 3\n",
    ] {
        let raw = format!("version = 4\nvolume = 55\n{extra}");
        let parsed = prefs::parse(raw.as_bytes()).expect("ne doit pas refuser le fichier");
        assert_eq!(parsed.volume, 55, "{extra}");
        assert_eq!(parsed.audio_language, None, "{extra}");
        assert!(parsed.remember_audio, "{extra}");
    }
}

/// Critere 1 & 2 (stockage) : GIVEN un fichier dont la 2e piste audio n'a pas de langue WHEN enregistree
/// dans resume.dat THEN retrouvee a la reouverture pour CE fichier seulement, sans toucher a l'autre fichier
/// ni a la langue generale retenue.
#[test]
fn given_unlabelled_audio_track_when_saved_in_resume_then_restored_for_that_file_only() {
    let dir = TempDir::new();
    let file_a = std::path::Path::new(r"C:\ZZ-TEST\film-a.mkv");
    let file_b = std::path::Path::new(r"C:\ZZ-TEST\film-b.mkv");

    let mut store = Store::open(dir.path(), NOW);
    store.acknowledge_first_use().expect("first use");
    assert_eq!(store.save_audio_track(file_a, 3, NOW), Ok(true));
    assert_eq!(store.resume_audio_track(file_a), Some(3));
    assert_eq!(store.resume_audio_track(file_b), None);
    assert_eq!(store.resume_position(file_a), None, "aucune position de reprise ne doit etre inventee");
    assert_eq!(store.preferences().audio_language, None, "langue generale inchangee");
    drop(store);

    let reopened = Store::open(dir.path(), NOW + 60);
    assert_eq!(reopened.resume_audio_track(file_a), Some(3));
    assert_eq!(reopened.resume_audio_track(file_b), None);
    assert_eq!(reopened.resume_position(file_a), None);
    assert_eq!(reopened.preferences().audio_language, None);
}

/// Critere 3 : GIVEN le mode prive ou l'historique de reprise desactive WHEN une piste sans langue est choisie
/// THEN rien n'est ecrit dans resume.dat.
#[test]
fn given_private_mode_or_resume_disabled_when_saving_audio_track_then_nothing_is_written() {
    let file_a = std::path::Path::new(r"C:\ZZ-TEST\film-prive.mkv");
    for (label, prefs_text) in
        [("mode prive", "version = 4\nprivate_mode = true\n"), ("reprise desactivee", "version = 4\nresume = false\n")]
    {
        let dir = TempDir::new();
        dir.put("preferences.toml", prefs_text.as_bytes());
        let mut store = Store::open(dir.path(), NOW);
        assert_eq!(store.save_audio_track(file_a, 3, NOW), Ok(false), "{label}");
        assert_eq!(store.resume_audio_track(file_a), None, "{label}");
        assert!(!dir.path().join("resume.dat").exists(), "{label} : resume.dat ne doit pas etre cree");
    }
}

/// Critere 4 : GIVEN l'historique efface (en entier ou pour ce fichier) THEN la piste retenue disparait avec lui.
#[test]
fn given_history_erased_all_or_for_file_when_reopened_then_saved_audio_track_is_gone() {
    let file_a = std::path::Path::new(r"C:\ZZ-TEST\film-efface-a.mkv");
    let file_b = std::path::Path::new(r"C:\ZZ-TEST\film-efface-b.mkv");

    let dir = TempDir::new();
    let mut store = Store::open(dir.path(), NOW);
    store.acknowledge_first_use().expect("first use");
    store.save_audio_track(file_a, 2, NOW).expect("a");
    store.save_audio_track(file_b, 4, NOW).expect("b");

    // Effacement pour ce fichier seulement.
    store.clear_position(file_a).expect("clear a");
    assert_eq!(store.resume_audio_track(file_a), None);
    assert_eq!(store.resume_audio_track(file_b), Some(4));

    // Effacement complet de l'historique.
    store.erase_playback_data().expect("erase all");
    assert_eq!(store.resume_audio_track(file_b), None);
    assert!(!dir.path().join("resume.dat").exists());
}

/// Critere 5 & compatibilite 0.3.0 / 0.4.0-rc.1 :
/// - Une ligne 3 colonnes (0.3.0 / 0.4.0-rc.1) est relue sans perte avec audio_track_id = None.
/// - Une 4e colonne illisible (abc, 0, -1, trop longue) retombe sur None sans erreur ni perte de la position.
/// - Un resume.dat structurellement corrompu est jete proprement sans erreur.
#[test]
fn given_legacy_or_corrupt_resume_dat_when_parsed_then_compatible_and_safe() {
    use utsushi_store::resume::ResumeCache;

    let id = "a".repeat(64);
    // Format 0.3.0 / 0.4.0-rc.1 (3 colonnes)
    let legacy = format!("utsushi-resume 1\n{id} 120 {NOW}\n");
    let parsed = ResumeCache::parse(legacy.as_bytes()).expect("legacy 3 colonnes");
    assert_eq!(parsed.len(), 1);
    let rendered = parsed.render();
    assert_eq!(rendered, legacy, "une entree sans audio_track_id garde le format exact 3 colonnes");

    // 4e colonne valide
    let with_track = format!("utsushi-resume 1\n{id} 120 {NOW} 3\n");
    let parsed_track = ResumeCache::parse(with_track.as_bytes()).expect("4 colonnes");
    assert_eq!(parsed_track.render(), with_track);

    // 4e colonne illisible -> piste ignoree (None), position conservee, pas d'erreur
    for bad_col in ["0", "abc", "-1", "99999999999999", "\u{202e}3"] {
        let raw = format!("utsushi-resume 1\n{id} 120 {NOW} {bad_col}\n");
        let parsed = ResumeCache::parse(raw.as_bytes()).expect("4e colonne illisible ne doit pas planter");
        assert_eq!(parsed.render(), legacy, "repli sans piste pour {bad_col:?}");
    }

    // Fichier completement corrompu -> Store::open jette sans erreur
    let dir = TempDir::new();
    dir.put("resume.dat", b"corrompu-ZZ-TEST\n");
    let store = Store::open(dir.path(), NOW);
    assert_eq!(store.resume_audio_track(std::path::Path::new(r"C:\ZZ-TEST\x.mkv")), None);
}

/// Point 1 : GIVEN la case retenir decochee WHEN on choisit une piste sans langue THEN rien n'est ecrit.
#[test]
fn given_remember_audio_unchecked_when_saving_unlabelled_track_then_nothing_is_written() {
    let dir = TempDir::new();
    dir.put("preferences.toml", b"version = 4\naudio_remember = false\n");
    let file_a = std::path::Path::new(r"C:\ZZ-TEST\decoche-a.mkv");
    let mut store = Store::open(dir.path(), NOW);
    assert_eq!(store.save_audio_track(file_a, 3, NOW), Ok(false));
    assert_eq!(store.resume_audio_track(file_a), None);
    assert!(!dir.path().join("resume.dat").exists(), "resume.dat ne doit pas etre cree");
}

/// Point 1 : GIVEN des pistes sans langue retenues et des positions de reprise WHEN la case est decochee
/// THEN toutes les pistes retenues sont effacees du disque et aucune position ni horodatage n'est perdu.
#[test]
fn given_saved_audio_tracks_and_positions_when_remember_audio_unchecked_then_tracks_cleared_and_positions_kept() {
    let dir = TempDir::new();
    let with_pos = std::path::Path::new(r"C:\ZZ-TEST\avec-pos.mkv");
    let track_only = std::path::Path::new(r"C:\ZZ-TEST\piste-seule.mkv");
    let pos_only = std::path::Path::new(r"C:\ZZ-TEST\pos-seule.mkv");

    let mut store = Store::open(dir.path(), NOW);
    store.acknowledge_first_use().expect("first use");
    assert_eq!(store.save_position(with_pos, 180, NOW + 10), Ok(true));
    assert_eq!(store.save_audio_track(with_pos, 4, NOW + 15), Ok(true));
    assert_eq!(store.save_audio_track(track_only, 2, NOW + 20), Ok(true));
    assert_eq!(store.save_position(pos_only, 420, NOW + 25), Ok(true));

    let before_raw = String::from_utf8(dir.read("resume.dat")).expect("utf8");
    let with_pos_ts = before_raw
        .lines()
        .skip(1)
        .find(|line| line.contains(" 180 "))
        .expect("entree with_pos")
        .split(' ')
        .nth(2)
        .expect("saved_at")
        .to_owned();
    let pos_only_ts = before_raw
        .lines()
        .skip(1)
        .find(|line| line.contains(" 420 "))
        .expect("entree pos_only")
        .split(' ')
        .nth(2)
        .expect("saved_at")
        .to_owned();

    // Decocher la case « retenir ».
    let mut prefs = store.preferences().clone();
    prefs.remember_audio = false;
    prefs.audio_language = None;
    store.set_preferences(prefs).expect("set prefs");

    assert_eq!(store.resume_audio_track(with_pos), None);
    assert_eq!(store.resume_audio_track(track_only), None);
    assert_eq!(store.resume_position(with_pos), Some(180));
    assert_eq!(store.resume_position(pos_only), Some(420));
    drop(store);

    // Sur disque : aucune 4e colonne restante, positions et horodatages conserves intacts.
    let after_raw = String::from_utf8(dir.read("resume.dat")).expect("utf8");
    let data_lines: Vec<&str> = after_raw.lines().skip(1).collect();
    assert_eq!(data_lines.len(), 2, "entree piste-seule retiree, les 2 positions conservees :\n{after_raw}");
    for line in &data_lines {
        assert_eq!(line.split(' ').count(), 3, "aucun audio_track_id ne doit rester : {line}");
    }
    assert!(data_lines.iter().any(|l| l.contains(&format!(" 180 {with_pos_ts}"))), "{after_raw}");
    assert!(data_lines.iter().any(|l| l.contains(&format!(" 420 {pos_only_ts}"))), "{after_raw}");

    // Meme si on recoche la case apres reouverture, les anciennes pistes ne reviennent pas.
    let mut reopened = Store::open(dir.path(), NOW + 100);
    let mut prefs = reopened.preferences().clone();
    prefs.remember_audio = true;
    reopened.set_preferences(prefs).expect("recheck");
    assert_eq!(reopened.resume_audio_track(with_pos), None);
    assert_eq!(reopened.resume_audio_track(track_only), None);
    assert_eq!(reopened.resume_position(with_pos), Some(180));
    assert_eq!(reopened.resume_position(pos_only), Some(420));
}

/// Point 5 : GIVEN un dossier exclu WHEN on appelle save_audio_track sur un fichier de ce dossier
/// THEN rien n'est ecrit dans resume.dat et resume_audio_track renvoie None.
#[test]
fn given_excluded_folder_when_saving_unlabelled_audio_track_then_nothing_is_written() {
    let dir = TempDir::new();
    let excluded_dir = dir.path().join("ZZ-TEST-exclu");
    std::fs::create_dir_all(&excluded_dir).expect("dossier exclu");
    let excluded_file = excluded_dir.join("film-exclu.mkv");

    let mut store = Store::open(dir.path(), NOW);
    store.acknowledge_first_use().expect("first use");
    store.add_exclusion(&excluded_dir).expect("add exclusion");

    assert_eq!(store.save_audio_track(&excluded_file, 3, NOW), Ok(false));
    assert_eq!(store.resume_audio_track(&excluded_file), None);
    assert!(!dir.path().join("resume.dat").exists(), "resume.dat ne doit pas etre cree pour un dossier exclu");
}

/// PR #352 point 2a : GIVEN une piste retenue et le mode prive WHEN je decoche THEN elle est effacee du disque,
/// sans perdre aucune position (comme `clear_resume` en mode prive), et `preferences.toml` n'est pas modifie.
#[test]
fn given_private_mode_when_remember_audio_unchecked_then_saved_tracks_are_cleared_on_disk_and_positions_kept() {
    let dir = TempDir::new();
    let with_pos = std::path::Path::new(r"C:\ZZ-TEST\prive-avec-pos.mkv");
    let track_only = std::path::Path::new(r"C:\ZZ-TEST\prive-piste-seule.mkv");

    // 1. Session normale : enregistrer une position + piste et une piste seule.
    {
        let mut store = Store::open(dir.path(), NOW);
        store.acknowledge_first_use().expect("first use");
        assert_eq!(store.save_position(with_pos, 240, NOW + 10), Ok(true));
        assert_eq!(store.save_audio_track(with_pos, 4, NOW + 15), Ok(true));
        assert_eq!(store.save_audio_track(track_only, 2, NOW + 20), Ok(true));
    }
    let prefs_before = dir.read("preferences.toml");

    // 2. Passage en mode prive et decochage de remember_audio.
    let mut store = Store::open(dir.path(), NOW + 30);
    let mut private_prefs = store.preferences().clone();
    private_prefs.private_mode = true;
    assert_eq!(store.set_preferences(private_prefs), Ok(SaveOutcome::NotWritten(NotWritten::PrivateMode)));

    let mut unchecked = store.preferences().clone();
    unchecked.remember_audio = false;
    assert_eq!(store.set_preferences(unchecked), Ok(SaveOutcome::NotWritten(NotWritten::PrivateMode)));
    drop(store);

    // preferences.toml reste intact (mode prive) ; resume.dat n'a plus aucune piste audio, position intacte.
    assert_eq!(dir.read("preferences.toml"), prefs_before, "preferences.toml intact en mode prive");
    let after_raw = String::from_utf8(dir.read("resume.dat")).expect("utf8");
    let data_lines: Vec<&str> = after_raw.lines().skip(1).collect();
    assert_eq!(data_lines.len(), 1, "seule l'entree avec position reste :\n{after_raw}");
    assert_eq!(data_lines[0].split(' ').count(), 3, "aucune 4e colonne : {}", data_lines[0]);
    assert!(data_lines[0].contains(" 240 "), "position conservee : {}", data_lines[0]);

    let reopened = Store::open(dir.path(), NOW + 60);
    assert_eq!(reopened.resume_audio_track(with_pos), None);
    assert_eq!(reopened.resume_audio_track(track_only), None);
    assert_eq!(reopened.resume_position(with_pos), Some(240));
}

/// PR #352 point 2b : GIVEN `resume.dat` avec des pistes et la case decochee WHEN le lecteur demarre (`Store::open`)
/// THEN les pistes sont purgees sur disque et en memoire, positions intactes.
#[test]
fn given_resume_dat_with_audio_tracks_and_remember_unchecked_when_store_opens_then_tracks_are_purged_and_positions_kept()
 {
    let dir = TempDir::new();
    let with_pos = std::path::Path::new(r"C:\ZZ-TEST\boot-avec-pos.mkv");
    let track_only = std::path::Path::new(r"C:\ZZ-TEST\boot-piste-seule.mkv");

    {
        let mut store = Store::open(dir.path(), NOW);
        store.acknowledge_first_use().expect("first use");
        assert_eq!(store.save_position(with_pos, 310, NOW + 10), Ok(true));
        assert_eq!(store.save_audio_track(with_pos, 5, NOW + 15), Ok(true));
        assert_eq!(store.save_audio_track(track_only, 3, NOW + 20), Ok(true));
    }
    // Simule un preferences.toml deja decoche alors que resume.dat contient encore des pistes.
    dir.put("preferences.toml", b"version = 4\naudio_remember = false\n");

    let store = Store::open(dir.path(), NOW + 40);
    assert!(!store.preferences().remember_audio);
    assert_eq!(store.resume_audio_track(with_pos), None);
    assert_eq!(store.resume_audio_track(track_only), None);
    assert_eq!(store.resume_position(with_pos), Some(310));
    drop(store);

    let after_raw = String::from_utf8(dir.read("resume.dat")).expect("utf8");
    let data_lines: Vec<&str> = after_raw.lines().skip(1).collect();
    assert_eq!(data_lines.len(), 1, "entree piste-seule purgee, position gardee :\n{after_raw}");
    assert_eq!(data_lines[0].split(' ').count(), 3, "aucune 4e colonne restante : {}", data_lines[0]);
    assert!(data_lines[0].contains(" 310 "), "position intacte : {}", data_lines[0]);
}

/// PR #352 point 2c : GIVEN un fichier `preferences.toml` refuse (`fault`) et `resume.dat` avec pistes
/// WHEN `Store::open` ou decochage THEN `resume.dat` et `preferences.toml` restent intacts sur disque.
#[test]
fn given_faulty_preferences_when_store_opens_or_unchecked_then_resume_dat_stays_intact() {
    let dir = TempDir::new();
    let with_pos = std::path::Path::new(r"C:\ZZ-TEST\fault-avec-pos.mkv");

    {
        let mut store = Store::open(dir.path(), NOW);
        store.acknowledge_first_use().expect("first use");
        assert_eq!(store.save_position(with_pos, 150, NOW + 10), Ok(true));
        assert_eq!(store.save_audio_track(with_pos, 4, NOW + 15), Ok(true));
    }
    let resume_before = dir.read("resume.dat");
    let faulty_prefs = b"version = 999\n";
    dir.put("preferences.toml", faulty_prefs);

    let mut store = Store::open(dir.path(), NOW + 30);
    assert!(store.prefs_fault().is_some());
    let mut unchecked = store.preferences().clone();
    unchecked.remember_audio = false;
    assert_eq!(store.set_preferences(unchecked), Ok(SaveOutcome::NotWritten(NotWritten::FaultyFileKept)));
    drop(store);

    assert_eq!(dir.read("resume.dat"), resume_before, "resume.dat intact sous fault");
    assert_eq!(dir.read("preferences.toml"), faulty_prefs, "preferences.toml intact sous fault");
}

/// PR #352 point 3 : GIVEN `resume.dat` non modifiable WHEN je decoche THEN `preferences.toml` enregistre quand meme
/// `audio_remember = false`, l'erreur d'ecriture de `resume.dat` est signalee, et la purge au demarrage suivant
/// rattrape l'effacement une fois `resume.dat` redevenu modifiable.
#[test]
fn given_readonly_resume_dat_when_remember_audio_unchecked_then_prefs_saved_error_reported_and_startup_purges_once_writable()
 {
    struct RestoreGuard {
        #[cfg(windows)]
        path: PathBuf,
        #[cfg(windows)]
        original: std::fs::Permissions,
        #[cfg(not(windows))]
        blocker: PathBuf,
        active: bool,
    }

    impl RestoreGuard {
        fn lock(dir: &std::path::Path) -> Self {
            #[cfg(windows)]
            {
                let path = dir.join("resume.dat");
                let original = std::fs::metadata(&path).expect("meta resume.dat").permissions();
                let mut perms = original.clone();
                perms.set_readonly(true);
                std::fs::set_permissions(&path, perms).expect("readonly resume.dat");
                Self { path, original, active: true }
            }
            #[cfg(not(windows))]
            {
                let blocker = dir.join("resume.dat.tmp");
                std::fs::create_dir(&blocker).expect("dossier bloquant resume.dat.tmp");
                Self { blocker, active: true }
            }
        }

        fn unlock(&mut self) {
            if !self.active {
                return;
            }
            self.active = false;
            #[cfg(windows)]
            {
                let _ = std::fs::set_permissions(&self.path, self.original.clone());
            }
            #[cfg(not(windows))]
            {
                let _ = std::fs::remove_dir(&self.blocker);
            }
        }
    }

    impl Drop for RestoreGuard {
        fn drop(&mut self) {
            self.unlock();
        }
    }

    let dir = TempDir::new();
    let with_pos = std::path::Path::new(r"C:\ZZ-TEST\readonly-avec-pos.mkv");

    let mut store = Store::open(dir.path(), NOW);
    store.acknowledge_first_use().expect("first use");
    assert_eq!(store.save_position(with_pos, 500, NOW + 10), Ok(true));
    assert_eq!(store.save_audio_track(with_pos, 6, NOW + 15), Ok(true));

    let mut guard = RestoreGuard::lock(&dir.path());

    let mut unchecked = store.preferences().clone();
    unchecked.remember_audio = false;
    let res = store.set_preferences(unchecked);
    assert!(matches!(res, Err(StoreError::Io(_))), "l'erreur d'ecriture de resume.dat doit etre signalee : {res:?}");

    // Le reglage decoche est quand meme enregistre dans preferences.toml.
    let prefs_text = String::from_utf8(dir.read("preferences.toml")).expect("utf8");
    assert!(
        prefs_text.contains("audio_remember = false"),
        "preferences.toml doit enregistrer le decochage :\n{prefs_text}"
    );
    drop(store);

    // Une fois resume.dat redevenu modifiable, le demarrage suivant rattrape l'effacement des pistes audio.
    guard.unlock();
    let reopened = Store::open(dir.path(), NOW + 60);
    assert!(!reopened.preferences().remember_audio);
    assert_eq!(reopened.resume_audio_track(with_pos), None);
    assert_eq!(reopened.resume_position(with_pos), Some(500));
    drop(reopened);

    let after_raw = String::from_utf8(dir.read("resume.dat")).expect("utf8");
    let data_lines: Vec<&str> = after_raw.lines().skip(1).collect();
    assert_eq!(data_lines.len(), 1, "{after_raw}");
    assert_eq!(data_lines[0].split(' ').count(), 3, "piste audio purgee au demarrage suivant : {}", data_lines[0]);
    assert!(data_lines[0].contains(" 500 "), "position conservee : {}", data_lines[0]);
}
