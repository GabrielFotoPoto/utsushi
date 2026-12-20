//! Tests TDD du lot P.2a (`docs/LOT-PISTES-AUDIO.md`) : règle « lisible » unique, partagée par le principal (sonde)
//! et le décodeur audio. Fonction pure, totale, sans état.
use utsushi_ipc::limits::{MAX_AUDIO_SAMPLE_RATE, MIN_AUDIO_SAMPLE_RATE};
use utsushi_ipc::{Codec, Readability, Unreadable, audio_readability, is_supported_channel_count};

const ALL_CODECS: [Codec; 16] = [
    Codec::Unknown,
    Codec::H264,
    Codec::Hevc,
    Codec::Av1,
    Codec::Vp9,
    Codec::Vp8,
    Codec::Mpeg2,
    Codec::Aac,
    Codec::Flac,
    Codec::Vorbis,
    Codec::Opus,
    Codec::Mp3,
    Codec::Pcm,
    Codec::Alac,
    Codec::Ac3,
    Codec::Eac3,
];

/// GIVEN les codecs audio décodés (PCM, FLAC, Vorbis, MP3, AAC, AC-3, E-AC-3) en stéréo 48 kHz THEN lisible.
#[test]
fn given_decoded_codecs_in_stereo_when_evaluated_then_readable() {
    for codec in [Codec::Pcm, Codec::Flac, Codec::Vorbis, Codec::Mp3, Codec::Aac, Codec::Ac3, Codec::Eac3] {
        assert_eq!(audio_readability(codec, 2, 48_000), Readability::Readable, "{codec:?}");
    }
}

/// GIVEN Opus, ALAC, un codec vidéo ou inconnu THEN illisible (codec), quel que soit le reste.
#[test]
fn given_codecs_without_decoder_when_evaluated_then_unreadable_codec() {
    for codec in [Codec::Opus, Codec::Alac, Codec::H264, Codec::Hevc, Codec::Av1, Codec::Mpeg2, Codec::Unknown] {
        assert_eq!(audio_readability(codec, 2, 48_000), Readability::Unreadable(Unreadable::Codec), "{codec:?}");
        assert_eq!(audio_readability(codec, 0, 0), Readability::Unreadable(Unreadable::Codec), "{codec:?}");
    }
}

/// GIVEN des canaux 1, 2, 6, 8 THEN lisible ; 3, 4, 5, 7 THEN illisible (disposition) ; 0 THEN inconnu.
#[test]
fn given_channel_counts_when_evaluated_then_layout_rule_of_the_downmix() {
    for ch in [1u8, 2, 6, 8] {
        assert_eq!(audio_readability(Codec::Flac, ch, 48_000), Readability::Readable, "{ch}");
        assert!(is_supported_channel_count(ch));
    }
    for ch in [3u8, 4, 5, 7, 9, 255] {
        assert_eq!(audio_readability(Codec::Flac, ch, 48_000), Readability::Unreadable(Unreadable::ChannelLayout));
        assert!(!is_supported_channel_count(ch));
    }
    assert_eq!(audio_readability(Codec::Flac, 0, 48_000), Readability::Unknown);
    assert!(!is_supported_channel_count(0));
}

/// GIVEN de l'AAC 7.1 (8 canaux) THEN illisible : le décodeur AAC ne sort que 1, 2 ou 6 canaux.
#[test]
fn given_aac_71_when_evaluated_then_unreadable_layout() {
    assert_eq!(audio_readability(Codec::Aac, 8, 48_000), Readability::Unreadable(Unreadable::ChannelLayout));
    assert_eq!(audio_readability(Codec::Aac, 6, 48_000), Readability::Readable);
}

/// GIVEN une fréquence connue hors bornes THEN illisible ; 0 THEN inconnu ; bornes incluses THEN lisible.
#[test]
fn given_sample_rates_when_evaluated_then_bounds_apply() {
    assert_eq!(audio_readability(Codec::Mp3, 2, MIN_AUDIO_SAMPLE_RATE), Readability::Readable);
    assert_eq!(audio_readability(Codec::Mp3, 2, MAX_AUDIO_SAMPLE_RATE), Readability::Readable);
    assert_eq!(
        audio_readability(Codec::Mp3, 2, MIN_AUDIO_SAMPLE_RATE - 1),
        Readability::Unreadable(Unreadable::SampleRate)
    );
    assert_eq!(
        audio_readability(Codec::Mp3, 2, MAX_AUDIO_SAMPLE_RATE + 1),
        Readability::Unreadable(Unreadable::SampleRate)
    );
    assert_eq!(audio_readability(Codec::Mp3, 2, u32::MAX), Readability::Unreadable(Unreadable::SampleRate));
    assert_eq!(audio_readability(Codec::Mp3, 2, 0), Readability::Unknown);
    assert_eq!(audio_readability(Codec::Mp3, 0, 0), Readability::Unknown);
}

/// Hostile : sonde forgée sur toutes les combinaisons de codecs, de canaux 0..=255 et de fréquences aux bornes
/// THEN jamais de panique, jamais « lisible » hors bornes de fréquence ou de disposition.
#[test]
fn given_forged_probe_values_when_evaluated_on_all_combinations_then_never_readable_out_of_bounds() {
    let rates = [
        0,
        1,
        MIN_AUDIO_SAMPLE_RATE - 1,
        MIN_AUDIO_SAMPLE_RATE,
        48_000,
        MAX_AUDIO_SAMPLE_RATE,
        MAX_AUDIO_SAMPLE_RATE + 1,
        u32::MAX,
    ];
    for codec in ALL_CODECS {
        for ch in 0..=255u8 {
            for rate in rates {
                if audio_readability(codec, ch, rate) == Readability::Readable {
                    assert!(is_supported_channel_count(ch), "{codec:?} {ch} {rate}");
                    assert!((MIN_AUDIO_SAMPLE_RATE..=MAX_AUDIO_SAMPLE_RATE).contains(&rate), "{codec:?} {ch} {rate}");
                }
            }
        }
    }
}
