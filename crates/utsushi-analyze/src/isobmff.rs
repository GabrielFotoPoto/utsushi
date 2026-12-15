//! Primitives ISO BMFF partagées entre la sonde (`probe`) et le démultiplexeur MOV (`demux_mov`).
//!
//! Zéro `unsafe`, zéro allocation, zéro panique.

#![deny(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects
)]

use utsushi_ipc::Codec;

/// En-tête d'une boîte ISO BMFF déjà validé : `payload_start <= end <= fin du parent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BoxHeader {
    pub(crate) kind: [u8; 4],
    pub(crate) payload_start: u64,
    pub(crate) end: u64,
}

impl BoxHeader {
    pub(crate) fn payload_len(&self) -> u64 {
        self.end.saturating_sub(self.payload_start)
    }
}

/// Erreur de lecture d'un en-tête de boîte ISO BMFF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeaderError {
    Truncated,
    InvalidBoxSize,
    BoxOverflow,
}

/// Décode un en-tête de boîte ISO BMFF à partir des 8 premiers octets, en lisant au besoin la taille
/// étendue 64 bits via `read_ext`. Garantit `header.end > pos`, `header.payload_start <= header.end <= parent_end`.
pub(crate) fn decode_box_header<E, F>(
    pos: u64,
    parent_end: u64,
    head8: [u8; 8],
    read_ext: F,
    map_err: fn(HeaderError) -> E,
) -> Result<BoxHeader, E>
where
    F: FnOnce(u64) -> Result<[u8; 8], E>,
{
    let remaining = parent_end.saturating_sub(pos);
    if remaining < 8 {
        return Err(map_err(HeaderError::Truncated));
    }
    let [b0, b1, b2, b3, b4, b5, b6, b7] = head8;
    let size32 = u32::from_be_bytes([b0, b1, b2, b3]);
    let kind = [b4, b5, b6, b7];
    let (header_len, size) = match size32 {
        0 => (8u64, remaining),
        1 => {
            if remaining < 16 {
                return Err(map_err(HeaderError::Truncated));
            }
            let offset = pos.checked_add(8).ok_or_else(|| map_err(HeaderError::BoxOverflow))?;
            (16u64, u64::from_be_bytes(read_ext(offset)?))
        }
        n => (8u64, u64::from(n)),
    };
    if size < header_len {
        return Err(map_err(HeaderError::InvalidBoxSize));
    }
    if size > remaining {
        return Err(map_err(HeaderError::BoxOverflow));
    }
    let end = pos.checked_add(size).ok_or_else(|| map_err(HeaderError::BoxOverflow))?;
    let payload_start = pos.checked_add(header_len).ok_or_else(|| map_err(HeaderError::BoxOverflow))?;
    if end <= pos {
        return Err(map_err(HeaderError::InvalidBoxSize));
    }
    Ok(BoxHeader { kind, payload_start, end })
}

/// Champs d'un tableau d'octets déjà lu, consommés de gauche à droite (entiers grands-boutiens).
pub(crate) struct Fields<'a>(pub(crate) &'a [u8]);

impl Fields<'_> {
    pub(crate) fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*head)
    }

    pub(crate) fn skip(&mut self, count: usize) -> Option<()> {
        let (_, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(())
    }

    pub(crate) fn u8(&mut self) -> Option<u8> {
        let [byte] = self.take::<1>()?;
        Some(byte)
    }

    pub(crate) fn i16(&mut self) -> Option<i16> {
        Some(i16::from_be_bytes(self.take()?))
    }

    pub(crate) fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.take()?))
    }

    pub(crate) fn i32(&mut self) -> Option<i32> {
        Some(i32::from_be_bytes(self.take()?))
    }

    pub(crate) fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take()?))
    }

    pub(crate) fn i64(&mut self) -> Option<i64> {
        Some(i64::from_be_bytes(self.take()?))
    }

    pub(crate) fn u64(&mut self) -> Option<u64> {
        Some(u64::from_be_bytes(self.take()?))
    }
}

/// Correspondance FourCC ISO BMFF -> `Codec` du contrat IPC.
pub(crate) fn codec_of(fourcc: &[u8; 4]) -> Codec {
    match fourcc {
        b"avc1" | b"avc3" => Codec::H264,
        b"hvc1" | b"hev1" => Codec::Hevc,
        b"av01" => Codec::Av1,
        b"vp09" => Codec::Vp9,
        b"vp08" => Codec::Vp8,
        _ => Codec::Unknown,
    }
}
