//! Ouverture directe à une position (lot D-a) : une position hors de la piste son est une fin de flux, pas un fichier
//! abîmé. Fixtures synthétiques : image de 40 s, son AAC de 10 s (`ZZ-TEST-son-court`), et MP4 dont le sous-titre
//! intégré finit à 3 s (`ZZ-TEST-sous-titre-court`).
use std::fs::File;
use std::path::PathBuf;

use utsushi_audio::AudioDecoderSession;
use utsushi_ipc::ErrorCode;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

fn open(name: &str, start_us: i64) -> Result<AudioDecoderSession, ErrorCode> {
    AudioDecoderSession::open_track(File::open(fixture(name)).expect("fixture"), start_us, None)
}

/// GIVEN image 40 s et son 10 s WHEN on ouvre à 30 s puis revient à 2 s THEN fin de flux, puis le son joue.
#[test]
fn given_a_position_past_the_end_of_the_sound_when_opened_then_it_ends_and_seeking_back_plays() {
    for name in ["ZZ-TEST-son-court.mp4", "ZZ-TEST-son-court.mkv"] {
        let mut session = open(name, 30_000_000).unwrap_or_else(|code| panic!("{name} : {code:?}"));
        let mut block = Vec::new();
        assert_eq!(session.next_block(&mut block), Ok(None), "{name}");
        session.seek(2_000_000).expect(name);
        let (_, pts) = session.next_block(&mut block).expect(name).expect(name);
        assert!((pts - 2_000_000).abs() < 100_000, "{name} : {pts}");
    }
}

/// GIVEN un sous-titre intégré fini à 3 s WHEN on ouvre à 30 s THEN le son est rendu à cette position.
#[test]
fn given_an_embedded_subtitle_ending_early_when_opened_past_it_then_the_sound_plays() {
    let mut session = open("ZZ-TEST-sous-titre-court.mp4", 30_000_000).expect("ouverture");
    let mut block = Vec::new();
    let (_, pts) = session.next_block(&mut block).expect("bloc").expect("son");
    assert!((pts - 30_000_000).abs() < 100_000, "{pts}");
    session.seek(2_000_000).expect("retour");
    let (_, pts) = session.next_block(&mut block).expect("bloc").expect("son");
    assert!((pts - 2_000_000).abs() < 100_000, "{pts}");
}

/// GIVEN un fichier vraiment abîmé (données coupées après l'en-tête) WHEN on ouvre à une position THEN
/// `CorruptMedia`, comme à l'ouverture au début.
#[test]
fn given_a_truly_corrupt_file_when_opened_at_a_position_then_it_is_still_reported() {
    // En-tête FLAC intact, trames remplacées par des octets qui ne sont pas du FLAC.
    let mut whole = std::fs::read(fixture("ZZ-TEST-s2-sine.flac")).expect("fixture");
    whole.truncate(120);
    whole.resize(8_000, 0x5a);
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("ZZ-TEST-reprise-abime.flac");
    std::fs::write(&path, &whole).expect("écriture");
    for start_us in [0, 1_000_000] {
        let opened = AudioDecoderSession::open_track(File::open(&path).expect("fichier"), start_us, None);
        assert_eq!(opened.err(), Some(ErrorCode::CorruptMedia), "{start_us}");
    }
}

/// Lot D-b : GIVEN un début à passer WHEN on ouvre à cette position THEN aucun bloc de son d'avant elle n'est rendu.
#[test]
fn given_a_start_position_when_opened_there_then_no_sound_block_comes_from_before_it() {
    for name in ["ZZ-TEST-son-court.mp4", "ZZ-TEST-son-court.mkv"] {
        for start_us in [5_000_000, 8_000_000] {
            let mut session = open(name, start_us).unwrap_or_else(|code| panic!("{name} : {code:?}"));
            let mut block = Vec::new();
            while let Some((_, pts)) = session.next_block(&mut block).expect(name) {
                assert!(pts >= start_us, "{name} : bloc à {pts} avant {start_us}");
            }
        }
    }
}
