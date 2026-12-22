//! Types communs de sous-titres image a palette (PGS, VobSub et trames ASS rendues).

use std::fmt;

pub use super::cue::{MAX_CUE_DURATION_MS, MAX_TIME_MS};

/// Dimension maximale (largeur ou hauteur) d'une image ou d'un canevas (section 4.3).
pub const MAX_IMAGE_DIM: u32 = 4_096;
/// Aire maximale d'une image ou d'un canevas de sous-titre (4 megapixels, section 4.3).
pub const MAX_IMAGE_PIXELS: usize = 4_000_000;
/// Nombre maximal d'entrees RGBA dans une palette 8 bits indexee.
pub const MAX_PALETTE_ENTRIES: usize = 256;
/// Nombre maximal d'images simultanees par `ImageCue` (section 4.3).
pub const MAX_IMAGES_PER_CUE: usize = 16;

/// Couleur RGBA 8 bits par canal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

/// Rectangle positionne dans le canevas de sous-titres.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubtitleRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Erreur typee lors de la validation d'une image ou cue image de sous-titres.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageError {
    /// Largeur ou hauteur de canevas nulle.
    EmptyCanvas,
    /// Largeur ou hauteur du rectangle nulle.
    EmptyRect,
    /// Depassement arithmetique `u32` sur le produit `width * height` (image ou canevas).
    DimensionOverflow,
    /// Largeur ou hauteur du rectangle superieure a [`MAX_IMAGE_DIM`] (4 096 px).
    DimensionTooLarge,
    /// Aire du rectangle superieure a [`MAX_IMAGE_PIXELS`] (4 megapixels).
    AreaTooLarge,
    /// Canevas hors bornes (cote > 4 096 ou aire > 4 Mpx), rectangle hors du canevas ou debordement sur `x + width` / `y + height`.
    OutOfBounds,
    /// Palette vide.
    EmptyPalette,
    /// Palette depassant [`MAX_PALETTE_ENTRIES`].
    PaletteTooLarge,
    /// Nombre de pixels different de `width * height`.
    PixelCountMismatch,
    /// Index de pixel hors de la palette.
    InvalidPixelIndex,
    /// Nombre d'images dans une `ImageCue` superieur a [`MAX_IMAGES_PER_CUE`] (16).
    TooManyImages,
    /// Fin de cue egale ou anterieure au debut.
    InvalidTimingOrder,
    /// Horodatage de cue au-dela de [`MAX_TIME_MS`] (7 jours).
    TimestampOutOfRange,
    /// Duree de cue superieure a [`MAX_CUE_DURATION_MS`] (1 heure).
    CueTooLong,
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            ImageError::EmptyCanvas => "le canevas de sous-titres est vide",
            ImageError::EmptyRect => "le rectangle d'image de sous-titres est vide",
            ImageError::DimensionOverflow => "depassement arithmetique sur les dimensions de l'image",
            ImageError::DimensionTooLarge => "cote d'image de sous-titres superieur au plafond autorise",
            ImageError::AreaTooLarge => "aire d'image de sous-titres superieure au plafond autorise",
            ImageError::OutOfBounds => "l'image de sous-titres depasse le canevas ou le canevas est hors bornes",
            ImageError::EmptyPalette => "la palette de sous-titres est vide",
            ImageError::PaletteTooLarge => "la palette de sous-titres depasse 256 entrees",
            ImageError::PixelCountMismatch => "le nombre de pixels ne correspond pas aux dimensions",
            ImageError::InvalidPixelIndex => "un index de pixel depasse la palette",
            ImageError::TooManyImages => "la cue depasse le nombre maximal d'images simultanees",
            ImageError::InvalidTimingOrder => "la fin d'une cue image doit etre posterieure a son debut",
            ImageError::TimestampOutOfRange => "un horodatage de cue image depasse la plage autorisee",
            ImageError::CueTooLong => "la duree d'une cue image depasse le plafond autorise",
        };
        f.write_str(message)
    }
}

impl std::error::Error for ImageError {}

/// Image 8 bits indexee a palette RGBA positionnee sur un canevas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PalettedImage {
    pub canvas_width: u32,
    pub canvas_height: u32,
    pub rect: SubtitleRect,
    pub palette: Vec<Rgba>,
    pub pixels: Vec<u8>,
}

impl PalettedImage {
    /// Verifie les plafonds section 4.3, la coherence geometrique, la taille de la palette et les indices de pixels.
    pub fn validate(&self) -> Result<(), ImageError> {
        if self.canvas_width == 0 || self.canvas_height == 0 {
            return Err(ImageError::EmptyCanvas);
        }
        if self.rect.width == 0 || self.rect.height == 0 {
            return Err(ImageError::EmptyRect);
        }
        let expected_pixels = self
            .rect
            .width
            .checked_mul(self.rect.height)
            .and_then(|count| usize::try_from(count).ok())
            .ok_or(ImageError::DimensionOverflow)?;
        let canvas_area = self
            .canvas_width
            .checked_mul(self.canvas_height)
            .and_then(|count| usize::try_from(count).ok())
            .ok_or(ImageError::DimensionOverflow)?;
        if self.rect.width > MAX_IMAGE_DIM || self.rect.height > MAX_IMAGE_DIM {
            return Err(ImageError::DimensionTooLarge);
        }
        if expected_pixels > MAX_IMAGE_PIXELS {
            return Err(ImageError::AreaTooLarge);
        }
        if self.canvas_width > MAX_IMAGE_DIM || self.canvas_height > MAX_IMAGE_DIM || canvas_area > MAX_IMAGE_PIXELS {
            return Err(ImageError::OutOfBounds);
        }
        let right = self.rect.x.checked_add(self.rect.width).ok_or(ImageError::OutOfBounds)?;
        let bottom = self.rect.y.checked_add(self.rect.height).ok_or(ImageError::OutOfBounds)?;
        if right > self.canvas_width || bottom > self.canvas_height {
            return Err(ImageError::OutOfBounds);
        }
        if self.palette.is_empty() {
            return Err(ImageError::EmptyPalette);
        }
        if self.palette.len() > MAX_PALETTE_ENTRIES {
            return Err(ImageError::PaletteTooLarge);
        }
        if self.pixels.len() != expected_pixels {
            return Err(ImageError::PixelCountMismatch);
        }
        let palette_len = self.palette.len();
        if palette_len < MAX_PALETTE_ENTRIES && self.pixels.iter().any(|&idx| usize::from(idx) >= palette_len) {
            return Err(ImageError::InvalidPixelIndex);
        }
        Ok(())
    }
}

/// Cue composee d'images a palette minutables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageCue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub images: Vec<PalettedImage>,
}

impl ImageCue {
    /// Verifie le minutage, les bornes de duree/plage, le nombre d'images et chaque image de la cue.
    pub fn validate(&self) -> Result<(), ImageError> {
        if self.end_ms <= self.start_ms {
            return Err(ImageError::InvalidTimingOrder);
        }
        if self.start_ms > MAX_TIME_MS || self.end_ms > MAX_TIME_MS {
            return Err(ImageError::TimestampOutOfRange);
        }
        if self.end_ms - self.start_ms > MAX_CUE_DURATION_MS {
            return Err(ImageError::CueTooLong);
        }
        if self.images.len() > MAX_IMAGES_PER_CUE {
            return Err(ImageError::TooManyImages);
        }
        for image in &self.images {
            image.validate()?;
        }
        Ok(())
    }
}

/// Indique si une piste de sous-titres image n'a ete lue que partiellement
/// (ensembles/paquets ecartes pour depassement de budget memoire ou cues ignorees au-dela du plafond).
#[must_use]
pub fn is_track_partially_read(budget_discarded: u64, dropped_cues: u64) -> bool {
    budget_discarded > 0 || dropped_cues > 0
}
