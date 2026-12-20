//! Decodeur PGS (Presentation Graphic Stream, Blu-ray HDMV) en Rust pur, sans dependance.
//!
//! Prend en charge :
//! - le decodage de flux `.sup` (en-tetes `"PG"` + PTS/DTS 90 kHz + segments) via [`parse_pgs_sup`] ;
//! - le decodage incremental par bloc ou segment brut (piste MKV `S_HDMV/PGS`) via [`PgsDecoder`].
//!
//! Garanties de securite (cadrage ST.5 et section 4.3) :
//! - `#![forbid(unsafe_code)]` (au niveau de la crate) ;
//! - verification de toutes les dimensions et tailles **avant** toute reservation memoire ;
//! - un ensemble d'affichage invalide est ecarte sans panique, les suivants restent lus ;
//! - aucune donnee brute du flux n'apparait dans les messages d'erreur ni dans `Debug`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Taille maximale d'un bloc / ensemble d'affichage PGS (1 Mio, section 4.3).
pub const MAX_PGS_BLOCK_BYTES: usize = 1024 * 1024;
/// Volume maximal d'octets lus sur un flux / une fenetre PGS (64 Mio, section 4.3).
pub const MAX_PGS_STREAM_BYTES: usize = 64 * 1024 * 1024;
/// Aire maximale d'une image de sous-titre (4 megapixels, section 4.3).
pub const MAX_IMAGE_PIXELS: usize = 4_000_000;
/// Dimension maximale (largeur ou hauteur) d'une image ou d'un canevas (section 4.3).
pub const MAX_IMAGE_DIM: u16 = 4_096;
/// Nombre maximal d'entrees dans une palette 8 bits (section 4.3).
pub const MAX_PALETTE_ENTRIES: usize = 256;
/// Nombre maximal de fenetres dans un WDS (hors perimetre ST.5 : > 2).
pub const MAX_WINDOWS: usize = 2;
/// Nombre maximal d'objets dans un PCS.
pub const MAX_COMPOSITION_OBJECTS: usize = 8;
/// Nombre maximal d'objets stockes simultanement dans une epoque.
pub const MAX_EPOCH_OBJECTS: usize = 64;
/// Nombre maximal de palettes stockees simultanement dans une epoque.
pub const MAX_EPOCH_PALETTES: usize = 8;
/// Nombre maximal d'images par `ImageCue` (section 4.3 : 16 images simultanees).
pub const MAX_IMAGES_PER_CUE: usize = 16;
/// Nombre maximal de cues d'images produites sur un flux.
pub const MAX_IMAGE_CUES: usize = 50_000;
/// Duree maximale d'une cue d'image (1 heure, comme le texte).
pub const MAX_CUE_DURATION_MS: u64 = 60 * 60 * 1_000;
/// Position maximale d'un horodatage (7 jours, comme le texte).
pub const MAX_TIME_MS: u64 = 7 * 24 * 60 * 60 * 1_000;
/// Duree de repli d'une cue non fermee en fin de flux (5 secondes).
const DEFAULT_OPEN_CUE_DURATION_MS: u64 = 5_000;

/// Type de segment PGS : Palette Definition Segment.
pub const SEG_PDS: u8 = 0x14;
/// Type de segment PGS : Object Definition Segment.
pub const SEG_ODS: u8 = 0x15;
/// Type de segment PGS : Presentation Composition Segment.
pub const SEG_PCS: u8 = 0x16;
/// Type de segment PGS : Window Definition Segment.
pub const SEG_WDS: u8 = 0x17;
/// Type de segment PGS : End of Display Set Segment.
pub const SEG_END: u8 = 0x80;

const COMP_STATE_NORMAL: u8 = 0x00;
const COMP_STATE_ACQUISITION: u8 = 0x40;
const COMP_STATE_EPOCH_START: u8 = 0x80;

const ODS_FLAG_LAST: u8 = 0x40;
const ODS_FLAG_FIRST: u8 = 0x80;

/// Erreur typee du decodeur PGS. Aucun message ne contient de donnees issues du flux.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PgsError {
    /// Flux au-dela de [`MAX_PGS_STREAM_BYTES`].
    StreamTooLarge,
    /// Bloc ou segment au-dela de [`MAX_PGS_BLOCK_BYTES`].
    BlockTooLarge,
    /// En-tete `.sup` invalide (signature `"PG"` absente).
    InvalidHeader,
    /// Segment tronque ou longueur depassant la fin du flux.
    TruncatedSegment,
    /// Trop de cues produites ([`MAX_IMAGE_CUES`]).
    TooManyCues,
}

impl fmt::Display for PgsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            PgsError::StreamTooLarge => "le flux PGS depasse le volume maximal autorise",
            PgsError::BlockTooLarge => "un bloc PGS depasse la taille maximale autorisee",
            PgsError::InvalidHeader => "en-tete de segment PGS invalide",
            PgsError::TruncatedSegment => "segment PGS tronque",
            PgsError::TooManyCues => "le flux PGS contient trop d'images",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for PgsError {}

/// Erreur typee de validation d'une image de sous-titre ou d'une `ImageCue` (plafonds section 4.3).
///
/// Prefigure les controles a porter dans `subtitles/image.rs::validate` des la fusion de ST.1 (#251).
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

/// Valide une `ImageCue` multi-images (minutage, duree, nombre d'images <= [`MAX_IMAGES_PER_CUE`], et chaque image).
pub fn validate_image_cue_images(
    start_ms: u64,
    end_ms: u64,
    images: &[SubtitleImageCue],
) -> Result<(), ImageValidationError> {
    if start_ms >= end_ms {
        return Err(ImageValidationError::InvalidTimingOrder);
    }
    if start_ms > MAX_TIME_MS || end_ms > MAX_TIME_MS {
        return Err(ImageValidationError::TimestampOutOfRange);
    }
    if end_ms - start_ms > MAX_CUE_DURATION_MS {
        return Err(ImageValidationError::CueTooLong);
    }
    if images.len() > MAX_IMAGES_PER_CUE {
        return Err(ImageValidationError::TooManyImages);
    }
    for img in images {
        img.validate()?;
    }
    Ok(())
}

/// Image de sous-titre a palette 8 bits indexee, minutage en millisecondes.
///
/// Type local minimal en attendant le socle commun `subtitles/image.rs` (lot ST.1).
#[derive(Clone, PartialEq, Eq)]
pub struct SubtitleImageCue {
    /// Debut d'affichage en millisecondes.
    pub start_ms: u64,
    /// Fin d'affichage en millisecondes (toujours `> start_ms`).
    pub end_ms: u64,
    /// Abscisse du rectangle sur le canevas.
    pub x: u16,
    /// Ordonnee du rectangle sur le canevas.
    pub y: u16,
    /// Largeur du rectangle en pixels (`1..=MAX_IMAGE_DIM`).
    pub width: u16,
    /// Hauteur du rectangle en pixels (`1..=MAX_IMAGE_DIM`).
    pub height: u16,
    /// Largeur du canevas video (`1..=MAX_IMAGE_DIM`).
    pub canvas_width: u16,
    /// Hauteur du canevas video (`1..=MAX_IMAGE_DIM`).
    pub canvas_height: u16,
    /// Palette RGBA8 premultipliee (`1..=256` entrees, `[r, g, b, a]` avec `r,g,b <= a`).
    pub palette: Vec<[u8; 4]>,
    /// Pixels indexes (exactement `width as usize * height as usize` octets, chaque octet `< palette.len()`).
    pub pixels: Vec<u8>,
}

impl SubtitleImageCue {
    /// Valide les plafonds de la section 4.3 sur cette cue image.
    pub fn validate(&self) -> Result<(), ImageValidationError> {
        if self.start_ms >= self.end_ms {
            return Err(ImageValidationError::InvalidTimingOrder);
        }
        if self.start_ms > MAX_TIME_MS || self.end_ms > MAX_TIME_MS {
            return Err(ImageValidationError::TimestampOutOfRange);
        }
        if self.end_ms - self.start_ms > MAX_CUE_DURATION_MS {
            return Err(ImageValidationError::CueTooLong);
        }
        let expected_pixels = validate_image_dimensions_u32(
            u32::from(self.width),
            u32::from(self.height),
            u32::from(self.canvas_width),
            u32::from(self.canvas_height),
            u32::from(self.x),
            u32::from(self.y),
        )?;
        if self.palette.is_empty() {
            return Err(ImageValidationError::EmptyPalette);
        }
        if self.palette.len() > MAX_PALETTE_ENTRIES {
            return Err(ImageValidationError::PaletteTooLarge);
        }
        for &[r, g, b, a] in &self.palette {
            if r > a || g > a || b > a {
                return Err(ImageValidationError::NonPremultipliedColor);
            }
        }
        if self.pixels.len() != expected_pixels {
            return Err(ImageValidationError::PixelCountMismatch);
        }
        if self.pixels.iter().any(|&px| usize::from(px) >= self.palette.len()) {
            return Err(ImageValidationError::PaletteIndexOutOfBounds);
        }
        Ok(())
    }
}

impl fmt::Debug for SubtitleImageCue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubtitleImageCue")
            .field("start_ms", &self.start_ms)
            .field("end_ms", &self.end_ms)
            .field("x", &self.x)
            .field("y", &self.y)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("canvas_width", &self.canvas_width)
            .field("canvas_height", &self.canvas_height)
            .field("palette_len", &self.palette.len())
            .field("pixels_len", &self.pixels.len())
            .finish()
    }
}

/// Convertit une entree de palette YCbCr (BT.709, plage studio 16..235 / 16..240) avec transparence
/// en couleur RGBA8 premultipliee `[r, g, b, a]`.
#[must_use]
pub fn ycbcr_to_rgba_premultiplied(y: u8, cr: u8, cb: u8, alpha: u8) -> [u8; 4] {
    if alpha == 0 {
        return [0, 0, 0, 0];
    }
    let y_s = (f64::from(y) - 16.0) * (255.0 / 219.0);
    let cb_s = f64::from(cb) - 128.0;
    let cr_s = f64::from(cr) - 128.0;

    // Coefficients ITU-R BT.709 (Kr = 0.2126, Kb = 0.0722) sur plage chroma 224.
    let r = (y_s + 1.792_741_071_428_571_4 * cr_s).clamp(0.0, 255.0).round() as u8;
    let g = (y_s - 0.213_248_614_273_729_63 * cb_s - 0.532_909_328_559_444 * cr_s).clamp(0.0, 255.0).round() as u8;
    let b = (y_s + 2.112_401_785_714_285_4 * cb_s).clamp(0.0, 255.0).round() as u8;

    let a = u16::from(alpha);
    let pr = ((u16::from(r) * a + 127) / 255) as u8;
    let pg = ((u16::from(g) * a + 127) / 255) as u8;
    let pb = ((u16::from(b) * a + 127) / 255) as u8;
    [pr, pg, pb, alpha]
}

#[derive(Clone)]
struct PgsPalette {
    entries: [[u8; 4]; MAX_PALETTE_ENTRIES],
    defined: [bool; MAX_PALETTE_ENTRIES],
}

impl Default for PgsPalette {
    fn default() -> Self {
        let mut defined = [false; MAX_PALETTE_ENTRIES];
        // En PGS (HDMV Blu-ray), les index 0x00 et 0xFF sont transparents par defaut si absents de la PDS.
        defined[0] = true;
        defined[255] = true;
        Self { entries: [[0, 0, 0, 0]; MAX_PALETTE_ENTRIES], defined }
    }
}

#[derive(Clone)]
struct DecodedObject {
    width: u16,
    height: u16,
    pixels: Vec<u8>,
}

struct PendingOds {
    version: u8,
    width: u16,
    height: u16,
    expected_rle_len: usize,
    rle_data: Vec<u8>,
    complete: bool,
}

#[derive(Clone, Copy)]
struct CompositionObject {
    object_id: u16,
    window_id: u8,
    x: u16,
    y: u16,
    crop: Option<(u16, u16, u16, u16)>,
}

struct ParsedPcs {
    pts_ms: u64,
    canvas_width: u16,
    canvas_height: u16,
    state: u8,
    palette_id: u8,
    objects: Vec<CompositionObject>,
}

#[derive(Default)]
struct EpochState {
    palettes: BTreeMap<u8, PgsPalette>,
    windows: BTreeSet<u8>,
    objects: BTreeMap<u16, DecodedObject>,
}

#[derive(Default)]
struct DisplaySetBuilder {
    active: bool,
    invalid: bool,
    bytes: usize,
    pcs: Option<ParsedPcs>,
    windows: BTreeSet<u8>,
    palettes: BTreeMap<u8, PgsPalette>,
    pending_ods: BTreeMap<u16, PendingOds>,
}

impl DisplaySetBuilder {
    fn reset(&mut self) {
        self.active = false;
        self.invalid = false;
        self.bytes = 0;
        self.pcs = None;
        self.windows.clear();
        self.palettes.clear();
        self.pending_ods.clear();
    }
}

/// Decodeur PGS incremental par segments ou blocs d'ensemble d'affichage.
pub struct PgsDecoder {
    epoch: EpochState,
    ds: DisplaySetBuilder,
    cues: Vec<SubtitleImageCue>,
    open_cue: Option<SubtitleImageCue>,
    total_bytes_read: usize,
    discarded_display_sets: u64,
}

impl Default for PgsDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for PgsDecoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgsDecoder")
            .field("cues_len", &self.cues.len())
            .field("has_open_cue", &self.open_cue.is_some())
            .field("total_bytes_read", &self.total_bytes_read)
            .field("discarded_display_sets", &self.discarded_display_sets)
            .finish()
    }
}

impl PgsDecoder {
    /// Cree un decodeur PGS neuf.
    #[must_use]
    pub fn new() -> Self {
        Self {
            epoch: EpochState::default(),
            ds: DisplaySetBuilder::default(),
            cues: Vec::new(),
            open_cue: None,
            total_bytes_read: 0,
            discarded_display_sets: 0,
        }
    }

    /// Nombre d'ensembles d'affichage invalides ecartes depuis le debut du flux.
    #[must_use]
    pub fn discarded_display_sets(&self) -> u64 {
        self.discarded_display_sets
    }

    /// Injecte un segment PGS brut (tel que contenu dans un bloc MKV `S_HDMV/PGS` ou un `.sup`).
    pub fn push_segment(&mut self, pts_ms: u64, segment_type: u8, payload: &[u8]) -> Result<(), PgsError> {
        if payload.len() > MAX_PGS_BLOCK_BYTES {
            return Err(PgsError::BlockTooLarge);
        }
        let next_total = self.total_bytes_read.saturating_add(payload.len());
        if next_total > MAX_PGS_STREAM_BYTES {
            return Err(PgsError::StreamTooLarge);
        }
        self.total_bytes_read = next_total;

        if segment_type == SEG_PCS {
            if self.ds.active {
                // Un nouvel ensemble d'affichage commence sans END du precedent : on ecarte l'incomplet.
                self.discarded_display_sets = self.discarded_display_sets.saturating_add(1);
                self.ds.reset();
            }
            self.ds.active = true;
            self.ds.bytes = payload.len();
            if pts_ms > MAX_TIME_MS {
                self.ds.invalid = true;
                return Ok(());
            }
            match parse_pcs(pts_ms, payload) {
                Some(pcs) => self.ds.pcs = Some(pcs),
                None => self.ds.invalid = true,
            }
            return Ok(());
        }

        if segment_type == SEG_END {
            if !payload.is_empty() {
                self.ds.invalid = true;
            }
            self.finalize_display_set()?;
            return Ok(());
        }

        if !self.ds.active {
            // Segment orphelin hors d'un ensemble d'affichage (pas de PCS) : ignore.
            return Ok(());
        }

        self.ds.bytes = self.ds.bytes.saturating_add(payload.len());
        if self.ds.bytes > MAX_PGS_BLOCK_BYTES {
            self.ds.invalid = true;
            return Ok(());
        }

        if self.ds.invalid {
            return Ok(());
        }

        let Some(pcs) = self.ds.pcs.as_ref() else {
            self.ds.invalid = true;
            return Ok(());
        };
        let (canvas_w, canvas_h) = (pcs.canvas_width, pcs.canvas_height);

        match segment_type {
            SEG_WDS => {
                if !parse_wds(payload, canvas_w, canvas_h, &mut self.ds.windows) {
                    self.ds.invalid = true;
                }
            }
            SEG_PDS => {
                if !parse_pds(payload, &mut self.ds.palettes) {
                    self.ds.invalid = true;
                }
            }
            SEG_ODS => {
                if !parse_ods(payload, &mut self.ds.pending_ods) {
                    self.ds.invalid = true;
                }
            }
            _ => {
                // Type de segment inconnu : ensemble d'affichage ecarte par prudence.
                self.ds.invalid = true;
            }
        }
        Ok(())
    }

    /// Injecte un bloc MKV `S_HDMV/PGS` contenant une suite de segments bruts `(type: u8, len: u16, payload)`
    /// associes a un meme horodatage `pts_ms`.
    pub fn push_mkv_block(&mut self, pts_ms: u64, block: &[u8]) -> Result<(), PgsError> {
        if block.len() > MAX_PGS_BLOCK_BYTES {
            return Err(PgsError::BlockTooLarge);
        }
        if self.total_bytes_read.saturating_add(block.len()) > MAX_PGS_STREAM_BYTES {
            return Err(PgsError::StreamTooLarge);
        }

        let mut pos = 0usize;
        while pos < block.len() {
            if block.len() - pos < 3 {
                self.discard_active_display_set();
                return Ok(());
            }
            let seg_type = block[pos];
            let seg_len = usize::from(u16::from_be_bytes([block[pos + 1], block[pos + 2]]));
            pos += 3;
            if block.len() - pos < seg_len {
                self.discard_active_display_set();
                return Ok(());
            }
            let payload = &block[pos..pos + seg_len];
            pos += seg_len;
            self.push_segment(pts_ms, seg_type, payload)?;
        }
        Ok(())
    }

    /// Termine le flux et renvoie les cues d'images produites.
    #[must_use]
    pub fn finish(mut self) -> Vec<SubtitleImageCue> {
        if let Some(mut cue) = self.open_cue.take() {
            let fallback_end = cue.start_ms.saturating_add(DEFAULT_OPEN_CUE_DURATION_MS).min(MAX_TIME_MS);
            if fallback_end > cue.start_ms && self.cues.len() < MAX_IMAGE_CUES {
                cue.end_ms = fallback_end;
                self.cues.push(cue);
            }
        }
        self.cues
    }

    fn discard_active_display_set(&mut self) {
        if self.ds.active {
            self.discarded_display_sets = self.discarded_display_sets.saturating_add(1);
            self.ds.reset();
        }
    }

    fn close_open_cue(&mut self, end_ms: u64) -> Result<(), PgsError> {
        let Some(mut cue) = self.open_cue.take() else {
            return Ok(());
        };
        if end_ms <= cue.start_ms {
            // Horodatage non croissant : la cue precedente n'a pas de duree positive, on l'ecarte.
            return Ok(());
        }
        let clamped_end = end_ms.min(cue.start_ms.saturating_add(MAX_CUE_DURATION_MS)).min(MAX_TIME_MS);
        if clamped_end <= cue.start_ms {
            return Ok(());
        }
        if self.cues.len() >= MAX_IMAGE_CUES {
            return Err(PgsError::TooManyCues);
        }
        cue.end_ms = clamped_end;
        self.cues.push(cue);
        Ok(())
    }

    fn finalize_display_set(&mut self) -> Result<(), PgsError> {
        if !self.ds.active {
            return Ok(());
        }

        if self.ds.invalid {
            self.discard_active_display_set();
            return Ok(());
        }

        let Some(pcs) = self.ds.pcs.take() else {
            self.discard_active_display_set();
            return Ok(());
        };

        // Verifier que tous les ODS de ce display set sont complets et decoder leur RLE.
        let mut decoded_ods: Vec<(u16, DecodedObject)> = Vec::with_capacity(self.ds.pending_ods.len());
        for (&obj_id, pending) in &self.ds.pending_ods {
            if !pending.complete || pending.rle_data.len() != pending.expected_rle_len {
                self.discard_active_display_set();
                return Ok(());
            }
            let Some(pixels) = decode_rle(&pending.rle_data, pending.width, pending.height) else {
                self.discard_active_display_set();
                return Ok(());
            };
            decoded_ods.push((obj_id, DecodedObject { width: pending.width, height: pending.height, pixels }));
        }

        // L'ensemble d'affichage est syntaxiquement valide : on met a jour l'etat de l'epoque.
        if pcs.state == COMP_STATE_EPOCH_START {
            self.epoch.palettes.clear();
            self.epoch.windows.clear();
            self.epoch.objects.clear();
        }

        for win_id in std::mem::take(&mut self.ds.windows) {
            if !self.epoch.windows.contains(&win_id) && self.epoch.windows.len() >= MAX_WINDOWS {
                self.discard_active_display_set();
                return Ok(());
            }
            self.epoch.windows.insert(win_id);
        }

        for (pal_id, pal) in std::mem::take(&mut self.ds.palettes) {
            if !self.epoch.palettes.contains_key(&pal_id) && self.epoch.palettes.len() >= MAX_EPOCH_PALETTES {
                self.discard_active_display_set();
                return Ok(());
            }
            self.epoch.palettes.insert(pal_id, pal);
        }

        for (obj_id, obj) in decoded_ods {
            if !self.epoch.objects.contains_key(&obj_id) && self.epoch.objects.len() >= MAX_EPOCH_OBJECTS {
                self.discard_active_display_set();
                return Ok(());
            }
            self.epoch.objects.insert(obj_id, obj);
        }

        self.ds.reset();

        // Fermer l'image precedente a l'instant de ce PCS (effacement ou remplacement).
        self.close_open_cue(pcs.pts_ms)?;

        if pcs.objects.is_empty() {
            // Effacement d'ecran (critere 5.2).
            return Ok(());
        }

        // Composer les objets sur la palette de ce PCS.
        match compose_cue(&pcs, &self.epoch) {
            Some(cue) => {
                self.open_cue = Some(cue);
            }
            None => {
                self.discarded_display_sets = self.discarded_display_sets.saturating_add(1);
            }
        }
        Ok(())
    }
}

/// Analyse un flux PGS complet au format `.sup` (segments prefixes par `"PG"`, PTS, DTS).
pub fn parse_pgs_sup(data: &[u8]) -> Result<Vec<SubtitleImageCue>, PgsError> {
    if data.len() > MAX_PGS_STREAM_BYTES {
        return Err(PgsError::StreamTooLarge);
    }
    if data.is_empty() {
        return Ok(Vec::new());
    }

    let mut decoder = PgsDecoder::new();
    let mut pos = 0usize;
    while pos < data.len() {
        if data.len() - pos < 13 {
            decoder.discard_active_display_set();
            if pos == 0 {
                return Err(PgsError::TruncatedSegment);
            }
            break;
        }
        if &data[pos..pos + 2] != b"PG" {
            decoder.discard_active_display_set();
            return Err(PgsError::InvalidHeader);
        }
        let pts_90k = u32::from_be_bytes([data[pos + 2], data[pos + 3], data[pos + 4], data[pos + 5]]);
        // DTS (octets 6..10) ignore pour le minutage d'affichage.
        let seg_type = data[pos + 10];
        let seg_len = usize::from(u16::from_be_bytes([data[pos + 11], data[pos + 12]]));
        pos += 13;

        if data.len() - pos < seg_len {
            decoder.discard_active_display_set();
            break;
        }

        let pts_ms = u64::from(pts_90k) / 90;
        let payload = &data[pos..pos + seg_len];
        pos += seg_len;

        decoder.push_segment(pts_ms, seg_type, payload)?;
    }

    Ok(decoder.finish())
}

fn check_dimensions(width: u16, height: u16) -> Option<usize> {
    if width == 0 || height == 0 || width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
        return None;
    }
    let area = usize::from(width).checked_mul(usize::from(height))?;
    if area > MAX_IMAGE_PIXELS {
        return None;
    }
    Some(area)
}

fn parse_pcs(pts_ms: u64, payload: &[u8]) -> Option<ParsedPcs> {
    if payload.len() < 11 {
        return None;
    }
    let canvas_width = u16::from_be_bytes([payload[0], payload[1]]);
    let canvas_height = u16::from_be_bytes([payload[2], payload[3]]);
    check_dimensions(canvas_width, canvas_height)?;

    // payload[4] = frame rate, payload[5..7] = composition_number
    let state = payload[7];
    if state != COMP_STATE_NORMAL && state != COMP_STATE_ACQUISITION && state != COMP_STATE_EPOCH_START {
        return None;
    }
    let palette_update_flag = payload[8];
    if palette_update_flag != 0x00 && palette_update_flag != 0x80 {
        return None;
    }
    let palette_id = payload[9];
    let num_objects = usize::from(payload[10]);
    if num_objects > MAX_COMPOSITION_OBJECTS {
        return None;
    }

    let mut pos = 11usize;
    let mut objects = Vec::with_capacity(num_objects);
    for _ in 0..num_objects {
        if payload.len() - pos < 8 {
            return None;
        }
        let object_id = u16::from_be_bytes([payload[pos], payload[pos + 1]]);
        let window_id = payload[pos + 2];
        let cropped_flag = payload[pos + 3];
        let x = u16::from_be_bytes([payload[pos + 4], payload[pos + 5]]);
        let y = u16::from_be_bytes([payload[pos + 6], payload[pos + 7]]);
        pos += 8;

        let crop = match cropped_flag {
            0x00 => None,
            0x40 => {
                if payload.len() - pos < 8 {
                    return None;
                }
                let cx = u16::from_be_bytes([payload[pos], payload[pos + 1]]);
                let cy = u16::from_be_bytes([payload[pos + 2], payload[pos + 3]]);
                let cw = u16::from_be_bytes([payload[pos + 4], payload[pos + 5]]);
                let ch = u16::from_be_bytes([payload[pos + 6], payload[pos + 7]]);
                pos += 8;
                check_dimensions(cw, ch)?;
                Some((cx, cy, cw, ch))
            }
            _ => return None,
        };

        objects.push(CompositionObject { object_id, window_id, x, y, crop });
    }

    if pos != payload.len() {
        return None;
    }

    Some(ParsedPcs { pts_ms, canvas_width, canvas_height, state, palette_id, objects })
}

fn parse_wds(payload: &[u8], canvas_w: u16, canvas_h: u16, out: &mut BTreeSet<u8>) -> bool {
    if payload.is_empty() {
        return false;
    }
    let count = usize::from(payload[0]);
    if count > MAX_WINDOWS || payload.len() != 1 + count * 9 {
        return false;
    }
    let mut pos = 1usize;
    for _ in 0..count {
        let win_id = payload[pos];
        let x = u16::from_be_bytes([payload[pos + 1], payload[pos + 2]]);
        let y = u16::from_be_bytes([payload[pos + 3], payload[pos + 4]]);
        let width = u16::from_be_bytes([payload[pos + 5], payload[pos + 6]]);
        let height = u16::from_be_bytes([payload[pos + 7], payload[pos + 8]]);
        pos += 9;

        if x.checked_add(width).is_none_or(|end| end > canvas_w)
            || y.checked_add(height).is_none_or(|end| end > canvas_h)
        {
            return false;
        }
        if !out.contains(&win_id) && out.len() >= MAX_WINDOWS {
            return false;
        }
        out.insert(win_id);
    }
    true
}

fn parse_pds(payload: &[u8], out: &mut BTreeMap<u8, PgsPalette>) -> bool {
    if payload.len() < 2 || !(payload.len() - 2).is_multiple_of(5) {
        return false;
    }
    let palette_id = payload[0];
    // payload[1] = palette_version
    if !out.contains_key(&palette_id) && out.len() >= MAX_EPOCH_PALETTES {
        return false;
    }

    let mut palette = PgsPalette::default();
    for &[id, y, cr, cb, alpha] in payload[2..].as_chunks::<5>().0 {
        let idx = usize::from(id);
        palette.entries[idx] = ycbcr_to_rgba_premultiplied(y, cr, cb, alpha);
        palette.defined[idx] = true;
    }
    out.insert(palette_id, palette);
    true
}

fn parse_ods(payload: &[u8], pending_map: &mut BTreeMap<u16, PendingOds>) -> bool {
    if payload.len() < 4 {
        return false;
    }
    let object_id = u16::from_be_bytes([payload[0], payload[1]]);
    let version = payload[2];
    let flags = payload[3];
    if flags & !(ODS_FLAG_FIRST | ODS_FLAG_LAST) != 0 {
        return false;
    }
    let is_first = (flags & ODS_FLAG_FIRST) != 0;
    let is_last = (flags & ODS_FLAG_LAST) != 0;

    if is_first {
        if payload.len() < 11 {
            return false;
        }
        if pending_map.contains_key(&object_id) {
            // Fragments en double / chevauchants pour le meme objet dans le meme display set.
            return false;
        }
        if pending_map.len() >= MAX_EPOCH_OBJECTS {
            return false;
        }
        let data_len = ((usize::from(payload[4])) << 16) | ((usize::from(payload[5])) << 8) | usize::from(payload[6]);
        if !(4..=MAX_PGS_BLOCK_BYTES).contains(&data_len) {
            return false;
        }
        let width = u16::from_be_bytes([payload[7], payload[8]]);
        let height = u16::from_be_bytes([payload[9], payload[10]]);
        // Controle des dimensions AVANT toute reservation.
        if check_dimensions(width, height).is_none() {
            return false;
        }
        let expected_rle_len = data_len - 4;
        let frag = &payload[11..];
        if frag.len() > expected_rle_len {
            return false;
        }
        if is_last && frag.len() != expected_rle_len {
            return false;
        }

        let mut rle_data = Vec::with_capacity(expected_rle_len);
        rle_data.extend_from_slice(frag);
        pending_map
            .insert(object_id, PendingOds { version, width, height, expected_rle_len, rle_data, complete: is_last });
        true
    } else {
        let Some(entry) = pending_map.get_mut(&object_id) else {
            return false;
        };
        if entry.complete || entry.version != version {
            return false;
        }
        let frag = &payload[4..];
        let Some(new_len) = entry.rle_data.len().checked_add(frag.len()) else {
            return false;
        };
        if new_len > entry.expected_rle_len {
            // Fragments chevauchants / depassant la longueur annoncee.
            return false;
        }
        entry.rle_data.extend_from_slice(frag);
        if is_last {
            if entry.rle_data.len() != entry.expected_rle_len {
                return false;
            }
            entry.complete = true;
        }
        true
    }
}

/// Decompresse un tampon RLE PGS en une image 8 bits indexee de taille `width * height`.
/// Verifie les bornes avant toute reservation et rejette tout surplus ou manque de pixels.
fn decode_rle(rle: &[u8], width: u16, height: u16) -> Option<Vec<u8>> {
    let total = check_dimensions(width, height)?;
    let w = usize::from(width);
    let h = usize::from(height);
    let mut pixels = vec![0u8; total];

    let mut i = 0usize;
    let mut row = 0usize;
    let mut col = 0usize;

    while i < rle.len() {
        let b0 = rle[i];
        i += 1;
        if b0 != 0 {
            if row >= h || col >= w {
                return None;
            }
            pixels[row * w + col] = b0;
            col += 1;
            continue;
        }

        if i >= rle.len() {
            return None;
        }
        let b1 = rle[i];
        i += 1;
        if b1 == 0 {
            // Fin de ligne (EOL).
            if row >= h || col != w {
                return None;
            }
            row += 1;
            col = 0;
            continue;
        }

        let (run_len, color) = match b1 >> 6 {
            0 => (usize::from(b1 & 0x3F), 0u8),
            1 => {
                if i >= rle.len() {
                    return None;
                }
                let b2 = rle[i];
                i += 1;
                (((usize::from(b1 & 0x3F)) << 8) | usize::from(b2), 0u8)
            }
            2 => {
                if i >= rle.len() {
                    return None;
                }
                let color = rle[i];
                i += 1;
                (usize::from(b1 & 0x3F), color)
            }
            _ => {
                if i + 1 >= rle.len() {
                    return None;
                }
                let b2 = rle[i];
                let color = rle[i + 1];
                i += 2;
                (((usize::from(b1 & 0x3F)) << 8) | usize::from(b2), color)
            }
        };

        if run_len == 0 || row >= h {
            return None;
        }
        let end_col = col.checked_add(run_len)?;
        if end_col > w {
            return None;
        }
        let start = row * w + col;
        pixels[start..start + run_len].fill(color);
        col = end_col;
    }

    // Exactement width * height pixels decodes (avec ou sans EOL final sur la derniere ligne).
    if (row == h && col == 0) || (row == h - 1 && col == w) { Some(pixels) } else { None }
}

struct ResolvedRect<'a> {
    dst_x: u16,
    dst_y: u16,
    src_x: u16,
    src_y: u16,
    width: u16,
    height: u16,
    obj: &'a DecodedObject,
}

fn compose_cue(pcs: &ParsedPcs, epoch: &EpochState) -> Option<SubtitleImageCue> {
    let palette = epoch.palettes.get(&pcs.palette_id)?;

    let mut rects: Vec<ResolvedRect<'_>> = Vec::with_capacity(pcs.objects.len());
    let mut min_x = u16::MAX;
    let mut min_y = u16::MAX;
    let mut max_x = 0u16;
    let mut max_y = 0u16;

    for comp in &pcs.objects {
        let obj = epoch.objects.get(&comp.object_id)?;
        // Si des fenetres sont definies dans l'epoque, verifier que la fenetre referencee existe.
        if !epoch.windows.is_empty() && !epoch.windows.contains(&comp.window_id) {
            return None;
        }
        let (src_x, src_y, width, height) = match comp.crop {
            None => (0, 0, obj.width, obj.height),
            Some((cx, cy, cw, ch)) => {
                if cx.checked_add(cw).is_none_or(|end| end > obj.width)
                    || cy.checked_add(ch).is_none_or(|end| end > obj.height)
                {
                    return None;
                }
                (cx, cy, cw, ch)
            }
        };
        let end_x = comp.x.checked_add(width)?;
        let end_y = comp.y.checked_add(height)?;
        if end_x > pcs.canvas_width || end_y > pcs.canvas_height {
            return None;
        }

        // Verifier que tous les pixels utilises referent une entree definie de la palette (critere 5.3).
        let obj_w = usize::from(obj.width);
        for dy in 0..usize::from(height) {
            let row_start = (usize::from(src_y) + dy) * obj_w + usize::from(src_x);
            for &idx in &obj.pixels[row_start..row_start + usize::from(width)] {
                if !palette.defined[usize::from(idx)] {
                    return None;
                }
            }
        }

        min_x = min_x.min(comp.x);
        min_y = min_y.min(comp.y);
        max_x = max_x.max(end_x);
        max_y = max_y.max(end_y);
        rects.push(ResolvedRect { dst_x: comp.x, dst_y: comp.y, src_x, src_y, width, height, obj });
    }

    if rects.is_empty() {
        return None;
    }

    let out_w = max_x.checked_sub(min_x)?;
    let out_h = max_y.checked_sub(min_y)?;
    let out_area = check_dimensions(out_w, out_h)?;

    let mut out_palette: Vec<[u8; 4]> = palette.entries.to_vec();
    let mut pixels: Vec<u8>;

    if rects.len() == 1
        && rects[0].src_x == 0
        && rects[0].src_y == 0
        && rects[0].width == rects[0].obj.width
        && rects[0].height == rects[0].obj.height
    {
        pixels = rects[0].obj.pixels.clone();
    } else {
        // Choisir un index transparent (alpha == 0) pour le fond de la boite englobante.
        let bg_idx = (0..MAX_PALETTE_ENTRIES)
            .find(|&i| palette.defined[i] && palette.entries[i][3] == 0)
            .or_else(|| (0..MAX_PALETTE_ENTRIES).find(|&i| !palette.defined[i]))?;
        out_palette[bg_idx] = [0, 0, 0, 0];

        pixels = vec![bg_idx as u8; out_area];
        let out_w_u = usize::from(out_w);
        for (layer, rect) in rects.iter().enumerate() {
            let obj_w = usize::from(rect.obj.width);
            let off_x = usize::from(rect.dst_x - min_x);
            let off_y = usize::from(rect.dst_y - min_y);
            for dy in 0..usize::from(rect.height) {
                let src_row = (usize::from(rect.src_y) + dy) * obj_w + usize::from(rect.src_x);
                let dst_row = (off_y + dy) * out_w_u + off_x;
                for dx in 0..usize::from(rect.width) {
                    let px = rect.obj.pixels[src_row + dx];
                    // Sur les couches suivantes, un pixel transparent ne masque pas la couche inferieure.
                    if layer == 0 || palette.entries[usize::from(px)][3] != 0 {
                        pixels[dst_row + dx] = px;
                    }
                }
            }
        }
    }

    // Compacter la palette jusqu'au plus grand index reellement present dans `pixels` (au moins 1 entree).
    let max_idx = pixels.iter().copied().max().unwrap_or(0);
    out_palette.truncate(usize::from(max_idx) + 1);

    Some(SubtitleImageCue {
        start_ms: pcs.pts_ms,
        end_ms: pcs.pts_ms,
        x: min_x,
        y: min_y,
        width: out_w,
        height: out_h,
        canvas_width: pcs.canvas_width,
        canvas_height: pcs.canvas_height,
        palette: out_palette,
        pixels,
    })
}
