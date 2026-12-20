//! Test croisé du lot P.2a : sur toutes les fixtures audio, la règle « lisible » partagée (`utsushi-ipc`) ne
//! contredit jamais le décodeur dans le sens « règle lisible, décodeur refuse » ; et quand la règle dit illisible,
//! le décodeur refuse avec le code qui correspond à la raison.
#![cfg(windows)]
use std::fs::File;
use std::path::PathBuf;

use utsushi_audio::AudioDecoderSession;
use utsushi_ipc::{Codec, ErrorCode, Readability, Unreadable, audio_readability};

fn open(name: &str) -> Result<AudioDecoderSession, ErrorCode> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join(name);
    AudioDecoderSession::open(File::open(path).expect("fixture"), 0)
}

/// (fixture, codec, canaux, fréquence) : valeurs que la sonde donnerait pour ces fichiers synthétiques.
const FIXTURES: &[(&str, Codec, u8, u32)] = &[
    ("ZZ-TEST-s2-sine.flac", Codec::Flac, 2, 48_000),
    ("ZZ-TEST-s2-sine.ogg", Codec::Vorbis, 2, 48_000),
    ("ZZ-TEST-s2-sine.mp3", Codec::Mp3, 2, 48_000),
    ("ZZ-TEST-s2-sine-aac.mp4", Codec::Aac, 2, 48_000),
    ("ZZ-TEST-s2-ac3.mp4", Codec::Ac3, 2, 48_000),
    ("ZZ-TEST-s2-eac3.mp4", Codec::Eac3, 2, 48_000),
    ("ZZ-TEST-lotac3-ac3-51.mkv", Codec::Ac3, 6, 48_000),
    ("ZZ-TEST-lotac3-eac3-51.mkv", Codec::Eac3, 6, 48_000),
    ("ZZ-TEST-lotac3-eac3-stereo.mkv", Codec::Eac3, 2, 48_000),
    ("ZZ-TEST-51.flac", Codec::Flac, 6, 48_000),
    ("ZZ-TEST-71.flac", Codec::Flac, 8, 48_000),
    ("ZZ-TEST-51.m4a", Codec::Aac, 6, 48_000),
    ("ZZ-TEST-s2-aac71.mp4", Codec::Aac, 8, 48_000),
    ("ZZ-TEST-s2-opus.ogg", Codec::Opus, 2, 48_000),
];

#[test]
fn given_every_audio_fixture_when_rule_and_decoder_are_compared_then_they_agree() {
    for &(name, codec, channels, rate) in FIXTURES {
        let verdict = audio_readability(codec, channels, rate);
        let opened = open(name);
        match verdict {
            Readability::Readable => {
                assert!(opened.is_ok(), "{name} : règle lisible, décodeur refuse {:?}", opened.err());
            }
            Readability::Unreadable(reason) => {
                let expected = match reason {
                    Unreadable::SampleRate => ErrorCode::LimitExceeded,
                    Unreadable::Codec | Unreadable::ChannelLayout => ErrorCode::UnsupportedAudio,
                };
                assert_eq!(opened.err(), Some(expected), "{name} : raison {reason:?}");
            }
            Readability::Unknown => panic!("{name} : verdict inconnu inattendu"),
        }
    }
}
