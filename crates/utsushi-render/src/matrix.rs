//! Matrice de couleur NV12 vers RGB : choix (flux, heuristique ou préférence, C5 et C31) et coefficients
//! du shader. Aucune dépendance GPU : tout se teste sans carte graphique.

use utsushi_ipc::ColorMatrix;

/// Matrice YCbCr de la vidéo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Matrix {
    Bt601,
    Bt709,
}

impl Matrix {
    /// Coefficients (Kr, Kb).
    pub fn coefficients(self) -> (f32, f32) {
        match self {
            Matrix::Bt601 => (0.299, 0.114),
            Matrix::Bt709 => (0.2126, 0.0722),
        }
    }
}

/// Réglage des préférences (C31) : « automatique » par défaut.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColorSetting {
    #[default]
    Auto,
    Bt601,
    Bt709,
}

/// D'où vient la matrice appliquée.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatrixSource {
    /// Annoncée par le décodeur (conteneur ou flux).
    Stream,
    /// Absente du flux : devinée d'après la taille (le cas général du H.264, `spikes/s2-gpu/RAPPORT.md`).
    Heuristic,
    /// Imposée par l'utilisateur dans les préférences.
    Preference,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedMatrix {
    pub matrix: Matrix,
    pub source: MatrixSource,
}

impl ResolvedMatrix {
    /// L'heuristique est une supposition : l'interface la signale à l'utilisateur (C5).
    pub fn must_be_reported(&self) -> bool {
        self.source == MatrixSource::Heuristic
    }
}

/// Convention des lecteurs : la haute définition est en BT.709, la définition standard en BT.601.
pub fn heuristic(width: u32, height: u32) -> Matrix {
    if height >= 720 || width >= 1280 { Matrix::Bt709 } else { Matrix::Bt601 }
}

/// Choisit la matrice : la préférence prime, puis le flux, puis l'heuristique.
pub fn resolve(announced: ColorMatrix, setting: ColorSetting, width: u32, height: u32) -> ResolvedMatrix {
    let (matrix, source) = match (setting, announced) {
        (ColorSetting::Bt601, _) => (Matrix::Bt601, MatrixSource::Preference),
        (ColorSetting::Bt709, _) => (Matrix::Bt709, MatrixSource::Preference),
        (ColorSetting::Auto, ColorMatrix::Bt601) => (Matrix::Bt601, MatrixSource::Stream),
        (ColorSetting::Auto, ColorMatrix::Bt709) => (Matrix::Bt709, MatrixSource::Stream),
        (ColorSetting::Auto, ColorMatrix::Unknown) => (heuristic(width, height), MatrixSource::Heuristic),
    };
    ResolvedMatrix { matrix, source }
}

/// Contenu du tampon uniforme du shader : `kr`, `kb`, plage complète (1.0) ou limitée (0.0), format P010 (1.0) ou NV12 (0.0).
pub fn shader_params(matrix: Matrix, full_range: bool) -> [u8; 16] {
    shader_params_for_format(matrix, full_range, false)
}

/// Variante de [`shader_params`] indiquant si la texture source est en P010 (10 bits, facteur 65535/65472).
pub fn shader_params_for_format(matrix: Matrix, full_range: bool, is_p010: bool) -> [u8; 16] {
    let (kr, kb) = matrix.coefficients();
    let mut out = [0u8; 16];
    for (i, v) in [kr, kb, if full_range { 1.0 } else { 0.0 }, if is_p010 { 1.0 } else { 0.0 }].into_iter().enumerate()
    {
        out[i * 4..i * 4 + 4].copy_from_slice(&f32::to_le_bytes(v));
    }
    out
}

/// Même calcul que `shader.wgsl`, sur le CPU : référence des tests (le test GPU compare les deux).
pub fn yuv_to_rgb(matrix: Matrix, full_range: bool, ycbcr: [u8; 3]) -> [u8; 3] {
    let (kr, kb) = matrix.coefficients();
    let [y, cb, cr] = ycbcr.map(f32::from);
    let (y, cb, cr) = if full_range {
        (y / 255.0, (cb - 128.0) / 255.0, (cr - 128.0) / 255.0)
    } else {
        ((y - 16.0) / 219.0, (cb - 128.0) / 224.0, (cr - 128.0) / 224.0)
    };
    let r = y + 2.0 * (1.0 - kr) * cr;
    let b = y + 2.0 * (1.0 - kb) * cb;
    let g = (y - kr * r - kb * b) / (1.0 - kr - kb);
    [r, g, b].map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8)
}

/// RGB 8 bits vers YCbCr 8 bits en plage limitée (génération des images de synthèse).
pub fn rgb_to_ycbcr_limited(matrix: Matrix, rgb: [u8; 3]) -> [u8; 3] {
    let (kr, kb) = matrix.coefficients();
    let [r, g, b] = rgb.map(|c| f32::from(c) / 255.0);
    let y = kr * r + (1.0 - kr - kb) * g + kb * b;
    let cb = (b - y) / (2.0 * (1.0 - kb));
    let cr = (r - y) / (2.0 * (1.0 - kr));
    [(16.0 + 219.0 * y).round() as u8, (128.0 + 224.0 * cb).round() as u8, (128.0 + 224.0 * cr).round() as u8]
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRIMARIES: [[u8; 3]; 8] = [
        [255, 255, 255],
        [255, 255, 0],
        [0, 255, 255],
        [0, 255, 0],
        [255, 0, 255],
        [255, 0, 0],
        [0, 0, 255],
        [0, 0, 0],
    ];

    fn close(a: [u8; 3], b: [u8; 3], tolerance: u8) -> bool {
        a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= tolerance)
    }

    #[test]
    fn heuristique_par_taille() {
        assert_eq!(heuristic(640, 480), Matrix::Bt601);
        assert_eq!(heuristic(720, 576), Matrix::Bt601);
        assert_eq!(heuristic(1280, 720), Matrix::Bt709);
        assert_eq!(heuristic(1920, 1080), Matrix::Bt709);
        // Un film large mais bas (bandes noires rognées) reste en haute définition.
        assert_eq!(heuristic(1920, 800), Matrix::Bt709);
    }

    #[test]
    fn le_flux_prime_sur_l_heuristique_et_la_preference_sur_le_flux() {
        let r = resolve(ColorMatrix::Bt601, ColorSetting::Auto, 1920, 1080);
        assert_eq!(r, ResolvedMatrix { matrix: Matrix::Bt601, source: MatrixSource::Stream });
        assert!(!r.must_be_reported());
        let r = resolve(ColorMatrix::Bt601, ColorSetting::Bt709, 640, 480);
        assert_eq!(r, ResolvedMatrix { matrix: Matrix::Bt709, source: MatrixSource::Preference });
        assert!(!r.must_be_reported());
        let r = resolve(ColorMatrix::Unknown, ColorSetting::Bt601, 1920, 1080);
        assert_eq!(r, ResolvedMatrix { matrix: Matrix::Bt601, source: MatrixSource::Preference });
    }

    #[test]
    fn sans_matrice_dans_le_flux_l_heuristique_est_signalee() {
        let r = resolve(ColorMatrix::Unknown, ColorSetting::Auto, 1920, 1080);
        assert_eq!(r, ResolvedMatrix { matrix: Matrix::Bt709, source: MatrixSource::Heuristic });
        assert!(r.must_be_reported());
        let r = resolve(ColorMatrix::Unknown, ColorSetting::Auto, 640, 360);
        assert_eq!(r.matrix, Matrix::Bt601);
        assert!(r.must_be_reported());
    }

    #[test]
    fn le_reglage_par_defaut_est_automatique() {
        assert_eq!(ColorSetting::default(), ColorSetting::Auto);
    }

    #[test]
    fn les_deux_matrices_reproduisent_les_couleurs_de_reference() {
        for m in [Matrix::Bt601, Matrix::Bt709] {
            for rgb in PRIMARIES {
                let back = yuv_to_rgb(m, false, rgb_to_ycbcr_limited(m, rgb));
                assert!(close(back, rgb, 2), "{m:?} {rgb:?} -> {back:?}");
            }
        }
    }

    #[test]
    fn la_mauvaise_matrice_se_voit() {
        // Couleurs saturées mais non écrêtées (les primaires pures écrêtent et se confondent) : codées en BT.709,
        // lues en BT.601, elles dévient au-delà de la tolérance de 14 niveaux de C5.
        for color in [[200, 40, 40], [40, 200, 40]] {
            let coded = rgb_to_ycbcr_limited(Matrix::Bt709, color);
            assert!(close(yuv_to_rgb(Matrix::Bt709, false, coded), color, 2));
            let wrong = yuv_to_rgb(Matrix::Bt601, false, coded);
            assert!(!close(wrong, color, 14), "{color:?} lu en BT.601 : {wrong:?}");
        }
    }

    #[test]
    fn plage_complete_et_limitee() {
        assert_eq!(yuv_to_rgb(Matrix::Bt709, false, [16, 128, 128]), [0, 0, 0]);
        assert_eq!(yuv_to_rgb(Matrix::Bt709, false, [235, 128, 128]), [255, 255, 255]);
        assert_eq!(yuv_to_rgb(Matrix::Bt709, true, [0, 128, 128]), [0, 0, 0]);
        assert_eq!(yuv_to_rgb(Matrix::Bt709, true, [255, 128, 128]), [255, 255, 255]);
        // Une valeur de plage limitée lue en plage complète est trop sombre : l'erreur se voit.
        assert_ne!(yuv_to_rgb(Matrix::Bt709, true, [16, 128, 128]), [0, 0, 0]);
    }

    #[test]
    fn le_tampon_du_shader_porte_les_coefficients_et_la_plage() {
        let read = |b: &[u8; 16], i: usize| f32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
        let b = shader_params(Matrix::Bt709, true);
        assert_eq!([read(&b, 0), read(&b, 1), read(&b, 2), read(&b, 3)], [0.2126, 0.0722, 1.0, 0.0]);
        let b = shader_params(Matrix::Bt601, false);
        assert_eq!([read(&b, 0), read(&b, 1), read(&b, 2)], [0.299, 0.114, 0.0]);
    }
}
