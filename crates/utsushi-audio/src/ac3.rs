//! Décodage AC-3 / E-AC-3 (lot AC-3, `docs/LOT-AC3.md`) par la crate `oxideav-ac3` (MIT, Rust pur, épinglée sur un
//! fork miroir figé du dépôt, voir `Cargo.toml` et `deny.toml`).
//!
//! Exécuté uniquement dans le fils confiné AppContainer. Garde-fous posés autour d'un décodeur non bit-exact :
//! - un seul paquet du conteneur à la fois, plafonné à `MAX_AC3_PACKET_BYTES` (mémoire bornée sur flux hostile) ;
//! - fréquence d'échantillonnage lue dans l'en-tête de la trame (le décodeur n'en annonce pas par trame) : un
//!   changement en cours de flux est refusé (`CorruptMedia`) ;
//! - nombre de canaux figé à la première trame décodée, tout changement ultérieur est refusé ;
//! - 7.1 remis dans l'ordre WAVE attendu par `downmix.rs` ; 7.1 décodé sur 6 canaux (sous-flux dépendant ignoré) :
//!   chemin 5.1 ; Atmos (JOC) jamais activé : seul le cœur 5.1 est lu.
#![forbid(unsafe_code)]

use oxideav_core::{CodecId, CodecParameters, CodecRegistry, Decoder, Error, Frame, Packet, SampleFormat, TimeBase};
use utsushi_ipc::ErrorCode;
use utsushi_ipc::limits::MAX_AUDIO_CHANNELS;

/// Plafond d'un paquet AC-3 / E-AC-3 : une trame fait au plus 3 840 octets (AC-3) ou 4 096 octets (E-AC-3), avec un
/// éventuel sous-flux dépendant ; 16 Kio laisse de la marge et borne la mémoire du décodeur (~20 x la taille du paquet).
pub const MAX_AC3_PACKET_BYTES: usize = 16 * 1024;

/// Plafond d'échantillons f32 produits par un paquet (garde-fou après décodage).
const MAX_OUTPUT_SAMPLES_PER_PACKET: usize = 8 * 1536 * 8 * 2;

/// Nombre maximal de sorties du décodeur lues pour un seul paquet (trames audio ou non) : une trame AC-3 / E-AC-3
/// donne au plus 6 blocs ; 64 laisse de la marge et interdit toute boucle sans fin si le décodeur émet des
/// évènements non audio.
pub const MAX_OUTPUTS_PER_PACKET: usize = 64;

/// Échec de décodage d'un paquet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ac3Error {
    /// Paquet illisible : ignoré par la session, qui échoue après plusieurs paquets consécutifs.
    Recoverable,
    /// La fréquence ou le nombre de canaux a changé en cours de flux : la session s'arrête en `CorruptMedia`.
    StreamChanged,
    /// Erreur typée qui arrête la session telle quelle.
    Fatal(ErrorCode),
}

/// Décodeur AC-3 / E-AC-3 d'une session.
pub struct Ac3Decoder {
    inner: Box<dyn Decoder>,
    sample_rate: u32,
    /// Figé à la première trame décodée.
    channels: Option<u8>,
}

impl Ac3Decoder {
    pub fn new(eac3: bool, sample_rate: u32, _declared_channels: u8) -> Result<Self, ErrorCode> {
        let mut params = CodecParameters::audio(CodecId::new(if eac3 { "eac3" } else { "ac3" }));
        params.sample_format = Some(SampleFormat::F32);
        let mut registry = CodecRegistry::new();
        oxideav_ac3::register_codecs(&mut registry);
        let inner = registry.first_decoder(&params).map_err(|_| ErrorCode::UnsupportedAudio)?;
        Ok(Self::from_decoder(inner, sample_rate))
    }

    /// Enveloppe un décodeur déjà construit (tests avec un décodeur factice).
    #[doc(hidden)]
    pub fn from_decoder(inner: Box<dyn Decoder>, sample_rate: u32) -> Self {
        Self { inner, sample_rate, channels: None }
    }

    /// Nombre de canaux de sortie (connu après la première trame décodée).
    pub fn channels(&self) -> Option<u8> {
        self.channels
    }

    pub fn reset(&mut self) {
        let _ = self.inner.reset();
    }

    /// Décode un paquet du conteneur vers du PCM f32 entrelacé en ordre WAVE, ajouté à `out`.
    pub fn decode_packet(&mut self, data: &[u8], out: &mut Vec<f32>) -> Result<(), Ac3Error> {
        if data.len() > MAX_AC3_PACKET_BYTES {
            return Err(Ac3Error::Fatal(ErrorCode::LimitExceeded));
        }
        match packet_sample_rate(data) {
            Some(rate) if rate == self.sample_rate => {}
            Some(_) => return Err(Ac3Error::StreamChanged),
            None => return Err(Ac3Error::Recoverable),
        }
        let packet = Packet::new(0, TimeBase::new(1, i64::from(self.sample_rate)), data.to_vec());
        self.inner.send_packet(&packet).map_err(|_| Ac3Error::Recoverable)?;
        let start = out.len();
        for _ in 0..MAX_OUTPUTS_PER_PACKET {
            match self.inner.receive_frame() {
                Ok(Frame::Audio(frame)) => self.append_frame(&frame, out)?,
                Ok(_) => {}
                Err(Error::NeedMore | Error::Eof) => return Ok(()),
                Err(_) => return Err(Ac3Error::Recoverable),
            }
            if out.len() - start > MAX_OUTPUT_SAMPLES_PER_PACKET {
                return Err(Ac3Error::Fatal(ErrorCode::LimitExceeded));
            }
        }
        Err(Ac3Error::Fatal(ErrorCode::LimitExceeded))
    }

    fn append_frame(&mut self, frame: &oxideav_core::AudioFrame, out: &mut Vec<f32>) -> Result<(), Ac3Error> {
        let samples = frame.samples as usize;
        let bytes = frame.data.first().ok_or(Ac3Error::Recoverable)?;
        if samples == 0 || bytes.is_empty() || bytes.len() % (4 * samples) != 0 {
            return Err(Ac3Error::Recoverable);
        }
        let channels =
            u8::try_from(bytes.len() / 4 / samples).map_err(|_| Ac3Error::Fatal(ErrorCode::UnsupportedAudio))?;
        let locked = match self.channels {
            Some(locked) => locked,
            None => {
                let negotiated = negotiate_channels(channels, channels).map_err(Ac3Error::Fatal)?;
                self.channels = Some(negotiated);
                negotiated
            }
        };
        if channels != locked {
            return Err(Ac3Error::StreamChanged);
        }
        let first = out.len();
        out.extend(bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)));
        if out[first..].iter().any(|s| !s.is_finite()) {
            out.truncate(first);
            return Err(Ac3Error::Recoverable);
        }
        if channels == 8 {
            remap_71_to_wave(&mut out[first..]);
        }
        Ok(())
    }
}

/// Résout le nombre de canaux : celui que le décodeur produit réellement prime sur celui que le conteneur déclare
/// (un 7.1 dont le sous-flux dépendant est ignoré sort en 6 canaux et suit le chemin 5.1). Refus typé hors
/// mono, stéréo, 5.1, 7.1.
pub fn negotiate_channels(_declared: u8, decoded: u8) -> Result<u8, ErrorCode> {
    if decoded == 0 || decoded > MAX_AUDIO_CHANNELS || !crate::downmix::is_supported_channel_count(decoded) {
        return Err(ErrorCode::UnsupportedAudio);
    }
    Ok(decoded)
}

/// Ordre 7.1 du décodeur (FL FC FR SL SR LFE BL BR) vers l'ordre WAVE (FL FR FC LFE BL BR SL SR), par trame.
pub fn remap_71_to_wave(samples: &mut [f32]) {
    for f in samples.as_chunks_mut::<8>().0 {
        let src = *f;
        *f = [src[0], src[2], src[1], src[5], src[6], src[7], src[3], src[4]];
    }
}

/// Fréquence d'échantillonnage (Hz) annoncée par la première trame du paquet, `None` si l'en-tête est absent ou
/// réservé. AC-3 : fscod puis décalage des `bsid` 9 et 10 ; E-AC-3 (`bsid` > 10) : fscod, ou fscod2 si fscod = 3.
pub fn packet_sample_rate(data: &[u8]) -> Option<u32> {
    if data.len() < 6 || data[0] != 0x0B || data[1] != 0x77 {
        return None;
    }
    let bsid = data[5] >> 3;
    let fscod = data[4] >> 6;
    let base = match fscod {
        0 => 48_000,
        1 => 44_100,
        2 => 32_000,
        _ if bsid > 10 => match (data[4] >> 4) & 0x03 {
            0 => return Some(24_000),
            1 => return Some(22_050),
            2 => return Some(16_000),
            _ => return None,
        },
        _ => return None,
    };
    if bsid > 10 { Some(base) } else { Some(base >> bsid.saturating_sub(8)) }
}
