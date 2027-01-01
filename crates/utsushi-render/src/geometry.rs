//! Géométrie de l'affichage : rapport d'aspect (C7) et conversion des pixels logiques de l'interface en
//! pixels physiques de la fenêtre fille (DPI). Calculs purs, sans fenêtre ni GPU.

/// Rectangle en pixels physiques.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Ratio d'affichage (largeur, hauteur) réduit : dimensions décodées corrigées du SAR (pixels non carrés).
/// Calculé une seule fois par l'application ; le rendu et le ratio de la fenêtre le partagent. `(0, 0)` si une
/// dimension est nulle.
pub fn display_aspect(width: u32, height: u32, sar: Option<(u32, u32)>) -> (u32, u32) {
    let (sar_num, sar_den) = sar.filter(|&(n, d)| n > 0 && d > 0).unwrap_or((1, 1));
    let (w, h) = (u64::from(width) * u64::from(sar_num), u64::from(height) * u64::from(sar_den));
    if w == 0 || h == 0 {
        return (0, 0);
    }
    let (mut a, mut b) = (w, h);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    // Entiers 32 bits bornés par les contrats (16 384 x 65 535) : la conversion ne déborde pas.
    (u32::try_from(w / a).unwrap_or(u32::MAX), u32::try_from(h / a).unwrap_or(u32::MAX))
}

/// Borne d'une dimension de capture (en pixels), avant toute allocation memoire (critere 8).
pub const MAX_CAPTURE_DIM: u32 = 16_384;
/// Borne de taille du tampon BGRA de capture (256 Mio = 64 millions de pixels, couvre la 8K).
pub const MAX_CAPTURE_BYTES: u64 = 256 * 1024 * 1024;

/// Dimensions cibles d'une capture d'image a la taille d'origine du film, corrigees du ratio d'affichage (SAR).
/// Bornees par `MAX_CAPTURE_DIM` et `MAX_CAPTURE_BYTES` avant toute allocation. `None` si une dimension est nulle
/// ou depasse les bornes.
pub fn capture_dimensions(width: u32, height: u32, display_aspect: Option<(u32, u32)>) -> Option<(u32, u32)> {
    if width == 0 || height == 0 {
        return None;
    }
    let (target_w, target_h) = match display_aspect.filter(|&(aw, ah)| aw > 0 && ah > 0) {
        Some((aw, ah)) => {
            let lhs = u128::from(width) * u128::from(ah);
            let rhs = u128::from(height) * u128::from(aw);
            if lhs == rhs {
                (u64::from(width), u64::from(height))
            } else if lhs < rhs {
                // Pixels plus larges que hauts : garder la hauteur d'origine et etendre la largeur.
                let num = u128::from(height) * u128::from(aw);
                let den = u128::from(ah);
                let scaled_w = ((num + den / 2) / den).max(1);
                (u64::try_from(scaled_w).ok()?, u64::from(height))
            } else {
                // Pixels plus hauts que larges : garder la largeur d'origine et etendre la hauteur.
                let num = u128::from(width) * u128::from(ah);
                let den = u128::from(aw);
                let scaled_h = ((num + den / 2) / den).max(1);
                (u64::from(width), u64::try_from(scaled_h).ok()?)
            }
        }
        None => (u64::from(width), u64::from(height)),
    };
    if target_w == 0 || target_h == 0 || target_w > u64::from(MAX_CAPTURE_DIM) || target_h > u64::from(MAX_CAPTURE_DIM)
    {
        return None;
    }
    let bytes = target_w.checked_mul(target_h)?.checked_mul(4)?;
    if bytes > MAX_CAPTURE_BYTES {
        return None;
    }
    Some((target_w as u32, target_h as u32))
}

/// Plus grand rectangle de rapport `video_width : video_height` contenu dans la surface, centré
/// (bandes noires de part et d'autre). `None` si l'une des dimensions est nulle : rien à dessiner.
pub fn fit_rect(video_width: u32, video_height: u32, surface_width: u32, surface_height: u32) -> Option<Rect> {
    if [video_width, video_height, surface_width, surface_height].contains(&0) {
        return None;
    }
    // Produits en u64 : 16 384 x 16 384 ne déborde pas, mais la surface vient d'une fenêtre.
    let (vw, vh, sw, sh) =
        (u64::from(video_width), u64::from(video_height), u64::from(surface_width), u64::from(surface_height));
    let (width, height) = if sw * vh <= sh * vw { (sw, (sw * vh / vw).max(1)) } else { ((sh * vw / vh).max(1), sh) };
    // Les deux valeurs sont bornées par la surface : la conversion ne peut pas échouer.
    let (width, height) = (width as u32, height as u32);
    Some(Rect { x: (surface_width - width) / 2, y: (surface_height - height) / 2, width, height })
}

/// Rectangle de l'interface, en pixels logiques (la zone vidéo que Slint réserve).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LogicalRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Position de la fenêtre fille dans sa fenêtre parente, en pixels physiques (peut être négative
/// si la zone déborde). La taille est d'au moins 1 x 1 : une fenêtre de taille nulle n'a pas de surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhysicalRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Convertit selon le facteur d'échelle de l'écran de la fenêtre (1.0, 1.25, 1.5, 2.0...).
/// Un facteur invalide (nul, négatif, non fini) est traité comme 1.0.
pub fn to_physical(rect: LogicalRect, scale_factor: f32) -> PhysicalRect {
    let scale = if scale_factor.is_finite() && scale_factor > 0.0 { scale_factor } else { 1.0 };
    // `as` sature : une valeur non finie ou démesurée ne provoque pas de dépassement.
    let px = |v: f32| (v * scale).round() as i32;
    PhysicalRect {
        x: px(rect.x),
        y: px(rect.y),
        width: px(rect.width).clamp(1, i32::MAX) as u32,
        height: px(rect.height).clamp(1, i32::MAX) as u32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_720_576_sar_64_45_s_affiche_en_16_9() {
        assert_eq!(display_aspect(720, 576, Some((64, 45))), (16, 9));
        assert_eq!(display_aspect(1920, 1080, None), (16, 9));
        assert_eq!(display_aspect(1440, 1080, Some((4, 3))), (16, 9));
        assert_eq!(display_aspect(0, 576, Some((64, 45))), (0, 0), "dimension inconnue : pas de ratio");
    }

    #[test]
    fn surface_plus_large_que_la_video_bandes_laterales() {
        // 16:9 dans 2000 x 900 : hauteur pleine, largeur 1600, bandes de 200.
        assert_eq!(fit_rect(1920, 1080, 2000, 900), Some(Rect { x: 200, y: 0, width: 1600, height: 900 }));
    }

    #[test]
    fn surface_plus_haute_que_la_video_bandes_haut_et_bas() {
        assert_eq!(fit_rect(1920, 1080, 1280, 1000), Some(Rect { x: 0, y: 140, width: 1280, height: 720 }));
    }

    #[test]
    fn meme_rapport_remplit_la_surface() {
        assert_eq!(fit_rect(1920, 1080, 960, 540), Some(Rect { x: 0, y: 0, width: 960, height: 540 }));
    }

    #[test]
    fn le_rapport_d_aspect_est_conserve_pour_toutes_les_tailles() {
        for (sw, sh) in [(1, 1), (7, 3), (333, 999), (1920, 1080), (3840, 2160), (100, 4000)] {
            let r = fit_rect(1920, 1080, sw, sh).expect("rectangle");
            assert!(r.x + r.width <= sw && r.y + r.height <= sh, "{sw}x{sh} : {r:?}");
            assert!(r.width == sw || r.height == sh, "{sw}x{sh} : {r:?}");
            // Rapport conservé à un pixel près (arrondi vers le bas de la dimension calculée).
            let expected_h = u64::from(r.width) * 1080 / 1920;
            assert!(u64::from(r.height).abs_diff(expected_h) <= 1, "{sw}x{sh} : {r:?}");
        }
    }

    #[test]
    fn dimensions_nulles_rien_a_dessiner() {
        assert_eq!(fit_rect(0, 1080, 100, 100), None);
        assert_eq!(fit_rect(1920, 0, 100, 100), None);
        assert_eq!(fit_rect(1920, 1080, 0, 100), None);
        assert_eq!(fit_rect(1920, 1080, 100, 0), None);
    }

    #[test]
    fn video_extreme_ne_donne_jamais_une_taille_nulle() {
        let r = fit_rect(16_384, 1, 100, 100).expect("rectangle");
        assert!(r.width >= 1 && r.height >= 1, "{r:?}");
    }

    #[test]
    fn dpi_pixels_logiques_vers_physiques() {
        let r = LogicalRect { x: 0.0, y: 40.0, width: 800.0, height: 450.0 };
        assert_eq!(to_physical(r, 1.0), PhysicalRect { x: 0, y: 40, width: 800, height: 450 });
        assert_eq!(to_physical(r, 1.25), PhysicalRect { x: 0, y: 50, width: 1000, height: 563 });
        assert_eq!(to_physical(r, 2.0), PhysicalRect { x: 0, y: 80, width: 1600, height: 900 });
    }

    #[test]
    fn dpi_facteurs_et_tailles_invalides() {
        let r = LogicalRect { x: 3.0, y: 4.0, width: 0.0, height: -5.0 };
        assert_eq!(to_physical(r, 1.0), PhysicalRect { x: 3, y: 4, width: 1, height: 1 });
        for bad in [0.0, -2.0, f32::NAN, f32::INFINITY] {
            assert_eq!(to_physical(LogicalRect { x: 1.0, y: 1.0, width: 10.0, height: 10.0 }, bad).width, 10);
        }
        let huge = LogicalRect { x: f32::MAX, y: 0.0, width: f32::MAX, height: f32::NAN };
        let p = to_physical(huge, 4.0);
        assert_eq!((p.x, p.height), (i32::MAX, 1));
    }

    #[test]
    fn capture_dimensions_applique_sar_et_borne_allocations() {
        // Pixels carres : dimensions d'origine conservees.
        assert_eq!(capture_dimensions(1920, 1080, Some((16, 9))), Some((1920, 1080)));
        assert_eq!(capture_dimensions(1920, 1080, None), Some((1920, 1080)));
        // 720x576 avec SAR 64:45 -> ratio 16:9 -> 1024x576 (aucune perte verticale, proportions vues a l'ecran).
        assert_eq!(capture_dimensions(720, 576, Some((16, 9))), Some((1024, 576)));
        // Video plus haute que large apres SAR (ex. 1920x1080 en 4:3 -> 1920x1440).
        assert_eq!(capture_dimensions(1920, 1080, Some((4, 3))), Some((1920, 1440)));
        // Dimensions nulles ou hors bornes refusees avant allocation.
        assert_eq!(capture_dimensions(0, 1080, None), None);
        assert_eq!(capture_dimensions(1920, 0, None), None);
        assert_eq!(capture_dimensions(MAX_CAPTURE_DIM + 1, 1080, None), None);
        // 16384 x 16384 x 4 = 1 Gio > MAX_CAPTURE_BYTES (256 Mio) -> refuse.
        assert_eq!(capture_dimensions(16_384, 16_384, None), None);
    }
}
