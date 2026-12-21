//! Decodeur VobSub (DVD Sub-Picture Unit, `.idx` + `.sub` et MKV `S_VOBSUB`) en Rust pur, sans dependance.
//!
//! Prend en charge :
//! - l'analyse d'un en-tete `.idx` ou `CodecPrivate` MKV (`size:`, `palette:`, `timestamp:` / `filepos:`) via [`parse_idx`] ;
//! - le decodage d'une paire `.idx` + `.sub` (démultiplexage MPEG-2 PS / PES Private Stream 1) via [`parse_vobsub_pair`] ;
//! - le decodage incremental de blocs SPU bruts (piste MKV `S_VOBSUB`, sans PES) via [`VobSubDecoder`].
//!
//! Garanties de securite (cadrage ST.6 et section 4.3) :
//! - `#![forbid(unsafe_code)]` (au niveau de la crate) ;
//! - verification de toutes les dimensions et tailles **avant** toute reservation memoire ;
//! - detection de boucle sur les offsets de sequences de controle SPU (`next_ctrl_offset`) ;
//! - bornes strictes sur le RLE 2 bits entrelace (aucun depassement de ligne ni de tampon) ;
//! - un paquet invalide est ecarte sans panique, les suivants restent lus ;
//! - aucune donnee brute du flux n'apparait dans les messages d'erreur ni dans `Debug`.

use std::collections::BTreeSet;
use std::fmt;

use super::image::{
    ImageCue, MAX_IMAGE_DIM as MAX_IMAGE_DIM_U32, PalettedImage, Rgba, SubtitleRect, is_track_partially_read,
};
pub use super::image::{MAX_CUE_DURATION_MS, MAX_IMAGE_PIXELS, MAX_IMAGES_PER_CUE, MAX_PALETTE_ENTRIES, MAX_TIME_MS};

/// Taille maximale d'un fichier `.idx` externe (8 Mio, section 4.3).
pub const MAX_IDX_BYTES: usize = 8 * 1024 * 1024;
/// Volume maximal d'octets lus sur un flux `.sub` ou une fenetre VobSub (64 Mio, section 4.3).
pub const MAX_SUB_BYTES: usize = 64 * 1024 * 1024;
/// Taille maximale d'un bloc / paquet SPU (1 Mio, section 4.3).
pub const MAX_SPU_BYTES: usize = 1024 * 1024;
/// Budget cumule maximal d'octets de pixels indexes et palettes vivants (32 Mio, section 4.3).
pub const MAX_LIVE_INDEXED_BYTES: usize = 32 * 1024 * 1024;
/// Plafond cumule maximal d'octets de pixels indexes et palettes emis sur toute la duree de vie
/// d'un [`VobSubDecoder`] (64 Mio), jamais remis a zero par [`VobSubDecoder::drain_cues`].
pub const MAX_TOTAL_EMITTED_BYTES: usize = 64 * 1024 * 1024;
const PALETTE_ENTRY_BYTES: usize = 4;
const SPU_PALETTE_BYTES: usize = 4 * PALETTE_ENTRY_BYTES;
/// Dimension maximale (largeur ou hauteur) d'une image ou d'un canevas (section 4.3).
pub const MAX_IMAGE_DIM: u16 = 4_096;
const _: () = assert!(MAX_IMAGE_DIM as u32 == MAX_IMAGE_DIM_U32);
/// Nombre maximal de cues d'images produites sur un flux.
pub const MAX_IMAGE_CUES: usize = 50_000;
/// Nombre maximal de lignes analysees dans un `.idx`.
pub const MAX_IDX_LINES: usize = 100_000;
/// Nombre maximal de sequences de controle (DCSQ) parcourues dans un SPU.
const MAX_CTRL_SEQUENCES: usize = 64;
/// Nombre maximal de commandes de controle par sequence DCSQ.
const MAX_CTRL_COMMANDS_PER_SEQ: usize = 64;
/// Nombre maximal de paquets MPEG-2 PS lus pour reconstruire un seul SPU dans `.sub`.
const MAX_PES_PACKETS_PER_SPU: usize = 128;
/// Duree de repli d'une cue non fermee en fin de flux (5 secondes).
const DEFAULT_OPEN_CUE_DURATION_MS: u64 = 5_000;
/// Largeur de canevas DVD PAL par defaut si `size:` est absent du `.idx`.
const DEFAULT_CANVAS_WIDTH: u16 = 720;
/// Hauteur de canevas DVD PAL par defaut si `size:` est absent du `.idx`.
const DEFAULT_CANVAS_HEIGHT: u16 = 576;

/// Palette RGB par defaut (16 couleurs) si `palette:` est absent du `.idx`.
const DEFAULT_IDX_PALETTE: [[u8; 3]; 16] = [
    [0x00, 0x00, 0x00],
    [0xFF, 0xFF, 0xFF],
    [0x80, 0x80, 0x80],
    [0xE0, 0xE0, 0xE0],
    [0xFF, 0x00, 0x00],
    [0x00, 0xFF, 0x00],
    [0x00, 0x00, 0xFF],
    [0xFF, 0xFF, 0x00],
    [0xFF, 0x00, 0xFF],
    [0x00, 0xFF, 0xFF],
    [0x80, 0x00, 0x00],
    [0x00, 0x80, 0x00],
    [0x00, 0x00, 0x80],
    [0x80, 0x80, 0x00],
    [0x80, 0x00, 0x80],
    [0x00, 0x80, 0x80],
];

/// Commandes de controle SPU (DVD-Video).
const CMD_FSTA_DSP: u8 = 0x00;
const CMD_STA_DSP: u8 = 0x01;
const CMD_STP_DSP: u8 = 0x02;
const CMD_SET_COLOR: u8 = 0x03;
const CMD_SET_CONTR: u8 = 0x04;
const CMD_SET_DAREA: u8 = 0x05;
const CMD_SET_DSPXA: u8 = 0x06;
const CMD_CHG_COLCON: u8 = 0x07;
const CMD_END: u8 = 0xFF;

/// Erreur typee du decodeur VobSub. Aucun message ne contient de donnees issues du flux.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VobSubError {
    /// En-tete `.idx` ou `CodecPrivate` au-dela de [`MAX_IDX_BYTES`].
    IdxTooLarge,
    /// Flux `.sub` ou volume cumule au-dela de [`MAX_SUB_BYTES`].
    SubTooLarge,
    /// Paquet SPU au-dela de [`MAX_SPU_BYTES`].
    SpuTooLarge,
    /// En-tete `.idx` malforme ou hors bornes (par exemple `size:` invalide ou trop de lignes).
    InvalidIdx,
}

impl fmt::Display for VobSubError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::IdxTooLarge => "l'en-tete VobSub (.idx) depasse la taille maximale autorisee",
            Self::SubTooLarge => "le flux VobSub (.sub) depasse le volume maximal autorise",
            Self::SpuTooLarge => "un paquet SPU VobSub depasse la taille maximale autorisee",
            Self::InvalidIdx => "en-tete VobSub (.idx) invalide",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for VobSubError {}

fn check_dimensions(width: u16, height: u16) -> Option<usize> {
    if width == 0 || height == 0 || width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
        return None;
    }
    let pixels = usize::from(width).checked_mul(usize::from(height))?;
    (pixels <= MAX_IMAGE_PIXELS).then_some(pixels)
}

fn cue_live_bytes(cue: &ImageCue) -> usize {
    cue.images
        .iter()
        .map(|img| img.pixels.len().saturating_add(img.palette.len().saturating_mul(PALETTE_ENTRY_BYTES)))
        .sum()
}

/// Entree d'indexation d'un fichier `.idx` (`timestamp:` + `filepos:`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdxEntry {
    /// Horodatage de debut en millisecondes.
    pub timestamp_ms: u64,
    /// Decalage en octets dans le fichier `.sub`.
    pub filepos: u64,
}

/// Metadonnees extraites d'un fichier `.idx` ou d'un `CodecPrivate` MKV `S_VOBSUB`.
#[derive(Clone, PartialEq, Eq)]
pub struct VobSubIdx {
    /// Largeur du canevas video (`1..=MAX_IMAGE_DIM`).
    pub canvas_width: u16,
    /// Hauteur du canevas video (`1..=MAX_IMAGE_DIM`).
    pub canvas_height: u16,
    /// Palette globale de 16 couleurs RGB 24 bits.
    pub palette: [[u8; 3]; 16],
    /// Indique si une directive `palette:` valide a ete lue.
    pub has_palette: bool,
    /// Entrees `timestamp:` / `filepos:` pour le decodage `.idx` + `.sub`.
    pub entries: Vec<IdxEntry>,
}

impl fmt::Debug for VobSubIdx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VobSubIdx")
            .field("canvas_width", &self.canvas_width)
            .field("canvas_height", &self.canvas_height)
            .field("has_palette", &self.has_palette)
            .field("entries_len", &self.entries.len())
            .finish()
    }
}

/// Convertit une couleur RGB 24 bits et un niveau d'opacite 4 bits (`0..=15`) en RGBA8 premultiplie.
#[must_use]
pub fn rgb_nibble_alpha_to_premultiplied(rgb: [u8; 3], alpha_nibble: u8) -> Rgba {
    let a = (alpha_nibble & 0x0F).saturating_mul(17);
    if a == 0 {
        return Rgba::default();
    }
    let premul = |c: u8| -> u8 {
        let num = u16::from(c) * u16::from(a) + 127;
        u8::try_from(num / 255).unwrap_or(a)
    };
    Rgba { r: premul(rgb[0]), g: premul(rgb[1]), b: premul(rgb[2]), a }
}

/// Analyse un en-tete `.idx` ou `CodecPrivate` MKV `S_VOBSUB`.
///
/// Choix de tolerance :
/// - une directive `size:` invalide ou hors bornes refuse tout le `.idx` (`Err(VobSubError::InvalidIdx)`),
///   car les dimensions du canevas conditionnent la validation de chaque rectangle SPU ;
/// - une directive `palette:` invalide est ignoree avec repli sur la palette par defaut (`has_palette == false`),
///   afin de ne pas bloquer le decodage sur un en-tete partiellement malforme.
pub fn parse_idx(bytes: &[u8]) -> Result<VobSubIdx, VobSubError> {
    if bytes.len() > MAX_IDX_BYTES {
        return Err(VobSubError::IdxTooLarge);
    }

    let mut canvas_width = DEFAULT_CANVAS_WIDTH;
    let mut canvas_height = DEFAULT_CANVAS_HEIGHT;
    let mut palette = DEFAULT_IDX_PALETTE;
    let mut has_palette = false;
    let mut entries = Vec::new();
    let mut line_count = 0usize;

    for raw_line in bytes.split(|&b| b == b'\n') {
        line_count += 1;
        if line_count > MAX_IDX_LINES {
            return Err(VobSubError::InvalidIdx);
        }
        let Ok(line_str) = std::str::from_utf8(raw_line) else {
            // Ignore une ligne non UTF-8 (ex. commentaire binaire) sans paniquer.
            continue;
        };
        let line = line_str.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        if let Some(rest) = strip_ascii_prefix_ignore_case(line, "size:") {
            let (w, h) = parse_idx_size(rest.trim()).ok_or(VobSubError::InvalidIdx)?;
            canvas_width = w;
            canvas_height = h;
        } else if let Some(rest) = strip_ascii_prefix_ignore_case(line, "palette:") {
            if let Some(parsed) = parse_idx_palette(rest.trim()) {
                palette = parsed;
                has_palette = true;
            }
        } else if let Some(rest) = strip_ascii_prefix_ignore_case(line, "timestamp:")
            && entries.len() < MAX_IMAGE_CUES
            && let Some(entry) = parse_idx_timestamp_line(rest.trim())
        {
            entries.push(entry);
        }
    }

    Ok(VobSubIdx { canvas_width, canvas_height, palette, has_palette, entries })
}

fn strip_ascii_prefix_ignore_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() < prefix.len() {
        return None;
    }
    let (head, tail) = s.split_at_checked(prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) { Some(tail) } else { None }
}

fn parse_idx_size(s: &str) -> Option<(u16, u16)> {
    let sep = s.find(['x', 'X'])?;
    let w_str = s[..sep].trim();
    let h_str = s[sep + 1..].trim();
    let w: u16 = w_str.parse().ok()?;
    let h: u16 = h_str.parse().ok()?;
    // Verifie les plafonds section 4.3 des l'analyse de `size:`.
    check_dimensions(w, h)?;
    Some((w, h))
}

fn parse_idx_palette(s: &str) -> Option<[[u8; 3]; 16]> {
    let mut out = [[0u8; 3]; 16];
    let mut count = 0usize;
    for part in s.split(',') {
        let token = part.trim();
        if token.is_empty() {
            continue;
        }
        if count >= 16 || token.len() != 6 || !token.is_ascii() {
            return None;
        }
        let r = u8::from_str_radix(&token[0..2], 16).ok()?;
        let g = u8::from_str_radix(&token[2..4], 16).ok()?;
        let b = u8::from_str_radix(&token[4..6], 16).ok()?;
        out[count] = [r, g, b];
        count += 1;
    }
    if count == 16 { Some(out) } else { None }
}

fn parse_idx_timestamp_line(s: &str) -> Option<IdxEntry> {
    let (ts_part, fp_part) = s.split_once(',')?;
    let ts_str = ts_part.trim();
    if ts_str.starts_with('-') {
        return None;
    }
    let timestamp_ms = parse_idx_timestamp_ms(ts_str)?;
    if timestamp_ms > MAX_TIME_MS {
        return None;
    }

    let fp_rest = strip_ascii_prefix_ignore_case(fp_part.trim(), "filepos:")?;
    let fp_hex = fp_rest.trim().trim_start_matches("0x").trim_start_matches("0X");
    if fp_hex.is_empty() || fp_hex.len() > 16 {
        return None;
    }
    let filepos = u64::from_str_radix(fp_hex, 16).ok()?;
    Some(IdxEntry { timestamp_ms, filepos })
}

fn parse_idx_timestamp_ms(s: &str) -> Option<u64> {
    // Format attendu : HH:MM:SS:mmm (ou HH:MM:SS.mmm).
    let mut parts = s.split([':', '.']);
    let hh: u64 = parts.next()?.parse().ok()?;
    let mm: u64 = parts.next()?.parse().ok()?;
    let ss: u64 = parts.next()?.parse().ok()?;
    let mmm: u64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || mm >= 60 || ss >= 60 || mmm >= 1_000 {
        return None;
    }
    hh.checked_mul(3_600_000)?
        .checked_add(mm.checked_mul(60_000)?)?
        .checked_add(ss.checked_mul(1_000)?)?
        .checked_add(mmm)
}

/// Resultat interne du decodage d'un paquet SPU (fin optionnelle si aucun `0x02` STP_DSP).
struct DecodedSpu {
    start_ms: u64,
    end_ms: Option<u64>,
    x: u16,
    y: u16,
    width: u16,
    height: u16,
    canvas_width: u16,
    canvas_height: u16,
    palette: Vec<Rgba>,
    pixels: Vec<u8>,
}

impl DecodedSpu {
    fn live_bytes(&self) -> usize {
        self.pixels.len().saturating_add(self.palette.len().saturating_mul(PALETTE_ENTRY_BYTES))
    }
}

enum DecodeSpuOutcome {
    Decoded(DecodedSpu),
    /// Paquet valide mais ignore sans allocation car `MAX_IMAGE_CUES` est deja atteint.
    ValidButSkipped,
    /// Paquet valide mais depassant le budget memoire vivant restant.
    BudgetExceeded,
    /// Paquet malforme, tronque, cyclique ou hors plafonds.
    Invalid,
}

/// Decode un paquet SPU brut (sans en-tete PES) a l'horodatage de base `base_pts_ms`.
/// Valide les dimensions, le RLE et le budget vivant `max_live_bytes` **avant** toute allocation de pixels.
fn decode_spu_packet(
    spu: &[u8],
    idx: &VobSubIdx,
    base_pts_ms: u64,
    max_live_bytes: usize,
    allocate_pixels: bool,
) -> DecodeSpuOutcome {
    if spu.len() < 4 || spu.len() > MAX_SPU_BYTES || base_pts_ms > MAX_TIME_MS {
        return DecodeSpuOutcome::Invalid;
    }
    let spu_size = usize::from(u16::from_be_bytes([spu[0], spu[1]]));
    let ctrl_offset = usize::from(u16::from_be_bytes([spu[2], spu[3]]));

    // Taille SPU incoherente ou decalage de controle hors du paquet.
    if spu_size < 4 || spu_size > spu.len() || ctrl_offset < 4 || ctrl_offset >= spu_size {
        return DecodeSpuOutcome::Invalid;
    }
    let packet = &spu[..spu_size];

    let mut color_indices = [0u8, 1, 2, 3];
    let mut alpha_nibbles = [0u8, 15, 15, 15];
    let mut area: Option<(u16, u16, u16, u16)> = None;
    let mut field_offsets: Option<(usize, usize)> = None;
    let mut start_delay_ms: Option<u64> = None;
    let mut stop_delay_ms: Option<u64> = None;

    let mut visited = BTreeSet::new();
    let mut seq_offset = ctrl_offset;

    loop {
        if visited.len() >= MAX_CTRL_SEQUENCES || !visited.insert(seq_offset) {
            // Boucle infinie ou trop de sequences de controle.
            return DecodeSpuOutcome::Invalid;
        }
        if seq_offset.checked_add(4).is_none_or(|end| end > spu_size) {
            return DecodeSpuOutcome::Invalid;
        }
        let delay_ticks = u16::from_be_bytes([packet[seq_offset], packet[seq_offset + 1]]);
        let next_offset = usize::from(u16::from_be_bytes([packet[seq_offset + 2], packet[seq_offset + 3]]));
        // Delai DVD : `delay * 1024 / 90` millisecondes.
        let delay_ms = (u64::from(delay_ticks) * 1_024) / 90;

        let mut pos = seq_offset + 4;
        let mut cmd_count = 0usize;
        let mut ended = false;

        while pos < spu_size {
            cmd_count += 1;
            if cmd_count > MAX_CTRL_COMMANDS_PER_SEQ {
                return DecodeSpuOutcome::Invalid;
            }
            let cmd = packet[pos];
            pos += 1;

            match cmd {
                CMD_FSTA_DSP | CMD_STA_DSP => {
                    if start_delay_ms.is_none() {
                        start_delay_ms = Some(delay_ms);
                    }
                }
                CMD_STP_DSP => {
                    if stop_delay_ms.is_none() {
                        stop_delay_ms = Some(delay_ms);
                    }
                }
                CMD_SET_COLOR => {
                    if pos.checked_add(2).is_none_or(|end| end > spu_size) {
                        return DecodeSpuOutcome::Invalid;
                    }
                    let b0 = packet[pos];
                    let b1 = packet[pos + 1];
                    pos += 2;
                    color_indices = [b1 & 0x0F, b1 >> 4, b0 & 0x0F, b0 >> 4];
                }
                CMD_SET_CONTR => {
                    if pos.checked_add(2).is_none_or(|end| end > spu_size) {
                        return DecodeSpuOutcome::Invalid;
                    }
                    let b0 = packet[pos];
                    let b1 = packet[pos + 1];
                    pos += 2;
                    alpha_nibbles = [b1 & 0x0F, b1 >> 4, b0 & 0x0F, b0 >> 4];
                }
                CMD_SET_DAREA => {
                    if pos.checked_add(6).is_none_or(|end| end > spu_size) {
                        return DecodeSpuOutcome::Invalid;
                    }
                    let b = &packet[pos..pos + 6];
                    pos += 6;
                    let x1 = (u16::from(b[0]) << 4) | (u16::from(b[1]) >> 4);
                    let x2 = ((u16::from(b[1]) & 0x0F) << 8) | u16::from(b[2]);
                    let y1 = (u16::from(b[3]) << 4) | (u16::from(b[4]) >> 4);
                    let y2 = ((u16::from(b[4]) & 0x0F) << 8) | u16::from(b[5]);
                    if x1 > x2 || y1 > y2 {
                        return DecodeSpuOutcome::Invalid;
                    }
                    let Some(width) = x2.checked_sub(x1).and_then(|d| d.checked_add(1)) else {
                        return DecodeSpuOutcome::Invalid;
                    };
                    let Some(height) = y2.checked_sub(y1).and_then(|d| d.checked_add(1)) else {
                        return DecodeSpuOutcome::Invalid;
                    };
                    area = Some((x1, y1, width, height));
                }
                CMD_SET_DSPXA => {
                    if pos.checked_add(4).is_none_or(|end| end > spu_size) {
                        return DecodeSpuOutcome::Invalid;
                    }
                    let top = usize::from(u16::from_be_bytes([packet[pos], packet[pos + 1]]));
                    let bottom = usize::from(u16::from_be_bytes([packet[pos + 2], packet[pos + 3]]));
                    pos += 4;
                    if top < 4 || top >= ctrl_offset || bottom < 4 || bottom >= ctrl_offset {
                        return DecodeSpuOutcome::Invalid;
                    }
                    field_offsets = Some((top, bottom));
                }
                CMD_CHG_COLCON => {
                    if pos.checked_add(2).is_none_or(|end| end > spu_size) {
                        return DecodeSpuOutcome::Invalid;
                    }
                    let len = usize::from(u16::from_be_bytes([packet[pos], packet[pos + 1]]));
                    if len < 2 || pos.checked_add(len).is_none_or(|end| end > spu_size) {
                        return DecodeSpuOutcome::Invalid;
                    }
                    pos += len;
                }
                CMD_END => {
                    ended = true;
                    break;
                }
                _ => {
                    // Commande SPU inconnue : rejet sans panique.
                    return DecodeSpuOutcome::Invalid;
                }
            }
        }

        if !ended {
            return DecodeSpuOutcome::Invalid;
        }
        if next_offset == seq_offset {
            break;
        }
        if next_offset < 4 || next_offset >= spu_size || visited.contains(&next_offset) {
            return DecodeSpuOutcome::Invalid;
        }
        seq_offset = next_offset;
    }

    let Some((x, y, width, height)) = area else {
        return DecodeSpuOutcome::Invalid;
    };
    let Some((top_offset, bottom_offset)) = field_offsets else {
        return DecodeSpuOutcome::Invalid;
    };

    // Validation des dimensions et de l'inclusion dans le canevas AVANT toute reservation memoire.
    let Some(pixel_count) = check_dimensions(width, height) else {
        return DecodeSpuOutcome::Invalid;
    };
    if check_dimensions(idx.canvas_width, idx.canvas_height).is_none()
        || x.checked_add(width).is_none_or(|end_x| end_x > idx.canvas_width)
        || y.checked_add(height).is_none_or(|end_y| end_y > idx.canvas_height)
    {
        return DecodeSpuOutcome::Invalid;
    }

    let Some(start_ms) = base_pts_ms.checked_add(start_delay_ms.unwrap_or(0)) else {
        return DecodeSpuOutcome::Invalid;
    };
    if start_ms > MAX_TIME_MS {
        return DecodeSpuOutcome::Invalid;
    }
    let end_ms = match stop_delay_ms {
        Some(stop_delay) => {
            let Some(end) = base_pts_ms.checked_add(stop_delay) else {
                return DecodeSpuOutcome::Invalid;
            };
            if end <= start_ms || end > MAX_TIME_MS || end - start_ms > MAX_CUE_DURATION_MS {
                return DecodeSpuOutcome::Invalid;
            }
            Some(end)
        }
        None => None,
    };

    let w = usize::from(width);
    let h = usize::from(height);
    let rle_data = &packet[..ctrl_offset];

    // Passe 1 sans allocation : rejette les paquets RLE tronques ou hostiles avant toute allocation de tampon.
    if !run_rle_field(rle_data, top_offset, w, h, 0, None) {
        return DecodeSpuOutcome::Invalid;
    }
    if h > 1 && !run_rle_field(rle_data, bottom_offset, w, h, 1, None) {
        return DecodeSpuOutcome::Invalid;
    }

    if !allocate_pixels {
        return DecodeSpuOutcome::ValidButSkipped;
    }

    // Controle strict du budget memoire vivant (pixels + 4 entrees de palette) AVANT allocation.
    let needed_bytes = pixel_count.saturating_add(SPU_PALETTE_BYTES);
    if needed_bytes > max_live_bytes {
        return DecodeSpuOutcome::BudgetExceeded;
    }

    // Construction de la palette 4 couleurs premultipliee a partir de la palette 16 couleurs du `.idx`.
    let mut palette = Vec::with_capacity(4);
    for (&color_idx, &alpha_nibble) in color_indices.iter().zip(alpha_nibbles.iter()) {
        let Some(&rgb) = idx.palette.get(usize::from(color_idx)) else {
            return DecodeSpuOutcome::Invalid;
        };
        palette.push(rgb_nibble_alpha_to_premultiplied(rgb, alpha_nibble));
    }

    // Passe 2 : decodage RLE 2 bits entrelace dans le tampon alloue sous budget.
    let mut pixels = vec![0u8; pixel_count];
    if !run_rle_field(rle_data, top_offset, w, h, 0, Some(&mut pixels)) {
        return DecodeSpuOutcome::Invalid;
    }
    if h > 1 && !run_rle_field(rle_data, bottom_offset, w, h, 1, Some(&mut pixels)) {
        return DecodeSpuOutcome::Invalid;
    }

    DecodeSpuOutcome::Decoded(DecodedSpu {
        start_ms,
        end_ms,
        x,
        y,
        width,
        height,
        canvas_width: idx.canvas_width,
        canvas_height: idx.canvas_height,
        palette,
        pixels,
    })
}

/// Lecteur de nibbles (4 bits, poids fort d'abord) sur une tranche d'octets.
struct NibbleReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    low_nibble: bool,
}

impl<'a> NibbleReader<'a> {
    fn new(data: &'a [u8], start_offset: usize) -> Self {
        Self { data, byte_pos: start_offset, low_nibble: false }
    }

    fn read_nibble(&mut self) -> Option<u8> {
        let byte = *self.data.get(self.byte_pos)?;
        if self.low_nibble {
            self.low_nibble = false;
            self.byte_pos += 1;
            Some(byte & 0x0F)
        } else {
            self.low_nibble = true;
            Some(byte >> 4)
        }
    }

    fn align_to_byte(&mut self) {
        if self.low_nibble {
            self.low_nibble = false;
            self.byte_pos = self.byte_pos.saturating_add(1);
        }
    }
}

/// Valide ou decode un champ entrelace (`start_row` = 0 pour les lignes paires, 1 pour les lignes impaires).
/// Quand `pixels` est `None`, aucune ecriture ni allocation n'est effectuee (validation pure).
fn run_rle_field(
    rle_data: &[u8],
    field_offset: usize,
    width: usize,
    height: usize,
    start_row: usize,
    mut pixels: Option<&mut [u8]>,
) -> bool {
    if field_offset >= rle_data.len() {
        return false;
    }
    let mut reader = NibbleReader::new(rle_data, field_offset);
    let mut row = start_row;

    while row < height {
        let Some(row_start) = row.checked_mul(width) else {
            return false;
        };
        let mut col = 0usize;

        while col < width {
            let Some(n0) = reader.read_nibble() else {
                return false;
            };
            let (run_len, color) = if n0 >= 4 {
                (usize::from(n0 >> 2), n0 & 0x03)
            } else {
                let Some(n1) = reader.read_nibble() else {
                    return false;
                };
                let v8 = (n0 << 4) | n1;
                if v8 >= 16 {
                    (usize::from(v8 >> 2), v8 & 0x03)
                } else {
                    let Some(n2) = reader.read_nibble() else {
                        return false;
                    };
                    let v12 = (u16::from(v8) << 4) | u16::from(n2);
                    if v12 >= 64 {
                        let Ok(color) = u8::try_from(v12 & 0x03) else {
                            return false;
                        };
                        (usize::from(v12 >> 2), color)
                    } else {
                        let Some(n3) = reader.read_nibble() else {
                            return false;
                        };
                        let v16 = (v12 << 4) | u16::from(n3);
                        let len = usize::from(v16 >> 2);
                        let Ok(color) = u8::try_from(v16 & 0x03) else {
                            return false;
                        };
                        if len == 0 {
                            // Code fin de ligne (`0x0000`..`0x0003`) : remplit le reste de la ligne.
                            (width - col, color)
                        } else {
                            (len, color)
                        }
                    }
                }
            };

            let Some(end_col) = col.checked_add(run_len) else {
                return false;
            };
            if end_col > width {
                // RLE hostile depassant la largeur de la ligne.
                return false;
            }
            if let Some(buf) = pixels.as_deref_mut() {
                let Some(slice_end) = row_start.checked_add(end_col) else {
                    return false;
                };
                let Some(slice) = buf.get_mut(row_start + col..slice_end) else {
                    return false;
                };
                slice.fill(color);
            }
            col = end_col;
        }

        // Chaque ligne se termine alignee sur une frontiere d'octet.
        reader.align_to_byte();
        row += 2;
    }

    true
}

/// Extrait un paquet SPU depuis un flux `.sub` (MPEG-2 Program Stream / PES) a partir de `filepos`.
fn extract_spu_from_sub(sub: &[u8], filepos: u64, next_filepos: Option<u64>) -> Option<Vec<u8>> {
    let start = usize::try_from(filepos).ok()?;
    if start >= sub.len() {
        return None;
    }
    let max_span = MAX_SPU_BYTES.saturating_add(4_096);
    let mut end_limit = sub.len().min(start.saturating_add(max_span));
    if let Some(next_fp) = next_filepos
        && let Ok(next_pos) = usize::try_from(next_fp)
        && next_pos > start
        && next_pos < end_limit
    {
        end_limit = next_pos;
    }

    let mut pos = start;
    let mut spu_buf: Vec<u8> = Vec::new();
    let mut expected_spu_len: Option<usize> = None;
    let mut chosen_substream: Option<u8> = None;
    let mut packets_seen = 0usize;

    while pos + 4 <= end_limit {
        packets_seen += 1;
        if packets_seen > MAX_PES_PACKETS_PER_SPU {
            break;
        }
        if sub[pos] != 0x00 || sub[pos + 1] != 0x00 || sub[pos + 2] != 0x01 {
            break;
        }
        let code = sub[pos + 3];
        if code == 0xBA {
            // En-tete de pack MPEG-2 PS ou MPEG-1 PS.
            if pos + 5 > end_limit {
                break;
            }
            let marker = sub[pos + 4];
            if (marker & 0xC0) == 0x40 {
                // MPEG-2 PS : 14 octets + stuffing (3 bits faibles de l'octet 13).
                if pos + 14 > end_limit {
                    break;
                }
                let stuffing = usize::from(sub[pos + 13] & 0x07);
                let next = pos.checked_add(14)?.checked_add(stuffing)?;
                if next > end_limit {
                    break;
                }
                pos = next;
            } else if (marker & 0xF0) == 0x20 {
                // MPEG-1 PS : 12 octets.
                if pos + 12 > end_limit {
                    break;
                }
                pos += 12;
            } else {
                break;
            }
        } else if code == 0xBD {
            // PES Private Stream 1 (sous-titres DVD).
            if pos + 9 > end_limit {
                break;
            }
            let pes_len = usize::from(u16::from_be_bytes([sub[pos + 4], sub[pos + 5]]));
            let pes_end = pos.checked_add(6)?.checked_add(pes_len)?;
            if pes_len < 3 || pes_end > end_limit {
                break;
            }
            if (sub[pos + 6] & 0xC0) != 0x80 {
                pos = pes_end;
                continue;
            }
            let header_data_len = usize::from(sub[pos + 8]);
            let payload_start = pos.checked_add(9)?.checked_add(header_data_len)?;
            if payload_start >= pes_end {
                pos = pes_end;
                continue;
            }
            let substream_id = sub[payload_start];
            if (0x20..=0x3F).contains(&substream_id) {
                let target = *chosen_substream.get_or_insert(substream_id);
                if substream_id == target {
                    let chunk = &sub[payload_start + 1..pes_end];
                    if spu_buf.len().saturating_add(chunk.len()) > MAX_SPU_BYTES {
                        return None;
                    }
                    spu_buf.extend_from_slice(chunk);
                    if expected_spu_len.is_none() && spu_buf.len() >= 2 {
                        let declared = usize::from(u16::from_be_bytes([spu_buf[0], spu_buf[1]]));
                        if !(4..=MAX_SPU_BYTES).contains(&declared) {
                            return None;
                        }
                        expected_spu_len = Some(declared);
                    }
                    if let Some(declared) = expected_spu_len
                        && spu_buf.len() >= declared
                    {
                        spu_buf.truncate(declared);
                        return Some(spu_buf);
                    }
                }
            }
            pos = pes_end;
        } else if code >= 0xBB {
            // Autre paquet PES ou system header : on saute selon la longueur sur 16 bits.
            if pos + 6 > end_limit {
                break;
            }
            let len = usize::from(u16::from_be_bytes([sub[pos + 4], sub[pos + 5]]));
            let next = pos.checked_add(6)?.checked_add(len)?;
            if next > end_limit || next <= pos {
                break;
            }
            pos = next;
        } else {
            break;
        }
    }

    if let Some(declared) = expected_spu_len
        && spu_buf.len() >= declared
    {
        spu_buf.truncate(declared);
        return Some(spu_buf);
    }
    None
}

/// Finalise une cue ouverte (`DecodedSpu` sans `end_ms`) a l'aide d'une borne de fin candidate.
fn finalize_open_spu(spu: DecodedSpu, next_start_ms: Option<u64>) -> Option<ImageCue> {
    let end_ms = match spu.end_ms {
        Some(end) => end,
        None => {
            let candidate = match next_start_ms {
                Some(next) if next > spu.start_ms => next.min(spu.start_ms.saturating_add(MAX_CUE_DURATION_MS)),
                _ => spu.start_ms.saturating_add(DEFAULT_OPEN_CUE_DURATION_MS),
            };
            candidate.min(MAX_TIME_MS)
        }
    };
    let cue = ImageCue {
        start_ms: spu.start_ms,
        end_ms,
        images: vec![PalettedImage {
            canvas_width: u32::from(spu.canvas_width),
            canvas_height: u32::from(spu.canvas_height),
            rect: SubtitleRect {
                x: u32::from(spu.x),
                y: u32::from(spu.y),
                width: u32::from(spu.width),
                height: u32::from(spu.height),
            },
            palette: spu.palette,
            pixels: spu.pixels,
        }],
    };
    cue.validate().ok()?;
    Some(cue)
}

/// Decode une paire de fichiers VobSub (`.idx` + `.sub`) en une liste d'images de sous-titres.
///
/// Un paquet SPU invalide, tronque, hors budget, dont `filepos` n'est pas strictement croissant ou
/// depasse la fin de `.sub` est ecarte sans panique et les entrees suivantes continuent d'etre lues.
/// Le volume cumule d'octets SPU extraits du `.sub` est plafonne a [`MAX_SUB_BYTES`] (64 Mio).
///
/// Le budget memoire vivant de 32 Mio ([`MAX_LIVE_INDEXED_BYTES`]) s'applique a l'ensemble des cues
/// gardees en memoire d'un coup par cette fonction. Pour les flux longs, utiliser [`VobSubDecoder`]
/// et appeler [`VobSubDecoder::drain_cues`] **uniquement si l'appelant libere aussitot** les cues
/// livrees (par exemple apres envoi IPC), dans la limite du plafond cumule global
/// [`MAX_TOTAL_EMITTED_BYTES`] (64 Mio).
pub fn parse_vobsub_pair(idx_bytes: &[u8], sub_bytes: &[u8]) -> Result<Vec<ImageCue>, VobSubError> {
    if sub_bytes.len() > MAX_SUB_BYTES {
        return Err(VobSubError::SubTooLarge);
    }
    let idx = parse_idx(idx_bytes)?;
    let entries = idx.entries.clone();
    let mut decoder = VobSubDecoder::from_idx(idx);
    let mut last_filepos: Option<u64> = None;
    let mut total_extracted_bytes = 0usize;

    for (i, entry) in entries.iter().enumerate() {
        let Ok(start) = usize::try_from(entry.filepos) else {
            decoder.discarded_packets = decoder.discarded_packets.saturating_add(1);
            continue;
        };
        if start >= sub_bytes.len() {
            decoder.discarded_packets = decoder.discarded_packets.saturating_add(1);
            continue;
        }
        if let Some(prev) = last_filepos
            && entry.filepos <= prev
        {
            decoder.discarded_packets = decoder.discarded_packets.saturating_add(1);
            continue;
        }
        last_filepos = Some(entry.filepos);

        let next_filepos = entries.get(i + 1).map(|e| e.filepos);
        let Some(spu_bytes) = extract_spu_from_sub(sub_bytes, entry.filepos, next_filepos) else {
            decoder.discarded_packets = decoder.discarded_packets.saturating_add(1);
            continue;
        };
        let next_total = total_extracted_bytes.saturating_add(spu_bytes.len());
        if next_total > MAX_SUB_BYTES {
            return Err(VobSubError::SubTooLarge);
        }
        total_extracted_bytes = next_total;
        decoder.push_spu_packet(entry.timestamp_ms, &spu_bytes);
    }

    Ok(decoder.finish())
}

/// Decodeur incremental VobSub pour piste MKV `S_VOBSUB` (`CodecPrivate` = `.idx`, blocs = SPU sans PES).
pub struct VobSubDecoder {
    idx: VobSubIdx,
    total_bytes: usize,
    pending_open: Option<DecodedSpu>,
    pending_open_bytes: usize,
    cues: Vec<ImageCue>,
    cues_indexed_bytes: usize,
    total_emitted_bytes: usize,
    emitted_cues: usize,
    discarded_packets: u64,
    budget_discarded_packets: u64,
    dropped_cues: u64,
}

impl fmt::Debug for VobSubDecoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VobSubDecoder")
            .field("idx", &self.idx)
            .field("cues_len", &self.cues.len())
            .field("emitted_cues", &self.emitted_cues)
            .field("has_pending_open", &self.pending_open.is_some())
            .field("live_indexed_bytes", &self.live_indexed_bytes())
            .field("total_emitted_bytes", &self.total_emitted_bytes)
            .field("total_bytes", &self.total_bytes)
            .field("discarded_packets", &self.discarded_packets)
            .field("budget_discarded_packets", &self.budget_discarded_packets)
            .field("dropped_cues", &self.dropped_cues)
            .finish()
    }
}

impl VobSubDecoder {
    fn from_idx(idx: VobSubIdx) -> Self {
        Self {
            idx,
            total_bytes: 0,
            pending_open: None,
            pending_open_bytes: 0,
            cues: Vec::new(),
            cues_indexed_bytes: 0,
            total_emitted_bytes: 0,
            emitted_cues: 0,
            discarded_packets: 0,
            budget_discarded_packets: 0,
            dropped_cues: 0,
        }
    }

    /// Initialise le decodeur a partir du `CodecPrivate` MKV (format `.idx`).
    pub fn from_codec_private(codec_private: &[u8]) -> Result<Self, VobSubError> {
        let idx = parse_idx(codec_private)?;
        Ok(Self::from_idx(idx))
    }

    /// Retourne les metadonnees `.idx` analysees.
    #[must_use]
    pub fn idx(&self) -> &VobSubIdx {
        &self.idx
    }

    /// Nombre de paquets SPU invalides ou hors budget ecartes depuis le debut du flux.
    #[must_use]
    pub fn discarded_packets(&self) -> u64 {
        self.discarded_packets
    }

    /// Nombre de paquets SPU ecartes pour depassement du budget memoire vivant
    /// ([`MAX_LIVE_INDEXED_BYTES`]) ou du plafond cumule global ([`MAX_TOTAL_EMITTED_BYTES`]).
    #[must_use]
    pub fn budget_discarded_packets(&self) -> u64 {
        self.budget_discarded_packets
    }

    /// Nombre de cues ignorees apres atteinte du plafond [`MAX_IMAGE_CUES`].
    #[must_use]
    pub fn dropped_cues(&self) -> u64 {
        self.dropped_cues
    }

    /// Indique si le flux n'a ete lu que partiellement (depassement de budget memoire ou de [`MAX_IMAGE_CUES`]).
    #[must_use]
    pub fn is_partially_read(&self) -> bool {
        is_track_partially_read(self.budget_discarded_packets, self.dropped_cues)
    }

    /// Nombre total d'octets de pixels indexes et palettes actuellement vivants dans le decodeur.
    #[must_use]
    pub fn live_indexed_bytes(&self) -> usize {
        self.cues_indexed_bytes.saturating_add(self.pending_open_bytes)
    }

    /// Nombre cumule d'octets de pixels indexes et palettes emis sur toute la duree de vie du
    /// decodeur (jamais remis a zero par [`Self::drain_cues`]).
    #[must_use]
    pub fn total_emitted_bytes(&self) -> usize {
        self.total_emitted_bytes
    }

    /// Vide et renvoie les cues terminees deja accumulees, liberant leurs octets du budget vivant.
    ///
    /// **Contrat d'appel** : cette methode ne doit etre appelee **que si l'appelant libere aussitot**
    /// les cues livrees (par exemple apres envoi IPC ou rendu), sans les re-accumuler en memoire.
    ///
    /// Une eventuelle cue encore ouverte (sans `STP_DSP`) reste dans le decodeur.
    /// Les plafonds cumules [`MAX_IMAGE_CUES`] et [`MAX_TOTAL_EMITTED_BYTES`] (64 Mio) restent
    /// appliques sur toute la duree de vie du decodeur et ne sont jamais remis a zero.
    #[must_use]
    pub fn drain_cues(&mut self) -> Vec<ImageCue> {
        self.cues_indexed_bytes = 0;
        std::mem::take(&mut self.cues)
    }

    /// Soumet un bloc MKV `S_VOBSUB` (paquet SPU brut sans en-tete PES) a l'horodatage `pts_ms`.
    ///
    /// Erreurs retournees :
    /// - `Err(VobSubError::SpuTooLarge)` si `block.len()` depasse 1 Mio ([`MAX_SPU_BYTES`]) ;
    /// - `Err(VobSubError::SubTooLarge)` si le volume cumule des blocs depasse [`MAX_SUB_BYTES`].
    ///
    /// Un bloc SPU corrompu, hors bornes internes ou hors budget memoire est ecarte sans panique
    /// (retourne `Ok(())`) afin que les blocs suivants restent lus.
    pub fn push_mkv_block(&mut self, pts_ms: u64, block: &[u8]) -> Result<(), VobSubError> {
        if block.len() > MAX_SPU_BYTES {
            return Err(VobSubError::SpuTooLarge);
        }
        let next_total = self.total_bytes.saturating_add(block.len());
        if next_total > MAX_SUB_BYTES {
            return Err(VobSubError::SubTooLarge);
        }
        self.total_bytes = next_total;

        self.push_spu_packet(pts_ms, block);
        Ok(())
    }

    fn push_spu_packet(&mut self, pts_ms: u64, spu: &[u8]) {
        let allocate_pixels = self.emitted_cues < MAX_IMAGE_CUES || self.pending_open.is_some();
        let remaining_live = MAX_LIVE_INDEXED_BYTES.saturating_sub(self.live_indexed_bytes());
        let committed_total = self.total_emitted_bytes.saturating_add(self.pending_open_bytes);
        let remaining_total = MAX_TOTAL_EMITTED_BYTES.saturating_sub(committed_total);
        let remaining_budget = remaining_live.min(remaining_total);

        let decoded = match decode_spu_packet(spu, &self.idx, pts_ms, remaining_budget, allocate_pixels) {
            DecodeSpuOutcome::Decoded(d) => d,
            DecodeSpuOutcome::ValidButSkipped => {
                self.dropped_cues = self.dropped_cues.saturating_add(1);
                return;
            }
            DecodeSpuOutcome::BudgetExceeded => {
                self.discarded_packets = self.discarded_packets.saturating_add(1);
                self.budget_discarded_packets = self.budget_discarded_packets.saturating_add(1);
                return;
            }
            DecodeSpuOutcome::Invalid => {
                self.discarded_packets = self.discarded_packets.saturating_add(1);
                return;
            }
        };

        if let Some(open) = self.pending_open.take() {
            self.pending_open_bytes = 0;
            if let Some(cue) = finalize_open_spu(open, Some(decoded.start_ms)) {
                self.record_cue(cue);
            }
        }

        if decoded.end_ms.is_some() {
            if let Some(cue) = finalize_open_spu(decoded, None) {
                self.record_cue(cue);
            }
        } else if self.emitted_cues >= MAX_IMAGE_CUES {
            self.dropped_cues = self.dropped_cues.saturating_add(1);
        } else {
            self.pending_open_bytes = decoded.live_bytes();
            self.pending_open = Some(decoded);
        }
    }

    fn record_cue(&mut self, cue: ImageCue) {
        if self.emitted_cues >= MAX_IMAGE_CUES {
            self.dropped_cues = self.dropped_cues.saturating_add(1);
            return;
        }
        let bytes = cue_live_bytes(&cue);
        self.cues.push(cue);
        self.emitted_cues = self.emitted_cues.saturating_add(1);
        self.cues_indexed_bytes = self.cues_indexed_bytes.saturating_add(bytes);
        self.total_emitted_bytes = self.total_emitted_bytes.saturating_add(bytes);
    }

    /// Termine le flux, ferme une eventuelle cue encore ouverte et retourne les cues restantes
    /// (non encore videes par [`Self::drain_cues`]).
    #[must_use]
    pub fn finish(mut self) -> Vec<ImageCue> {
        if let Some(open) = self.pending_open.take() {
            self.pending_open_bytes = 0;
            if let Some(cue) = finalize_open_spu(open, None) {
                self.record_cue(cue);
            }
        }
        self.cues
    }
}
