//! Règle « lisible » unique pour une piste audio : un même verdict pour le principal (qui lit la sonde) et pour le
//! décodeur audio confiné (qui lit les paramètres du conteneur). Fonction pure, totale, sans état ni entrée/sortie.
//!
//! Le décodeur reste l'autorité : des refus ne se voient que dans le flux (AAC en PCE, HE-AAC multicanal, flux
//! corrompu) et sont constatés à l'ouverture. Une valeur forgée (sonde d'un processus compromis) peut au pire faire
//! barrer une piste à tort ou ne pas la barrer, jamais contourner le décodeur.
use crate::limits::{MAX_AUDIO_SAMPLE_RATE, MIN_AUDIO_SAMPLE_RATE};
use crate::message::Codec;

/// Verdict de la règle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readability {
    Readable,
    Unreadable(Unreadable),
    /// Canaux ou fréquence inconnus (0) : on n'écarte pas à tort.
    Unknown,
}

/// Raison d'un verdict « illisible ».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unreadable {
    /// Pas de décodeur pour ce codec (Opus, ALAC, codec vidéo ou inconnu).
    Codec,
    /// Fréquence connue hors de `MIN_AUDIO_SAMPLE_RATE..=MAX_AUDIO_SAMPLE_RATE`.
    SampleRate,
    /// Disposition de canaux non prise en charge (3, 4, 5, 7, plus de 8 ; AAC en 7.1).
    ChannelLayout,
}

/// Dispositions prises en charge par le downmix : mono, stéréo, 5.1, 7.1 (3, 4, 5 et 7 canaux refusés).
pub fn is_supported_channel_count(channels: u8) -> bool {
    matches!(channels, 1 | 2 | 6 | 8)
}

/// Verdict pour une piste de codec `codec`, `channels` canaux et `sample_rate` Hz (`0` = inconnu).
pub fn audio_readability(codec: Codec, channels: u8, sample_rate: u32) -> Readability {
    if !matches!(codec, Codec::Pcm | Codec::Flac | Codec::Vorbis | Codec::Mp3 | Codec::Aac | Codec::Ac3 | Codec::Eac3) {
        return Readability::Unreadable(Unreadable::Codec);
    }
    if sample_rate != 0 && !(MIN_AUDIO_SAMPLE_RATE..=MAX_AUDIO_SAMPLE_RATE).contains(&sample_rate) {
        return Readability::Unreadable(Unreadable::SampleRate);
    }
    if channels != 0 {
        // Le décodeur AAC (Media Foundation) ne sort que 1, 2 ou 6 canaux.
        let layout_ok = is_supported_channel_count(channels) && !(codec == Codec::Aac && channels == 8);
        if !layout_ok {
            return Readability::Unreadable(Unreadable::ChannelLayout);
        }
    }
    if channels == 0 || sample_rate == 0 { Readability::Unknown } else { Readability::Readable }
}
