//! Image de test synthétique (reprise de `spikes/s2-gpu/src/pattern.rs`). Haut : 8 barres de couleur ; milieu :
//! bande défilante ; bas : 16 cases noir ou blanc qui codent le numéro de l'image, relu après rendu.
#![allow(dead_code)]

use utsushi_render::matrix::{Matrix, rgb_to_ycbcr_limited};

pub const BARS: [[u8; 3]; 8] =
    [[255, 255, 255], [255, 255, 0], [0, 255, 255], [0, 255, 0], [255, 0, 255], [255, 0, 0], [0, 0, 255], [0, 0, 0]];
/// Couleurs saturées mais non écrêtées : seules à distinguer BT.601 de BT.709 (les primaires pures se confondent).
pub const MIDS: [[u8; 3]; 8] = [
    [200, 40, 40],
    [40, 200, 40],
    [40, 40, 200],
    [200, 120, 40],
    [40, 150, 130],
    [130, 60, 160],
    [180, 180, 60],
    [100, 100, 100],
];
pub const BITS: usize = 16;
/// Tolérance de couleur de C5 (niveaux sur 255).
pub const TOLERANCE: u8 = 14;

fn rows(h: usize) -> (usize, usize) {
    ((h * 70 / 100) & !1, (h * 75 / 100) & !1)
}

/// Centre (x, y) de la barre `i` (rangée du haut : primaires).
pub fn bar_center(w: usize, h: usize, i: usize) -> (usize, usize) {
    (w / 8 * i + w / 16, rows(h).0 / 4)
}

/// Centre (x, y) de la couleur intermédiaire `i` (rangée du dessous).
pub fn mid_center(w: usize, h: usize, i: usize) -> (usize, usize) {
    (w / 8 * i + w / 16, rows(h).0 * 3 / 4)
}

/// Centre (x, y) de la case du bit `b` (0 = poids fort).
pub fn bit_center(w: usize, h: usize, b: usize) -> (usize, usize) {
    let top = rows(h).1;
    (w / BITS * b + w / BITS / 2, top + (h - top) / 2)
}

/// Fond fixe NV12 (barres et cases noires). Largeur et hauteur paires.
pub fn background(w: usize, h: usize, matrix: Matrix) -> Vec<u8> {
    let mut f = vec![0u8; w * h * 3 / 2];
    let (bars_end, strip_end) = rows(h);
    for y in 0..h {
        for x in 0..w {
            let ycc = match y {
                _ if y < bars_end / 2 => rgb_to_ycbcr_limited(matrix, BARS[(x * 8 / w).min(7)]),
                _ if y < bars_end => rgb_to_ycbcr_limited(matrix, MIDS[(x * 8 / w).min(7)]),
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

/// Écrit le mouvement et le numéro `n` sur une copie du fond.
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

/// Numéro d'image lu dans un rendu RGB : `pixel(x, y)` rend les composantes du pixel.
pub fn read_number(w: usize, h: usize, pixel: impl Fn(usize, usize) -> [u8; 3]) -> u32 {
    (0..BITS).fold(0u32, |acc, b| {
        let (x, y) = bit_center(w, h, b);
        (acc << 1) | u32::from(pixel(x, y)[1] > 128)
    })
}

/// Vrai si les huit barres primaires sont à la couleur attendue, à la tolérance de C5.
pub fn bars_ok(w: usize, h: usize, pixel: impl Fn(usize, usize) -> [u8; 3]) -> bool {
    BARS.iter().enumerate().all(|(i, want)| {
        let (x, y) = bar_center(w, h, i);
        within(pixel(x, y), *want)
    })
}

fn within(got: [u8; 3], want: [u8; 3]) -> bool {
    got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= TOLERANCE)
}

/// Vrai si les couleurs intermédiaires sont toutes à la tolérance de C5.
pub fn mids_ok(w: usize, h: usize, pixel: impl Fn(usize, usize) -> [u8; 3]) -> bool {
    MIDS.iter().enumerate().all(|(i, want)| {
        let (x, y) = mid_center(w, h, i);
        within(pixel(x, y), *want)
    })
}
