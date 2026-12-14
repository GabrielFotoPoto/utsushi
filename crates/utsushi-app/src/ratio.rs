//! Ratio de la vidéo pendant le redimensionnement à la souris (issue #128) : calcul pur du rectangle de la fenêtre,
//! sans écran ni appel système, donc testable. `sizing` le branche sur `WM_SIZING`.
//!
//! Tout est en pixels physiques, en rectangle de bords (gauche, haut, droite, bas) comme `WM_SIZING`. Le ratio
//! porte sur la **zone vidéo** : la fenêtre moins `chrome` (cadre, barre de commandes, ligne d'état).

/// Bords du rectangle : gauche, haut, droite, bas.
pub type Edges = (i32, i32, i32, i32);

/// Le bord ou le coin tiré (valeurs `WMSZ_*` de Windows).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Edge {
    /// Convertit le paramètre `WPARAM` de `WM_SIZING` ; `None` pour une valeur inconnue (le rectangle reste intact).
    pub fn from_wmsz(value: usize) -> Option<Self> {
        Some(match value {
            1 => Self::Left,
            2 => Self::Right,
            3 => Self::Top,
            4 => Self::TopLeft,
            5 => Self::TopRight,
            6 => Self::Bottom,
            7 => Self::BottomLeft,
            8 => Self::BottomRight,
            _ => return None,
        })
    }

    const fn moves_left(self) -> bool {
        matches!(self, Self::Left | Self::TopLeft | Self::BottomLeft)
    }

    const fn moves_top(self) -> bool {
        matches!(self, Self::Top | Self::TopLeft | Self::TopRight)
    }

    const fn is_corner(self) -> bool {
        matches!(self, Self::TopLeft | Self::TopRight | Self::BottomLeft | Self::BottomRight)
    }

    /// Gauche et droite font varier la largeur ; haut et bas, la hauteur.
    const fn drives_width(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }
}

/// Ce qu'il faut savoir pour tenir le ratio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Constraint {
    /// Ratio d'affichage de la vidéo : largeur, hauteur.
    pub aspect: (u32, u32),
    /// Ce que la fenêtre ajoute à la zone vidéo : largeur et hauteur (cadre, barres).
    pub chrome: (u32, u32),
    /// Taille minimale de la fenêtre entière.
    pub min: (u32, u32),
    /// Zone de travail de l'écran (gauche, haut, droite, bas) : la fenêtre n'en dépasse pas la taille.
    pub work: Edges,
}

/// Le rectangle à imposer pour `proposed` quand on tire `edge`, en gardant le ratio de la zone vidéo.
/// Le bord opposé (ou le coin opposé) ne bouge pas. Priorités : 1) la zone de travail, 2) le ratio, 3) la taille minimale :
/// si le minimum au ratio ne tient pas depuis ce bord ou ce coin, on prend le plus grand rectangle au ratio qui tient,
/// même sous le minimum. Un ratio nul laisse `proposed` tel quel.
pub fn constrain(proposed: Edges, edge: Edge, c: Constraint) -> Edges {
    let (aw, ah) = (i64::from(c.aspect.0), i64::from(c.aspect.1));
    if aw == 0 || ah == 0 {
        return proposed;
    }
    let (cw, ch) = (i64::from(c.chrome.0), i64::from(c.chrome.1));
    let width = i64::from(proposed.2) - i64::from(proposed.0);
    let height = i64::from(proposed.3) - i64::from(proposed.1);

    // Largeur de la zone vidéo visée : un bord de côté suit la largeur, haut et bas la hauteur, un coin la plus grande.
    let from_width = width - cw;
    let from_height = ceil_div((height - ch) * aw, ah);
    let wanted = if edge.drives_width() {
        from_width
    } else if edge.is_corner() {
        from_width.max(from_height)
    } else {
        from_height
    };

    // Bornes de la largeur vidéo : le minimum de la fenêtre dans les deux sens, et la place restante dans la zone de
    // travail depuis le bord qui ne bouge pas (le coin fixe peut être loin de l'origine).
    let min_video = (i64::from(c.min.0) - cw).max(ceil_div((i64::from(c.min.1) - ch) * aw, ah)).max(1);
    let room_width = if edge.moves_left() {
        i64::from(proposed.2) - i64::from(c.work.0)
    } else {
        i64::from(c.work.2) - i64::from(proposed.0)
    };
    let room_height = if edge.moves_top() {
        i64::from(proposed.3) - i64::from(c.work.1)
    } else {
        i64::from(c.work.3) - i64::from(proposed.1)
    };
    let max_video = (room_width - cw).min((room_height - ch) * aw / ah);
    // La zone de travail prime sur le minimum : s'il n'y tient pas depuis le bord fixe, on prend la plus grande largeur
    // qui tient. Si aucune zone vidéo d'au moins 1 ne tient (cadre et barres déjà trop grands), le ratio ne peut pas
    // être tenu : la zone de travail prime encore, on renvoie le rectangle proposé ramené dedans.
    if max_video < 1 {
        return into_work(proposed, c.work);
    }
    let video_width = wanted.clamp(min_video.min(max_video), max_video);
    let video_height = ceil_div(video_width * ah, aw);

    let (new_width, new_height) = (video_width + cw, video_height + ch);
    let left = if edge.moves_left() { i64::from(proposed.2) - new_width } else { i64::from(proposed.0) };
    let top = if edge.moves_top() { i64::from(proposed.3) - new_height } else { i64::from(proposed.1) };
    (clamp_i32(left), clamp_i32(top), clamp_i32(left + new_width), clamp_i32(top + new_height))
}

/// Ramène chaque bord dans la zone de travail (cas dégénéré : le ratio est abandonné, la zone de travail prime).
fn into_work(rect: Edges, work: Edges) -> Edges {
    let clamp = |value: i32, low: i32, high: i32| value.max(low).min(high);
    (
        clamp(rect.0, work.0, work.2),
        clamp(rect.1, work.1, work.3),
        clamp(rect.2, work.0, work.2),
        clamp(rect.3, work.1, work.3),
    )
}

/// Taille minimale de la fenêtre entière en pixels physiques : le minimum, exprimé en pixels logiques, est converti
/// avec le DPI de la fenêtre (96 = 100 %), puis on y ajoute le cadre (déjà physique).
pub fn physical_min(logical: (u32, u32), dpi: u32, frame: (u32, u32)) -> (u32, u32) {
    let scale = |value: u32| {
        u32::try_from((u64::from(value) * u64::from(if dpi == 0 { 96 } else { dpi })).div_ceil(96)).unwrap_or(u32::MAX)
    };
    (scale(logical.0).saturating_add(frame.0), scale(logical.1).saturating_add(frame.1))
}

/// Division entière arrondie vers le haut : la hauteur ne rogne jamais l'image.
fn ceil_div(numerator: i64, denominator: i64) -> i64 {
    numerator.div_euclid(denominator) + i64::from(numerator.rem_euclid(denominator) != 0)
}

fn clamp_i32(value: i64) -> i32 {
    i32::try_from(value).unwrap_or(if value < 0 { i32::MIN } else { i32::MAX })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Zone vidéo 16:9, cadre et barres : 16 pixels de large, 100 de haut ; minimum 656 x 420 ; écran 1920 x 1040.
    fn sixteen_nine() -> Constraint {
        Constraint { aspect: (16, 9), chrome: (16, 100), min: (656, 420), work: (0, 0, 1920, 1040) }
    }

    fn video_of(rect: Edges, c: Constraint) -> (i64, i64) {
        (i64::from(rect.2 - rect.0) - i64::from(c.chrome.0), i64::from(rect.3 - rect.1) - i64::from(c.chrome.1))
    }

    fn inside(rect: Edges, c: Constraint) -> bool {
        rect.0 >= c.work.0 && rect.1 >= c.work.1 && rect.2 <= c.work.2 && rect.3 <= c.work.3
    }

    fn keeps_ratio(rect: Edges, c: Constraint) -> bool {
        let (vw, vh) = video_of(rect, c);
        (vw * 9 - vh * 16).abs() < 16
    }

    #[test]
    fn given_a_16_9_video_when_the_right_edge_is_dragged_then_the_height_follows_to_keep_16_9() {
        let c = sixteen_nine();
        let result = constrain((100, 20, 100 + 1616, 20 + 676), Edge::Right, c);
        assert_eq!(video_of(result, c), (1600, 900));
        assert_eq!((result.0, result.1), (100, 20), "le coin haut gauche ne bouge pas");
    }

    #[test]
    fn given_a_16_9_video_when_the_bottom_edge_is_dragged_then_the_width_follows() {
        let c = sixteen_nine();
        let result = constrain((0, 0, 800, 100 + 450), Edge::Bottom, c);
        assert_eq!(video_of(result, c), (800, 450));
    }

    #[test]
    fn given_the_left_edge_when_dragged_then_the_right_and_top_edges_stay() {
        let c = sixteen_nine();
        let result = constrain((300, 50, 1316, 50 + 100 + 450), Edge::Left, c);
        assert_eq!((result.1, result.2), (50, 1316));
        assert_eq!(video_of(result, c), (1000, 563)); // 1000 x 9 / 16 = 562,5 : arrondi vers le haut
    }

    #[test]
    fn given_a_corner_when_dragged_then_the_size_follows_the_ratio_and_the_opposite_corner_stays() {
        let c = sixteen_nine();
        let result = constrain((200, 100, 1000, 600), Edge::TopLeft, c);
        assert!(keeps_ratio(result, c), "{:?}", video_of(result, c));
        assert_eq!((result.2, result.3), (1000, 600), "le coin bas droit ne bouge pas");
    }

    #[test]
    fn given_a_corner_dragged_beyond_the_work_area_when_constrained_then_the_window_never_exceeds_it() {
        let c = sixteen_nine();
        let result = constrain((0, 0, 5000, 4000), Edge::BottomRight, c);
        assert!(result.2 - result.0 <= 1920 && result.3 - result.1 <= 1040, "{result:?}");
        assert!(keeps_ratio(result, c), "{:?}", video_of(result, c));
    }

    #[test]
    fn given_the_minimum_reached_when_the_user_shrinks_more_then_the_window_stays_at_the_minimum_with_the_ratio() {
        let c = sixteen_nine();
        for edge in [Edge::Right, Edge::Left, Edge::Top, Edge::Bottom, Edge::TopLeft, Edge::BottomRight] {
            let result = constrain((700, 500, 800, 580), edge, c);
            assert!(result.2 - result.0 >= 656 && result.3 - result.1 >= 420, "{edge:?} : {result:?}");
            assert!(keeps_ratio(result, c), "{edge:?} : {:?}", video_of(result, c));
        }
    }

    #[test]
    fn given_a_fixed_corner_off_the_origin_when_dragged_far_then_the_window_stays_inside_the_work_area() {
        let c = sixteen_nine();
        let inside = |r: Edges| r.0 >= 0 && r.1 >= 0 && r.2 <= 1920 && r.3 <= 1040;
        // Coin haut gauche fixe en (100, 100) : le bas ne doit pas passer 1040.
        let result = constrain((100, 100, 5000, 4000), Edge::BottomRight, c);
        assert!(inside(result), "{result:?}");
        assert_eq!((result.0, result.1), (100, 100));
        assert!(keeps_ratio(result, c), "{:?}", video_of(result, c));
        // Coin bas droit fixe en (1800, 1000) : le haut et la gauche ne doivent pas passer sous 0.
        let result = constrain((-3000, -3000, 1800, 1000), Edge::TopLeft, c);
        assert!(inside(result), "{result:?}");
        assert_eq!((result.2, result.3), (1800, 1000));
        assert!(keeps_ratio(result, c), "{:?}", video_of(result, c));
        // Bord droit tiré loin, coin haut gauche en (100, 100).
        let result = constrain((100, 100, 5000, 600), Edge::Right, c);
        assert!(inside(result), "{result:?}");
        // Bord bas tiré loin : la largeur suit, sans sortir par la droite.
        let result = constrain((1000, 100, 1500, 4000), Edge::Bottom, c);
        assert!(inside(result), "{result:?}");
        // Bord gauche tiré loin : la hauteur suit, sans sortir par le bas.
        let result = constrain((-3000, 100, 1900, 1000), Edge::Left, c);
        assert!(inside(result), "{result:?}");
    }

    #[test]
    fn given_a_150_percent_scale_when_the_minimum_is_converted_then_it_is_physical_plus_the_frame() {
        assert_eq!(physical_min((640, 420), 144, (16, 39)), (976, 669));
        assert_eq!(physical_min((640, 420), 96, (16, 39)), (656, 459));
        assert_eq!(physical_min((640, 420), 0, (0, 0)), (640, 420), "DPI inconnu : 96, sans division par zéro");
    }

    #[test]
    fn given_an_invalid_aspect_when_constrained_then_the_rectangle_is_left_alone() {
        let c = Constraint { aspect: (0, 9), ..sixteen_nine() };
        assert_eq!(constrain((1, 2, 300, 400), Edge::Right, c), (1, 2, 300, 400));
    }

    #[test]
    fn given_a_portrait_video_when_the_right_edge_is_dragged_then_the_height_grows_faster_than_the_width() {
        let c = Constraint { aspect: (9, 16), work: (0, 0, 1920, 1440), ..sixteen_nine() };
        let result = constrain((0, 0, 16 + 720, 700), Edge::Right, c);
        assert_eq!(video_of(result, c), (720, 1280)); // 720 x 16 / 9 = 1280 : arrondi vers le haut
    }

    #[test]
    fn given_the_wmsz_values_when_converted_then_known_edges_map_and_unknown_ones_are_refused() {
        assert_eq!(Edge::from_wmsz(1), Some(Edge::Left));
        assert_eq!(Edge::from_wmsz(8), Some(Edge::BottomRight));
        assert_eq!(Edge::from_wmsz(0), None);
        assert_eq!(Edge::from_wmsz(9), None);
    }

    #[test]
    fn given_a_work_area_smaller_than_the_minimum_when_constrained_then_the_largest_ratio_rectangle_that_fits_is_taken()
    {
        let c = Constraint { work: (0, 0, 300, 200), ..sixteen_nine() };
        let result = constrain((0, 0, 400, 300), Edge::BottomRight, c);
        assert_eq!(result, (0, 0, 193, 200), "il reste 100 de hauteur vidéo : 178 de large (100 x 16 / 9 = 177,8)");
    }

    #[test]
    fn given_a_fixed_corner_too_low_for_the_minimum_when_dragged_then_the_work_area_and_ratio_win_over_the_minimum() {
        // Coin haut gauche fixe en (100, 600) : il reste 440 de haut, le minimum au ratio en demande 460.
        let c = sixteen_nine();
        for (edge, proposed) in [
            (Edge::BottomRight, (100, 600, 100 + 900, 600 + 480)),
            (Edge::Right, (100, 600, 100 + 900, 600 + 420)),
            (Edge::Bottom, (100, 600, 100 + 700, 600 + 440)),
            (Edge::Left, (50, 600, 100 + 700, 600 + 420)),
        ] {
            let result = constrain(proposed, edge, c);
            assert!(inside(result, c), "{edge:?} : {result:?}");
            assert!(keeps_ratio(result, c), "{edge:?} : {:?}", video_of(result, c));
            assert!(result.3 - result.1 <= 440, "{edge:?} : plus grand rectangle qui tient, sous le minimum");
        }
    }

    #[test]
    fn given_a_fixed_corner_too_far_right_and_down_for_the_minimum_when_dragged_left_and_up_then_the_ratio_holds_inside_the_work_area()
     {
        // Coin bas droit fixe en (500, 300) : il reste 500 x 300 vers la gauche et le haut, le minimum en demande plus.
        let c = sixteen_nine();
        let result = constrain((0, 0, 500, 300), Edge::TopLeft, c);
        assert_eq!((result.2, result.3), (500, 300), "le coin fixe ne bouge pas");
        assert_eq!(video_of(result, c), (355, 200), "plus grand rectangle au ratio qui tient dans les 500 x 300");
        assert!(inside(result, c) && keeps_ratio(result, c), "{result:?}");
    }

    #[test]
    fn given_a_free_form_window_after_shift_when_dragged_again_without_shift_then_the_ratio_is_restored() {
        // Scénario de la relecture : forme libre 684 x 320 (zone vidéo 668 x 220) obtenue avec Maj, puis glissement
        // sans Maj depuis le coin haut gauche (100, 600), où le minimum au ratio ne tient pas dans la zone de travail.
        let c = sixteen_nine();
        let result = constrain((100, 600, 100 + 684, 600 + 320), Edge::BottomRight, c);
        assert!(inside(result, c), "{result:?}");
        assert!(keeps_ratio(result, c), "{:?}", video_of(result, c));
        assert_ne!(video_of(result, c), (668, 220), "la forme libre n'est pas gardée");
    }

    #[test]
    fn given_no_video_size_fitting_from_the_fixed_corner_when_dragged_then_the_work_area_wins_over_the_ratio() {
        // Coin haut gauche fixe en (100, 1000), zone de travail jusqu'à 1040, 100 de barres : aucune zone vidéo ne tient.
        let c = sixteen_nine();
        let result = constrain((100, 1000, 500, 1200), Edge::BottomRight, c);
        assert!(inside(result, c), "{result:?}");
        assert!(result.3 <= 1040, "{result:?}");
        assert_eq!((result.0, result.1), (100, 1000), "le coin fixe ne bouge pas");
    }

    #[test]
    fn given_a_top_right_corner_when_dragged_then_the_bottom_left_stays_and_the_ratio_holds_inside_the_work_area() {
        let c = sixteen_nine();
        let result = constrain((200, -500, 1400, 900), Edge::TopRight, c);
        assert_eq!((result.0, result.3), (200, 900), "le coin bas gauche ne bouge pas");
        assert!(inside(result, c) && keeps_ratio(result, c), "{result:?}");
        // Zone de travail dépassée en haut et à droite.
        let result = constrain((1000, -3000, 5000, 600), Edge::TopRight, c);
        assert_eq!((result.0, result.3), (1000, 600));
        assert!(inside(result, c) && keeps_ratio(result, c), "{result:?}");
    }

    #[test]
    fn given_a_bottom_left_corner_when_dragged_then_the_top_right_stays_and_the_ratio_holds_inside_the_work_area() {
        let c = sixteen_nine();
        let result = constrain((300, 100, 1500, 900), Edge::BottomLeft, c);
        assert_eq!((result.2, result.1), (1500, 100), "le coin haut droit ne bouge pas");
        assert!(inside(result, c) && keeps_ratio(result, c), "{result:?}");
        // Zone de travail dépassée à gauche et en bas.
        let result = constrain((-3000, 200, 1500, 4000), Edge::BottomLeft, c);
        assert_eq!((result.2, result.1), (1500, 200));
        assert!(inside(result, c) && keeps_ratio(result, c), "{result:?}");
    }
}
