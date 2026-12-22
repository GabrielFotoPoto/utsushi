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

use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom};

/// Taille des blocs de lecture sequentielle de `idx1` / `ix##` (64 Kio = 4 096 entrees de 16 octets).
pub const IDX1_READ_BLOCK_BYTES: usize = 64 * 1024;

/// Taille d'une entree d'index `idx1` (FourCC + flags + offset + size).
pub const IDX1_ENTRY_BYTES: usize = 16;

/// Nombre maximal de segments RIFF top-level (`RIFF AVI ` + `RIFF AVIX`).
pub const MAX_RIFF_SEGMENTS: usize = 64;

/// Nombre maximal d'entrees dans un super-index OpenDML (`indx`, `AVI_INDEX_OF_INDEXES`).
pub const MAX_SUPER_INDEX_ENTRIES: usize = 4_096;

/// Taille maximale acceptee pour un sous-index standard OpenDML (`ix##`, 16 Mio).
pub const MAX_STD_INDEX_BYTES: u64 = 16 * 1024 * 1024;

/// Nombre maximal d'entrees retenues dans un index OpenDML par piste (500 000 entrees :
/// ~5h33 a 25 i/s ou ~2h18 a 60 i/s en video ; ~3h37 a 44,1 kHz ou ~3h20 a 48 kHz en MP3 a 1 trame/chunk).
pub const MAX_OPENDML_INDEX_ENTRIES: usize = 500_000;

/// Borne de chunks sautes lors du controle de fin de segment `movi` apres la derniere entree indexee
/// de la piste choisie (8 192 chunks couvrent > 3 min de MP3 48 kHz ou > 5 min de video 25 i/s).
pub const MAX_TAIL_SCAN_CHUNKS: u32 = 8_192;

/// Drapeau `AVIIF_KEYFRAME` dans `IndexedChunk::flags`.
pub const AVIIF_KEYFRAME: u32 = 0x0000_0010;

/// Drapeau `AVIIF_LIST` dans `idx1` (entree de conteneur `LIST rec `).
const AVIIF_LIST: u32 = 0x0000_0001;

/// Nombre maximal de chunks de niveau 1 inspectes dans un segment RIFF lors de `parse_riff_segments`.
const MAX_SEGMENT_TOP_CHUNKS: u32 = 4_096;

/// Taille de l'en-tete commun d'un index OpenDML (`indx` / `ix##`).
const OPENDML_HEADER_BYTES: u64 = 24;

/// Taille d'une entree de super-index OpenDML (`qwOffset`, `dwSize`, `dwDuration`).
const OPENDML_SUPER_ENTRY_BYTES: usize = 16;

/// Taille d'une entree d'index standard OpenDML (`dwOffset`, `dwSize`).
const OPENDML_STD_ENTRY_BYTES: usize = 8;

/// Bit 31 de `dwSize` dans un index standard OpenDML : 1 = non-keyframe, 0 = keyframe.
const OPENDML_NOT_KEYFRAME_BIT: u32 = 0x8000_0000;

/// Segment RIFF top-level (`RIFF AVI ` ou `RIFF AVIX`) et sa plage `movi` de niveau 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RiffSegment {
    /// Position absolue du mot `RIFF` (0 pour `AVI `, fin alignee du segment precedent pour `AVIX`).
    pub riff_start: u64,
    /// Position absolue de fin du contenu RIFF (`riff_start + 8 + riff_size`).
    pub riff_end: u64,
    /// `true` pour `RIFF AVIX`, `false` pour le segment initial `RIFF AVI `.
    pub is_avix: bool,
    /// Plage `(movi_body_start, movi_end)` de la liste `LIST movi` de niveau 1, si presente.
    pub movi: Option<(u64, u64)>,
}

/// Resultat valide d'un index OpenDML (`indx` super-index ou index standard direct).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenDmlIndex {
    /// Entrees d'echantillons validees dans l'ordre strictement croissant des positions.
    pub chunks: Vec<IndexedChunk>,
    /// Fin alignee de la derniere entree comptee par segment `movi` (meme ordre que `segments`).
    /// `None` indique qu'aucune entree comptee ne tombe dans ce segment (controle depuis `seg_start`).
    pub last_end_per_segment: Vec<Option<u64>>,
}

/// Resume leger d'un index OpenDML obtenu par la sonde Option A (sans lire les entrees intermediaires).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenDmlProbeSummary {
    /// Nombre total d'entrees declarees dans l'index OpenDML de la piste choisie.
    pub total_entries: u64,
    /// Fin alignee de la derniere entree de chaque segment `movi` (meme ordre que `segments`).
    pub last_end_per_segment: Vec<Option<u64>>,
}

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
    /// L'index `indx` vise au-dela du dernier segment RIFF reconnu (segment `AVIX` perdu ou tronque).
    OutOfSegments,
    IndexTooLarge,
    LimitExceeded,
    ReadBudgetExceeded,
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

fn read_fixed_budgeted<R: Read + Seek, const N: usize>(
    source: &mut R,
    offset: u64,
    bytes_read: &mut u64,
    max_bytes_read: u64,
) -> Result<[u8; N], RiffError> {
    let count = u64::try_from(N).map_err(|_| RiffError::ReadBudgetExceeded)?;
    *bytes_read = bytes_read.saturating_add(count);
    if *bytes_read > max_bytes_read {
        return Err(RiffError::ReadBudgetExceeded);
    }
    read_fixed_at::<_, N>(source, offset)
}

fn read_exact_budgeted<R: Read + Seek>(
    source: &mut R,
    offset: u64,
    buf: &mut [u8],
    bytes_read: &mut u64,
    max_bytes_read: u64,
) -> Result<(), RiffError> {
    let count = u64::try_from(buf.len()).map_err(|_| RiffError::ReadBudgetExceeded)?;
    *bytes_read = bytes_read.saturating_add(count);
    if *bytes_read > max_bytes_read {
        return Err(RiffError::ReadBudgetExceeded);
    }
    source.seek(SeekFrom::Start(offset))?;
    source.read_exact(buf)?;
    Ok(())
}

fn four_bytes_at(buf: &[u8], offset: usize) -> Result<[u8; 4], RiffError> {
    let end = offset.checked_add(4).ok_or(RiffError::MalformedData)?;
    let slice = buf.get(offset..end).ok_or(RiffError::MalformedData)?;
    slice.try_into().map_err(|_| RiffError::MalformedData)
}

fn u32_le_at(buf: &[u8], offset: usize) -> Result<u32, RiffError> {
    Ok(u32::from_le_bytes(four_bytes_at(buf, offset)?))
}

fn u16_le_at(buf: &[u8], offset: usize) -> Result<u16, RiffError> {
    let end = offset.checked_add(2).ok_or(RiffError::MalformedData)?;
    let slice = buf.get(offset..end).ok_or(RiffError::MalformedData)?;
    let arr: [u8; 2] = slice.try_into().map_err(|_| RiffError::MalformedData)?;
    Ok(u16::from_le_bytes(arr))
}

fn u64_le_at(buf: &[u8], offset: usize) -> Result<u64, RiffError> {
    let end = offset.checked_add(8).ok_or(RiffError::MalformedData)?;
    let slice = buf.get(offset..end).ok_or(RiffError::MalformedData)?;
    let arr: [u8; 8] = slice.try_into().map_err(|_| RiffError::MalformedData)?;
    Ok(u64::from_le_bytes(arr))
}

/// Parcourt la chaine top-level `RIFF AVI ` puis zero ou plusieurs `RIFF AVIX` en O(nb segments),
/// sans jamais descendre dans `LIST movi`.
///
/// Ignore les octets residuels apres le dernier segment RIFF valide (ex. etiquette ID3, remplissage)
/// des lors qu'ils ne commencent pas par `RIFF`.
/// Rejette : taille RIFF < 4, troncature (`riff_end > file_len`), debordement 64 bits,
/// segment suivant commencant par `RIFF` mais non-`AVIX` ou tronque, et depassement de `max_segments`.
pub fn parse_riff_segments<R: Read + Seek>(
    source: &mut R,
    file_len: u64,
    max_segments: usize,
) -> Result<Vec<RiffSegment>, RiffError> {
    let mut bytes_read = 0u64;
    parse_riff_segments_budgeted(source, file_len, max_segments, &mut bytes_read, u64::MAX)
}

/// Comme [`parse_riff_segments`], en comptabilisant chaque octet lu dans `bytes_read`
/// avec refus explicite [`RiffError::ReadBudgetExceeded`] au-dela de `max_bytes_read`.
pub fn parse_riff_segments_budgeted<R: Read + Seek>(
    source: &mut R,
    file_len: u64,
    max_segments: usize,
    bytes_read: &mut u64,
    max_bytes_read: u64,
) -> Result<Vec<RiffSegment>, RiffError> {
    if max_segments == 0 {
        return Err(RiffError::LimitExceeded);
    }
    if file_len < 12 {
        return Err(RiffError::Truncated);
    }

    let mut segments = Vec::new();
    let mut pos = 0u64;

    while pos < file_len {
        let is_avix = !segments.is_empty();
        let remaining = file_len.saturating_sub(pos);
        let head = if is_avix {
            if remaining < 4 {
                let rem_len = usize::try_from(remaining).map_err(|_| RiffError::MalformedData)?;
                let mut prefix = [0u8; 4];
                let slice = prefix.get_mut(..rem_len).ok_or(RiffError::MalformedData)?;
                read_exact_budgeted(source, pos, slice, bytes_read, max_bytes_read)?;
                if b"RIFF".starts_with(slice) {
                    return Err(RiffError::Truncated);
                }
                // Moins de 4 octets residuels ne commencant pas par `RIFF` (ex. remplissage) : ignores.
                break;
            }
            if remaining < 12 {
                let magic = read_fixed_budgeted::<_, 4>(source, pos, bytes_read, max_bytes_read)?;
                if magic == *b"RIFF" {
                    return Err(RiffError::Truncated);
                }
                // Octets residuels < 12 o ne commencant pas par `RIFF` (ex. TAG/remplissage) : ignores.
                break;
            }
            let head = read_fixed_budgeted::<_, 12>(source, pos, bytes_read, max_bytes_read)?;
            if four_bytes_at(&head, 0)? != *b"RIFF" {
                if four_bytes_at(&head, 8)? == *b"AVIX" {
                    // Segment `AVIX` present avec en-tete `RIFF` abime : refuser pour ne pas perdre le segment.
                    return Err(RiffError::MalformedData);
                }
                // Octets residuels apres le dernier segment RIFF valide (ex. etiquette ID3, remplissage).
                break;
            }
            head
        } else {
            if remaining < 12 {
                return Err(RiffError::Truncated);
            }
            read_fixed_budgeted::<_, 12>(source, pos, bytes_read, max_bytes_read)?
        };

        if segments.len() >= max_segments {
            return Err(RiffError::LimitExceeded);
        }
        let header_end = pos.checked_add(12).ok_or(RiffError::MalformedData)?;
        let (magic, riff_size, form) =
            (four_bytes_at(&head, 0)?, u64::from(u32_le_at(&head, 4)?), four_bytes_at(&head, 8)?);

        let expected_form = if is_avix { *b"AVIX" } else { *b"AVI " };
        if magic != *b"RIFF" || form != expected_form {
            return Err(RiffError::MalformedData);
        }
        if riff_size < 4 {
            return Err(RiffError::MalformedData);
        }
        let riff_end = pos.checked_add(8).and_then(|v| v.checked_add(riff_size)).ok_or(RiffError::MalformedData)?;
        if riff_end > file_len {
            return Err(RiffError::Truncated);
        }

        let movi = find_segment_movi_budgeted(source, header_end, riff_end, is_avix, bytes_read, max_bytes_read)?;
        segments.push(RiffSegment { riff_start: pos, riff_end, is_avix, movi });

        pos = if !riff_size.is_multiple_of(2) && riff_end < file_len {
            riff_end.checked_add(1).ok_or(RiffError::MalformedData)?
        } else {
            riff_end
        };
    }

    if segments.is_empty() {
        return Err(RiffError::Truncated);
    }
    Ok(segments)
}

/// Releve la plage `(movi_body_start, movi_end)` de la liste `LIST movi` de niveau 1 d'un segment RIFF,
/// sans descendre dans `movi` (O(nb chunks de niveau 1)).
fn find_segment_movi_budgeted<R: Read + Seek>(
    source: &mut R,
    mut pos: u64,
    riff_end: u64,
    is_avix: bool,
    bytes_read: &mut u64,
    max_bytes_read: u64,
) -> Result<Option<(u64, u64)>, RiffError> {
    let mut movi = None;
    let mut chunks = 0u32;

    while pos < riff_end {
        let header_end = pos.checked_add(8).ok_or(RiffError::MalformedData)?;
        if header_end > riff_end {
            return Err(RiffError::Truncated);
        }
        chunks = chunks.saturating_add(1);
        if chunks > MAX_SEGMENT_TOP_CHUNKS {
            return Err(RiffError::LimitExceeded);
        }
        let head = read_fixed_budgeted::<_, 8>(source, pos, bytes_read, max_bytes_read)?;
        let id = four_bytes_at(&head, 0)?;
        let size = u64::from(u32_le_at(&head, 4)?);
        // Fichier minimal de signature seule (ex. F.1 `RIFF\x24\0\0\0AVI ` suivi de zeros).
        if !is_avix && id == [0, 0, 0, 0] && size == 0 {
            break;
        }
        let payload_end = header_end.checked_add(size).ok_or(RiffError::MalformedData)?;
        if payload_end > riff_end {
            return Err(RiffError::Truncated);
        }
        if id == *b"LIST" {
            if size < 4 {
                return Err(RiffError::MalformedData);
            }
            let list_type = read_fixed_budgeted::<_, 4>(source, header_end, bytes_read, max_bytes_read)?;
            if list_type == *b"movi" {
                if movi.is_some() {
                    return Err(RiffError::MalformedData);
                }
                let movi_body_start = header_end.checked_add(4).ok_or(RiffError::MalformedData)?;
                movi = Some((movi_body_start, payload_end));
            }
        }
        pos = if !size.is_multiple_of(2) && payload_end < riff_end {
            payload_end.checked_add(1).ok_or(RiffError::MalformedData)?
        } else {
            payload_end
        };
    }

    Ok(movi)
}

fn is_opendml_subindex_id(id: [u8; 4]) -> bool {
    let prefix_ix = id[0] == b'i' && id[1] == b'x' && id[2].is_ascii_hexdigit() && id[3].is_ascii_hexdigit();
    let suffix_ix = id[2] == b'i' && id[3] == b'x' && id[0].is_ascii_hexdigit() && id[1].is_ascii_hexdigit();
    prefix_ix || suffix_ix
}

fn insert_disjoint_range(ranges: &mut BTreeMap<u64, u64>, start: u64, end: u64) -> Result<(), RiffError> {
    if start >= end {
        return Err(RiffError::MalformedData);
    }
    if let Some((_, &prev_end)) = ranges.range(..=start).next_back()
        && prev_end > start
    {
        return Err(RiffError::MalformedData);
    }
    if let Some((&next_start, _)) = ranges.range(start..).next()
        && end > next_start
    {
        return Err(RiffError::MalformedData);
    }
    ranges.insert(start, end);
    Ok(())
}

fn range_inside_riff_segments(segments: &[RiffSegment], start: u64, end: u64) -> bool {
    if start >= end {
        return false;
    }
    segments.iter().any(|seg| {
        let Some(body_start) = seg.riff_start.checked_add(12) else {
            return false;
        };
        start >= body_start && end <= seg.riff_end
    })
}

fn extract_validated_movi_segments(segments: &[RiffSegment], file_len: u64) -> Result<Vec<(u64, u64)>, RiffError> {
    if segments.is_empty() {
        return Err(RiffError::MalformedData);
    }
    let mut movi_segments = Vec::with_capacity(segments.len());
    let mut prev_seg_end = 0u64;
    let mut prev_riff_end = 0u64;
    for seg in segments {
        if seg.riff_start >= seg.riff_end || seg.riff_end > file_len || seg.riff_start < prev_riff_end {
            return Err(RiffError::MalformedData);
        }
        prev_riff_end = seg.riff_end;
        let Some((seg_start, seg_end)) = seg.movi else {
            return Err(RiffError::Truncated);
        };
        if seg_start > seg_end || seg_end > seg.riff_end || seg_start < prev_seg_end {
            return Err(RiffError::MalformedData);
        }
        prev_seg_end = seg_end;
        movi_segments.push((seg_start, seg_end));
    }
    Ok(movi_segments)
}

/// Analyse un index OpenDML `indx` (super-index `bIndexType == 0x00` avec sous-index `ix##`,
/// ou index standard direct `bIndexType == 0x01`) en lecture sequentielle bornee (blocs 64 Kio).
///
/// Controle pour chaque entree :
/// - absence de debordement 64 bits et bornes strictes dans `file_len` ;
/// - appartenance de chaque sous-index `ix##` a un segment RIFF valide et absence de chevauchement / doublon ;
/// - taille `size <= max_chunk_bytes` et `[chunk_pos, data_offset + size]` strictement a l'interieur
///   d'une des plages `movi` des `segments` ;
/// - ordre strictement croissant (`chunk_pos >= prev_end`, interdisant tout chevauchement ou retour arriere) ;
/// - total d'entrees `<= max_entries`.
///
/// Si `ignore_zero_size` est `true` (audio), les entrees de taille 0 sont comptees dans le budget
/// mais omises de `chunks` et ne font pas avancer `last_end_per_segment`.
#[allow(clippy::too_many_arguments)]
pub fn parse_opendml_index<R, F>(
    source: &mut R,
    file_len: u64,
    indx_start: u64,
    indx_len: u64,
    segments: &[RiffSegment],
    expected_stream_id_fn: F,
    max_entries: usize,
    max_chunk_bytes: u32,
    ignore_zero_size: bool,
) -> Result<OpenDmlIndex, RiffError>
where
    R: Read + Seek,
    F: FnMut([u8; 4]) -> bool,
{
    let mut entries_budget_used = 0usize;
    parse_opendml_index_with_budget(
        source,
        file_len,
        indx_start,
        indx_len,
        segments,
        expected_stream_id_fn,
        &mut entries_budget_used,
        max_entries,
        max_chunk_bytes,
        ignore_zero_size,
    )
}

/// Comme [`parse_opendml_index`], en partageant le compteur cumule `entries_budget_used`
/// (verifie avant chaque lecture d'`ix##` sans repartir a zero si plusieurs pistes sont essayees).
#[allow(clippy::too_many_arguments)]
pub fn parse_opendml_index_with_budget<R, F>(
    source: &mut R,
    file_len: u64,
    indx_start: u64,
    indx_len: u64,
    segments: &[RiffSegment],
    mut expected_stream_id_fn: F,
    entries_budget_used: &mut usize,
    max_entries: usize,
    max_chunk_bytes: u32,
    ignore_zero_size: bool,
) -> Result<OpenDmlIndex, RiffError>
where
    R: Read + Seek,
    F: FnMut([u8; 4]) -> bool,
{
    let movi_segments = extract_validated_movi_segments(segments, file_len)?;

    if indx_len < OPENDML_HEADER_BYTES {
        return Err(RiffError::MalformedData);
    }
    let indx_end = indx_start.checked_add(indx_len).ok_or(RiffError::MalformedData)?;
    if indx_end > file_len {
        return Err(RiffError::Truncated);
    }

    let hdr = read_fixed_at::<_, 24>(source, indx_start)?;
    let longs_per_entry = u16_le_at(&hdr, 0)?;
    let index_sub_type = *hdr.get(2).ok_or(RiffError::MalformedData)?;
    let index_type = *hdr.get(3).ok_or(RiffError::MalformedData)?;
    let entries_in_use = u32_le_at(&hdr, 4)?;
    let chunk_id = four_bytes_at(&hdr, 8)?;

    if index_sub_type != 0 || !expected_stream_id_fn(chunk_id) {
        return Err(RiffError::MalformedData);
    }

    let mut chunks = Vec::new();
    let mut last_end_per_segment = vec![None; movi_segments.len()];
    let mut last_end: Option<u64> = None;
    let mut read_block = vec![0u8; IDX1_READ_BLOCK_BYTES];

    match index_type {
        // Super-index `AVI_INDEX_OF_INDEXES`
        0x00 => {
            if longs_per_entry != 4 {
                return Err(RiffError::MalformedData);
            }
            let super_count = usize::try_from(entries_in_use).map_err(|_| RiffError::IndexTooLarge)?;
            if super_count > MAX_SUPER_INDEX_ENTRIES {
                return Err(RiffError::IndexTooLarge);
            }
            let needed = u64::from(entries_in_use)
                .checked_mul(OPENDML_SUPER_ENTRY_BYTES as u64)
                .and_then(|v| v.checked_add(OPENDML_HEADER_BYTES))
                .ok_or(RiffError::MalformedData)?;
            if needed > indx_len {
                return Err(RiffError::Truncated);
            }

            // Lit toutes les entrees du super-index en une fois (<= 4 096 * 16 = 64 Kio).
            let super_bytes_len = super_count.checked_mul(OPENDML_SUPER_ENTRY_BYTES).ok_or(RiffError::IndexTooLarge)?;
            let mut super_buf = vec![0u8; super_bytes_len];
            let entries_pos = indx_start.checked_add(OPENDML_HEADER_BYTES).ok_or(RiffError::MalformedData)?;
            source.seek(SeekFrom::Start(entries_pos))?;
            source.read_exact(&mut super_buf)?;

            let mut occupied_ranges: BTreeMap<u64, u64> = BTreeMap::new();
            let self_chunk_pos = indx_start.saturating_sub(8);
            insert_disjoint_range(&mut occupied_ranges, self_chunk_pos, indx_end)?;

            let mut idx = 0usize;
            while idx < super_count {
                let off = idx.checked_mul(OPENDML_SUPER_ENTRY_BYTES).ok_or(RiffError::MalformedData)?;
                let qw_offset = u64_le_at(&super_buf, off)?;
                let dw_size = u32_le_at(&super_buf, off.checked_add(8).ok_or(RiffError::MalformedData)?)?;

                if u64::from(dw_size) > MAX_STD_INDEX_BYTES {
                    return Err(RiffError::IndexTooLarge);
                }
                if u64::from(dw_size) < OPENDML_HEADER_BYTES {
                    return Err(RiffError::MalformedData);
                }
                let declared_end = qw_offset.checked_add(u64::from(dw_size)).ok_or(RiffError::MalformedData)?;
                if declared_end > file_len {
                    return Err(RiffError::Truncated);
                }
                let max_seg_end = segments.last().map_or(0, |s| s.riff_end);
                if qw_offset >= max_seg_end || declared_end > max_seg_end {
                    return Err(RiffError::OutOfSegments);
                }

                // Verifie l'en-tete RIFF du sous-index `ix##` / `##ix`.
                let sub_hdr_end = qw_offset.checked_add(8).ok_or(RiffError::MalformedData)?;
                if sub_hdr_end > file_len {
                    return Err(RiffError::Truncated);
                }
                let sub_riff_hdr = read_fixed_at::<_, 8>(source, qw_offset)?;
                let sub_id = four_bytes_at(&sub_riff_hdr, 0)?;
                let sub_riff_size = u32_le_at(&sub_riff_hdr, 4)?;
                if !is_opendml_subindex_id(sub_id) {
                    return Err(RiffError::MalformedData);
                }
                if u64::from(sub_riff_size) > MAX_STD_INDEX_BYTES {
                    return Err(RiffError::IndexTooLarge);
                }
                // Coherence entre `dwSize` du super-index (taille totale incluant 8 o selon OpenDML/ffmpeg,
                // ou taille payload seule selon certains multiplexeurs) et `sub_riff_size`.
                let sub_total = u64::from(sub_riff_size).checked_add(8).ok_or(RiffError::MalformedData)?;
                if u64::from(dw_size) != sub_total && dw_size != sub_riff_size {
                    return Err(RiffError::MalformedData);
                }
                let sub_payload_end =
                    sub_hdr_end.checked_add(u64::from(sub_riff_size)).ok_or(RiffError::MalformedData)?;
                if sub_payload_end > file_len {
                    return Err(RiffError::Truncated);
                }
                if sub_payload_end > max_seg_end {
                    return Err(RiffError::OutOfSegments);
                }
                // Controle l'appartenance du sous-index a un segment RIFF valide et l'absence de chevauchement / doublon.
                if !range_inside_riff_segments(segments, qw_offset, sub_payload_end) {
                    return Err(RiffError::MalformedData);
                }
                insert_disjoint_range(&mut occupied_ranges, qw_offset, sub_payload_end)?;

                read_std_index_payload(
                    source,
                    file_len,
                    sub_hdr_end,
                    u64::from(sub_riff_size),
                    &movi_segments,
                    &mut expected_stream_id_fn,
                    entries_budget_used,
                    max_entries,
                    max_chunk_bytes,
                    ignore_zero_size,
                    &mut read_block,
                    &mut last_end,
                    &mut last_end_per_segment,
                    &mut chunks,
                )?;
                idx = idx.saturating_add(1);
            }
        }
        // Index standard direct `AVI_INDEX_OF_CHUNKS`
        0x01 => {
            if indx_len > MAX_STD_INDEX_BYTES {
                return Err(RiffError::IndexTooLarge);
            }
            read_std_index_payload(
                source,
                file_len,
                indx_start,
                indx_len,
                &movi_segments,
                &mut expected_stream_id_fn,
                entries_budget_used,
                max_entries,
                max_chunk_bytes,
                ignore_zero_size,
                &mut read_block,
                &mut last_end,
                &mut last_end_per_segment,
                &mut chunks,
            )?;
        }
        _ => return Err(RiffError::MalformedData),
    }

    Ok(OpenDmlIndex { chunks, last_end_per_segment })
}

#[allow(clippy::too_many_arguments)]
fn read_std_index_payload<R, F>(
    source: &mut R,
    file_len: u64,
    payload_start: u64,
    payload_len: u64,
    movi_segments: &[(u64, u64)],
    expected_stream_id_fn: &mut F,
    entries_budget_used: &mut usize,
    max_entries: usize,
    max_chunk_bytes: u32,
    ignore_zero_size: bool,
    read_block: &mut [u8],
    last_end: &mut Option<u64>,
    last_end_per_segment: &mut [Option<u64>],
    out: &mut Vec<IndexedChunk>,
) -> Result<(), RiffError>
where
    R: Read + Seek,
    F: FnMut([u8; 4]) -> bool,
{
    if payload_len < OPENDML_HEADER_BYTES {
        return Err(RiffError::MalformedData);
    }
    let hdr = read_fixed_at::<_, 24>(source, payload_start)?;
    let longs_per_entry = u16_le_at(&hdr, 0)?;
    let index_sub_type = *hdr.get(2).ok_or(RiffError::MalformedData)?;
    let index_type = *hdr.get(3).ok_or(RiffError::MalformedData)?;
    let entries_in_use = u32_le_at(&hdr, 4)?;
    let chunk_id = four_bytes_at(&hdr, 8)?;
    let base_offset = u64_le_at(&hdr, 12)?;

    if longs_per_entry != 2 || index_sub_type != 0 || index_type != 0x01 {
        return Err(RiffError::MalformedData);
    }
    if !expected_stream_id_fn(chunk_id) {
        return Err(RiffError::MalformedData);
    }

    let count = usize::try_from(entries_in_use).map_err(|_| RiffError::IndexTooLarge)?;
    let new_total = entries_budget_used.checked_add(count).ok_or(RiffError::IndexTooLarge)?;
    if new_total > max_entries {
        return Err(RiffError::IndexTooLarge);
    }
    *entries_budget_used = new_total;

    let entries_bytes =
        u64::from(entries_in_use).checked_mul(OPENDML_STD_ENTRY_BYTES as u64).ok_or(RiffError::MalformedData)?;
    let needed = OPENDML_HEADER_BYTES.checked_add(entries_bytes).ok_or(RiffError::MalformedData)?;
    if needed > payload_len {
        return Err(RiffError::Truncated);
    }

    let entries_start = payload_start.checked_add(OPENDML_HEADER_BYTES).ok_or(RiffError::MalformedData)?;
    source.seek(SeekFrom::Start(entries_start))?;

    let mut remaining_bytes = entries_bytes;
    let block_cap = u64::try_from(read_block.len()).unwrap_or(IDX1_READ_BLOCK_BYTES as u64);
    // Assure que `block_cap` est un multiple de 8.
    let aligned_cap = block_cap.saturating_sub(block_cap.checked_rem(OPENDML_STD_ENTRY_BYTES as u64).unwrap_or(0));
    if aligned_cap < OPENDML_STD_ENTRY_BYTES as u64 {
        return Err(RiffError::MalformedData);
    }

    while remaining_bytes > 0 {
        let to_read_u64 = remaining_bytes.min(aligned_cap);
        let to_read = usize::try_from(to_read_u64).map_err(|_| RiffError::MalformedData)?;
        let slice = read_block.get_mut(..to_read).ok_or(RiffError::MalformedData)?;
        source.read_exact(slice)?;

        let mut i = 0usize;
        while i.saturating_add(OPENDML_STD_ENTRY_BYTES) <= to_read {
            let dw_offset = u32_le_at(slice, i)?;
            let dw_size = u32_le_at(slice, i.checked_add(4).ok_or(RiffError::MalformedData)?)?;

            let data_offset = base_offset.checked_add(u64::from(dw_offset)).ok_or(RiffError::MalformedData)?;
            let chunk_pos = data_offset.checked_sub(8).ok_or(RiffError::MalformedData)?;
            let size = dw_size & !OPENDML_NOT_KEYFRAME_BIT;
            let keyframe = (dw_size & OPENDML_NOT_KEYFRAME_BIT) == 0;

            if size > max_chunk_bytes {
                return Err(RiffError::LimitExceeded);
            }
            let data_end = data_offset.checked_add(u64::from(size)).ok_or(RiffError::MalformedData)?;
            if data_end > file_len {
                return Err(RiffError::Truncated);
            }

            // Verifie que `[chunk_pos, data_end]` est strictement contenu dans un segment `movi`.
            if movi_segments.last().is_none_or(|&(_, last_end)| chunk_pos >= last_end || data_end > last_end) {
                return Err(RiffError::OutOfSegments);
            }
            let seg_idx = movi_segments
                .partition_point(|&(seg_start, _)| seg_start <= chunk_pos)
                .checked_sub(1)
                .ok_or(RiffError::MalformedData)?;
            let &(seg_start, seg_end) = movi_segments.get(seg_idx).ok_or(RiffError::MalformedData)?;
            if chunk_pos < seg_start || data_end > seg_end {
                return Err(RiffError::MalformedData);
            }

            // Ordre strictement croissant sans chevauchement ni retour arriere.
            if let Some(prev_end) = *last_end
                && chunk_pos < prev_end
            {
                return Err(RiffError::MalformedData);
            }
            *last_end = Some(data_end);

            if !(ignore_zero_size && size == 0) {
                let padded_end = if !u64::from(size).is_multiple_of(2) && data_end < seg_end {
                    data_end.checked_add(1).ok_or(RiffError::MalformedData)?
                } else {
                    data_end
                };
                if let Some(slot) = last_end_per_segment.get_mut(seg_idx) {
                    *slot = Some(padded_end);
                }

                let flags = if keyframe { AVIIF_KEYFRAME } else { 0 };
                out.push(IndexedChunk { id: chunk_id, chunk_pos, data_offset, size, flags });
            }
            i = i.saturating_add(OPENDML_STD_ENTRY_BYTES);
        }

        remaining_bytes = remaining_bytes.saturating_sub(to_read_u64);
    }

    Ok(())
}

/// Sonde Option A d'un index OpenDML (`indx` + en-tetes `ix##` de 32 octets + derniere entree de 8 octets).
///
/// Toutes les lectures sont comptabilisees dans `bytes_read` (refus `ReadBudgetExceeded` au-dela de
/// `max_bytes_read`). Les entrees intermediaires des sous-index `ix##` ne sont pas lues ici : ce sont
/// les demultiplexeurs qui valident entree par entree a l'ouverture.
#[allow(clippy::too_many_arguments)]
pub fn probe_opendml_index_budgeted<R, F>(
    source: &mut R,
    file_len: u64,
    indx_start: u64,
    indx_len: u64,
    segments: &[RiffSegment],
    mut expected_stream_id_fn: F,
    max_entries: usize,
    max_chunk_bytes: u32,
    ignore_zero_size: bool,
    bytes_read: &mut u64,
    max_bytes_read: u64,
) -> Result<OpenDmlProbeSummary, RiffError>
where
    R: Read + Seek,
    F: FnMut([u8; 4]) -> bool,
{
    let movi_segments = extract_validated_movi_segments(segments, file_len)?;

    if indx_len < OPENDML_HEADER_BYTES {
        return Err(RiffError::MalformedData);
    }
    let indx_end = indx_start.checked_add(indx_len).ok_or(RiffError::MalformedData)?;
    if indx_end > file_len {
        return Err(RiffError::Truncated);
    }

    let hdr = read_fixed_budgeted::<_, 24>(source, indx_start, bytes_read, max_bytes_read)?;
    let longs_per_entry = u16_le_at(&hdr, 0)?;
    let index_sub_type = *hdr.get(2).ok_or(RiffError::MalformedData)?;
    let index_type = *hdr.get(3).ok_or(RiffError::MalformedData)?;
    let entries_in_use = u32_le_at(&hdr, 4)?;
    let chunk_id = four_bytes_at(&hdr, 8)?;

    if index_sub_type != 0 || !expected_stream_id_fn(chunk_id) {
        return Err(RiffError::MalformedData);
    }

    let mut total_entries = 0usize;
    let mut last_end_per_segment = vec![None; movi_segments.len()];
    let mut last_global_end: Option<u64> = None;

    match index_type {
        0x00 => {
            if longs_per_entry != 4 {
                return Err(RiffError::MalformedData);
            }
            let super_count = usize::try_from(entries_in_use).map_err(|_| RiffError::IndexTooLarge)?;
            if super_count > MAX_SUPER_INDEX_ENTRIES {
                return Err(RiffError::IndexTooLarge);
            }
            let needed = u64::from(entries_in_use)
                .checked_mul(OPENDML_SUPER_ENTRY_BYTES as u64)
                .and_then(|v| v.checked_add(OPENDML_HEADER_BYTES))
                .ok_or(RiffError::MalformedData)?;
            if needed > indx_len {
                return Err(RiffError::Truncated);
            }

            let super_bytes_len = super_count.checked_mul(OPENDML_SUPER_ENTRY_BYTES).ok_or(RiffError::IndexTooLarge)?;
            // Verifie le budget de lecture avant d'allouer le tampon du super-index.
            let projected =
                bytes_read.saturating_add(u64::try_from(super_bytes_len).map_err(|_| RiffError::ReadBudgetExceeded)?);
            if projected > max_bytes_read {
                return Err(RiffError::ReadBudgetExceeded);
            }
            let mut super_buf = vec![0u8; super_bytes_len];
            let entries_pos = indx_start.checked_add(OPENDML_HEADER_BYTES).ok_or(RiffError::MalformedData)?;
            read_exact_budgeted(source, entries_pos, &mut super_buf, bytes_read, max_bytes_read)?;

            let mut occupied_ranges: BTreeMap<u64, u64> = BTreeMap::new();
            let self_chunk_pos = indx_start.saturating_sub(8);
            insert_disjoint_range(&mut occupied_ranges, self_chunk_pos, indx_end)?;

            let mut idx = 0usize;
            while idx < super_count {
                let off = idx.checked_mul(OPENDML_SUPER_ENTRY_BYTES).ok_or(RiffError::MalformedData)?;
                let qw_offset = u64_le_at(&super_buf, off)?;
                let dw_size = u32_le_at(&super_buf, off.checked_add(8).ok_or(RiffError::MalformedData)?)?;

                if u64::from(dw_size) > MAX_STD_INDEX_BYTES {
                    return Err(RiffError::IndexTooLarge);
                }
                if u64::from(dw_size) < OPENDML_HEADER_BYTES {
                    return Err(RiffError::MalformedData);
                }
                let declared_end = qw_offset.checked_add(u64::from(dw_size)).ok_or(RiffError::MalformedData)?;
                if declared_end > file_len {
                    return Err(RiffError::Truncated);
                }
                let max_seg_end = segments.last().map_or(0, |s| s.riff_end);
                if qw_offset >= max_seg_end || declared_end > max_seg_end {
                    return Err(RiffError::OutOfSegments);
                }

                // Lit l'en-tete RIFF (8 o) + l'en-tete OpenDML (24 o) du sous-index en une lecture de 32 octets.
                let sub_hdr_end = qw_offset.checked_add(8).ok_or(RiffError::MalformedData)?;
                let sub_full_hdr_end = qw_offset.checked_add(32).ok_or(RiffError::MalformedData)?;
                if sub_full_hdr_end > file_len {
                    return Err(RiffError::Truncated);
                }
                let sub_hdr = read_fixed_budgeted::<_, 32>(source, qw_offset, bytes_read, max_bytes_read)?;
                let sub_id = four_bytes_at(&sub_hdr, 0)?;
                let sub_riff_size = u32_le_at(&sub_hdr, 4)?;
                if !is_opendml_subindex_id(sub_id) {
                    return Err(RiffError::MalformedData);
                }
                if u64::from(sub_riff_size) > MAX_STD_INDEX_BYTES {
                    return Err(RiffError::IndexTooLarge);
                }
                let sub_total = u64::from(sub_riff_size).checked_add(8).ok_or(RiffError::MalformedData)?;
                if u64::from(dw_size) != sub_total && dw_size != sub_riff_size {
                    return Err(RiffError::MalformedData);
                }
                let sub_payload_end =
                    sub_hdr_end.checked_add(u64::from(sub_riff_size)).ok_or(RiffError::MalformedData)?;
                if sub_payload_end > file_len {
                    return Err(RiffError::Truncated);
                }
                if sub_payload_end > max_seg_end {
                    return Err(RiffError::OutOfSegments);
                }
                if !range_inside_riff_segments(segments, qw_offset, sub_payload_end) {
                    return Err(RiffError::MalformedData);
                }
                insert_disjoint_range(&mut occupied_ranges, qw_offset, sub_payload_end)?;

                let std_hdr = sub_hdr.get(8..32).ok_or(RiffError::MalformedData)?;
                probe_std_index_tail_entry(
                    source,
                    file_len,
                    sub_hdr_end,
                    u64::from(sub_riff_size),
                    std_hdr,
                    &movi_segments,
                    &mut expected_stream_id_fn,
                    &mut total_entries,
                    max_entries,
                    max_chunk_bytes,
                    ignore_zero_size,
                    &mut last_global_end,
                    &mut last_end_per_segment,
                    bytes_read,
                    max_bytes_read,
                )?;
                idx = idx.saturating_add(1);
            }
        }
        0x01 => {
            if indx_len > MAX_STD_INDEX_BYTES {
                return Err(RiffError::IndexTooLarge);
            }
            probe_std_index_tail_entry(
                source,
                file_len,
                indx_start,
                indx_len,
                &hdr,
                &movi_segments,
                &mut expected_stream_id_fn,
                &mut total_entries,
                max_entries,
                max_chunk_bytes,
                ignore_zero_size,
                &mut last_global_end,
                &mut last_end_per_segment,
                bytes_read,
                max_bytes_read,
            )?;
        }
        _ => return Err(RiffError::MalformedData),
    }

    let total_u64 = u64::try_from(total_entries).map_err(|_| RiffError::IndexTooLarge)?;
    Ok(OpenDmlProbeSummary { total_entries: total_u64, last_end_per_segment })
}

#[allow(clippy::too_many_arguments)]
fn probe_std_index_tail_entry<R, F>(
    source: &mut R,
    file_len: u64,
    payload_start: u64,
    payload_len: u64,
    std_hdr: &[u8],
    movi_segments: &[(u64, u64)],
    expected_stream_id_fn: &mut F,
    total_entries: &mut usize,
    max_entries: usize,
    max_chunk_bytes: u32,
    ignore_zero_size: bool,
    last_global_end: &mut Option<u64>,
    last_end_per_segment: &mut [Option<u64>],
    bytes_read: &mut u64,
    max_bytes_read: u64,
) -> Result<(), RiffError>
where
    R: Read + Seek,
    F: FnMut([u8; 4]) -> bool,
{
    if payload_len < OPENDML_HEADER_BYTES {
        return Err(RiffError::MalformedData);
    }
    let longs_per_entry = u16_le_at(std_hdr, 0)?;
    let index_sub_type = *std_hdr.get(2).ok_or(RiffError::MalformedData)?;
    let index_type = *std_hdr.get(3).ok_or(RiffError::MalformedData)?;
    let entries_in_use = u32_le_at(std_hdr, 4)?;
    let chunk_id = four_bytes_at(std_hdr, 8)?;
    let base_offset = u64_le_at(std_hdr, 12)?;

    if longs_per_entry != 2 || index_sub_type != 0 || index_type != 0x01 {
        return Err(RiffError::MalformedData);
    }
    if !expected_stream_id_fn(chunk_id) {
        return Err(RiffError::MalformedData);
    }

    let count = usize::try_from(entries_in_use).map_err(|_| RiffError::IndexTooLarge)?;
    let new_total = total_entries.checked_add(count).ok_or(RiffError::IndexTooLarge)?;
    if new_total > max_entries {
        return Err(RiffError::IndexTooLarge);
    }
    *total_entries = new_total;

    let entries_bytes =
        u64::from(entries_in_use).checked_mul(OPENDML_STD_ENTRY_BYTES as u64).ok_or(RiffError::MalformedData)?;
    let needed = OPENDML_HEADER_BYTES.checked_add(entries_bytes).ok_or(RiffError::MalformedData)?;
    if needed > payload_len {
        return Err(RiffError::Truncated);
    }

    if entries_in_use == 0 {
        return Ok(());
    }

    // Lit d'abord la derniere entree (8 octets) du sous-index `ix##`.
    let entries_base = payload_start.checked_add(OPENDML_HEADER_BYTES).ok_or(RiffError::MalformedData)?;
    let last_idx = u64::from(entries_in_use).saturating_sub(1);
    let last_entry_off = entries_base
        .checked_add(last_idx.checked_mul(OPENDML_STD_ENTRY_BYTES as u64).ok_or(RiffError::MalformedData)?)
        .ok_or(RiffError::MalformedData)?;
    let entry_buf = read_fixed_budgeted::<_, 8>(source, last_entry_off, bytes_read, max_bytes_read)?;
    let (seg_idx, seg_end, chunk_pos, data_end, size) =
        validate_std_index_entry(&entry_buf, base_offset, file_len, movi_segments, max_chunk_bytes)?;

    if let Some(prev_end) = *last_global_end
        && chunk_pos < prev_end
    {
        return Err(RiffError::MalformedData);
    }
    *last_global_end = Some(data_end);

    if !(ignore_zero_size && size == 0) {
        update_last_end_per_segment(last_end_per_segment, seg_idx, data_end, size, seg_end)?;
        return Ok(());
    }

    // Si `ignore_zero_size` (son) et derniere entree vide : remonte l'`ix##` dans le budget
    // `max_bytes_read` pour trouver la derniere entree non vide, a l'identique du lecteur audio.
    const REV_BATCH_ENTRIES: usize = 64;
    let mut rev_buf = [0u8; REV_BATCH_ENTRIES * OPENDML_STD_ENTRY_BYTES];
    let mut remaining = last_idx;
    while remaining > 0 {
        let batch_u64 = remaining.min(REV_BATCH_ENTRIES as u64);
        let batch = usize::try_from(batch_u64).map_err(|_| RiffError::MalformedData)?;
        let start_idx = remaining.saturating_sub(batch_u64);
        let byte_len = batch.checked_mul(OPENDML_STD_ENTRY_BYTES).ok_or(RiffError::MalformedData)?;
        let read_off = entries_base
            .checked_add(start_idx.checked_mul(OPENDML_STD_ENTRY_BYTES as u64).ok_or(RiffError::MalformedData)?)
            .ok_or(RiffError::MalformedData)?;
        let slice = rev_buf.get_mut(..byte_len).ok_or(RiffError::MalformedData)?;
        read_exact_budgeted(source, read_off, slice, bytes_read, max_bytes_read)?;

        let mut i = batch;
        while i > 0 {
            i = i.saturating_sub(1);
            let off = i.checked_mul(OPENDML_STD_ENTRY_BYTES).ok_or(RiffError::MalformedData)?;
            let end_off = off.checked_add(OPENDML_STD_ENTRY_BYTES).ok_or(RiffError::MalformedData)?;
            let e = slice.get(off..end_off).ok_or(RiffError::MalformedData)?;
            let (e_seg_idx, e_seg_end, _e_pos, e_data_end, e_size) =
                validate_std_index_entry(e, base_offset, file_len, movi_segments, max_chunk_bytes)?;
            if e_size > 0 {
                update_last_end_per_segment(last_end_per_segment, e_seg_idx, e_data_end, e_size, e_seg_end)?;
                return Ok(());
            }
        }
        remaining = start_idx;
    }

    Ok(())
}

fn validate_std_index_entry(
    entry_buf: &[u8],
    base_offset: u64,
    file_len: u64,
    movi_segments: &[(u64, u64)],
    max_chunk_bytes: u32,
) -> Result<(usize, u64, u64, u64, u32), RiffError> {
    let dw_offset = u32_le_at(entry_buf, 0)?;
    let dw_size = u32_le_at(entry_buf, 4)?;
    let data_offset = base_offset.checked_add(u64::from(dw_offset)).ok_or(RiffError::MalformedData)?;
    let chunk_pos = data_offset.checked_sub(8).ok_or(RiffError::MalformedData)?;
    let size = dw_size & !OPENDML_NOT_KEYFRAME_BIT;

    if size > max_chunk_bytes {
        return Err(RiffError::LimitExceeded);
    }
    let data_end = data_offset.checked_add(u64::from(size)).ok_or(RiffError::MalformedData)?;
    if data_end > file_len {
        return Err(RiffError::Truncated);
    }
    if movi_segments.last().is_none_or(|&(_, last_end)| chunk_pos >= last_end || data_end > last_end) {
        return Err(RiffError::OutOfSegments);
    }
    let seg_idx = movi_segments
        .partition_point(|&(seg_start, _)| seg_start <= chunk_pos)
        .checked_sub(1)
        .ok_or(RiffError::MalformedData)?;
    let &(seg_start, seg_end) = movi_segments.get(seg_idx).ok_or(RiffError::MalformedData)?;
    if chunk_pos < seg_start || data_end > seg_end {
        return Err(RiffError::MalformedData);
    }
    Ok((seg_idx, seg_end, chunk_pos, data_end, size))
}

fn update_last_end_per_segment(
    last_end_per_segment: &mut [Option<u64>],
    seg_idx: usize,
    data_end: u64,
    size: u32,
    seg_end: u64,
) -> Result<(), RiffError> {
    let padded_end = if !u64::from(size).is_multiple_of(2) && data_end < seg_end {
        data_end.checked_add(1).ok_or(RiffError::MalformedData)?
    } else {
        data_end
    };
    if let Some(slot) = last_end_per_segment.get_mut(seg_idx)
        && slot.is_none_or(|prev| padded_end > prev)
    {
        *slot = Some(padded_end);
    }
    Ok(())
}

/// Indique si l'index d'une piste couvre deja `strh.dwLength` :
/// - `strh_length == 0` : longueur inconnue -> `false` ;
/// - `strh_sample_size == 0` (video, MP3 VBR et MP3 CBR produit par ffmpeg) : `indexed_chunks >= strh_length` ;
/// - `strh_sample_size > 0` (flux a taille d'echantillon fixe) : `indexed_bytes >= strh_length * strh_sample_size`.
pub fn index_covers_strh_length(
    indexed_chunks: u64,
    indexed_bytes: Option<u64>,
    strh_length: u32,
    strh_sample_size: u32,
) -> bool {
    if strh_length == 0 {
        return false;
    }
    if strh_sample_size == 0 {
        return indexed_chunks >= u64::from(strh_length);
    }
    let required_bytes = u128::from(strh_length).saturating_mul(u128::from(strh_sample_size));
    indexed_bytes.is_some_and(|bytes| u128::from(bytes) >= required_bytes)
}

/// Controle borne de fin de chaque segment `movi` apres la derniere entree indexee de la piste choisie
/// (ou depuis le debut du `movi` pour les segments sans entree indexee de cette piste).
///
/// Renvoie `Err(RiffError::MalformedData)` si un chunk non indexe correspondant a `is_unindexed_target`
/// est trouve avant la borne. Si plus de `max_tail_chunks` chunks sont parcourus sans trouver de chunk
/// cible, accepte (`Ok(())`) uniquement lorsque `accept_on_limit` est vrai (l'index couvre deja
/// `strh.dwLength`), sinon renvoie `Err(RiffError::LimitExceeded)`.
#[allow(clippy::too_many_arguments)]
pub fn verify_movi_tails<R, F>(
    source: &mut R,
    movi_segments: &[(u64, u64)],
    last_end_per_segment: &[Option<u64>],
    max_tail_chunks: u32,
    max_depth: usize,
    accept_on_limit: bool,
    is_unindexed_target: F,
) -> Result<(), RiffError>
where
    R: Read + Seek,
    F: FnMut([u8; 4], u32) -> bool,
{
    let mut bytes_read = 0u64;
    verify_movi_tails_budgeted(
        source,
        movi_segments,
        last_end_per_segment,
        max_tail_chunks,
        max_depth,
        accept_on_limit,
        &mut bytes_read,
        u64::MAX,
        is_unindexed_target,
    )
}

/// Comme [`verify_movi_tails`], en comptabilisant chaque octet lu dans `bytes_read`
/// avec refus explicite [`RiffError::ReadBudgetExceeded`] au-dela de `max_bytes_read`.
#[allow(clippy::too_many_arguments)]
pub fn verify_movi_tails_budgeted<R, F>(
    source: &mut R,
    movi_segments: &[(u64, u64)],
    last_end_per_segment: &[Option<u64>],
    max_tail_chunks: u32,
    max_depth: usize,
    accept_on_limit: bool,
    bytes_read: &mut u64,
    max_bytes_read: u64,
    mut is_unindexed_target: F,
) -> Result<(), RiffError>
where
    R: Read + Seek,
    F: FnMut([u8; 4], u32) -> bool,
{
    let mut skipped_chunks = 0u32;
    for (seg_idx, &(seg_start, seg_end)) in movi_segments.iter().enumerate() {
        let scan_start = last_end_per_segment.get(seg_idx).copied().flatten().unwrap_or(seg_start);
        if scan_start > seg_end {
            return Err(RiffError::MalformedData);
        }
        if scan_start < seg_end {
            walk_movi_tail(
                source,
                scan_start,
                seg_end,
                1,
                &mut skipped_chunks,
                max_tail_chunks,
                max_depth,
                accept_on_limit,
                bytes_read,
                max_bytes_read,
                &mut is_unindexed_target,
            )?;
            if skipped_chunks > max_tail_chunks {
                return Ok(());
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn walk_movi_tail<R, F>(
    source: &mut R,
    mut pos: u64,
    end: u64,
    depth: usize,
    skipped_chunks: &mut u32,
    max_tail_chunks: u32,
    max_depth: usize,
    accept_on_limit: bool,
    bytes_read: &mut u64,
    max_bytes_read: u64,
    is_unindexed_target: &mut F,
) -> Result<(), RiffError>
where
    R: Read + Seek,
    F: FnMut([u8; 4], u32) -> bool,
{
    if depth > max_depth {
        return Err(RiffError::NestingTooDeep);
    }
    while pos < end {
        let header_end = pos.checked_add(8).ok_or(RiffError::MalformedData)?;
        if header_end > end {
            return Err(RiffError::Truncated);
        }
        *skipped_chunks = skipped_chunks.saturating_add(1);
        if *skipped_chunks > max_tail_chunks {
            return if accept_on_limit { Ok(()) } else { Err(RiffError::LimitExceeded) };
        }
        if accept_on_limit && bytes_read.saturating_add(8) > max_bytes_read {
            *skipped_chunks = max_tail_chunks.saturating_add(1);
            return Ok(());
        }
        let head = read_fixed_budgeted::<_, 8>(source, pos, bytes_read, max_bytes_read)?;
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
            if accept_on_limit && bytes_read.saturating_add(4) > max_bytes_read {
                *skipped_chunks = max_tail_chunks.saturating_add(1);
                return Ok(());
            }
            let list_type = read_fixed_budgeted::<_, 4>(source, header_end, bytes_read, max_bytes_read)?;
            if list_type == *b"rec " {
                let sub_start = header_end.checked_add(4).ok_or(RiffError::MalformedData)?;
                walk_movi_tail(
                    source,
                    sub_start,
                    payload_end,
                    depth.saturating_add(1),
                    skipped_chunks,
                    max_tail_chunks,
                    max_depth,
                    accept_on_limit,
                    bytes_read,
                    max_bytes_read,
                    is_unindexed_target,
                )?;
                if *skipped_chunks > max_tail_chunks {
                    return Ok(());
                }
            }
        } else if is_unindexed_target(id, size) {
            return Err(RiffError::MalformedData);
        }
        pos = next_pos;
    }
    Ok(())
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

    fn build_opendml_header(longs: u16, sub_type: u8, idx_type: u8, count: u32, id: &[u8; 4], base: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(24);
        out.extend_from_slice(&longs.to_le_bytes());
        out.push(sub_type);
        out.push(idx_type);
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(id);
        out.extend_from_slice(&base.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out
    }

    /// Construit un AVI OpenDML minimal a `num_segments` segments (`RIFF AVI ` + `RIFF AVIX`...),
    /// avec 2 chunks `00dc` par segment et un super-index `indx` + sous-index `ix00`.
    /// Renvoie `(bytes, indx_payload_start, indx_payload_len, movi_segments)`.
    fn build_valid_opendml_multi_segment(num_segments: usize) -> (Vec<u8>, u64, u64, Vec<(u64, u64)>) {
        let mut file = Vec::new();
        let super_len = 24 + num_segments * 16;
        let mut indx_placeholder = vec![0u8; super_len];
        let mut super_entries = Vec::new();
        let mut movi_segments = Vec::new();
        let mut indx_payload_start = 0u64;

        for seg in 0..num_segments {
            let form = if seg == 0 { b"AVI " } else { b"AVIX" };
            let mut body = form.to_vec();
            if seg == 0 {
                // Place `indx` dans un chunk `LIST hdrl` factice pour connaitre son offset absolu.
                let hdrl_start_in_file = (file.len() + 8 + body.len()) as u64;
                // LIST (4) + size (4) + hdrl (4) + indx (4) + size (4) = 20 octets avant payload indx
                indx_payload_start = hdrl_start_in_file + 20;
                let mut hdrl_body = Vec::new();
                push_chunk(&mut hdrl_body, b"indx", &indx_placeholder);
                body.extend_from_slice(&make_list(b"hdrl", &hdrl_body));
            }
            let movi_list_pos = (file.len() + 8 + body.len()) as u64;
            let movi_body_start = movi_list_pos + 12;
            let mut movi_body = Vec::new();
            let mut std_entries = Vec::new();
            for frame_i in 0..2u32 {
                let chunk_rel = movi_body.len() as u64;
                let payload = format!("ZZ-TEST-s{seg}-f{frame_i}");
                push_chunk(&mut movi_body, b"00dc", payload.as_bytes());
                let data_rel = (4 + chunk_rel + 8) as u32;
                let dw_size = (payload.len() as u32) | if frame_i == 0 { 0 } else { 0x8000_0000 };
                std_entries.extend_from_slice(&data_rel.to_le_bytes());
                std_entries.extend_from_slice(&dw_size.to_le_bytes());
            }
            let ix_abs_pos = movi_body_start + movi_body.len() as u64;
            let mut ix_payload = build_opendml_header(2, 0, 1, 2, b"00dc", movi_list_pos + 8);
            ix_payload.extend_from_slice(&std_entries);
            push_chunk(&mut movi_body, b"ix00", &ix_payload);
            let movi_end = movi_body_start + movi_body.len() as u64;
            movi_segments.push((movi_body_start, movi_end));

            super_entries.extend_from_slice(&ix_abs_pos.to_le_bytes());
            super_entries.extend_from_slice(&((ix_payload.len() + 8) as u32).to_le_bytes());
            super_entries.extend_from_slice(&2u32.to_le_bytes());

            body.extend_from_slice(&make_list(b"movi", &movi_body));
            push_chunk(&mut file, b"RIFF", &body);
        }

        indx_placeholder = build_opendml_header(4, 0, 0, num_segments as u32, b"00dc", 0);
        indx_placeholder.extend_from_slice(&super_entries);
        let start = indx_payload_start as usize;
        file[start..start + indx_placeholder.len()].copy_from_slice(&indx_placeholder);

        (file, indx_payload_start, indx_placeholder.len() as u64, movi_segments)
    }

    #[test]
    fn riff_parse_riff_segments_handles_multi_avix_and_rejects_hostile() {
        let (file, _, _, expected_movis) = build_valid_opendml_multi_segment(3);
        let segs = parse_riff_segments(&mut Cursor::new(&file), file.len() as u64, MAX_RIFF_SEGMENTS)
            .expect("3 segments valides");
        assert_eq!(segs.len(), 3);
        assert!(!segs[0].is_avix && segs[1].is_avix && segs[2].is_avix);
        assert_eq!(segs.iter().map(|s| s.movi.unwrap()).collect::<Vec<_>>(), expected_movis);

        // Depassement max_segments -> LimitExceeded
        assert_eq!(parse_riff_segments(&mut Cursor::new(&file), file.len() as u64, 2), Err(RiffError::LimitExceeded));

        // Troncature du dernier segment AVIX -> Truncated
        assert_eq!(
            parse_riff_segments(&mut Cursor::new(&file[..file.len() - 4]), (file.len() - 4) as u64, MAX_RIFF_SEGMENTS),
            Err(RiffError::Truncated)
        );

        // Octets residuels en fin de fichier (ex. etiquette ID3 ou remplissage) -> ignores proprement.
        let mut with_id3 = file.clone();
        with_id3.extend_from_slice(b"TAGZZ-TEST-etiquette-fin-de-fichier");
        let segs_id3 = parse_riff_segments(&mut Cursor::new(&with_id3), with_id3.len() as u64, MAX_RIFF_SEGMENTS)
            .expect("octets residuels ID3 apres dernier segment doivent etre ignores");
        assert_eq!(segs_id3.len(), 3);

        let mut with_pad = file.clone();
        with_pad.extend_from_slice(&[0u8; 3]);
        let segs_pad = parse_riff_segments(&mut Cursor::new(&with_pad), with_pad.len() as u64, MAX_RIFF_SEGMENTS)
            .expect("remplissage < 4 octets en fin de fichier doit etre ignore");
        assert_eq!(segs_pad.len(), 3);

        // Segment suivant non-AVIX (commence par RIFF) -> MalformedData
        let mut bad_next = file.clone();
        bad_next.extend_from_slice(b"RIFF\x04\0\0\0WAVE");
        assert_eq!(
            parse_riff_segments(&mut Cursor::new(&bad_next), bad_next.len() as u64, MAX_RIFF_SEGMENTS),
            Err(RiffError::MalformedData)
        );

        // En-tete suivant tronque (6 octets en fin de fichier) -> Truncated
        let mut trunc_next = file.clone();
        trunc_next.extend_from_slice(b"RIFF\x10\0");
        assert_eq!(
            parse_riff_segments(&mut Cursor::new(&trunc_next), trunc_next.len() as u64, MAX_RIFF_SEGMENTS),
            Err(RiffError::Truncated)
        );

        // Taille RIFF < 4 -> MalformedData
        let bad_size = b"RIFF\x02\0\0\0AVI ".to_vec();
        assert_eq!(
            parse_riff_segments(&mut Cursor::new(&bad_size), bad_size.len() as u64, MAX_RIFF_SEGMENTS),
            Err(RiffError::MalformedData)
        );

        // Fichier signature seule F.1 (`RIFF\x24\0\0\0AVI ` + zeros) accepte
        let mut sig_only = vec![0u8; 44];
        sig_only[0..4].copy_from_slice(b"RIFF");
        sig_only[4..8].copy_from_slice(&36u32.to_le_bytes());
        sig_only[8..12].copy_from_slice(b"AVI ");
        let sig_segs = parse_riff_segments(&mut Cursor::new(&sig_only), sig_only.len() as u64, MAX_RIFF_SEGMENTS)
            .expect("signature seule acceptee");
        assert_eq!(sig_segs.len(), 1);
        assert_eq!(sig_segs[0].movi, None);
    }

    #[test]
    fn riff_parse_opendml_index_valid_multi_segment_and_direct_std_index() {
        let (file, indx_start, indx_len, _) = build_valid_opendml_multi_segment(2);
        let segs = parse_riff_segments(&mut Cursor::new(&file), file.len() as u64, MAX_RIFF_SEGMENTS)
            .expect("segments valides");
        let parsed = parse_opendml_index(
            &mut Cursor::new(&file),
            file.len() as u64,
            indx_start,
            indx_len,
            &segs,
            |id| id == *b"00dc",
            100,
            1024,
            false,
        )
        .expect("super-index 2 segments valide");
        assert_eq!(parsed.chunks.len(), 4);
        assert!(parsed.last_end_per_segment.iter().all(Option::is_some));
        assert_eq!(parsed.chunks[0].flags, AVIIF_KEYFRAME);
        assert_eq!(parsed.chunks[1].flags, 0);
        assert_eq!(parsed.chunks[2].flags, AVIIF_KEYFRAME);
        assert_eq!(parsed.chunks[3].flags, 0);

        // Controle borne de fin de segment : aucun chunk video non indexe en fin de movi.
        let movis: Vec<(u64, u64)> = segs.iter().map(|s| s.movi.unwrap()).collect();
        verify_movi_tails(
            &mut Cursor::new(&file),
            &movis,
            &parsed.last_end_per_segment,
            MAX_TAIL_SCAN_CHUNKS,
            32,
            false,
            |id, _| id == *b"00dc",
        )
        .expect("fin de segment propre");

        // Verifie la lecture reelle de chaque chunk (y compris dans le 2e segment)
        for (i, c) in parsed.chunks.iter().enumerate() {
            let data = read_verified_chunk(&mut Cursor::new(&file), c.chunk_pos, c.id, c.size, 1024)
                .expect("lecture verifiee");
            let expected = format!("ZZ-TEST-s{}-f{}", i / 2, i % 2);
            assert_eq!(data, expected.as_bytes());
        }

        // Index standard direct (`bIndexType == 0x01`) dans un `indx`
        let mut direct_movi = Vec::new();
        push_chunk(&mut direct_movi, b"01wb", b"ZZ-TEST-audio");
        let (mut buf, m_start, m_end, _, _) = build_movi_and_idx1(&direct_movi, &[]);
        let mut std_idx = build_opendml_header(2, 0, 1, 1, b"01wb", m_start - 4);
        std_idx.extend_from_slice(&12u32.to_le_bytes()); // 4 ('movi') + 8 (hdr)
        std_idx.extend_from_slice(&(13u32).to_le_bytes());
        let idx_pos = push_chunk(&mut buf, b"indx", &std_idx);
        let direct_seg =
            [RiffSegment { riff_start: 0, riff_end: buf.len() as u64, is_avix: false, movi: Some((m_start, m_end)) }];
        let direct = parse_opendml_index(
            &mut Cursor::new(&buf),
            buf.len() as u64,
            idx_pos + 8,
            std_idx.len() as u64,
            &direct_seg,
            |id| id == *b"01wb",
            100,
            1024,
            true,
        )
        .expect("index standard direct valide");
        assert_eq!(direct.chunks.len(), 1);
        assert_eq!(direct.chunks[0].size, 13);
    }

    #[test]
    fn riff_parse_opendml_index_rejects_hostile_cases() {
        let (base_file, indx_start, indx_len, _) = build_valid_opendml_multi_segment(2);
        let segs = parse_riff_segments(&mut Cursor::new(&base_file), base_file.len() as u64, MAX_RIFF_SEGMENTS)
            .expect("segments");
        let movis: Vec<(u64, u64)> = segs.iter().map(|s| s.movi.unwrap()).collect();
        let entry0_off = (indx_start + 24) as usize;
        let entry1_off = (indx_start + 24 + 16) as usize;

        // 1. Doublon de sous-index (entree 1 pointe vers le meme `qwOffset` que entree 0)
        // avec `entries_in_use == 0` dans `ix00` : prouve que l'echec vient du doublon, pas de l'ordre.
        let mut dup = base_file.clone();
        let qw0 = u64::from_le_bytes(dup[entry0_off..entry0_off + 8].try_into().unwrap());
        let sz0 = u32::from_le_bytes(dup[entry0_off + 8..entry0_off + 12].try_into().unwrap());
        // Met `nEntriesInUse = 0` dans `ix00` pour que l'ordre croissant ne se declenche jamais.
        let ix0_n_entries_off = (qw0 + 8 + 4) as usize;
        dup[ix0_n_entries_off..ix0_n_entries_off + 4].copy_from_slice(&0u32.to_le_bytes());
        dup[entry1_off..entry1_off + 8].copy_from_slice(&qw0.to_le_bytes());
        dup[entry1_off + 8..entry1_off + 12].copy_from_slice(&sz0.to_le_bytes());
        assert_eq!(
            parse_opendml_index(
                &mut Cursor::new(&dup),
                dup.len() as u64,
                indx_start,
                indx_len,
                &segs,
                |_| true,
                100,
                1024,
                false
            ),
            Err(RiffError::MalformedData)
        );
        // Meme refus en sonde Option A.
        let mut br = 0u64;
        assert_eq!(
            probe_opendml_index_budgeted(
                &mut Cursor::new(&dup),
                dup.len() as u64,
                indx_start,
                indx_len,
                &segs,
                |_| true,
                100,
                1024,
                false,
                &mut br,
                64 * 1024
            ),
            Err(RiffError::MalformedData)
        );

        // 2. Debordement 64 bits sur `qwOffset + dwSize`
        let mut ovf = base_file.clone();
        ovf[entry0_off..entry0_off + 8].copy_from_slice(&(u64::MAX - 4).to_le_bytes());
        assert_eq!(
            parse_opendml_index(
                &mut Cursor::new(&ovf),
                ovf.len() as u64,
                indx_start,
                indx_len,
                &segs,
                |_| true,
                100,
                1024,
                false
            ),
            Err(RiffError::MalformedData)
        );

        // 3. `qwOffset` hors fichier -> Truncated
        let mut oob = base_file.clone();
        let oob_off = (oob.len() as u64) + 100;
        oob[entry0_off..entry0_off + 8].copy_from_slice(&oob_off.to_le_bytes());
        assert_eq!(
            parse_opendml_index(
                &mut Cursor::new(&oob),
                oob.len() as u64,
                indx_start,
                indx_len,
                &segs,
                |_| true,
                100,
                1024,
                false
            ),
            Err(RiffError::Truncated)
        );

        // 4. `dwSize` menteur (ne correspond pas au chunk `ix00`) -> MalformedData
        let mut bad_sz = base_file.clone();
        bad_sz[entry0_off + 8..entry0_off + 12].copy_from_slice(&(sz0 + 4).to_le_bytes());
        assert_eq!(
            parse_opendml_index(
                &mut Cursor::new(&bad_sz),
                bad_sz.len() as u64,
                indx_start,
                indx_len,
                &segs,
                |_| true,
                100,
                1024,
                false
            ),
            Err(RiffError::MalformedData)
        );

        // 5. Chevauchement entre deux entrees dans `ix00` -> MalformedData
        let mut overlap = base_file.clone();
        let ix0_entries_off = (qw0 + 8 + 24) as usize;
        let first_dw_off = u32::from_le_bytes(overlap[ix0_entries_off..ix0_entries_off + 4].try_into().unwrap());
        overlap[ix0_entries_off + 8..ix0_entries_off + 12].copy_from_slice(&first_dw_off.to_le_bytes());
        assert_eq!(
            parse_opendml_index(
                &mut Cursor::new(&overlap),
                overlap.len() as u64,
                indx_start,
                indx_len,
                &segs,
                |_| true,
                100,
                1024,
                false
            ),
            Err(RiffError::MalformedData)
        );

        // 6. Taille d'entree depassant `max_chunk_bytes` -> LimitExceeded
        assert_eq!(
            parse_opendml_index(
                &mut Cursor::new(&base_file),
                base_file.len() as u64,
                indx_start,
                indx_len,
                &segs,
                |_| true,
                100,
                4,
                false
            ),
            Err(RiffError::LimitExceeded)
        );

        // 7. Total d'entrees depassant `max_entries` -> IndexTooLarge
        assert_eq!(
            parse_opendml_index(
                &mut Cursor::new(&base_file),
                base_file.len() as u64,
                indx_start,
                indx_len,
                &segs,
                |_| true,
                3,
                1024,
                false
            ),
            Err(RiffError::IndexTooLarge)
        );

        // 8. Segment AVIX non couvert par l'index (`nEntriesInUse = 1` sur 2 segments) :
        // `last_end_per_segment[1] == None`, puis `verify_movi_tails` detecte le chunk `00dc` non indexe -> MalformedData.
        let mut partial = base_file.clone();
        let n_entries_off = (indx_start + 4) as usize;
        partial[n_entries_off..n_entries_off + 4].copy_from_slice(&1u32.to_le_bytes());
        let res = parse_opendml_index(
            &mut Cursor::new(&partial),
            partial.len() as u64,
            indx_start,
            indx_len,
            &segs,
            |_| true,
            100,
            1024,
            false,
        )
        .expect("parse reussi avant controle de fin de segment");
        assert!(res.last_end_per_segment[0].is_some());
        assert!(res.last_end_per_segment[1].is_none());
        assert_eq!(
            verify_movi_tails(
                &mut Cursor::new(&partial),
                &movis,
                &res.last_end_per_segment,
                MAX_TAIL_SCAN_CHUNKS,
                32,
                false,
                |id, _| id == *b"00dc"
            ),
            Err(RiffError::MalformedData)
        );

        // 9. Nombre d'entrees super-index > MAX_SUPER_INDEX_ENTRIES -> IndexTooLarge
        let mut huge_super = base_file.clone();
        huge_super[n_entries_off..n_entries_off + 4]
            .copy_from_slice(&((MAX_SUPER_INDEX_ENTRIES as u32) + 1).to_le_bytes());
        assert_eq!(
            parse_opendml_index(
                &mut Cursor::new(&huge_super),
                huge_super.len() as u64,
                indx_start,
                indx_len,
                &segs,
                |_| true,
                100,
                1024,
                false
            ),
            Err(RiffError::IndexTooLarge)
        );

        // 10. Depassement du budget MAX_OPENDML_INDEX_ENTRIES (500 001 entrees) -> IndexTooLarge immediat
        let mut over_500k = base_file.clone();
        over_500k[ix0_n_entries_off..ix0_n_entries_off + 4]
            .copy_from_slice(&((MAX_OPENDML_INDEX_ENTRIES as u32) + 1).to_le_bytes());
        assert_eq!(
            parse_opendml_index(
                &mut Cursor::new(&over_500k),
                over_500k.len() as u64,
                indx_start,
                indx_len,
                &segs,
                |_| true,
                MAX_OPENDML_INDEX_ENTRIES,
                1024,
                false
            ),
            Err(RiffError::IndexTooLarge)
        );

        // 11. Point 6 : sous-index `ix00` place hors de tout segment RIFF (dans octets residuels en fin de fichier)
        let mut outside_ix = base_file.clone();
        let fake_ix_pos = outside_ix.len() as u64;
        let fake_ix_payload = build_opendml_header(2, 0, 1, 0, b"00dc", 0);
        push_chunk(&mut outside_ix, b"ix00", &fake_ix_payload);
        outside_ix[entry1_off..entry1_off + 8].copy_from_slice(&fake_ix_pos.to_le_bytes());
        outside_ix[entry1_off + 8..entry1_off + 12]
            .copy_from_slice(&((fake_ix_payload.len() + 8) as u32).to_le_bytes());
        assert_eq!(
            parse_opendml_index(
                &mut Cursor::new(&outside_ix),
                outside_ix.len() as u64,
                indx_start,
                indx_len,
                &segs,
                |_| true,
                100,
                1024,
                false
            ),
            Err(RiffError::OutOfSegments)
        );

        // 12. Point 6 : deux sous-index `ix##` dont les plages se chevauchent partiellement -> MalformedData.
        // On imbrique un faux en-tete `ix00` (0 entree) 8 octets apres le debut de `ix00` existant.
        let mut overlap_ix = base_file;
        let fake_inner_pos = qw0 + 8 + 24; // dans la zone des entrees de `ix00`
        let inner_payload = build_opendml_header(2, 0, 1, 0, b"00dc", 0);
        // `ix00` existant a 24 + 16 = 40 o de payload ; on met `nEntriesInUse = 0` sur `ix00`
        // pour qu'il ne lise pas les octets ecrases, puis on ecrit un chunk `ix00` de 24 o en plein milieu.
        overlap_ix[ix0_n_entries_off..ix0_n_entries_off + 4].copy_from_slice(&0u32.to_le_bytes());
        let inner_start = (qw0 + 8 + 12) as usize;
        // Pour que `inner_start + 8 + 24` tienne dans `ix00` (taille totale 48 o) : non, 12 + 32 = 44 <= 48 !
        let _ = fake_inner_pos;
        overlap_ix[inner_start..inner_start + 4].copy_from_slice(b"ix00");
        overlap_ix[inner_start + 4..inner_start + 8].copy_from_slice(&(inner_payload.len() as u32).to_le_bytes());
        overlap_ix[inner_start + 8..inner_start + 8 + inner_payload.len()].copy_from_slice(&inner_payload);
        overlap_ix[entry1_off..entry1_off + 8].copy_from_slice(&(inner_start as u64).to_le_bytes());
        overlap_ix[entry1_off + 8..entry1_off + 12].copy_from_slice(&((inner_payload.len() + 8) as u32).to_le_bytes());
        assert_eq!(
            parse_opendml_index(
                &mut Cursor::new(&overlap_ix),
                overlap_ix.len() as u64,
                indx_start,
                indx_len,
                &segs,
                |_| true,
                100,
                1024,
                false
            ),
            Err(RiffError::MalformedData)
        );
    }

    #[test]
    fn riff_verify_movi_tails_enforces_limit_and_detects_unindexed_chunk() {
        let mut movi = Vec::new();
        for _ in 0..10 {
            push_chunk(&mut movi, b"01wb", b"ZZ");
        }
        let movis = [(0u64, movi.len() as u64)];
        // Aucun chunk `00dc` -> OK si la borne suffit.
        assert_eq!(
            verify_movi_tails(&mut Cursor::new(&movi), &movis, &[None], 10, 32, false, |id, _| id == *b"00dc"),
            Ok(())
        );
        // Borne depassee (9 < 10 chunks sautes) : refuse si accept_on_limit == false, accepte si true.
        assert_eq!(
            verify_movi_tails(&mut Cursor::new(&movi), &movis, &[None], 9, 32, false, |id, _| id == *b"00dc"),
            Err(RiffError::LimitExceeded)
        );
        assert_eq!(
            verify_movi_tails(&mut Cursor::new(&movi), &movis, &[None], 9, 32, true, |id, _| id == *b"00dc"),
            Ok(())
        );
        // Chunk `00dc` non indexe en fin de segment -> MalformedData meme si accept_on_limit == true.
        push_chunk(&mut movi, b"00dc", b"ZZ-unindexed");
        let movis2 = [(0u64, movi.len() as u64)];
        assert_eq!(
            verify_movi_tails(&mut Cursor::new(&movi), &movis2, &[None], 20, 32, true, |id, _| id == *b"00dc"),
            Err(RiffError::MalformedData)
        );
        // Budget d'octets depasse en mode budgeted -> ReadBudgetExceeded.
        let mut br = 0u64;
        assert_eq!(
            verify_movi_tails_budgeted(
                &mut Cursor::new(&movi),
                &movis2,
                &[None],
                20,
                32,
                false,
                &mut br,
                16,
                |id, _| id == *b"00dc"
            ),
            Err(RiffError::ReadBudgetExceeded)
        );
        // Formule index_covers_strh_length : 0 -> false ; sample_size == 0 -> chunks ; sample_size > 0 -> octets.
        assert!(!index_covers_strh_length(10, Some(1000), 0, 0));
        assert!(index_covers_strh_length(116, None, 116, 0));
        assert!(!index_covers_strh_length(115, None, 116, 0));
        assert!(index_covers_strh_length(10, Some(48_483), 48_483, 1));
        assert!(!index_covers_strh_length(10, Some(48_482), 48_483, 1));
        assert!(!index_covers_strh_length(10, None, 10, 1));
    }

    #[test]
    fn riff_parse_opendml_index_accepts_consecutive_zero_size_entries() {
        // Entrees de taille nulle (`size == 0`, images repetees) consecutives dans 2 segments.
        let mut file = Vec::new();
        let super_len = 24 + 2 * 16;
        let mut indx_payload_start = 0u64;
        let mut super_entries = Vec::new();

        for seg in 0..2usize {
            let mut body = if seg == 0 { b"AVI ".to_vec() } else { b"AVIX".to_vec() };
            if seg == 0 {
                indx_payload_start = (file.len() + 8 + body.len() + 20) as u64;
                let mut hdrl_body = Vec::new();
                push_chunk(&mut hdrl_body, b"indx", &vec![0u8; super_len]);
                body.extend_from_slice(&make_list(b"hdrl", &hdrl_body));
            }
            let movi_list_pos = (file.len() + 8 + body.len()) as u64;
            let movi_body_start = movi_list_pos + 12;
            let mut movi_body = Vec::new();
            let mut std_entries = Vec::new();

            // 1 chunk normal + 2 chunks consecutifs de taille 0 (non-keyframe bit 31 = 1)
            let payloads: [&[u8]; 3] = [b"ZZ-TEST-key", b"", b""];
            for (i, payload) in payloads.iter().enumerate() {
                let chunk_rel = movi_body.len() as u64;
                push_chunk(&mut movi_body, b"00dc", payload);
                let data_rel = (4 + chunk_rel + 8) as u32;
                let dw_size = (payload.len() as u32) | if i == 0 { 0 } else { OPENDML_NOT_KEYFRAME_BIT };
                std_entries.extend_from_slice(&data_rel.to_le_bytes());
                std_entries.extend_from_slice(&dw_size.to_le_bytes());
            }

            let ix_abs_pos = movi_body_start + movi_body.len() as u64;
            let mut ix_payload = build_opendml_header(2, 0, 1, 3, b"00dc", movi_list_pos + 8);
            ix_payload.extend_from_slice(&std_entries);
            push_chunk(&mut movi_body, b"ix00", &ix_payload);

            super_entries.extend_from_slice(&ix_abs_pos.to_le_bytes());
            super_entries.extend_from_slice(&((ix_payload.len() + 8) as u32).to_le_bytes());
            super_entries.extend_from_slice(&3u32.to_le_bytes());

            body.extend_from_slice(&make_list(b"movi", &movi_body));
            push_chunk(&mut file, b"RIFF", &body);
        }

        let mut super_idx = build_opendml_header(4, 0, 0, 2, b"00dc", 0);
        super_idx.extend_from_slice(&super_entries);
        let start = indx_payload_start as usize;
        file[start..start + super_idx.len()].copy_from_slice(&super_idx);

        let segs = parse_riff_segments(&mut Cursor::new(&file), file.len() as u64, MAX_RIFF_SEGMENTS)
            .expect("segments valides");
        let parsed = parse_opendml_index(
            &mut Cursor::new(&file),
            file.len() as u64,
            indx_payload_start,
            super_idx.len() as u64,
            &segs,
            |id| id == *b"00dc",
            MAX_OPENDML_INDEX_ENTRIES,
            1024,
            false,
        )
        .expect("entrees OpenDML de taille 0 consecutives doivent etre acceptees");
        assert_eq!(parsed.chunks.len(), 6);
        assert!(parsed.last_end_per_segment.iter().all(Option::is_some));
        assert_eq!(parsed.chunks[0].size, 11);
        assert_eq!(parsed.chunks[1].size, 0);
        assert_eq!(parsed.chunks[2].size, 0);
        assert_eq!(parsed.chunks[3].size, 11);
        assert_eq!(parsed.chunks[4].size, 0);
        assert_eq!(parsed.chunks[5].size, 0);
    }

    #[test]
    fn riff_rejects_lost_segment_avix_damaged_or_truncated_riff_prefix_and_keeps_id3_padding() {
        let mut base = Vec::new();
        let mut body0 = b"AVI ".to_vec();
        let mut movi0 = Vec::new();
        push_chunk(&mut movi0, b"00dc", b"ZZ-TEST");
        body0.extend_from_slice(&make_list(b"movi", &movi0));
        push_chunk(&mut base, b"RIFF", &body0);

        // 1. Debut de `RIFF` de moins de 12 octets en fin de fichier -> Truncated.
        for prefix in [
            b"R".as_slice(),
            b"RI".as_slice(),
            b"RIF".as_slice(),
            b"RIFF".as_slice(),
            b"RIFF\x20\0\0\0".as_slice(),
            b"RIFF\x20\0\0\0AVI".as_slice(),
        ] {
            let mut f = base.clone();
            f.extend_from_slice(prefix);
            assert_eq!(
                parse_riff_segments(&mut Cursor::new(&f), f.len() as u64, MAX_RIFF_SEGMENTS),
                Err(RiffError::Truncated),
                "prefix={prefix:?} doit etre refuse"
            );
        }

        // 2. Octets restants portant `AVIX` a l'offset +8..+12 meme si `RIFF` est abime -> MalformedData.
        let mut damaged_avix = base.clone();
        damaged_avix.extend_from_slice(b"XIFF\x10\0\0\0AVIX123456789012");
        assert_eq!(
            parse_riff_segments(&mut Cursor::new(&damaged_avix), damaged_avix.len() as u64, MAX_RIFF_SEGMENTS),
            Err(RiffError::MalformedData)
        );

        // 3. ID3 et remplissage restent ignores.
        for tail in [b"TAG".as_slice(), b"ID3\x03\0\0\0\0\0\0\0\0\0\0".as_slice(), &[0u8; 3], &[0u8; 16]] {
            let mut f = base.clone();
            f.extend_from_slice(tail);
            let segs = parse_riff_segments(&mut Cursor::new(&f), f.len() as u64, MAX_RIFF_SEGMENTS)
                .expect("ID3/remplissage doit etre ignore");
            assert_eq!(segs.len(), 1);
        }
    }

    #[test]
    fn riff_opendml_subindex_straddling_riff_end_returns_out_of_segments() {
        // `ix00` place dans un `JUNK` en fin de `RIFF AVI ` de sorte que `qwOffset + dwSize == riff_end`
        // (`dwSize == sub_riff_size`, sans les 8 o d'en-tete) tandis que la vraie fin
        // `qwOffset + 8 + sub_riff_size == riff_end + 8` deborde sur 8 octets hors RIFF.
        let mut body = b"AVI ".to_vec();
        let super_len = 24 + 16;
        let mut hdrl_body = Vec::new();
        push_chunk(&mut hdrl_body, b"indx", &vec![0u8; super_len]);
        body.extend_from_slice(&make_list(b"hdrl", &hdrl_body));

        let movi_list_pos = (8 + body.len()) as u64;
        let mut movi_body = Vec::new();
        let r0 = movi_body.len() as u64;
        push_chunk(&mut movi_body, b"00dc", b"ZZ-TEST");
        body.extend_from_slice(&make_list(b"movi", &movi_body));

        let mut ix_payload = build_opendml_header(2, 0, 1, 1, b"00dc", movi_list_pos + 8);
        ix_payload.extend_from_slice(&((4 + r0 + 8) as u32).to_le_bytes());
        ix_payload.extend_from_slice(&7u32.to_le_bytes());
        let sub_riff_size = ix_payload.len() as u32; // 32 octets

        // On coupe les 8 derniers octets de l'`ix00` apres la fin du RIFF.
        let mut ix_full = Vec::with_capacity(8 + ix_payload.len());
        ix_full.extend_from_slice(b"ix00");
        ix_full.extend_from_slice(&sub_riff_size.to_le_bytes());
        ix_full.extend_from_slice(&ix_payload);

        let qw_offset = (8 + body.len() + 8) as u64; // debut de la charge du chunk `JUNK`
        push_chunk(&mut body, b"JUNK", &ix_full[..ix_payload.len()]);

        let mut file = Vec::new();
        push_chunk(&mut file, b"RIFF", &body);
        let riff_end = file.len() as u64;
        assert_eq!(qw_offset + u64::from(sub_riff_size), riff_end);
        // Ajoute les 8 derniers octets de `ix00` derriere le RIFF (premier octet != 'R', < 12 o).
        file.extend_from_slice(&ix_full[ix_payload.len()..]);

        let mut super_idx = build_opendml_header(4, 0, 0, 1, b"00dc", 0);
        super_idx.extend_from_slice(&qw_offset.to_le_bytes());
        super_idx.extend_from_slice(&sub_riff_size.to_le_bytes()); // dwSize = charge seule sans 8 o
        super_idx.extend_from_slice(&1u32.to_le_bytes());
        let indx_pos = file.windows(4).position(|w| w == b"indx").expect("indx");
        let indx_start = (indx_pos + 8) as u64;
        file[indx_pos + 8..indx_pos + 8 + super_idx.len()].copy_from_slice(&super_idx);

        let segs = parse_riff_segments(&mut Cursor::new(&file), file.len() as u64, MAX_RIFF_SEGMENTS)
            .expect("segment RIFF valide");
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].riff_end, riff_end);

        assert_eq!(
            parse_opendml_index(
                &mut Cursor::new(&file),
                file.len() as u64,
                indx_start,
                super_idx.len() as u64,
                &segs,
                |id| id == *b"00dc",
                100,
                1024,
                false,
            ),
            Err(RiffError::OutOfSegments)
        );

        let mut bytes_read = 0u64;
        assert_eq!(
            probe_opendml_index_budgeted(
                &mut Cursor::new(&file),
                file.len() as u64,
                indx_start,
                super_idx.len() as u64,
                &segs,
                |id| id == *b"00dc",
                100,
                1024,
                false,
                &mut bytes_read,
                64 * 1024,
            ),
            Err(RiffError::OutOfSegments)
        );
    }

    #[test]
    fn riff_verify_movi_tails_budgeted_list_type_respects_accept_on_limit_at_64k() {
        const BUDGET_64K: u64 = 64 * 1024;
        let mut movi = Vec::new();
        movi.extend_from_slice(&make_list(b"rec ", &[]));
        let movis = [(0u64, movi.len() as u64)];

        // Exactement 8 octets disponibles avant la limite 64 Kio : la lecture de l'en-tete `LIST` (8 o)
        // atteint 64 Kio, puis la lecture du type `LIST` (4 o) franchit le seuil.
        let mut br_accept = BUDGET_64K - 8;
        assert_eq!(
            verify_movi_tails_budgeted(
                &mut Cursor::new(&movi),
                &movis,
                &[None],
                8_192,
                32,
                true,
                &mut br_accept,
                BUDGET_64K,
                |id, _| id == *b"00dc",
            ),
            Ok(())
        );
        assert_eq!(br_accept, BUDGET_64K);

        // Sans `accept_on_limit`, le meme seuil exact doit refuser avec `ReadBudgetExceeded`.
        let mut br_reject = BUDGET_64K - 8;
        assert_eq!(
            verify_movi_tails_budgeted(
                &mut Cursor::new(&movi),
                &movis,
                &[None],
                8_192,
                32,
                false,
                &mut br_reject,
                BUDGET_64K,
                |id, _| id == *b"00dc",
            ),
            Err(RiffError::ReadBudgetExceeded)
        );
    }
}
