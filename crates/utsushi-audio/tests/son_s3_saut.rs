//! Lot son S.3a : un saut dans le fichier doit marcher aussi après la fin du flux (relecture, retour en arrière).
//! Régression trouvée en branchant le son : le lecteur MP4 de Symphonia ne se repositionne plus une fois le fichier
//! lu jusqu'au bout (`isomp4: no atom pending read`).
#![cfg(windows)]

use std::fs::File;
use std::path::PathBuf;

use utsushi_audio::AudioDecoderSession;

fn fixture(name: &str) -> File {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join(name);
    File::open(&path).unwrap_or_else(|e| panic!("fixture {name} : {e}"))
}

fn read_to_the_end(session: &mut AudioDecoderSession) -> usize {
    let mut out = Vec::new();
    let mut blocks = 0;
    while let Ok(Some(_)) = session.next_block(&mut out) {
        blocks += 1;
    }
    blocks
}

#[test]
fn given_a_stream_read_to_the_end_when_seeking_back_then_decoding_resumes_at_the_target_for_every_container() {
    for name in ["ZZ-TEST-s2-sine-aac.mp4", "ZZ-TEST-s2-sine.flac", "ZZ-TEST-s2-sine.mp3", "ZZ-TEST-s2-sine.ogg"] {
        let mut session = AudioDecoderSession::open(fixture(name), 0).unwrap_or_else(|e| panic!("{name} : {e:?}"));
        let first_pass = read_to_the_end(&mut session);
        assert!(first_pass > 0, "{name} : rien décodé");

        session.seek(100_000).unwrap_or_else(|e| panic!("{name} : saut refusé {e:?}"));
        let mut out = Vec::new();
        let (frames, pts_us) = session
            .next_block(&mut out)
            .unwrap_or_else(|e| panic!("{name} : lecture après le saut {e:?}"))
            .unwrap_or_else(|| panic!("{name} : flux vide après le saut"));
        assert!(frames > 0, "{name}");
        assert_eq!(pts_us, 100_000, "{name} : le bloc doit porter la cible du saut");
        // Le premier bloc d'un MP3 est encore en amorçage : le signal doit être là dans les blocs qui suivent.
        let mut loud = out.iter().any(|s| s.abs() > 0.1);
        for _ in 0..4 {
            if let Ok(Some(_)) = session.next_block(&mut out) {
                loud |= out.iter().any(|s| s.abs() > 0.1);
            }
        }
        assert!(loud, "{name} : le son après le saut est muet");
        // Une seconde passe complète : le saut ne laisse pas le lecteur dans un état à demi lu.
        assert!(read_to_the_end(&mut session) > 0, "{name} : fin de fichier non atteinte après le saut");
    }
}
