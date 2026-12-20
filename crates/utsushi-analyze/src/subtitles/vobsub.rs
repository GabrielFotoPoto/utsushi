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

pub use super::cue::{MAX_CUE_DURATION_MS, MAX_TIME_MS};
pub use super::image::MAX_PALETTE_ENTRIES;
use super::image::{ImageCue, ImageError, PalettedImage, Rgba, SubtitleRect};

/// Taille maximale d'un fichier `.idx` externe (8 Mio, section 4.3).
pub const MAX_IDX_BYTES: usize = 8 * 1024 * 1024;
/// Volume maximal d'octets lus sur un flux `.sub` ou une fenetre VobSub (64 Mio, section 4.3).
pub const MAX_SUB_BYTES: usize = 64 * 1024 * 1024;
/// Taille maximale d'un bloc / paquet SPU (1 Mio, section 4.3).
pub const MAX_SPU_BYTES: usize = 1024 * 1024;
/// Aire maximale d'une image de sous-titre (4 megapixels, section 4.3).
pub const MAX_IMAGE_PIXELS: usize = 4_000_000;
/// Dimension maximale (largeur ou hauteur) d'une image ou d'un canevas (section 4.3).
pub const MAX_IMAGE_DIM: u16 = 4_096;
/// Nombre maximal d'images par `ImageCue` (section 4.3 : 16 images simultanees).
pub const MAX_IMAGES_PER_CUE: usize = 16;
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
    /// Trop de cues produites ([`MAX_IMAGE_CUES`]).
    TooManyCues,
}

impl fmt::Display for VobSubError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::IdxTooLarge => "l'en-tete VobSub (.idx) depasse la taille maximale autorisee",
            Self::SubTooLarge => "le flux VobSub (.sub) depasse le volume maximal autorise",
            Self::SpuTooLarge => "un paquet SPU VobSub depasse la taille maximale autorisee",
            Self::InvalidIdx => "en-tete VobSub (.idx) invalide",
            Self::TooManyCues => "le flux VobSub contient trop d'images",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for VobSubError {}

/// Erreur typee de validation d'une image de sous-titre ou d'une `ImageCue` (plafonds section 4.3).
///
/// Prefigure les controles a porter dans `subtitles/image.rs::validate` des la fusion de ST.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageValidationError {
    /// Largeur ou hauteur nulle (image ou canevas).
    ZeroDimension,
    /// Depassement arithmetique `u32` (produit `largeur * hauteur` ou borne `x + largeur` / `y + hauteur`).
    DimensionOverflow,
    /// Cote d'image superieur a [`MAX_IMAGE_DIM`] (4 096 px).
    DimensionTooLarge,
    /// Aire d'image superieure a [`MAX_IMAGE_PIXELS`] (4 megapixels).
    AreaTooLarge,
    /// Canevas hors bornes (cote > 4 096 ou aire > 4 Mpx) ou rectangle hors du canevas.
    CanvasOutOfBounds,
    /// Palette vide.
    EmptyPalette,
    /// Palette de plus de [`MAX_PALETTE_ENTRIES`] (256) entrees.
    PaletteTooLarge,
    /// Entree de palette RGBA non premultipliee (`r > a || g > a || b > a`).
    NonPremultipliedColor,
    /// Nombre d'octets de pixels different de `width * height`.
    PixelCountMismatch,
    /// Pixel referencant un index hors de la palette.
    PaletteIndexOutOfBounds,
    /// Nombre d'images dans une `ImageCue` superieur a [`MAX_IMAGES_PER_CUE`] (16).
    TooManyImages,
    /// Fin anterieure ou egale au debut (`start_ms >= end_ms`).
    InvalidTimingOrder,
    /// Horodatage au-dela de [`MAX_TIME_MS`] (7 jours).
    TimestampOutOfRange,
    /// Duree superieure a [`MAX_CUE_DURATION_MS`] (1 heure).
    CueTooLong,
}

impl fmt::Display for ImageValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::ZeroDimension => "dimension d'image ou de canevas nulle",
            Self::DimensionOverflow => "depassement arithmetique sur les dimensions de l'image",
            Self::DimensionTooLarge => "cote d'image superieur au plafond autorise",
            Self::AreaTooLarge => "aire d'image superieure au plafond autorise",
            Self::CanvasOutOfBounds => "canevas hors bornes ou rectangle hors du canevas",
            Self::EmptyPalette => "palette d'image vide",
            Self::PaletteTooLarge => "palette d'image superieure au plafond autorise",
            Self::NonPremultipliedColor => "couleur de palette non premultipliee",
            Self::PixelCountMismatch => "nombre de pixels incoherent avec les dimensions",
            Self::PaletteIndexOutOfBounds => "index de palette hors bornes",
            Self::TooManyImages => "nombre d'images par cue superieur au plafond autorise",
            Self::InvalidTimingOrder => "la fin d'une cue image doit etre posterieure a son debut",
            Self::TimestampOutOfRange => "horodatage de cue image hors bornes",
            Self::CueTooLong => "duree de cue image superieure au plafond autorise",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for ImageValidationError {}

/// Valide les dimensions et l'inclusion dans le canevas sur des coordonnees `u32` (section 4.3).
/// Classe explicitement tout depassement arithmetique `u32` dans [`ImageValidationError::DimensionOverflow`].
pub fn validate_image_dimensions_u32(
    width: u32,
    height: u32,
    canvas_width: u32,
    canvas_height: u32,
    x: u32,
    y: u32,
) -> Result<usize, ImageValidationError> {
    if width == 0 || height == 0 || canvas_width == 0 || canvas_height == 0 {
        return Err(ImageValidationError::ZeroDimension);
    }
    let area = width.checked_mul(height).ok_or(ImageValidationError::DimensionOverflow)?;
    let canvas_area = canvas_width.checked_mul(canvas_height).ok_or(ImageValidationError::DimensionOverflow)?;
    let end_x = x.checked_add(width).ok_or(ImageValidationError::DimensionOverflow)?;
    let end_y = y.checked_add(height).ok_or(ImageValidationError::DimensionOverflow)?;

    let max_dim = u32::from(MAX_IMAGE_DIM);
    if width > max_dim || height > max_dim {
        return Err(ImageValidationError::DimensionTooLarge);
    }
    let area_usize = usize::try_from(area).map_err(|_| ImageValidationError::DimensionOverflow)?;
    if area_usize > MAX_IMAGE_PIXELS {
        return Err(ImageValidationError::AreaTooLarge);
    }
    let canvas_area_usize = usize::try_from(canvas_area).map_err(|_| ImageValidationError::DimensionOverflow)?;
    if canvas_width > max_dim
        || canvas_height > max_dim
        || canvas_area_usize > MAX_IMAGE_PIXELS
        || end_x > canvas_width
        || end_y > canvas_height
    {
        return Err(ImageValidationError::CanvasOutOfBounds);
    }
    Ok(area_usize)
}

/// Valide une [`PalettedImage`] selon les plafonds section 4.3 et le socle `subtitles/image.rs`.
pub fn validate_paletted_image(image: &PalettedImage) -> Result<(), ImageValidationError> {
    let expected_pixels = validate_image_dimensions_u32(
        image.rect.width,
        image.rect.height,
        image.canvas_width,
        image.canvas_height,
        image.rect.x,
        image.rect.y,
    )?;
    if image.palette.is_empty() {
        return Err(ImageValidationError::EmptyPalette);
    }
    if image.palette.len() > MAX_PALETTE_ENTRIES {
        return Err(ImageValidationError::PaletteTooLarge);
    }
    for color in &image.palette {
        if color.r > color.a || color.g > color.a || color.b > color.a {
            return Err(ImageValidationError::NonPremultipliedColor);
        }
    }
    if image.pixels.len() != expected_pixels {
        return Err(ImageValidationError::PixelCountMismatch);
    }
    if image.pixels.iter().any(|&px| usize::from(px) >= image.palette.len()) {
        return Err(ImageValidationError::PaletteIndexOutOfBounds);
    }
    image.validate().map_err(|err| match err {
        ImageError::EmptyCanvas | ImageError::EmptyRect => ImageValidationError::ZeroDimension,
        ImageError::OutOfBounds => ImageValidationError::CanvasOutOfBounds,
        ImageError::PaletteTooLarge => ImageValidationError::PaletteTooLarge,
        ImageError::PixelCountMismatch => ImageValidationError::PixelCountMismatch,
        ImageError::InvalidPixelIndex => ImageValidationError::PaletteIndexOutOfBounds,
        ImageError::InvalidTimingOrder => ImageValidationError::InvalidTimingOrder,
    })
}

/// Valide une [`ImageCue`] complete (minutage, duree, plage, nombre d'images <= [`MAX_IMAGES_PER_CUE`] et chaque image).
pub fn validate_image_cue(cue: &ImageCue) -> Result<(), ImageValidationError> {
    if cue.start_ms >= cue.end_ms {
        return Err(ImageValidationError::InvalidTimingOrder);
    }
    if cue.start_ms > MAX_TIME_MS || cue.end_ms > MAX_TIME_MS {
        return Err(ImageValidationError::TimestampOutOfRange);
    }
    if cue.end_ms - cue.start_ms > MAX_CUE_DURATION_MS {
        return Err(ImageValidationError::CueTooLong);
    }
    if cue.images.len() > MAX_IMAGES_PER_CUE {
        return Err(ImageValidationError::TooManyImages);
    }
    for img in &cue.images {
        validate_paletted_image(img)?;
    }
    cue.validate().map_err(|_| ImageValidationError::InvalidTimingOrder)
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
    let w: u32 = w_str.parse().ok()?;
    let h: u32 = h_str.parse().ok()?;
    // Verifie les plafonds section 4.3 des l'analyse de `size:`.
    let _ = validate_image_dimensions_u32(w, h, w, h, 0, 0).ok()?;
    Some((u16::try_from(w).ok()?, u16::try_from(h).ok()?))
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

/// Decode un paquet SPU brut (sans en-tete PES) a l'horodatage de base `base_pts_ms`.
/// Retourne `None` si le paquet est malforme, tronque, cyclique ou hors plafonds.
fn decode_spu_packet(spu: &[u8], idx: &VobSubIdx, base_pts_ms: u64) -> Option<DecodedSpu> {
    if spu.len() < 4 || spu.len() > MAX_SPU_BYTES || base_pts_ms > MAX_TIME_MS {
        return None;
    }
    let spu_size = usize::from(u16::from_be_bytes([spu[0], spu[1]]));
    let ctrl_offset = usize::from(u16::from_be_bytes([spu[2], spu[3]]));

    // Taille SPU incoherente ou decalage de controle hors du paquet.
    if spu_size < 4 || spu_size > spu.len() || ctrl_offset < 4 || ctrl_offset >= spu_size {
        return None;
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
            return None;
        }
        if seq_offset.checked_add(4)? > spu_size {
            return None;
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
                return None;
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
                    if pos.checked_add(2)? > spu_size {
                        return None;
                    }
                    let b0 = packet[pos];
                    let b1 = packet[pos + 1];
                    pos += 2;
                    color_indices = [b1 & 0x0F, b1 >> 4, b0 & 0x0F, b0 >> 4];
                }
                CMD_SET_CONTR => {
                    if pos.checked_add(2)? > spu_size {
                        return None;
                    }
                    let b0 = packet[pos];
                    let b1 = packet[pos + 1];
                    pos += 2;
                    alpha_nibbles = [b1 & 0x0F, b1 >> 4, b0 & 0x0F, b0 >> 4];
                }
                CMD_SET_DAREA => {
                    if pos.checked_add(6)? > spu_size {
                        return None;
                    }
                    let b = &packet[pos..pos + 6];
                    pos += 6;
                    let x1 = (u16::from(b[0]) << 4) | (u16::from(b[1]) >> 4);
                    let x2 = ((u16::from(b[1]) & 0x0F) << 8) | u16::from(b[2]);
                    let y1 = (u16::from(b[3]) << 4) | (u16::from(b[4]) >> 4);
                    let y2 = ((u16::from(b[4]) & 0x0F) << 8) | u16::from(b[5]);
                    if x1 > x2 || y1 > y2 {
                        return None;
                    }
                    let width = x2.checked_sub(x1)?.checked_add(1)?;
                    let height = y2.checked_sub(y1)?.checked_add(1)?;
                    area = Some((x1, y1, width, height));
                }
                CMD_SET_DSPXA => {
                    if pos.checked_add(4)? > spu_size {
                        return None;
                    }
                    let top = usize::from(u16::from_be_bytes([packet[pos], packet[pos + 1]]));
                    let bottom = usize::from(u16::from_be_bytes([packet[pos + 2], packet[pos + 3]]));
                    pos += 4;
                    if top < 4 || top >= ctrl_offset || bottom < 4 || bottom >= ctrl_offset {
                        return None;
                    }
                    field_offsets = Some((top, bottom));
                }
                CMD_CHG_COLCON => {
                    if pos.checked_add(2)? > spu_size {
                        return None;
                    }
                    let len = usize::from(u16::from_be_bytes([packet[pos], packet[pos + 1]]));
                    if len < 2 || pos.checked_add(len)? > spu_size {
                        return None;
                    }
                    pos += len;
                }
                CMD_END => {
                    ended = true;
                    break;
                }
                _ => {
                    // Commande SPU inconnue : rejet sans panique.
                    return None;
                }
            }
        }

        if !ended {
            return None;
        }
        if next_offset == seq_offset {
            break;
        }
        if next_offset < 4 || next_offset >= spu_size || visited.contains(&next_offset) {
            return None;
        }
        seq_offset = next_offset;
    }

    let (x, y, width, height) = area?;
    let (top_offset, bottom_offset) = field_offsets?;

    // Validation des dimensions et de l'inclusion dans le canevas AVANT toute reservation memoire.
    let pixel_count = validate_image_dimensions_u32(
        u32::from(width),
        u32::from(height),
        u32::from(idx.canvas_width),
        u32::from(idx.canvas_height),
        u32::from(x),
        u32::from(y),
    )
    .ok()?;

    let start_ms = base_pts_ms.checked_add(start_delay_ms.unwrap_or(0))?;
    if start_ms > MAX_TIME_MS {
        return None;
    }
    let end_ms = match stop_delay_ms {
        Some(stop_delay) => {
            let end = base_pts_ms.checked_add(stop_delay)?;
            if end <= start_ms || end > MAX_TIME_MS || end - start_ms > MAX_CUE_DURATION_MS {
                return None;
            }
            Some(end)
        }
        None => None,
    };

    // Construction de la palette 4 couleurs premultipliee a partir de la palette 16 couleurs du `.idx`.
    let mut palette = Vec::with_capacity(4);
    for (&color_idx, &alpha_nibble) in color_indices.iter().zip(alpha_nibbles.iter()) {
        let rgb = *idx.palette.get(usize::from(color_idx))?;
        palette.push(rgb_nibble_alpha_to_premultiplied(rgb, alpha_nibble));
    }

    // Decodage RLE 2 bits entrelace (champ pair : lignes 0, 2, ... ; champ impair : lignes 1, 3, ...).
    let mut pixels = vec![0u8; pixel_count];
    let w = usize::from(width);
    let h = usize::from(height);
    let rle_data = &packet[..ctrl_offset];

    decode_rle_field(rle_data, top_offset, w, h, 0, &mut pixels)?;
    if h > 1 {
        decode_rle_field(rle_data, bottom_offset, w, h, 1, &mut pixels)?;
    }

    Some(DecodedSpu {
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

/// Decode un champ entrelace (`start_row` = 0 pour les lignes paires, 1 pour les lignes impaires).
fn decode_rle_field(
    rle_data: &[u8],
    field_offset: usize,
    width: usize,
    height: usize,
    start_row: usize,
    pixels: &mut [u8],
) -> Option<()> {
    if field_offset >= rle_data.len() {
        return None;
    }
    let mut reader = NibbleReader::new(rle_data, field_offset);
    let mut row = start_row;

    while row < height {
        let row_start = row.checked_mul(width)?;
        let mut col = 0usize;

        while col < width {
            let n0 = reader.read_nibble()?;
            let (run_len, color) = if n0 >= 4 {
                (usize::from(n0 >> 2), n0 & 0x03)
            } else {
                let n1 = reader.read_nibble()?;
                let v8 = (n0 << 4) | n1;
                if v8 >= 16 {
                    (usize::from(v8 >> 2), v8 & 0x03)
                } else {
                    let n2 = reader.read_nibble()?;
                    let v12 = (u16::from(v8) << 4) | u16::from(n2);
                    if v12 >= 64 {
                        (usize::from(v12 >> 2), u8::try_from(v12 & 0x03).ok()?)
                    } else {
                        let n3 = reader.read_nibble()?;
                        let v16 = (v12 << 4) | u16::from(n3);
                        let len = usize::from(v16 >> 2);
                        let color = u8::try_from(v16 & 0x03).ok()?;
                        if len == 0 {
                            // Code fin de ligne (`0x0000`..`0x0003`) : remplit le reste de la ligne.
                            (width - col, color)
                        } else {
                            (len, color)
                        }
                    }
                }
            };

            let end_col = col.checked_add(run_len)?;
            if end_col > width {
                // RLE hostile depassant la largeur de la ligne.
                return None;
            }
            let slice_end = row_start.checked_add(end_col)?;
            pixels.get_mut(row_start + col..slice_end)?.fill(color);
            col = end_col;
        }

        // Chaque ligne se termine alignee sur une frontiere d'octet.
        reader.align_to_byte();
        row += 2;
    }

    Some(())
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
    validate_image_cue(&cue).ok()?;
    Some(cue)
}

/// Enregistre un `DecodedSpu` en fermant d'abord une eventuelle cue ouverte precedente.
fn push_decoded_spu(
    cues: &mut Vec<ImageCue>,
    pending_open: &mut Option<DecodedSpu>,
    decoded: DecodedSpu,
) -> Result<(), VobSubError> {
    if let Some(open) = pending_open.take()
        && let Some(cue) = finalize_open_spu(open, Some(decoded.start_ms))
    {
        if cues.len() >= MAX_IMAGE_CUES {
            return Err(VobSubError::TooManyCues);
        }
        cues.push(cue);
    }

    if decoded.end_ms.is_some() {
        if let Some(cue) = finalize_open_spu(decoded, None) {
            if cues.len() >= MAX_IMAGE_CUES {
                return Err(VobSubError::TooManyCues);
            }
            cues.push(cue);
        }
    } else {
        *pending_open = Some(decoded);
    }
    Ok(())
}

/// Decode une paire de fichiers VobSub (`.idx` + `.sub`) en une liste d'images de sous-titres.
///
/// Un paquet SPU invalide, tronque ou dont `filepos` depasse la fin de `.sub` est ecarte sans panique
/// et les entrees suivantes continuent d'etre lues.
pub fn parse_vobsub_pair(idx_bytes: &[u8], sub_bytes: &[u8]) -> Result<Vec<ImageCue>, VobSubError> {
    if sub_bytes.len() > MAX_SUB_BYTES {
        return Err(VobSubError::SubTooLarge);
    }
    let idx = parse_idx(idx_bytes)?;
    let mut cues: Vec<ImageCue> = Vec::new();
    let mut pending_open: Option<DecodedSpu> = None;

    for (i, entry) in idx.entries.iter().enumerate() {
        let next_filepos = idx.entries.get(i + 1).map(|e| e.filepos);
        let Some(spu_bytes) = extract_spu_from_sub(sub_bytes, entry.filepos, next_filepos) else {
            continue;
        };
        let Some(decoded) = decode_spu_packet(&spu_bytes, &idx, entry.timestamp_ms) else {
            continue;
        };
        push_decoded_spu(&mut cues, &mut pending_open, decoded)?;
    }

    if let Some(open) = pending_open.take()
        && let Some(cue) = finalize_open_spu(open, None)
    {
        if cues.len() >= MAX_IMAGE_CUES {
            return Err(VobSubError::TooManyCues);
        }
        cues.push(cue);
    }

    Ok(cues)
}

/// Decodeur incremental VobSub pour piste MKV `S_VOBSUB` (`CodecPrivate` = `.idx`, blocs = SPU sans PES).
pub struct VobSubDecoder {
    idx: VobSubIdx,
    total_bytes: usize,
    pending_open: Option<DecodedSpu>,
    cues: Vec<ImageCue>,
}

impl VobSubDecoder {
    /// Initialise le decodeur a partir du `CodecPrivate` MKV (format `.idx`).
    pub fn from_codec_private(codec_private: &[u8]) -> Result<Self, VobSubError> {
        let idx = parse_idx(codec_private)?;
        Ok(Self { idx, total_bytes: 0, pending_open: None, cues: Vec::new() })
    }

    /// Retourne les metadonnees `.idx` analysees.
    #[must_use]
    pub fn idx(&self) -> &VobSubIdx {
        &self.idx
    }

    /// Soumet un bloc MKV `S_VOBSUB` (paquet SPU brut sans en-tete PES) a l'horodatage `pts_ms`.
    ///
    /// Un bloc SPU corrompu ou hors bornes internes est ecarte sans panique (retourne `Ok(())`)
    /// afin que les blocs suivants restent lus.
    pub fn push_mkv_block(&mut self, pts_ms: u64, block: &[u8]) -> Result<(), VobSubError> {
        if block.len() > MAX_SPU_BYTES {
            return Err(VobSubError::SpuTooLarge);
        }
        let next_total = self.total_bytes.saturating_add(block.len());
        if next_total > MAX_SUB_BYTES {
            return Err(VobSubError::SubTooLarge);
        }
        self.total_bytes = next_total;

        let Some(decoded) = decode_spu_packet(block, &self.idx, pts_ms) else {
            return Ok(());
        };
        push_decoded_spu(&mut self.cues, &mut self.pending_open, decoded)
    }

    /// Termine le flux, ferme une eventuelle cue encore ouverte et retourne les cues valides.
    #[must_use]
    pub fn finish(mut self) -> Vec<ImageCue> {
        if let Some(open) = self.pending_open.take()
            && self.cues.len() < MAX_IMAGE_CUES
            && let Some(cue) = finalize_open_spu(open, None)
        {
            self.cues.push(cue);
        }
        self.cues
    }
}
