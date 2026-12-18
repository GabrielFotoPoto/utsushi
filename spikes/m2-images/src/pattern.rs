//! Motif synthetique NV12 (BT.601, plage video) : 8 barres verticales de couleur et, en bas, le numero de l'image
//! code en 16 blocs (blanc = 1, noir = 0). Il survit a la compression H.264 et se verifie sur les plans NV12 comme
//! sur une relecture RGBA. Le motif temoin (uniforme, absent des barres) sert aux tests de reecriture (CM14).

/// (Y, Cb, Cr) des 8 barres, de gauche a droite.
pub const BARS: [(u8, u8, u8); 8] = [
    (235, 128, 128), // blanc
    (210, 16, 146),  // jaune
    (170, 166, 16),  // cyan
    (145, 54, 34),   // vert
    (106, 202, 222), // magenta
    (81, 90, 240),   // rouge
    (41, 240, 110),  // bleu
    (16, 128, 128),  // noir
];

/// Couleur du motif temoin (CM14) : aucune barre ne s'en approche.
pub const WITNESS: (u8, u8, u8) = (180, 200, 60);

pub const NUMBER_BITS: usize = 16;
const TOLERANCE_YUV: i32 = 14;
const TOLERANCE_RGB: i32 = 24;

/// Hauteur de la bande du numero : le huitieme bas de l'image.
fn band_top(height: usize) -> usize {
    height - height / 8
}

fn number_bit(number: u32, block: usize) -> bool {
    (number >> (NUMBER_BITS - 1 - block)) & 1 == 1
}

/// (Y, Cb, Cr) attendu au pixel (x, y) de l'image `number`.
pub fn yuv_at(width: usize, height: usize, number: u32, x: usize, y: usize) -> (u8, u8, u8) {
    if y >= band_top(height) {
        let block = x * NUMBER_BITS / width;
        if number_bit(number, block) {
            (235, 128, 128)
        } else {
            (16, 128, 128)
        }
    } else {
        BARS[x * BARS.len() / width]
    }
}

/// Remplit des plans NV12 (luma puis chroma entrelacee Cb, Cr), avec leurs pas de ligne.
pub fn fill_nv12(
    width: usize,
    height: usize,
    number: u32,
    luma: &mut [u8],
    luma_stride: usize,
    chroma: &mut [u8],
    chroma_stride: usize,
) {
    for y in 0..height {
        for x in 0..width {
            luma[y * luma_stride + x] = yuv_at(width, height, number, x, y).0;
        }
    }
    for cy in 0..height / 2 {
        for cx in 0..width / 2 {
            let (_, cb, cr) = yuv_at(width, height, number, cx * 2, cy * 2);
            chroma[cy * chroma_stride + cx * 2] = cb;
            chroma[cy * chroma_stride + cx * 2 + 1] = cr;
        }
    }
}

/// Remplit des plans NV12 avec le motif temoin uniforme (`height` lignes de luminance, la moitie de chrominance).
pub fn fill_witness(height: usize, luma: &mut [u8], luma_stride: usize, chroma: &mut [u8], chroma_stride: usize) {
    for row in luma.chunks_mut(luma_stride).take(height) {
        row.fill(WITNESS.0);
    }
    for row in chroma.chunks_mut(chroma_stride).take(height / 2) {
        for pair in row.chunks_mut(2) {
            pair[0] = WITNESS.1;
            if pair.len() > 1 {
                pair[1] = WITNESS.2;
            }
        }
    }
}

/// Points de controle : centre de chaque barre (a mi-hauteur de la zone des barres) et centre de chaque bloc du numero.
fn bar_points(width: usize, height: usize) -> impl Iterator<Item = (usize, usize, usize)> {
    let y = band_top(height) / 2;
    (0..BARS.len()).map(move |i| (i, (2 * i + 1) * width / (2 * BARS.len()), y))
}

fn number_points(width: usize, height: usize) -> impl Iterator<Item = (usize, usize, usize)> {
    let y = band_top(height) + height / 16;
    (0..NUMBER_BITS).map(move |b| (b, (2 * b + 1) * width / (2 * NUMBER_BITS), y))
}

fn close(a: (i32, i32, i32), b: (i32, i32, i32), tolerance: i32) -> bool {
    (a.0 - b.0).abs() <= tolerance && (a.1 - b.1).abs() <= tolerance && (a.2 - b.2).abs() <= tolerance
}

/// Image RGBA8 relue a la sortie de la commande d'affichage (4 octets par pixel, lignes jointives).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

impl Image {
    pub fn pixel(&self, x: usize, y: usize) -> (i32, i32, i32) {
        let i = (y * self.width + x) * 4;
        (self.rgba[i] as i32, self.rgba[i + 1] as i32, self.rgba[i + 2] as i32)
    }

    /// Conversion CPU de plans NV12 (affichage de controle sans GPU), meme formule que le shader.
    pub fn from_nv12(width: usize, height: usize, luma: &[u8], ls: usize, chroma: &[u8], cs: usize) -> Image {
        let mut rgba = Vec::with_capacity(width * height * 4);
        for y in 0..height {
            for x in 0..width {
                let c = (y / 2) * cs + (x / 2) * 2;
                let (r, g, b) = to_rgb((luma[y * ls + x], chroma[c], chroma[c + 1]));
                rgba.extend_from_slice(&[r as u8, g as u8, b as u8, 255]);
            }
        }
        Image { width, height, rgba }
    }

    pub fn classify(&self) -> Seen {
        classify(self.width, self.height, true, |x, y| self.pixel(x, y))
    }

    /// Nombre de pixels qui s'ecartent de `expected(x, y)` de plus que la tolerance RGB.
    pub fn mismatches(&self, expected: impl Fn(usize, usize) -> (i32, i32, i32)) -> usize {
        (0..self.height)
            .flat_map(|y| (0..self.width).map(move |x| (x, y)))
            .filter(|&(x, y)| !close(self.pixel(x, y), expected(x, y), TOLERANCE_RGB))
            .count()
    }
}

/// Couleur RGB du motif temoin, telle que le shader la produit.
pub fn witness_rgb() -> (i32, i32, i32) {
    to_rgb(WITNESS)
}

/// Ce que montre une image relue.
#[derive(Debug, PartialEq, Eq)]
pub enum Seen {
    /// Le motif, avec le numero lu.
    Frame(u32),
    /// Le motif temoin partout (reecriture complete).
    Witness,
    /// Ni l'un ni l'autre : image melangee ou fausse (nombre de points en defaut).
    Mixed(usize),
}

/// Analyse une image a partir d'un lecteur de pixel (Y, Cb, Cr ou R, G, B selon `rgb`).
fn classify(width: usize, height: usize, rgb: bool, pixel: impl Fn(usize, usize) -> (i32, i32, i32)) -> Seen {
    let tolerance = if rgb { TOLERANCE_RGB } else { TOLERANCE_YUV };
    let expect = |c: (u8, u8, u8)| {
        if rgb {
            to_rgb(c)
        } else {
            (c.0 as i32, c.1 as i32, c.2 as i32)
        }
    };
    let witness = expect(WITNESS);
    let points: Vec<(usize, usize)> = bar_points(width, height)
        .map(|(_, x, y)| (x, y))
        .chain(number_points(width, height).map(|(_, x, y)| (x, y)))
        .collect();
    if points.iter().all(|&(x, y)| close(pixel(x, y), witness, tolerance)) {
        // Temoin seulement si chaque pixel l'est.
        let off = (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .filter(|&(x, y)| !close(pixel(x, y), witness, tolerance))
            .count();
        return if off == 0 { Seen::Witness } else { Seen::Mixed(off) };
    }
    let mut bad = 0;
    for (i, x, y) in bar_points(width, height) {
        if !close(pixel(x, y), expect(BARS[i]), tolerance) {
            bad += 1;
        }
    }
    let mut number = 0u32;
    for (b, x, y) in number_points(width, height) {
        let p = pixel(x, y);
        if close(p, expect((235, 128, 128)), tolerance) {
            number |= 1 << (NUMBER_BITS - 1 - b);
        } else if !close(p, expect((16, 128, 128)), tolerance) {
            bad += 1;
        }
    }
    if bad == 0 {
        Seen::Frame(number)
    } else {
        Seen::Mixed(bad)
    }
}

/// Analyse des plans NV12.
pub fn classify_nv12(
    width: usize,
    height: usize,
    luma: &[u8],
    luma_stride: usize,
    chroma: &[u8],
    chroma_stride: usize,
) -> Seen {
    classify(width, height, false, |x, y| {
        let c = (y / 2) * chroma_stride + (x / 2) * 2;
        (luma[y * luma_stride + x] as i32, chroma[c] as i32, chroma[c + 1] as i32)
    })
}

/// Conversion BT.601 plage video vers RGB plein, comme le shader.
pub fn to_rgb((y, cb, cr): (u8, u8, u8)) -> (i32, i32, i32) {
    let y = (y as f32 - 16.0) * 255.0 / 219.0;
    let cb = (cb as f32 - 128.0) * 255.0 / 224.0;
    let cr = (cr as f32 - 128.0) * 255.0 / 224.0;
    let r = y + 1.402 * cr;
    let g = y - 0.344_136 * cb - 0.714_136 * cr;
    let b = y + 1.772 * cb;
    let c = |v: f32| v.round().clamp(0.0, 255.0) as i32;
    (c(r), c(g), c(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(width: usize, height: usize, number: u32) -> (Vec<u8>, Vec<u8>) {
        let mut luma = vec![0; width * height];
        let mut chroma = vec![0; width * height / 2];
        fill_nv12(width, height, number, &mut luma, width, &mut chroma, width);
        (luma, chroma)
    }

    #[test]
    fn given_a_generated_frame_when_classified_then_its_number_is_read_back() {
        for number in [0, 1, 299, 0xBEEF] {
            let (luma, chroma) = frame(320, 240, number);
            assert_eq!(classify_nv12(320, 240, &luma, 320, &chroma, 320), Seen::Frame(number));
        }
    }

    #[test]
    fn given_a_witness_frame_when_classified_then_it_is_recognised() {
        let (mut luma, mut chroma) = frame(320, 240, 7);
        fill_witness(240, &mut luma, 320, &mut chroma, 320);
        assert_eq!(classify_nv12(320, 240, &luma, 320, &chroma, 320), Seen::Witness);
    }

    #[test]
    fn given_a_half_rewritten_frame_when_classified_then_it_is_mixed() {
        let (mut luma, mut chroma) = frame(320, 240, 7);
        let (top_luma, _) = luma.split_at_mut(320 * 120);
        let (top_chroma, _) = chroma.split_at_mut(320 * 60);
        fill_witness(120, top_luma, 320, top_chroma, 320);
        assert!(matches!(classify_nv12(320, 240, &luma, 320, &chroma, 320), Seen::Mixed(_)));
    }

    #[test]
    fn given_an_almost_complete_witness_when_classified_then_it_is_not_a_witness() {
        let (mut luma, mut chroma) = frame(320, 240, 7);
        let (top_luma, _) = luma.split_at_mut(320 * 238);
        let (top_chroma, _) = chroma.split_at_mut(320 * 119);
        fill_witness(238, top_luma, 320, top_chroma, 320);
        assert_eq!(Image::from_nv12(320, 240, &luma, 320, &chroma, 320).classify(), Seen::Mixed(640));
    }

    #[test]
    fn given_an_rgba_image_when_compared_then_only_differing_pixels_count() {
        let (luma, chroma) = frame(64, 32, 3);
        let image = Image::from_nv12(64, 32, &luma, 64, &chroma, 64);
        assert_eq!(image.classify(), Seen::Frame(3));
        assert_eq!(image.mismatches(|x, y| image.pixel(x, y)), 0);
        assert_eq!(image.mismatches(|x, y| if y == 0 && x < 5 { (-100, -100, -100) } else { image.pixel(x, y) }), 5);
    }

    #[test]
    fn given_the_witness_colour_then_no_bar_is_close_to_it() {
        for bar in BARS {
            assert!(!close(to_rgb(bar), to_rgb(WITNESS), TOLERANCE_RGB), "{bar:?}");
        }
    }
}
