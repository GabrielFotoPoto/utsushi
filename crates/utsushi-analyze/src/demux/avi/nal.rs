//! Unités NAL H.264 des images d'un AVI : Annex B ou préfixées par leur longueur.

#![deny(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects
)]

use utsushi_ipc::Codec;
use utsushi_ipc::h264::{avcc_sps_formats, sps_format};
use utsushi_ipc::packet::nal_length_size_from_codec_private;

use super::{DemuxError, Result};
use crate::limits::{MAX_CODEC_PRIVATE_BYTES, MAX_VIDEO_PACKET_BYTES};

pub(super) const NAL_SLICE: u8 = 1;
pub(super) const NAL_IDR: u8 = 5;
pub(super) const NAL_SPS: u8 = 7;
pub(super) const NAL_PPS: u8 = 8;

pub(super) fn nal_type(nal: &[u8]) -> u8 {
    nal.first().map_or(0, |header| header & 0x1F)
}

/// Comment les unités sont séparées dans les images du fichier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NalFormat {
    AnnexB,
    /// Chaque unité est précédée de sa longueur, sur ce nombre d'octets.
    Prefixed(usize),
}

impl NalFormat {
    pub(super) fn nals(self, data: &[u8]) -> Vec<&[u8]> {
        match self {
            NalFormat::AnnexB => annexb_nals(data),
            NalFormat::Prefixed(size) => prefixed_nals(data, size),
        }
    }

    /// Octets des longueurs dans les paquets envoyés au décodeur.
    pub(super) fn length_size(self) -> usize {
        match self {
            NalFormat::AnnexB => 4,
            NalFormat::Prefixed(size) => size,
        }
    }
}

pub(super) fn is_avcc(extra: &[u8]) -> bool {
    extra.first() == Some(&1) && avcc_sps_formats(extra).is_ok_and(|sps| !sps.is_empty())
}

/// Un SPS lisible, ou un PPS : des données quelconques peuvent en avoir l'en-tête.
pub(super) fn is_parameter_set(nal: &[u8]) -> bool {
    match nal_type(nal) {
        // Son en-tête, son profil, ses contraintes et son niveau vont dans l'`avcC`.
        NAL_SPS => nal.len() >= 4 && sps_format(nal).is_ok(),
        NAL_PPS => nal.first().is_some_and(|header| header & 0x80 == 0),
        _ => false,
    }
}

/// Un `avcC` peut accompagner des images en Annex B : la première image tranche.
pub(super) fn with_avcc(mut extra: Vec<u8>, image: &[u8]) -> Result<(Vec<u8>, NalFormat)> {
    let size = nal_length_size_from_codec_private(Codec::H264, &extra).ok_or(DemuxError::MalformedData)?;
    // Un code de départ peut suivre des zéros de bourrage.
    let zeros = image.iter().take_while(|byte| **byte == 0).count();
    let start_code = zeros >= 2 && image.get(zeros) == Some(&1);
    // Une longueur de 256 à 511 octets ressemble à un code de départ.
    if !start_code || lengths_add_up(image, size) {
        return Ok((extra, NalFormat::Prefixed(size)));
    }
    // Les images converties ont des longueurs de 4 octets.
    if let Some(length_size) = extra.get_mut(4) {
        *length_size |= 3;
    }
    Ok((extra, NalFormat::AnnexB))
}

/// Les unités d'un flux Annex B, sans code de départ ni zéros de bourrage.
pub(super) fn annexb_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    let mut start = None;
    let mut pos = 0usize;
    let close = |nals: &mut Vec<_>, start: Option<usize>, end: usize| {
        if let Some(mut nal) = start.and_then(|start| data.get(start..end)) {
            while let [head @ .., 0] = nal {
                nal = head;
            }
            if !nal.is_empty() {
                nals.push(nal);
            }
        }
    };
    while let Some(window) = data.get(pos..pos.saturating_add(3)) {
        if window == [0, 0, 1] {
            close(&mut nals, start, pos);
            pos = pos.saturating_add(3);
            start = Some(pos);
        } else {
            pos = pos.saturating_add(1);
        }
    }
    close(&mut nals, start, data.len());
    nals
}

/// La longueur annoncée au début de `data`, et ce qui la suit.
pub(super) fn split_length(data: &[u8], size: usize) -> Option<(usize, &[u8])> {
    let (prefix, rest) = data.split_at_checked(size)?;
    let len = prefix.iter().fold(0usize, |len, byte| len.saturating_mul(256).saturating_add(usize::from(*byte)));
    Some((len, rest))
}

/// Les unités préfixées par des longueurs de `size` octets, la dernière coupée si `data` l'est.
pub(super) fn prefixed_nals(mut data: &[u8], size: usize) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    while let Some((len, rest)) = split_length(data, size) {
        let (nal, rest) = rest.split_at_checked(len).unwrap_or((rest, &[]));
        if !nal.is_empty() {
            nals.push(nal);
        }
        data = rest;
    }
    nals
}

/// Les longueurs mènent-elles à la fin de l'image, à quelques zéros de bourrage près ?
fn lengths_add_up(mut data: &[u8], size: usize) -> bool {
    while let Some(rest) = split_length(data, size).and_then(|(len, rest)| rest.get(len..)) {
        data = rest;
    }
    data.len() < size && data.iter().all(|byte| *byte == 0)
}

/// Un paquet, avec des longueurs de `size` octets.
pub(super) fn length_prefixed(nals: &[&[u8]], size: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for nal in nals {
        let len = nal.len().to_be_bytes();
        let (excess, len) = len.split_last_chunk::<4>().ok_or(DemuxError::PacketTooLarge)?;
        let (high, len) = len.split_at_checked(4usize.saturating_sub(size)).ok_or(DemuxError::PacketTooLarge)?;
        if excess.iter().chain(high).any(|byte| *byte != 0) {
            return Err(DemuxError::PacketTooLarge);
        }
        out.extend_from_slice(len);
        out.extend_from_slice(nal);
    }
    if out.is_empty() {
        return Err(DemuxError::MalformedData);
    }
    if out.len() > MAX_VIDEO_PACKET_BYTES {
        return Err(DemuxError::PacketTooLarge);
    }
    Ok(out)
}

/// Bloc `avcC` construit avec les jeux de paramètres trouvés dans le flux, préfixes de 4 octets.
pub(super) fn avcc_from(nals: &[&[u8]]) -> Result<Vec<u8>> {
    let of = |kind: u8, max: usize| {
        let mut found: Vec<&[u8]> = Vec::new();
        for nal in nals.iter().filter(|nal| nal_type(nal) == kind && is_parameter_set(nal)) {
            if !found.contains(nal) && found.len() < max {
                found.push(nal);
            }
        }
        found
    };
    let (sps, pps) = (of(NAL_SPS, 31), of(NAL_PPS, 255));
    let Some([_, profile, constraints, level, ..]) = sps.first() else { return Err(DemuxError::MalformedData) };
    if pps.is_empty() {
        return Err(DemuxError::MalformedData);
    }
    let count = |len: usize| u8::try_from(len).map_err(|_| DemuxError::MalformedData);
    let mut out = vec![1, *profile, *constraints, *level, 0xFF, 0xE0 | count(sps.len())?];
    let push_all = |out: &mut Vec<u8>, sets: &[&[u8]]| -> Result<()> {
        for set in sets {
            let len = u16::try_from(set.len()).map_err(|_| DemuxError::CodecPrivateTooLarge)?;
            out.extend_from_slice(&len.to_be_bytes());
            out.extend_from_slice(set);
        }
        Ok(())
    };
    push_all(&mut out, &sps)?;
    out.push(count(pps.len())?);
    push_all(&mut out, &pps)?;
    if out.len() > MAX_CODEC_PRIVATE_BYTES {
        return Err(DemuxError::CodecPrivateTooLarge);
    }
    Ok(out)
}

/// Le premier SPS d'un bloc `avcC`.
pub(super) fn first_sps(avcc: &[u8]) -> Option<&[u8]> {
    let [high, low] = *avcc.get(6..8)? else { return None };
    avcc.get(8..)?.get(..usize::from(u16::from_be_bytes([high, low])))
}
