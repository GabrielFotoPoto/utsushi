//! Saut après la fin du flux dans `AudioDecoderSession` (lot son S.3) : un MP4/AAC lu jusqu'à `Eos`
//! doit pouvoir se repositionner sans échouer en `CorruptMedia` (« isomp4: no atom pending read »).
#![cfg(windows)]

use std::fs::File;
use std::path::{Path, PathBuf};

use utsushi_audio::AudioDecoderSession;

fn fixture(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join(name);
    assert!(path.is_file(), "fixture manquante : {}", path.display());
    path
}

fn read_to_end(session: &mut AudioDecoderSession) -> u64 {
    let mut out = Vec::new();
    let mut frames_total = 0u64;
    while let Some((frames, _)) = session.next_block(&mut out).expect("lecture jusqu'à la fin") {
        frames_total += u64::from(frames);
    }
    frames_total
}

/// GIVEN un flux audio (MP4/AAC, FLAC, WAV, MP3, OGG) lu jusqu'à la fin (`Eos`)
/// WHEN on appelle `seek(100_000)` puis `next_block`
/// THEN le repositionnement réussit, le bloc porte la cible du saut et le signal n'est pas muet.
#[test]
fn given_audio_stream_at_eof_when_seeking_then_decoding_resumes_with_signal() {
    for name in ["ZZ-TEST-s2-sine-aac.mp4", "ZZ-TEST-s2-sine.flac", "ZZ-TEST-s2-sine.mp3", "ZZ-TEST-s2-sine.ogg"] {
        let file = File::open(fixture(name)).unwrap_or_else(|e| panic!("{name} : ouverture {e}"));
        let mut session = AudioDecoderSession::open(file, 0).unwrap_or_else(|e| panic!("{name} : open {e:?}"));
        let first_pass = read_to_end(&mut session);
        assert!(first_pass > 0, "{name} : aucun échantillon décodé");

        session.seek(100_000).unwrap_or_else(|e| panic!("{name} : saut après fin refusé {e:?}"));
        let mut out = Vec::new();
        let (frames, pts_us) = session
            .next_block(&mut out)
            .unwrap_or_else(|e| panic!("{name} : lecture après saut {e:?}"))
            .unwrap_or_else(|| panic!("{name} : flux vide après saut"));
        assert!(frames > 0, "{name}");
        assert_eq!(pts_us, 100_000, "{name} : le bloc doit porter la cible du saut");

        let mut loud = out.iter().any(|s| s.abs() > 0.1);
        for _ in 0..4 {
            if let Ok(Some(_)) = session.next_block(&mut out) {
                loud |= out.iter().any(|s| s.abs() > 0.1);
            }
        }
        assert!(loud, "{name} : le son après saut est muet");
        assert!(read_to_end(&mut session) > 0, "{name} : seconde passe incomplète");
    }
}

struct TempTestFile {
    path: PathBuf,
}

impl TempTestFile {
    fn copy_from(tag: &str, src: &Path) -> Self {
        let path = std::env::temp_dir().join(format!("ZZ-TEST-saut-{tag}-{}.mp4", std::process::id()));
        std::fs::copy(src, &path).expect("copie fixture temporaire");
        Self { path }
    }
}

impl Drop for TempTestFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// GIVEN un saut au-dela de la fin de la piste audio (MP4/AAC)
/// WHEN il est traite
/// THEN Eos propre sans erreur `CorruptMedia`, et un saut arriere ensuite fait revenir le son.
#[test]
fn given_seek_past_audio_end_when_processed_then_clean_eos_and_backward_seek_resumes_sound() {
    let tmp = TempTestFile::copy_from("oor", &fixture("ZZ-TEST-s2-sine-aac.mp4"));
    let file = File::open(&tmp.path).expect("ouverture fixture temporaire");
    let mut session = AudioDecoderSession::open(file, 0).expect("open AAC");

    let mut out = Vec::new();
    let (first_frames, _) = session.next_block(&mut out).expect("premier bloc").expect("bloc initial attendu");
    assert!(first_frames > 0);

    // Saut bien au-dela de la fin de la piste audio (60 s pour un fichier d'environ 1-2 s).
    session.seek(60_000_000).expect("saut au-dela de la fin doit reussir en Eos propre");
    assert_eq!(session.next_block(&mut out).expect("next_block apres OutOfRange"), None, "Eos propre attendu");

    // Saut arriere : le son doit revenir avec des echantillons non muets.
    session.seek(100_000).expect("saut arriere apres OutOfRange doit reussir");
    let (frames, pts_us) =
        session.next_block(&mut out).expect("lecture apres saut arriere").expect("bloc PCM attendu apres saut arriere");
    assert!(frames > 0);
    assert_eq!(pts_us, 100_000, "le bloc doit porter la cible du saut arriere");

    let mut loud = out.iter().any(|s| s.abs() > 0.1);
    for _ in 0..4 {
        if let Ok(Some(_)) = session.next_block(&mut out) {
            loud |= out.iter().any(|s| s.abs() > 0.1);
        }
    }
    assert!(loud, "le son apres saut arriere ne doit pas etre muet");
}

/// GIVEN un fichier FLAC reel tronque sur disque apres avoir atteint EOF
/// WHEN `session.seek(...)` tente de rouvrir le demultiplexeur (`reopen_demuxer`)
/// THEN `CorruptMedia` reste rendu (l'isolation directe de `FormatReader::seek` est couverte par `decode::tests`).
#[test]
fn given_corrupted_file_when_reopen_on_seek_fails_then_corrupt_media() {
    let tmp = TempTestFile::copy_from("corrupt", &fixture("ZZ-TEST-s2-sine.flac"));
    let file = File::open(&tmp.path).expect("ouverture fixture temporaire");
    let mut session = AudioDecoderSession::open(file, 0).expect("open FLAC");
    assert!(read_to_end(&mut session) > 0);

    let writer = std::fs::OpenOptions::new().write(true).open(&tmp.path).expect("ouverture ecriture");
    writer.set_len(20).expect("troncature fichier FLAC");
    drop(writer);

    let err = session.seek(100_000).expect_err("un vrai fichier corrompu doit rendre une erreur au seek");
    assert_eq!(err, utsushi_ipc::ErrorCode::CorruptMedia);
}
