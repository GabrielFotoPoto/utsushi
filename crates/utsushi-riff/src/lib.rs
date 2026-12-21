//! Lecture bornee RIFF/AVI (`idx1`, parcours `movi` et lecture verifiee de chunk, 0 `unsafe`, 0 dependance).
//!
//! Conception orientee performance et securite :
//! - A l'ouverture (`parse_idx1`), `base` est resolu sur la premiere entree (un seul seek + lecture 8 octets),
//!   puis toutes les entrees de toutes les pistes sont validees par calcul en lecture sequentielle (blocs 64 Kio) :
//!   bornes, ordre strict, absence de doublon et continuite de `movi` (debut et fin compris).
//! - `verify_movi_gap` n'est appele que sur les trous reels (admis uniquement pour `JUNK` ou `LIST rec `).
//!   Aucun sondage d'en-tete au milieu ni a la fin de `movi` pendant l'ouverture.
//! - A la lecture (`read_verified_chunk`), l'en-tete reel de 8 octets et la charge utile sont lus ensemble ;
//!   tout ecart de FourCC ou de taille renvoie `RiffError::HeaderMismatch` (sans repli en cours de lecture).

#![forbid(unsafe_code)]
#![deny(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects
)]

use std::io::{self, Read, Seek, SeekFrom};

/// Taille des blocs de lecture sequentielle de `idx1` (64 Kio = 4 096 entrees de 16 octets).
pub const IDX1_READ_BLOCK_BYTES: usize = 64 * 1024;

/// Taille d'une entree d'index `idx1` (FourCC + flags + offset + size).
pub const IDX1_ENTRY_BYTES: usize = 16;

/// Drapeau `AVIIF_LIST` dans `idx1` (entree de conteneur `LIST rec `).
const AVIIF_LIST: u32 = 0x0000_0001;

/// Entree d'index retenue apres validation de `idx1` ou parcours de `movi`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexedChunk {
    /// FourCC du chunk (ex. `00dc`, `01wb`).
    pub id: [u8; 4],
    /// Position absolue dans le fichier de l'en-tete RIFF de 8 octets (`id` + `size`).
    pub chunk_pos: u64,
    /// Position absolue dans le fichier du premier octet de donnees (`chunk_pos + 8`).
    pub data_offset: u64,
    /// Taille declaree des donnees en octets.
    pub size: u32,
    /// Drapeaux `idx1` (`0` lors d'un parcours `movi`).
    pub flags: u32,
}

/// Erreur typee de lecture RIFF/AVI (sans chemin ni octet brut du fichier).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RiffError {
    Io(io::ErrorKind),
    Truncated,
    MalformedData,
    /// Ecart entre l'en-tete RIFF reel (FourCC ou taille) et l'entree indexee au moment de la lecture.
    HeaderMismatch,
    IndexTooLarge,
    LimitExceeded,
    NestingTooDeep,
}

impl From<io::Error> for RiffError {
    fn from(err: io::Error) -> Self {
        match err.kind() {
            io::ErrorKind::UnexpectedEof => RiffError::Truncated,
            kind => RiffError::Io(kind),
        }
    }
}

/// Valide `idx1` en lecture sequentielle (blocs de 64 Kio) sur toutes les pistes :
/// - resout `base` (`movi_body_start - 4` ou `0`) sur la premiere entree non-`LIST rec `
///   (un seul seek + lecture 8 octets verifiant FourCC et taille) ;
/// - controle par calcul les bornes, l'ordre strict et la continuite (bourrage pair compris)
///   du debut a la fin de `movi` ;
/// - appelle `verify_movi_gap` uniquement sur les trous reels (`JUNK` ou `LIST rec ` admis) ;
/// - conserve les entrees pour lesquelles `keep(entry_id)` renvoie `true`.
///
/// Renvoie `Ok(None)` si `idx1` est incoherent ou incomplet (repli borne `movi` a l'ouverture).
#[allow(clippy::too_many_arguments)]
pub fn parse_idx1<R, F>(
    source: &mut R,
    idx_start: u64,
    idx_len: u64,
    movi_body_start: u64,
    movi_end: u64,
    max_entries: usize,
    max_gap_chunks: u32,
    keep: F,
) -> Result<Option<Vec<IndexedChunk>>, RiffError>
where
    R: Read + Seek,
    F: FnMut([u8; 4]) -> bool,
{
    parse_idx1_with_chunk_limit(
        source,
        idx_start,
        idx_len,
        movi_body_start,
        movi_end,
        max_entries,
        max_gap_chunks,
        u32::MAX,
        keep,
    )
}

/// Comme [`parse_idx1`], en rejetant immediatement par [`RiffError::LimitExceeded`] toute entree
/// conservee (`keep(id) == true`) dont la taille declaree depasse `max_chunk_bytes`.
#[allow(clippy::too_many_arguments)]
pub fn parse_idx1_with_chunk_limit<R, F>(
    source: &mut R,
    idx_start: u64,
    idx_len: u64,
    movi_body_start: u64,
    movi_end: u64,
    max_entries: usize,
    max_gap_chunks: u32,
    max_chunk_bytes: u32,
    mut keep: F,
) -> Result<Option<Vec<IndexedChunk>>, RiffError>
where
    R: Read + Seek,
    F: FnMut([u8; 4]) -> bool,
{
    if !idx_len.is_multiple_of(16) {
        return Ok(None);
    }
    let total_entries = usize::try_from(idx_len.checked_div(16).ok_or(RiffError::MalformedData)?)
        .map_err(|_| RiffError::IndexTooLarge)?;
    if total_entries > max_entries {
        return Err(RiffError::IndexTooLarge);
    }
    if total_entries == 0 {
        return Ok(None);
    }

    let list_type_pos = movi_body_start.saturating_sub(4);
    let mut base: Option<u64> = None;
    let mut cursor = movi_body_start;
    let mut gap_chunks = 0u32;
    let mut kept = Vec::new();
    let mut block = vec![0u8; IDX1_READ_BLOCK_BYTES];
    let mut offset = 0u64;
    let mut seq_pos: Option<u64> = None;

    while offset < idx_len {
        let remaining = idx_len.saturating_sub(offset);
        let to_read =
            usize::try_from(remaining.min(IDX1_READ_BLOCK_BYTES as u64)).map_err(|_| RiffError::MalformedData)?;
        let read_pos = idx_start.checked_add(offset).ok_or(RiffError::MalformedData)?;
        if seq_pos != Some(read_pos) {
            source.seek(SeekFrom::Start(read_pos))?;
        }
        let slice = block.get_mut(..to_read).ok_or(RiffError::MalformedData)?;
        source.read_exact(slice)?;
        seq_pos = read_pos.checked_add(u64::try_from(to_read).map_err(|_| RiffError::MalformedData)?);

        let mut i = 0usize;
        while i.saturating_add(IDX1_ENTRY_BYTES) <= to_read {
            let entry = slice.get(i..i.saturating_add(IDX1_ENTRY_BYTES)).ok_or(RiffError::MalformedData)?;
            let entry_id = four_bytes_at(entry, 0)?;
            let flags = u32_le_at(entry, 4)?;
            let raw_off = u64::from(u32_le_at(entry, 8)?);
            let size = u32_le_at(entry, 12)?;

            if entry_id == *b"rec " && (flags & AVIIF_LIST) != 0 {
                i = i.saturating_add(IDX1_ENTRY_BYTES);
                continue;
            }

            let is_kept = keep(entry_id);
            if is_kept && size > max_chunk_bytes {
                return Err(RiffError::LimitExceeded);
            }

            let resolved_base = match base {
                Some(b) => b,
                None => {
                    // Un seul seek+read (8 octets) sur la premiere entree pour resoudre `base`
                    // et recouper FourCC + taille.
                    seq_pos = None;
                    let Some(found) =
                        resolve_idx1_base(source, list_type_pos, movi_body_start, movi_end, raw_off, entry_id, size)
                    else {
                        return Ok(None);
                    };
                    base = Some(found);
                    found
                }
            };

            let Some(chunk_pos) = resolved_base.checked_add(raw_off) else {
                return Ok(None);
            };
            let Some(data_offset) = chunk_pos.checked_add(8) else {
                return Ok(None);
            };
            let Some(data_end) = data_offset.checked_add(u64::from(size)) else {
                return Ok(None);
            };
            if chunk_pos < movi_body_start || data_end > movi_end || chunk_pos < cursor {
                return Ok(None);
            }
            if chunk_pos > cursor {
                seq_pos = None;
                if !verify_movi_gap(source, cursor, chunk_pos, movi_end, &mut gap_chunks, max_gap_chunks)? {
                    return Ok(None);
                }
            }

            let padded_end = if !u64::from(size).is_multiple_of(2) && data_end < movi_end {
                data_end.checked_add(1).ok_or(RiffError::MalformedData)?
            } else {
                data_end
            };
            cursor = padded_end;

            if is_kept {
                if kept.len() >= max_entries {
                    return Err(RiffError::IndexTooLarge);
                }
                kept.push(IndexedChunk { id: entry_id, chunk_pos, data_offset, size, flags });
            }
            i = i.saturating_add(IDX1_ENTRY_BYTES);
        }
        offset = offset.saturating_add(u64::try_from(to_read).map_err(|_| RiffError::MalformedData)?);
    }

    if cursor < movi_end && !verify_movi_gap(source, cursor, movi_end, movi_end, &mut gap_chunks, max_gap_chunks)? {
        return Ok(None);
    }

    Ok((!kept.is_empty()).then_some(kept))
}

fn resolve_idx1_base<R: Read + Seek>(
    source: &mut R,
    list_type_pos: u64,
    movi_body_start: u64,
    movi_end: u64,
    raw_off: u64,
    entry_id: [u8; 4],
    entry_size: u32,
) -> Option<u64> {
    for candidate in [list_type_pos, 0] {
        let Some(pos) = candidate.checked_add(raw_off) else {
            continue;
        };
        if pos < movi_body_start || pos.checked_add(8).is_none_or(|e| e > movi_end) {
            continue;
        }
        if let Ok(hdr) = read_fixed_at::<_, 8>(source, pos)
            && four_bytes_at(&hdr, 0).ok() == Some(entry_id)
            && u32_le_at(&hdr, 4).ok() == Some(entry_size)
        {
            return Some(candidate);
        }
    }
    None
}

/// Verifie de facon bornee que `[pos, target)` dans `movi` ne contient que des chunks `JUNK`
/// ou des en-tetes `LIST rec ` (12 octets).
fn verify_movi_gap<R: Read + Seek>(
    source: &mut R,
    mut pos: u64,
    target: u64,
    movi_end: u64,
    gap_chunks: &mut u32,
    max_gap_chunks: u32,
) -> Result<bool, RiffError> {
    while pos < target {
        *gap_chunks = gap_chunks.saturating_add(1);
        if *gap_chunks > max_gap_chunks {
            return Err(RiffError::LimitExceeded);
        }
        let Some(header_end) = pos.checked_add(8) else {
            return Ok(false);
        };
        if header_end > movi_end || header_end > target {
            return Ok(false);
        }
        let Ok(head) = read_fixed_at::<_, 8>(source, pos) else {
            return Ok(false);
        };
        let Ok(id) = four_bytes_at(&head, 0) else {
            return Ok(false);
        };
        let Ok(size_u32) = u32_le_at(&head, 4) else {
            return Ok(false);
        };
        let size = u64::from(size_u32);
        let Some(payload_end) = header_end.checked_add(size) else {
            return Ok(false);
        };
        if payload_end > movi_end {
            return Ok(false);
        }
        if id == *b"JUNK" {
            let padded_end = if !size.is_multiple_of(2) && payload_end < movi_end {
                let Some(p) = payload_end.checked_add(1) else {
                    return Ok(false);
                };
                p
            } else {
                payload_end
            };
            if padded_end > target {
                return Ok(false);
            }
            pos = padded_end;
        } else if id == *b"LIST" {
            if size < 4 {
                return Ok(false);
            }
            let Some(list_hdr_end) = header_end.checked_add(4) else {
                return Ok(false);
            };
            if list_hdr_end > target {
                return Ok(false);
            }
            if read_fixed_at::<_, 4>(source, header_end).ok() != Some(*b"rec ") {
                return Ok(false);
            }
            pos = list_hdr_end;
        } else {
            return Ok(false);
        }
    }
    Ok(pos == target)
}

/// Parcours borne de `movi` (entree dans `LIST rec ` jusqu'a `max_depth`), sans ignorer les troncatures.
pub fn scan_movi<R, F>(
    source: &mut R,
    movi_body_start: u64,
    movi_end: u64,
    max_chunks: u32,
    max_entries: usize,
    max_depth: usize,
    mut keep: F,
) -> Result<Vec<IndexedChunk>, RiffError>
where
    R: Read + Seek,
    F: FnMut([u8; 4]) -> bool,
{
    let mut chunks_seen = 0u32;
    let mut out = Vec::new();
    walk_movi(
        source,
        movi_body_start,
        movi_end,
        1,
        &mut chunks_seen,
        max_chunks,
        max_entries,
        max_depth,
        &mut keep,
        &mut out,
    )?;
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn walk_movi<R, F>(
    source: &mut R,
    mut pos: u64,
    end: u64,
    depth: usize,
    chunks_seen: &mut u32,
    max_chunks: u32,
    max_entries: usize,
    max_depth: usize,
    keep: &mut F,
    out: &mut Vec<IndexedChunk>,
) -> Result<(), RiffError>
where
    R: Read + Seek,
    F: FnMut([u8; 4]) -> bool,
{
    if depth > max_depth {
        return Err(RiffError::NestingTooDeep);
    }
    while pos < end {
        let header_end = pos.checked_add(8).ok_or(RiffError::MalformedData)?;
        if header_end > end {
            return Err(RiffError::Truncated);
        }
        *chunks_seen = chunks_seen.saturating_add(1);
        if *chunks_seen > max_chunks {
            return Err(RiffError::LimitExceeded);
        }
        let head = read_fixed_at::<_, 8>(source, pos)?;
        let id = four_bytes_at(&head, 0)?;
        let size = u32_le_at(&head, 4)?;
        let payload_end = header_end.checked_add(u64::from(size)).ok_or(RiffError::MalformedData)?;
        if payload_end > end {
            return Err(RiffError::Truncated);
        }
        let next_pos = if !u64::from(size).is_multiple_of(2) && payload_end < end {
            payload_end.checked_add(1).ok_or(RiffError::MalformedData)?
        } else {
            payload_end
        };
        if id == *b"LIST" {
            if size < 4 {
                return Err(RiffError::MalformedData);
            }
            let list_type = read_fixed_at::<_, 4>(source, header_end)?;
            if list_type == *b"rec " {
                let sub_start = header_end.checked_add(4).ok_or(RiffError::MalformedData)?;
                walk_movi(
                    source,
                    sub_start,
                    payload_end,
                    depth.saturating_add(1),
                    chunks_seen,
                    max_chunks,
                    max_entries,
                    max_depth,
                    keep,
                    out,
                )?;
            }
        } else if keep(id) {
            if out.len() >= max_entries {
                return Err(RiffError::IndexTooLarge);
            }
            out.push(IndexedChunk { id, chunk_pos: pos, data_offset: header_end, size, flags: 0 });
        }
        pos = next_pos;
    }
    Ok(())
}

/// Lit en une seule operation l'en-tete RIFF de 8 octets et la charge utile d'un chunk,
/// puis compare le FourCC et la taille reels a l'index.
///
/// En cas d'ecart, renvoie `RiffError::HeaderMismatch` (jamais de repli en cours de lecture).
pub fn read_verified_chunk<R: Read + Seek>(
    source: &mut R,
    chunk_pos: u64,
    expected_id: [u8; 4],
    expected_size: u32,
    max_bytes: usize,
) -> Result<Vec<u8>, RiffError> {
    let size = usize::try_from(expected_size).map_err(|_| RiffError::LimitExceeded)?;
    if size > max_bytes {
        return Err(RiffError::LimitExceeded);
    }
    let total = size.checked_add(8).ok_or(RiffError::LimitExceeded)?;
    let mut buf = vec![0u8; total];
    source.seek(SeekFrom::Start(chunk_pos))?;
    source.read_exact(&mut buf)?;
    let real_id = four_bytes_at(&buf, 0)?;
    let real_size = u32_le_at(&buf, 4)?;
    if real_id != expected_id || real_size != expected_size {
        return Err(RiffError::HeaderMismatch);
    }
    buf.copy_within(8.., 0);
    buf.truncate(size);
    Ok(buf)
}

/// Comme [`read_verified_chunk`], mais ne lit que les `min(expected_size, max_head_bytes)` premiers octets
/// de charge utile (toujours avec controle de l'en-tete RIFF reel de 8 octets).
pub fn read_verified_chunk_head<R: Read + Seek>(
    source: &mut R,
    chunk_pos: u64,
    expected_id: [u8; 4],
    expected_size: u32,
    max_head_bytes: usize,
) -> Result<Vec<u8>, RiffError> {
    let size = usize::try_from(expected_size).unwrap_or(max_head_bytes).min(max_head_bytes);
    let total = size.checked_add(8).ok_or(RiffError::LimitExceeded)?;
    let mut buf = vec![0u8; total];
    source.seek(SeekFrom::Start(chunk_pos))?;
    source.read_exact(&mut buf)?;
    let real_id = four_bytes_at(&buf, 0)?;
    let real_size = u32_le_at(&buf, 4)?;
    if real_id != expected_id || real_size != expected_size {
        return Err(RiffError::HeaderMismatch);
    }
    buf.copy_within(8.., 0);
    buf.truncate(size);
    Ok(buf)
}

fn read_fixed_at<R: Read + Seek, const N: usize>(source: &mut R, offset: u64) -> Result<[u8; N], RiffError> {
    source.seek(SeekFrom::Start(offset))?;
    let mut buf = [0u8; N];
    source.read_exact(&mut buf)?;
    Ok(buf)
}

fn four_bytes_at(buf: &[u8], offset: usize) -> Result<[u8; 4], RiffError> {
    let end = offset.checked_add(4).ok_or(RiffError::MalformedData)?;
    let slice = buf.get(offset..end).ok_or(RiffError::MalformedData)?;
    slice.try_into().map_err(|_| RiffError::MalformedData)
}

fn u32_le_at(buf: &[u8], offset: usize) -> Result<u32, RiffError> {
    Ok(u32::from_le_bytes(four_bytes_at(buf, offset)?))
}
