//! Tests de la langue audio retenue dans les preferences (retour d'essai 0.4.0-rc.1).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use utsushi_store::prefs::{self, SubtitleLanguage};
use utsushi_store::{ColorChoice, Language, Preferences, Store, Theme, WindowPlacement};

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
