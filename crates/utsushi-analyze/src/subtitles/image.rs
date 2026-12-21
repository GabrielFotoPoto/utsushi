//! Types communs de sous-titres image a palette (PGS, VobSub et trames ASS rendues).

use std::fmt;

/// Nombre maximal d'entrees RGBA dans une palette 8 bits indexee.
pub const MAX_PALETTE_ENTRIES: usize = 256;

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
    /// Rectangle hors des bornes du canevas ou debordement arithmetique.
    OutOfBounds,
    /// Palette depassant [`MAX_PALETTE_ENTRIES`].
    PaletteTooLarge,
    /// Nombre de pixels different de `width * height`.
    PixelCountMismatch,
    /// Index de pixel hors de la palette.
    InvalidPixelIndex,
    /// Fin de cue egale ou anterieure au debut.
    InvalidTimingOrder,
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            ImageError::EmptyCanvas => "le canevas de sous-titres est vide",
            ImageError::EmptyRect => "le rectangle d'image de sous-titres est vide",
            ImageError::OutOfBounds => "l'image de sous-titres depasse le canevas",
            ImageError::PaletteTooLarge => "la palette de sous-titres depasse 256 entrees",
            ImageError::PixelCountMismatch => "le nombre de pixels ne correspond pas aux dimensions",
            ImageError::InvalidPixelIndex => "un index de pixel depasse la palette",
            ImageError::InvalidTimingOrder => "la fin d'une cue image doit etre posterieure a son debut",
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
    /// Verifie la coherence geometrique, la taille de la palette et les indices de pixels.
    pub fn validate(&self) -> Result<(), ImageError> {
        if self.canvas_width == 0 || self.canvas_height == 0 {
            return Err(ImageError::EmptyCanvas);
        }
        if self.rect.width == 0 || self.rect.height == 0 {
            return Err(ImageError::EmptyRect);
        }
        let right = self.rect.x.checked_add(self.rect.width).ok_or(ImageError::OutOfBounds)?;
        let bottom = self.rect.y.checked_add(self.rect.height).ok_or(ImageError::OutOfBounds)?;
        if right > self.canvas_width || bottom > self.canvas_height {
            return Err(ImageError::OutOfBounds);
        }
        if self.palette.len() > MAX_PALETTE_ENTRIES {
            return Err(ImageError::PaletteTooLarge);
        }
        let expected_pixels = self
            .rect
            .width
            .checked_mul(self.rect.height)
            .and_then(|count| usize::try_from(count).ok())
            .ok_or(ImageError::PixelCountMismatch)?;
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
    /// Verifie le minutage et chaque image de la cue.
    pub fn validate(&self) -> Result<(), ImageError> {
        if self.end_ms <= self.start_ms {
            return Err(ImageError::InvalidTimingOrder);
        }
        for image in &self.images {
            image.validate()?;
        }
        Ok(())
    }
}
