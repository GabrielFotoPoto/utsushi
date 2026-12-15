//! Conversion `avcC` (H.264) et `hvcC` (HEVC) vers flux élémentaire Annex B (sous-lot F.2a).
//! Zéro `unsafe`, zéro panique : chaque taille (bloc `CodecPrivate`, préfixe NALU de 1, 2 ou 4 octets,
//! taille de sortie Annex B) est vérifiée contre les bornes avant toute allocation.

use utsushi_ipc::Codec;
use utsushi_ipc::ErrorCode;
use utsushi_ipc::packet::{MAX_CODEC_PRIVATE_LEN, MAX_VIDEO_PACKET_LEN};

use crate::error::Fail;

/// Code de départ Annex B sur 4 octets.
const START_CODE: [u8; 4] = [0x00, 0x00, 0x00, 0x01];

/// Configuration extraite de `avcC` ou `hvcC`, prête à être injectée en Annex B.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodecConfig {
    pub codec: Codec,
    /// Longueur en octets du préfixe de taille NALU dans les paquets (1, 2 ou 4).
    pub nal_length_size: usize,
    /// Jeux de paramètres (SPS/PPS pour H.264 ; VPS/SPS/PPS pour HEVC) déjà formatés en Annex B.
    pub parameter_sets_annexb: Vec<u8>,
}

impl CodecConfig {
    /// Analyse `codec_private` (`avcC` pour H.264, `hvcC` pour HEVC) avec bornes strictes (<= 64 Kio).
    pub fn parse(codec: Codec, codec_private: &[u8]) -> Result<CodecConfig, Fail> {
        if codec_private.len() > MAX_CODEC_PRIVATE_LEN {
            return Err(Fail::new(ErrorCode::LimitExceeded, "codec_private limit"));
        }
        match codec {
            Codec::H264 => parse_avcc(codec_private),
            Codec::Hevc => parse_hvcc(codec_private),
            _ => Err(Fail::new(ErrorCode::UnsupportedFormat, "codec_private unsupported codec")),
        }
    }
}

/// Analyse un bloc `avcC` (ISO/IEC 14496-15) et produit les SPS/PPS en Annex B.
pub fn parse_avcc(data: &[u8]) -> Result<CodecConfig, Fail> {
    if data.len() > MAX_CODEC_PRIVATE_LEN {
        return Err(Fail::new(ErrorCode::LimitExceeded, "avcC limit"));
    }
    if data.len() < 7 {
        return Err(Fail::new(ErrorCode::CorruptMedia, "avcC too short"));
    }
    if *data.first().ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "avcC empty"))? != 1 {
        return Err(Fail::new(ErrorCode::CorruptMedia, "avcC version"));
    }
    let length_size_minus_one =
        usize::from(*data.get(4).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "avcC truncated"))? & 0x03);
    let nal_length_size = length_size_minus_one + 1;
    if !matches!(nal_length_size, 1 | 2 | 4) {
        return Err(Fail::new(ErrorCode::CorruptMedia, "avcC nal_length_size"));
    }

    let mut pos = 5usize;
    let num_sps = usize::from(*data.get(pos).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "avcC num_sps"))? & 0x1F);
    pos += 1;

    let mut annexb = Vec::new();
    for _ in 0..num_sps {
        let len = usize::from(read_be_u16(data, &mut pos)?);
        let slice = take_slice(data, &mut pos, len)?;
        push_nal(&mut annexb, slice, MAX_CODEC_PRIVATE_LEN)?;
    }

    let num_pps = usize::from(*data.get(pos).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "avcC num_pps"))?);
    pos += 1;
    for _ in 0..num_pps {
        let len = usize::from(read_be_u16(data, &mut pos)?);
        let slice = take_slice(data, &mut pos, len)?;
        push_nal(&mut annexb, slice, MAX_CODEC_PRIVATE_LEN)?;
    }

    if annexb.is_empty() {
        return Err(Fail::new(ErrorCode::CorruptMedia, "avcC no parameter sets"));
    }
    Ok(CodecConfig { codec: Codec::H264, nal_length_size, parameter_sets_annexb: annexb })
}

/// Analyse un bloc `hvcC` (ISO/IEC 14496-15) et produit les VPS/SPS/PPS en Annex B.
pub fn parse_hvcc(data: &[u8]) -> Result<CodecConfig, Fail> {
    if data.len() > MAX_CODEC_PRIVATE_LEN {
        return Err(Fail::new(ErrorCode::LimitExceeded, "hvcC limit"));
    }
    if data.len() < 23 {
        return Err(Fail::new(ErrorCode::CorruptMedia, "hvcC too short"));
    }
    let length_size_minus_one =
        usize::from(*data.get(21).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "hvcC truncated"))? & 0x03);
    let nal_length_size = length_size_minus_one + 1;
    if !matches!(nal_length_size, 1 | 2 | 4) {
        return Err(Fail::new(ErrorCode::CorruptMedia, "hvcC nal_length_size"));
    }

    let num_arrays = usize::from(*data.get(22).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "hvcC num_arrays"))?);
    let mut pos = 23usize;
    let mut annexb = Vec::new();

    for _ in 0..num_arrays {
        let _header = *data.get(pos).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "hvcC array header"))?;
        pos += 1;
        let num_nalus = usize::from(read_be_u16(data, &mut pos)?);
        for _ in 0..num_nalus {
            let len = usize::from(read_be_u16(data, &mut pos)?);
            let slice = take_slice(data, &mut pos, len)?;
            push_nal(&mut annexb, slice, MAX_CODEC_PRIVATE_LEN)?;
        }
    }

    if annexb.is_empty() {
        return Err(Fail::new(ErrorCode::CorruptMedia, "hvcC no parameter sets"));
    }
    Ok(CodecConfig { codec: Codec::Hevc, nal_length_size, parameter_sets_annexb: annexb })
}

/// Convertit un paquet length-prefixed (`avcC`/`hvcC`) en Annex B.
/// Valide intégralement les préfixes de longueur NALU et calcule la taille finale avant toute allocation.
/// Si `prepend_params` est vrai (démarrage, image clé ou après seek), préfixe par les SPS/PPS/VPS.
pub fn packet_to_annexb(config: &CodecConfig, packet: &[u8], prepend_params: bool) -> Result<Vec<u8>, Fail> {
    if packet.len() > MAX_VIDEO_PACKET_LEN {
        return Err(Fail::new(ErrorCode::LimitExceeded, "packet limit"));
    }
    if !matches!(config.nal_length_size, 1 | 2 | 4) {
        return Err(Fail::new(ErrorCode::CorruptMedia, "invalid nal_length_size"));
    }

    // Passe 1 : validation complète de chaque longueur NALU et calcul de la taille de sortie avant allocation.
    let mut total_len = if prepend_params { config.parameter_sets_annexb.len() } else { 0 };
    let mut pos = 0usize;
    let n = config.nal_length_size;
    while pos < packet.len() {
        let nal_len = read_nal_length(packet, pos, n)?;
        pos = pos.checked_add(n).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "nal pos overflow"))?;
        let end = pos.checked_add(nal_len).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "nal end overflow"))?;
        if end > packet.len() {
            return Err(Fail::new(ErrorCode::CorruptMedia, "nal length exceeds packet"));
        }
        if nal_len > 0 {
            total_len = total_len
                .checked_add(START_CODE.len())
                .and_then(|v| v.checked_add(nal_len))
                .ok_or_else(|| Fail::new(ErrorCode::LimitExceeded, "annexb size overflow"))?;
            if total_len > MAX_VIDEO_PACKET_LEN {
                return Err(Fail::new(ErrorCode::LimitExceeded, "annexb output limit"));
            }
        }
        pos = end;
    }

    if total_len == 0 {
        return Err(Fail::new(ErrorCode::CorruptMedia, "empty annexb packet"));
    }

    // Passe 2 : allocation exacte et copie.
    let mut out = Vec::with_capacity(total_len);
    if prepend_params {
        out.extend_from_slice(&config.parameter_sets_annexb);
    }
    pos = 0;
    while pos < packet.len() {
        let nal_len = read_nal_length(packet, pos, n)?;
        pos += n;
        let end = pos + nal_len;
        if nal_len > 0 {
            out.extend_from_slice(&START_CODE);
            if let Some(nal) = packet.get(pos..end) {
                out.extend_from_slice(nal);
            } else {
                return Err(Fail::new(ErrorCode::CorruptMedia, "nal slice out of bounds"));
            }
        }
        pos = end;
    }
    Ok(out)
}

fn read_nal_length(packet: &[u8], pos: usize, n: usize) -> Result<usize, Fail> {
    if packet.len().saturating_sub(pos) < n {
        return Err(Fail::new(ErrorCode::CorruptMedia, "truncated nal length prefix"));
    }
    match n {
        1 => Ok(usize::from(*packet.get(pos).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "nal len 1"))?)),
        2 => {
            let b0 = *packet.get(pos).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "nal len 2"))?;
            let b1 = *packet.get(pos + 1).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "nal len 2"))?;
            Ok(usize::from(u16::from_be_bytes([b0, b1])))
        }
        4 => {
            let b0 = *packet.get(pos).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "nal len 4"))?;
            let b1 = *packet.get(pos + 1).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "nal len 4"))?;
            let b2 = *packet.get(pos + 2).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "nal len 4"))?;
            let b3 = *packet.get(pos + 3).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "nal len 4"))?;
            Ok(u32::from_be_bytes([b0, b1, b2, b3]) as usize)
        }
        _ => Err(Fail::new(ErrorCode::CorruptMedia, "unsupported nal_length_size")),
    }
}

fn push_nal(out: &mut Vec<u8>, nal: &[u8], max_bytes: usize) -> Result<(), Fail> {
    let next_len = out
        .len()
        .checked_add(START_CODE.len())
        .and_then(|v| v.checked_add(nal.len()))
        .ok_or_else(|| Fail::new(ErrorCode::LimitExceeded, "annexb overflow"))?;
    if next_len > max_bytes {
        return Err(Fail::new(ErrorCode::LimitExceeded, "annexb limit"));
    }
    out.extend_from_slice(&START_CODE);
    out.extend_from_slice(nal);
    Ok(())
}

fn read_be_u16(data: &[u8], pos: &mut usize) -> Result<u16, Fail> {
    let b0 = *data.get(*pos).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "u16 truncated"))?;
    let next = pos.checked_add(1).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "u16 overflow"))?;
    let b1 = *data.get(next).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "u16 truncated"))?;
    *pos = pos.checked_add(2).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "u16 overflow"))?;
    Ok(u16::from_be_bytes([b0, b1]))
}

fn take_slice<'a>(data: &'a [u8], pos: &mut usize, len: usize) -> Result<&'a [u8], Fail> {
    let end = pos.checked_add(len).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "slice overflow"))?;
    let slice = data.get(*pos..end).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "slice out of bounds"))?;
    *pos = end;
    Ok(slice)
}
