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
