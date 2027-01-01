//! En-têtes AAC des fichiers AVI : `AudioSpecificConfig` (dans `strf`) et ADTS (dans les chunks).
//!
//! Fonctions pures sur des octets hostiles : aucune allocation, aucune entrée/sortie.

#![forbid(unsafe_code)]
#![deny(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects
)]

use utsushi_ipc::ErrorCode;
use utsushi_ipc::limits::{MAX_AUDIO_SAMPLE_RATE, MIN_AUDIO_SAMPLE_RATE};

/// Trames PCM d'une trame AAC (les trames de 960 sont refusées).
pub(crate) const SAMPLES_PER_FRAME: u64 = 1024;
/// Taille maximale d'un chunk AAC : borne d'une trame ADTS, au-dessus des 6 144 bits par canal d'une trame à 8 canaux.
pub(crate) const MAX_AAC_CHUNK_BYTES: usize = 8 * 1024;
/// Taille maximale d'une configuration `AudioSpecificConfig` retenue.
const MAX_ASC_BYTES: usize = 64;
/// Octets de `HEAACWAVEINFO` (étiquette 0x1610) qui précèdent la configuration.
const HEAAC_INFO_BYTES: usize = 12;

const SAMPLE_RATES: [u32; 13] =
    [96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000, 7_350];

/// Étiquettes `WAVEFORMATEX` de l'AAC : brut ou ADTS (0x00FF), ADTS (0x1600), HE-AAC (0x1610).
pub(crate) fn is_aac_tag(format_tag: u16) -> bool {
    matches!(format_tag, 0x00FF | 0x1600 | 0x1610)
}

/// Configuration d'une piste AAC.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AacConfig {
    asc: [u8; MAX_ASC_BYTES],
    asc_len: usize,
    /// Fréquence du cœur AAC : base des horodatages (1 024 trames par trame AAC).
    pub(crate) sample_rate: u32,
    pub(crate) channels: u8,
}

impl AacConfig {
    pub(crate) fn asc(&self) -> &[u8] {
        self.asc.get(..self.asc_len).unwrap_or_default()
    }
}

/// Ce que dit `strf` d'une piste AAC.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AacStream {
    /// Configuration de `strf`, ou configuration supposée tant que l'en-tête ADTS n'est pas lu.
    pub(crate) config: AacConfig,
    /// Les chunks doivent porter un en-tête ADTS (aucune configuration dans `strf`).
    pub(crate) needs_adts: bool,
    /// Canaux et fréquence de `WAVEFORMATEX`, à recouper avec l'en-tête ADTS.
    wfx_channels: u16,
    wfx_rate: u32,
}

/// Lit la configuration d'une piste AAC ; `extra` est la suite de `WAVEFORMATEX` (`cbSize` octets).
pub(crate) fn parse_strf(format_tag: u16, channels: u16, rate: u32, extra: &[u8]) -> Result<AacStream, ErrorCode> {
    let asc = match format_tag {
        0x00FF if !extra.is_empty() => Some(extra),
        0x00FF | 0x1600 => None,
        0x1610 => {
            let payload_type = match (extra.first(), extra.get(1)) {
                (Some(&low), Some(&high)) if extra.len() >= HEAAC_INFO_BYTES => u16::from_le_bytes([low, high]),
                _ => return Err(ErrorCode::CorruptMedia),
            };
            match payload_type {
                0 => Some(extra.get(HEAAC_INFO_BYTES..).ok_or(ErrorCode::CorruptMedia)?),
                1 => None,
                // ADIF et LATM : non pris en charge.
                _ => return Err(ErrorCode::UnsupportedAudio),
            }
        }
        _ => return Err(ErrorCode::UnsupportedAudio),
    };
    let (config, needs_adts) = match asc {
        Some(asc) => (parse_asc(asc, channels, rate)?, false),
        None => (lc_config(channels, rate)?, true),
    };
    Ok(AacStream { config, needs_adts, wfx_channels: channels, wfx_rate: rate })
}

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn take(&mut self, count: u32) -> Result<u32, ErrorCode> {
        let mut value = 0u32;
        for _ in 0..count {
            let byte = self.data.get(self.pos / 8).ok_or(ErrorCode::CorruptMedia)?;
            let shift = 7usize.saturating_sub(self.pos % 8);
            value = (value << 1) | u32::from((byte >> shift) & 1);
            self.pos = self.pos.saturating_add(1);
        }
        Ok(value)
    }

    fn rate(&mut self) -> Result<u32, ErrorCode> {
        match self.take(4)? {
            15 => self.take(24),
            index => {
                usize::try_from(index).ok().and_then(|i| SAMPLE_RATES.get(i)).copied().ok_or(ErrorCode::CorruptMedia)
            }
        }
    }
}

fn check_rate(rate: u32) -> Result<(), ErrorCode> {
    if (MIN_AUDIO_SAMPLE_RATE..=MAX_AUDIO_SAMPLE_RATE).contains(&rate) { Ok(()) } else { Err(ErrorCode::CorruptMedia) }
}

/// Valide l'`AudioSpecificConfig` et sa cohérence avec `WAVEFORMATEX`.
fn parse_asc(asc: &[u8], wfx_channels: u16, wfx_rate: u32) -> Result<AacConfig, ErrorCode> {
    if asc.len() > MAX_ASC_BYTES {
        return Err(ErrorCode::CorruptMedia);
    }
    let mut bits = Bits { data: asc, pos: 0 };
    let mut object_type = bits.take(5)?;
    if object_type == 31 {
        object_type = 32u32.saturating_add(bits.take(6)?);
    }
    let core_rate = bits.rate()?;
    let channel_config = bits.take(4)?;
    // LC, SBR explicite (HE-AAC) et PS ; PCE (0) et dispositions étendues refusés.
    let channels: u8 = match channel_config {
        1..=6 => u8::try_from(channel_config).map_err(|_| ErrorCode::CorruptMedia)?,
        7 => 8,
        _ => return Err(ErrorCode::UnsupportedAudio),
    };
    let mut output_rate = core_rate;
    match object_type {
        2 => {}
        5 | 29 => {
            output_rate = bits.rate()?;
            if bits.take(5)? != 2 {
                return Err(ErrorCode::UnsupportedAudio);
            }
        }
        _ => return Err(ErrorCode::UnsupportedAudio),
    }
    // `frameLengthFlag` : les trames de 960 échantillons ne sont pas prises en charge.
    if bits.take(1)? != 0 {
        return Err(ErrorCode::UnsupportedAudio);
    }
    // La fréquence de sortie (SBR) part au décodeur : bornée comme celle du cœur.
    check_rate(core_rate)?;
    check_rate(output_rate)?;
    let rate_ok = wfx_rate == core_rate || wfx_rate == output_rate || Some(wfx_rate) == core_rate.checked_mul(2);
    let channels_ok = wfx_channels == u16::from(channels) || (object_type == 29 && channels == 1 && wfx_channels == 2);
    if !rate_ok || !channels_ok {
        return Err(ErrorCode::CorruptMedia);
    }
    let mut stored = [0u8; MAX_ASC_BYTES];
    stored.get_mut(..asc.len()).ok_or(ErrorCode::CorruptMedia)?.copy_from_slice(asc);
    Ok(AacConfig { asc: stored, asc_len: asc.len(), sample_rate: core_rate, channels })
}

/// `AudioSpecificConfig` AAC-LC de deux octets pour une fréquence et des canaux donnés.
fn lc_config(channels: u16, rate: u32) -> Result<AacConfig, ErrorCode> {
    check_rate(rate)?;
    let index = SAMPLE_RATES
        .iter()
        .position(|&r| r == rate)
        .and_then(|i| u8::try_from(i).ok())
        .ok_or(ErrorCode::CorruptMedia)?;
    let (channel_config, channels): (u8, u8) = match channels {
        1..=6 => {
            let c = u8::try_from(channels).map_err(|_| ErrorCode::CorruptMedia)?;
            (c, c)
        }
        8 => (7, 8),
        _ => return Err(ErrorCode::CorruptMedia),
    };
    let mut asc = [0u8; MAX_ASC_BYTES];
    asc.get_mut(..2)
        .ok_or(ErrorCode::CorruptMedia)?
        .copy_from_slice(&[(2 << 3) | (index >> 1), ((index & 1) << 7) | (channel_config << 3)]);
    Ok(AacConfig { asc, asc_len: 2, sample_rate: rate, channels })
}

/// En-tête ADTS d'un chunk qui contient exactement une trame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AdtsHeader {
    pub(crate) header_len: usize,
    rate_index: u8,
    channel_config: u8,
}

/// `None` si `chunk` n'est pas exactement une trame ADTS AAC-LC d'un seul bloc.
pub(crate) fn parse_adts(chunk: &[u8]) -> Option<AdtsHeader> {
    let [b0, b1, b2, b3, b4, b5, b6] = *chunk.first_chunk::<7>()?;
    // Syncword 0xFFF et couche 00.
    if b0 != 0xFF || (b1 & 0xF6) != 0xF0 {
        return None;
    }
    let header_len: usize = if b1 & 1 == 1 { 7 } else { 9 };
    let profile = b2 >> 6;
    let frame_len = (usize::from(b3 & 0x03) << 11) | (usize::from(b4) << 3) | usize::from(b5 >> 5);
    let raw_blocks = b6 & 0x03;
    if profile != 1 || raw_blocks != 0 || frame_len != chunk.len() || frame_len <= header_len {
        return None;
    }
    Some(AdtsHeader { header_len, rate_index: (b2 >> 2) & 0x0F, channel_config: ((b2 & 1) << 2) | (b3 >> 6) })
}

impl AacStream {
    /// Configuration tirée du premier en-tête ADTS, recoupée avec `strf`.
    pub(crate) fn config_from_adts(&self, header: AdtsHeader) -> Result<AacConfig, ErrorCode> {
        let rate = SAMPLE_RATES.get(usize::from(header.rate_index)).copied().ok_or(ErrorCode::CorruptMedia)?;
        let channels: u16 = match header.channel_config {
            0 => return Err(ErrorCode::UnsupportedAudio),
            7 => 8,
            c => u16::from(c),
        };
        // HE-AAC implicite : `strf` peut annoncer le double de la fréquence du cœur.
        let rate_ok = self.wfx_rate == rate || Some(self.wfx_rate) == rate.checked_mul(2);
        if !rate_ok || channels != self.wfx_channels {
            return Err(ErrorCode::CorruptMedia);
        }
        let config = lc_config(channels, rate)?;
        // Configuration présente dans `strf` et en-têtes ADTS : ils doivent s'accorder.
        if !self.needs_adts
            && (config.sample_rate != self.config.sample_rate || config.channels != self.config.channels)
        {
            return Err(ErrorCode::CorruptMedia);
        }
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::{is_aac_tag, parse_adts, parse_strf};

    /// GIVEN n'importe quelle configuration de deux octets et n'importe quel en-tête court WHEN on les lit THEN
    /// aucune panique et jamais de configuration hors bornes.
    #[test]
    fn hostile_headers_never_panic() {
        for value in 0..=u16::MAX {
            let asc = value.to_be_bytes();
            for tag in [0x00FF, 0x1600, 0x1610] {
                if let Ok(stream) = parse_strf(tag, 2, 48_000, &asc) {
                    assert!(stream.config.sample_rate <= 192_000 && stream.config.channels <= 8);
                }
            }
            let mut chunk = [0xFFu8; 16];
            chunk[2..4].copy_from_slice(&asc);
            let _ = parse_adts(&chunk);
        }
        for len in 0..8 {
            assert!(parse_adts(&vec![0xFF; len]).is_none());
        }
        assert!(parse_strf(0x00FF, 2, 48_000, &[0x11; 65]).is_err());
        assert!(!is_aac_tag(0x0055));
    }

    /// `AudioSpecificConfig` HE-AAC stéréo à cœur 24 kHz ; `output` est l'index de fréquence de sortie, suivi de la
    /// fréquence explicite quand il vaut 15.
    #[allow(clippy::arithmetic_side_effects, clippy::expect_used)]
    fn he_aac_asc(output_index: u32, explicit: Option<u32>) -> Vec<u8> {
        let mut fields = vec![(5, 5), (6, 4), (2, 4), (output_index, 4)];
        fields.extend(explicit.map(|rate| (rate, 24)));
        fields.extend([(2, 5), (0, 1)]);
        let (mut bytes, mut used) = (Vec::new(), 0);
        for (value, width) in fields {
            for bit in (0..width).rev() {
                if used % 8 == 0 {
                    bytes.push(0u8);
                }
                *bytes.last_mut().expect("octet") |= u8::from((value >> bit) & 1 == 1) << (7 - used % 8);
                used += 1;
            }
        }
        bytes
    }

    /// GIVEN un HE-AAC dont la fréquence de sortie est hors bornes WHEN on lit `strf` THEN il est refusé ; 24 000 vers
    /// 48 000 est accepté.
    #[test]
    fn he_aac_output_rate_is_bounded() {
        for rate in [0, 16_777_215] {
            assert!(parse_strf(0x00FF, 2, 24_000, &he_aac_asc(15, Some(rate))).is_err(), "sortie {rate}");
        }
        assert!(parse_strf(0x00FF, 2, 48_000, &he_aac_asc(3, None)).is_ok());
    }
}
