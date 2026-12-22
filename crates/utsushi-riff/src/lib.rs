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
    max_chunks: u32,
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
        max_chunks,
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
    max_chunks: u32,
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
    if total_entries > usize::try_from(max_chunks).unwrap_or(usize::MAX) {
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::arithmetic_side_effects)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn push_chunk(dst: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) -> u64 {
        let pos = dst.len() as u64;
        dst.extend_from_slice(id);
        dst.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
        dst.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            dst.push(0);
        }
        pos
    }

    fn make_list(list_type: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut payload = Vec::with_capacity(4 + body.len());
        payload.extend_from_slice(list_type);
        payload.extend_from_slice(body);
        let mut out = Vec::new();
        push_chunk(&mut out, b"LIST", &payload);
        out
    }

    fn push_idx1_entry(dst: &mut Vec<u8>, id: &[u8; 4], flags: u32, offset: u32, size: u32) {
        dst.extend_from_slice(id);
        dst.extend_from_slice(&flags.to_le_bytes());
        dst.extend_from_slice(&offset.to_le_bytes());
        dst.extend_from_slice(&size.to_le_bytes());
    }

    /// Construit un tampon minimal `[LIST movi ...][idx1 ...]` et renvoie `(buf, movi_body_start, movi_end, idx_start, idx_len)`.
    fn build_movi_and_idx1(movi_body: &[u8], idx1_body: &[u8]) -> (Vec<u8>, u64, u64, u64, u64) {
        let mut buf = b"RIFF".to_vec();
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(b"AVI ");
        let movi_list = make_list(b"movi", movi_body);
        let movi_list_pos = buf.len() as u64;
        buf.extend_from_slice(&movi_list);
        let movi_body_start = movi_list_pos + 12;
        let movi_end = movi_body_start + movi_body.len() as u64;
        let idx_chunk_pos = push_chunk(&mut buf, b"idx1", idx1_body);
        let idx_start = idx_chunk_pos + 8;
        let idx_len = idx1_body.len() as u64;
        (buf, movi_body_start, movi_end, idx_start, idx_len)
    }

    #[test]
    fn riff_parse_idx1_rejects_non_multiple_of_16_len_and_empty() {
        let mut movi = Vec::new();
        push_chunk(&mut movi, b"00dc", b"ZZ-TEST-a");
        let (buf, m_start, m_end, i_start, _) = build_movi_and_idx1(&movi, &[0u8; 15]);
        assert_eq!(parse_idx1(&mut Cursor::new(&buf), i_start, 15, m_start, m_end, 100, 100, 100, |_| true), Ok(None));
        assert_eq!(parse_idx1(&mut Cursor::new(&buf), i_start, 0, m_start, m_end, 100, 100, 100, |_| true), Ok(None));
    }

    #[test]
    fn riff_parse_idx1_rejects_total_entries_above_max_chunks() {
        let mut movi = Vec::new();
        let mut idx1 = Vec::new();
        for i in 0..3u8 {
            let off = 4 + movi.len() as u32;
            let data = [b'Z', b'Z', i];
            push_chunk(&mut movi, b"01wb", &data);
            push_idx1_entry(&mut idx1, b"01wb", 0, off, data.len() as u32);
        }
        let (buf, m_start, m_end, i_start, i_len) = build_movi_and_idx1(&movi, &idx1);
        let res = parse_idx1(&mut Cursor::new(&buf), i_start, i_len, m_start, m_end, 2, 10, 10, |_| false);
        assert_eq!(res, Err(RiffError::IndexTooLarge));
    }

    #[test]
    fn riff_parse_idx1_rejects_kept_entries_above_max_entries_independently_of_max_chunks() {
        // Point 7 : 5 entrees totales (<= max_chunks=10), dont 3 gardees (> max_entries=2) -> IndexTooLarge immediat.
        let mut movi = Vec::new();
        let mut idx1 = Vec::new();
        for i in 0..5u8 {
            let off = 4 + movi.len() as u32;
            let id = if i % 2 == 0 { b"00dc" } else { b"01wb" };
            let data = [b'Z', b'Z', i, 0];
            push_chunk(&mut movi, id, &data);
            push_idx1_entry(&mut idx1, id, 0x10, off, data.len() as u32);
        }
        let (buf, m_start, m_end, i_start, i_len) = build_movi_and_idx1(&movi, &idx1);
        let res = parse_idx1(&mut Cursor::new(&buf), i_start, i_len, m_start, m_end, 10, 2, 10, |id| id == *b"00dc");
        assert_eq!(res, Err(RiffError::IndexTooLarge));
    }

    #[test]
    fn riff_parse_idx1_accepts_junk_and_list_rec_gaps_and_trailing_junk() {
        let mut movi = Vec::new();
        let mut idx1 = Vec::new();

        // Chunk 0
        let off0 = 4 + movi.len() as u32;
        push_chunk(&mut movi, b"00dc", b"ZZ-TEST-0");
        push_idx1_entry(&mut idx1, b"00dc", 0x10, off0, 9);

        // Trou JUNK de taille impaire (teste aussi le bourrage pair dans verify_movi_gap)
        push_chunk(&mut movi, b"JUNK", b"abc");

        // Trou LIST rec contenant chunk 1 (avec entree AVIIF_LIST rec dans idx1)
        let mut rec_body = Vec::new();
        push_chunk(&mut rec_body, b"00dc", b"ZZ-TEST-1");
        let rec_off = 4 + movi.len() as u32;
        let rec_list = make_list(b"rec ", &rec_body);
        movi.extend_from_slice(&rec_list);
        push_idx1_entry(&mut idx1, b"rec ", AVIIF_LIST, rec_off, (rec_list.len() - 8) as u32);
        push_idx1_entry(&mut idx1, b"00dc", 0, rec_off + 12, 9);

        // Trou final JUNK apres la derniere entree
        push_chunk(&mut movi, b"JUNK", b"end!");

        let (buf, m_start, m_end, i_start, i_len) = build_movi_and_idx1(&movi, &idx1);
        let kept =
            parse_idx1(&mut Cursor::new(&buf), i_start, i_len, m_start, m_end, 100, 100, 10, |id| id == *b"00dc")
                .expect("gaps JUNK + LIST rec valides")
                .expect("2 entrees");
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].size, 9);
        assert_eq!(kept[1].size, 9);
    }

    #[test]
    fn riff_parse_idx1_rejects_invalid_gap_chunk_non_rec_list_and_trailing_unindexed() {
        // 1. Trou avec chunk non-JUNK (`01wb` oublie de idx1) -> Ok(None)
        let mut movi = Vec::new();
        let mut idx1 = Vec::new();
        let off0 = 4 + movi.len() as u32;
        push_chunk(&mut movi, b"00dc", b"ZZ-0");
        push_idx1_entry(&mut idx1, b"00dc", 0x10, off0, 4);
        push_chunk(&mut movi, b"01wb", b"HIDE");
        let off1 = 4 + movi.len() as u32;
        push_chunk(&mut movi, b"00dc", b"ZZ-1");
        push_idx1_entry(&mut idx1, b"00dc", 0, off1, 4);
        let (buf, m_start, m_end, i_start, i_len) = build_movi_and_idx1(&movi, &idx1);
        assert_eq!(
            parse_idx1(&mut Cursor::new(&buf), i_start, i_len, m_start, m_end, 100, 100, 10, |_| true),
            Ok(None)
        );

        // 2. Trou avec LIST non-`rec ` (`LIST INFO`) -> Ok(None)
        let mut movi2 = Vec::new();
        let mut idx2 = Vec::new();
        let off0 = 4 + movi2.len() as u32;
        push_chunk(&mut movi2, b"00dc", b"ZZ-0");
        push_idx1_entry(&mut idx2, b"00dc", 0x10, off0, 4);
        let info_list = make_list(b"INFO", &[]);
        movi2.extend_from_slice(&info_list);
        let off1 = 4 + movi2.len() as u32;
        push_chunk(&mut movi2, b"00dc", b"ZZ-1");
        push_idx1_entry(&mut idx2, b"00dc", 0, off1, 4);
        let (buf2, m_start2, m_end2, i_start2, i_len2) = build_movi_and_idx1(&movi2, &idx2);
        assert_eq!(
            parse_idx1(&mut Cursor::new(&buf2), i_start2, i_len2, m_start2, m_end2, 100, 100, 10, |_| true),
            Ok(None)
        );

        // 3. Donnees non indexees en fin de movi -> Ok(None)
        let mut movi3 = Vec::new();
        let mut idx3 = Vec::new();
        let off0 = 4 + movi3.len() as u32;
        push_chunk(&mut movi3, b"00dc", b"ZZ-0");
        push_idx1_entry(&mut idx3, b"00dc", 0x10, off0, 4);
        push_chunk(&mut movi3, b"00dc", b"TAIL");
        let (buf3, m_start3, m_end3, i_start3, i_len3) = build_movi_and_idx1(&movi3, &idx3);
        assert_eq!(
            parse_idx1(&mut Cursor::new(&buf3), i_start3, i_len3, m_start3, m_end3, 100, 100, 10, |_| true),
            Ok(None)
        );
    }

    #[test]
    fn riff_parse_idx1_rejects_gap_exceeding_max_gap_chunks() {
        let mut movi = Vec::new();
        let mut idx1 = Vec::new();
        let off0 = 4 + movi.len() as u32;
        push_chunk(&mut movi, b"00dc", b"ZZ-0");
        push_idx1_entry(&mut idx1, b"00dc", 0x10, off0, 4);
        push_chunk(&mut movi, b"JUNK", b"aa");
        push_chunk(&mut movi, b"JUNK", b"bb");
        push_chunk(&mut movi, b"JUNK", b"cc");
        let off1 = 4 + movi.len() as u32;
        push_chunk(&mut movi, b"00dc", b"ZZ-1");
        push_idx1_entry(&mut idx1, b"00dc", 0, off1, 4);
        let (buf, m_start, m_end, i_start, i_len) = build_movi_and_idx1(&movi, &idx1);
        let res = parse_idx1(&mut Cursor::new(&buf), i_start, i_len, m_start, m_end, 100, 100, 2, |_| true);
        assert_eq!(res, Err(RiffError::LimitExceeded));
    }

    #[test]
    fn riff_parse_idx1_resolves_absolute_offsets_and_rejects_oob_or_overlap() {
        let mut movi = Vec::new();
        push_chunk(&mut movi, b"00dc", b"ZZ-0");
        push_chunk(&mut movi, b"00dc", b"ZZ-1");
        let (buf, m_start, m_end, _, _) = build_movi_and_idx1(&movi, &[]);

        // 1. Offsets absolus (base = 0) acceptes
        let mut abs_idx = Vec::new();
        push_idx1_entry(&mut abs_idx, b"00dc", 0x10, m_start as u32, 4);
        push_idx1_entry(&mut abs_idx, b"00dc", 0, (m_start + 12) as u32, 4);
        let (buf_abs, ms, me, is, il) = build_movi_and_idx1(&movi, &abs_idx);
        let kept = parse_idx1(&mut Cursor::new(&buf_abs), is, il, ms, me, 100, 100, 10, |_| true)
            .expect("abs OK")
            .expect("2 entrees");
        assert_eq!(kept.len(), 2);

        // 2. Hors bornes (data_end > movi_end) -> Ok(None)
        let mut oob_idx = Vec::new();
        push_idx1_entry(&mut oob_idx, b"00dc", 0x10, 4, 4);
        push_idx1_entry(&mut oob_idx, b"00dc", 0, 16, 999);
        let (buf_oob, ms, me, is, il) = build_movi_and_idx1(&movi, &oob_idx);
        assert_eq!(parse_idx1(&mut Cursor::new(&buf_oob), is, il, ms, me, 100, 100, 10, |_| true), Ok(None));

        // 3. Chevauchement pur (`chunk_pos < cursor`) avec fin exactement egale a `movi_end`
        // (ainsi seule la defense `chunk_pos < cursor` rejette, pas `cursor < movi_end`).
        let mut single_movi = Vec::new();
        push_chunk(&mut single_movi, b"00dc", b"ZZ-TEST-0123"); // 8 + 12 = 20 octets
        let mut ov_dup = Vec::new();
        push_idx1_entry(&mut ov_dup, b"00dc", 0x10, 4, 12);
        push_idx1_entry(&mut ov_dup, b"00dc", 0, 4, 12);
        let (buf_ov, ms, me, is, il) = build_movi_and_idx1(&single_movi, &ov_dup);
        assert_eq!(parse_idx1(&mut Cursor::new(&buf_ov), is, il, ms, me, 100, 100, 10, |_| true), Ok(None));

        let mut ov_partial = Vec::new();
        push_idx1_entry(&mut ov_partial, b"00dc", 0x10, 4, 12);
        push_idx1_entry(&mut ov_partial, b"00dc", 0, 12, 4); // chunk_pos=12 < cursor=24, data_end=24 == movi_end
        let (buf_ov2, ms2, me2, is2, il2) = build_movi_and_idx1(&single_movi, &ov_partial);
        assert_eq!(parse_idx1(&mut Cursor::new(&buf_ov2), is2, il2, ms2, me2, 100, 100, 10, |_| true), Ok(None));
        let _ = (buf, m_end);
    }

    #[test]
    fn riff_scan_movi_enforces_depth_chunks_entries_truncation_and_short_list() {
        // 1. Profondeur LIST rec > max_depth -> NestingTooDeep
        let mut nested = Vec::new();
        push_chunk(&mut nested, b"00dc", b"ZZ");
        for _ in 0..4 {
            nested = make_list(b"rec ", &nested);
        }
        let res_depth = scan_movi(&mut Cursor::new(&nested), 0, nested.len() as u64, 100, 100, 3, |_| true);
        assert_eq!(res_depth, Err(RiffError::NestingTooDeep));

        // 2. Chunks > max_chunks -> LimitExceeded
        let mut many = Vec::new();
        for _ in 0..4 {
            push_chunk(&mut many, b"01wb", b"ZZ");
        }
        let res_chunks = scan_movi(&mut Cursor::new(&many), 0, many.len() as u64, 3, 100, 8, |_| false);
        assert_eq!(res_chunks, Err(RiffError::LimitExceeded));

        // 3. Entrees conservees > max_entries -> IndexTooLarge
        let res_entries = scan_movi(&mut Cursor::new(&many), 0, many.len() as u64, 100, 2, 8, |_| true);
        assert_eq!(res_entries, Err(RiffError::IndexTooLarge));

        // 4. Chunk tronque (payload depasse movi_end) -> Truncated
        let mut trunc = Vec::new();
        trunc.extend_from_slice(b"00dc");
        trunc.extend_from_slice(&100u32.to_le_bytes());
        trunc.extend_from_slice(b"short");
        let res_trunc = scan_movi(&mut Cursor::new(&trunc), 0, trunc.len() as u64, 100, 100, 8, |_| true);
        assert_eq!(res_trunc, Err(RiffError::Truncated));

        // 5. LIST de taille < 4 -> MalformedData
        let mut short_list = Vec::new();
        short_list.extend_from_slice(b"LIST");
        short_list.extend_from_slice(&2u32.to_le_bytes());
        short_list.extend_from_slice(b"ab");
        let res_list = scan_movi(&mut Cursor::new(&short_list), 0, short_list.len() as u64, 100, 100, 8, |_| true);
        assert_eq!(res_list, Err(RiffError::MalformedData));
    }

    #[test]
    fn riff_read_verified_chunk_and_head_enforce_max_bytes_and_header_mismatch() {
        let mut buf = Vec::new();
        let pos = push_chunk(&mut buf, b"00dc", b"ZZ-TEST-payload");

        // Lecture valide
        let full = read_verified_chunk(&mut Cursor::new(&buf), pos, *b"00dc", 15, 64).expect("lecture valide");
        assert_eq!(full, b"ZZ-TEST-payload");
        let head = read_verified_chunk_head(&mut Cursor::new(&buf), pos, *b"00dc", 15, 7).expect("tete valide");
        assert_eq!(head, b"ZZ-TEST");

        // Plafond max_bytes depasse -> LimitExceeded
        assert_eq!(read_verified_chunk(&mut Cursor::new(&buf), pos, *b"00dc", 15, 10), Err(RiffError::LimitExceeded));

        // Ecart de FourCC -> HeaderMismatch
        assert_eq!(read_verified_chunk(&mut Cursor::new(&buf), pos, *b"01wb", 15, 64), Err(RiffError::HeaderMismatch));
        assert_eq!(
            read_verified_chunk_head(&mut Cursor::new(&buf), pos, *b"01wb", 15, 8),
            Err(RiffError::HeaderMismatch)
        );

        // Ecart de taille (y compris expected_size == 0 sur un chunk reel de 15 octets) -> HeaderMismatch
        assert_eq!(read_verified_chunk(&mut Cursor::new(&buf), pos, *b"00dc", 0, 64), Err(RiffError::HeaderMismatch));
        assert_eq!(
            read_verified_chunk_head(&mut Cursor::new(&buf), pos, *b"00dc", 0, 8),
            Err(RiffError::HeaderMismatch)
        );
    }
}
