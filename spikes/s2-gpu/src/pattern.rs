//! Image de test synthetique, partagee par le generateur et la verification.
//! Haut : 8 barres de couleur ; milieu : bande defilante (mouvement pour l'encodeur) ;
//! bas : 16 cases noir/blanc qui codent le numero de l'image (verifie apres rendu).

pub const BARS: [[u8; 3]; 8] =
    [[255, 255, 255], [255, 255, 0], [0, 255, 255], [0, 255, 0], [255, 0, 255], [255, 0, 0], [0, 0, 255], [0, 0, 0]];
pub const BITS: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Matrix {
    Bt601,
    Bt709,
}

impl Matrix {
    /// Coefficients (Kr, Kb) de la matrice.
    pub fn coeffs(self) -> (f32, f32) {
        match self {
            Matrix::Bt601 => (0.299, 0.114),
            Matrix::Bt709 => (0.2126, 0.0722),
        }
    }
}

/// RGB 8 bits pleine echelle vers YCbCr 8 bits plage limitee (16-235 / 16-240).
pub fn to_ycbcr_limited(m: Matrix, rgb: [u8; 3]) -> [u8; 3] {
    let (kr, kb) = m.coeffs();
    let [r, g, b] = rgb.map(|c| c as f32 / 255.0);
    let y = kr * r + (1.0 - kr - kb) * g + kb * b;
    let cb = (b - y) / (2.0 * (1.0 - kb));
    let cr = (r - y) / (2.0 * (1.0 - kr));
    [(16.0 + 219.0 * y).round() as u8, (128.0 + 224.0 * cb).round() as u8, (128.0 + 224.0 * cr).round() as u8]
}

fn rows(h: usize) -> (usize, usize) {
    ((h * 70 / 100) & !1, (h * 75 / 100) & !1)
}

/// Centre (x, y) de la barre `i`.
pub fn bar_center(w: usize, h: usize, i: usize) -> (usize, usize) {
    (w / 8 * i + w / 16, rows(h).0 / 2)
}

/// Centre (x, y) de la case du bit `b` (0 = poids fort).
pub fn bit_center(w: usize, h: usize, b: usize) -> (usize, usize) {
    let top = rows(h).1;
    (w / BITS * b + w / BITS / 2, top + (h - top) / 2)
}

/// Fond fixe NV12 (barres + cases noires). Largeur et hauteur paires.
pub fn background(w: usize, h: usize, m: Matrix) -> Vec<u8> {
    let mut f = vec![0u8; w * h * 3 / 2];
    let (bars_end, strip_end) = rows(h);
    for y in 0..h {
        for x in 0..w {
            let ycc = match y {
                _ if y < bars_end => to_ycbcr_limited(m, BARS[(x * 8 / w).min(7)]),
                _ if y < strip_end => [128, 128, 128],
                _ => [16, 128, 128],
            };
            f[y * w + x] = ycc[0];
            if y % 2 == 0 && x % 2 == 0 {
                let c = w * h + (y / 2) * w + x;
                f[c] = ycc[1];
                f[c + 1] = ycc[2];
            }
        }
    }
    f
}

/// Ecrit le mouvement et le numero `n` sur une copie du fond.
pub fn stamp(f: &mut [u8], w: usize, h: usize, n: u32) {
    let (bars_end, strip_end) = rows(h);
    for y in bars_end..strip_end {
        for x in 0..w {
            f[y * w + x] = 32 + ((x + 4 * n as usize) % 192) as u8;
        }
    }
    let cell = w / BITS;
    for b in 0..BITS {
        if (n >> (BITS - 1 - b)) & 1 == 1 {
            for y in strip_end..h {
                f[y * w + cell * b..y * w + cell * (b + 1)].fill(235);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blanc_et_noir_en_plage_limitee() {
        assert_eq!(to_ycbcr_limited(Matrix::Bt709, [255, 255, 255]), [235, 128, 128]);
        assert_eq!(to_ycbcr_limited(Matrix::Bt601, [0, 0, 0]), [16, 128, 128]);
    }

    #[test]
    fn le_numero_d_image_se_relit() {
        let (w, h) = (320, 240);
        let mut f = background(w, h, Matrix::Bt709);
        stamp(&mut f, w, h, 0xA5C3);
        let n = (0..BITS).fold(0u32, |a, b| {
            let (x, y) = bit_center(w, h, b);
            (a << 1) | u32::from(f[y * w + x] > 128)
        });
        assert_eq!(n, 0xA5C3);
    }

    #[test]
    fn les_matrices_donnent_des_jaunes_differents() {
        assert_ne!(to_ycbcr_limited(Matrix::Bt601, BARS[1]), to_ycbcr_limited(Matrix::Bt709, BARS[1]));
    }
}
