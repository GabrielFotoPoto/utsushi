//! Taille de la fenêtre à un pourcentage de la vidéo (lot Z) : calcul pur, sans fenêtre ni appel système.
//!
//! Tout est en pixels physiques : 100 % vaut un pixel de la vidéo pour un pixel de l'écran, quelle que soit l'échelle
//! de Windows. Seule la taille minimale de la fenêtre suit cette échelle. La rotation de la vidéo n'est pas appliquée.

use crate::factory::Rect;
use crate::placement::{INVISIBLE_BORDER, MIN_SIZE};
use crate::ratio::physical_min;

/// La vidéo ouverte, telle que `Started` la donne : sa hauteur et son ratio d'affichage (pixels non carrés compris).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Video {
    pub height: u32,
    pub aspect: (u32, u32),
}

impl Video {
    fn is_known(self) -> bool {
        self.height != 0 && self.aspect.0 != 0 && self.aspect.1 != 0
    }
}

/// La fenêtre au moment de la demande, mesurée comme pour le redimensionnement au ratio (`sizing`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    /// Rectangle de la fenêtre entière, cadre compris.
    pub rect: Rect,
    /// Taille de la zone intérieure.
    pub client: (u32, u32),
    /// Taille de la zone vidéo.
    pub zone: (u32, u32),
    pub dpi: u32,
    /// Zone de travail de l'écran qui porte la fenêtre.
    pub work: Rect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    Resize {
        rect: Rect,
        /// Taille de l'image affichée.
        image: (u32, u32),
        /// La demande dépassait l'écran : le pourcentage réellement obtenu.
        adapted: Option<u32>,
    },
    /// La fenêtre entière serait sous le minimum en largeur et en hauteur : l'image y serait agrandie.
    TooSmall,
}

/// La suite à donner à une demande de taille.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Rien ne change, pas même le plein écran : dimension de la vidéo inconnue.
    Keep,
    /// Taille plus petite que la fenêtre minimale : rien ne change non plus, et la raison est dite.
    Refused,
    /// Zone vidéo pas encore mesurable : sortir du plein écran, poser la taille au contrôle suivant.
    Unmeasured,
    Resize {
        rect: Rect,
        /// La demande dépassait l'écran : le pourcentage réellement obtenu.
        adapted: Option<u32>,
    },
}

/// `window` : `None` tant que la zone vidéo n'est pas mesurable.
pub fn step(percent: u32, video: Video, window: Option<Window>) -> Step {
    if !video.is_known() {
        return Step::Keep;
    }
    let Some(window) = window else { return Step::Unmeasured };
    match plan(percent, video, window) {
        Some(Plan::Resize { rect, adapted, .. }) => Step::Resize { rect, adapted },
        Some(Plan::TooSmall) => Step::Refused,
        None => Step::Keep,
    }
}

/// Que faire pour afficher `video` à `percent` pour cent. `None` : rien à calculer (dimension inconnue).
pub fn plan(percent: u32, video: Video, window: Window) -> Option<Plan> {
    let (aspect_width, aspect_height) = (u64::from(video.aspect.0), u64::from(video.aspect.1));
    if !video.is_known() {
        return None;
    }
    let chrome = (window.rect.2.saturating_sub(window.zone.0), window.rect.3.saturating_sub(window.zone.1));
    let frame = (window.rect.2.saturating_sub(window.client.0), window.rect.3.saturating_sub(window.client.1));
    let min = physical_min(MIN_SIZE, window.dpi, frame);

    let scaled_height = u64::from(video.height) * u64::from(percent);
    let height = (scaled_height + 50) / 100;
    let width = (scaled_height * aspect_width + 50 * aspect_height) / (100 * aspect_height);
    let mut image = (saturated(width), saturated(height));
    if image.0.saturating_add(chrome.0) < min.0 && image.1.saturating_add(chrome.1) < min.1 {
        return Some(Plan::TooSmall);
    }

    let room = (window.work.2.saturating_sub(chrome.0).max(1), window.work.3.saturating_sub(chrome.1).max(1));
    let mut adapted = None;
    if image.0 > room.0 || image.1 > room.1 {
        image = fitted(video.aspect, room);
        let real = u64::from(image.1) * 100 / u64::from(video.height);
        adapted = Some(saturated(real).min(percent.saturating_sub(1)));
    }

    let size = (image.0.saturating_add(chrome.0).max(min.0), image.1.saturating_add(chrome.1).max(min.1));
    let (left, top, old_width, old_height) = window.rect;
    let x = place(left, old_width, size.0, window.work.0, window.work.2);
    let y = place(top, old_height, size.1, window.work.1, window.work.3);
    Some(Plan::Resize { rect: (x, y, size.0, size.1), image, adapted })
}

/// La plus grande image au ratio `aspect` qui tient dans `room`.
fn fitted(aspect: (u32, u32), room: (u32, u32)) -> (u32, u32) {
    let (aw, ah) = (u64::from(aspect.0), u64::from(aspect.1));
    let (width, height) = (u64::from(room.0), u64::from(room.1));
    if width * ah <= height * aw {
        (room.0, saturated(width * ah / aw).max(1))
    } else {
        (saturated(height * aw / ah).max(1), room.1)
    }
}

/// Position sur un axe, dans cet ordre : tenir dans la zone de travail, rester collé au bord où la fenêtre l'était
/// (à la bordure invisible de Windows près), garder le centre.
fn place(start: i32, length: u32, new_length: u32, work_start: i32, work_length: u32) -> i32 {
    let (start, length, new_length) = (i64::from(start), i64::from(length), i64::from(new_length));
    let (work_start, work_end) = (i64::from(work_start), i64::from(work_start) + i64::from(work_length));
    // Plus grande que la zone (minimum sur un très petit écran) : le début, donc la barre de titre, reste visible.
    let last = (work_end - new_length).max(work_start);
    let border = i64::from(INVISIBLE_BORDER);
    let at_start = (start - work_start).abs() <= border;
    let at_end = (start + length - work_end).abs() <= border;
    let position = match (at_start, at_end) {
        _ if new_length > work_end - work_start => work_start,
        (true, false) => start,
        (false, true) => start + length - new_length,
        _ => (start + (length - new_length) / 2).clamp(work_start, last),
    };
    i32::try_from(position).unwrap_or(if position < 0 { i32::MIN } else { i32::MAX })
}

fn saturated(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Écran 1920 x 1080 à 100 %, barre des tâches de 48 pixels.
    const WORK: Rect = (0, 0, 1920, 1032);

    /// Entourage mesuré sur `lecteur.slint` : barre et ligne d'état de 196 pixels logiques sous la vidéo ; cadre de
    /// Windows de 16 x 39 à 100 %, 18 x 47 à 125 %, 22 x 56 à 150 %.
    fn window(dpi: u32, rect: Rect, work: Rect) -> Window {
        let frame = match dpi {
            120 => (18, 47),
            144 => (22, 56),
            _ => (16, 39),
        };
        let client = (rect.2 - frame.0, rect.3 - frame.1);
        Window { rect, client, zone: (client.0, client.1 - 196 * dpi / 96), dpi, work }
    }

    fn usual() -> Window {
        window(96, (400, 200, 1016, 640), WORK)
    }

    const FULL_HD: Video = Video { height: 1080, aspect: (16, 9) };
    const HD: Video = Video { height: 720, aspect: (16, 9) };

    fn resized(percent: u32, video: Video, window: Window) -> (Rect, (u32, u32), Option<u32>) {
        match plan(percent, video, window) {
            Some(Plan::Resize { rect, image, adapted }) => (rect, image, adapted),
            other => panic!("{percent} % : {other:?}"),
        }
    }

    #[test]
    fn given_full_hd_at_100_percent_scaling_when_25_percent_then_the_image_is_480_by_270_with_side_bands() {
        let (rect, image, adapted) = resized(25, FULL_HD, usual());
        assert_eq!((image, adapted), ((480, 270), None));
        assert_eq!((rect.2, rect.3), (656, 505), "largeur minimale, hauteur de l'image et de l'entourage");
    }

    #[test]
    fn given_720p_at_150_percent_scaling_when_25_percent_then_it_is_refused() {
        assert_eq!(plan(25, HD, window(144, (100, 100, 1200, 800), WORK)), Some(Plan::TooSmall));
    }

    #[test]
    fn given_non_square_pixels_when_100_percent_then_the_height_is_kept_and_the_width_corrected() {
        for (aspect, width) in [((4, 3), 768), ((16, 9), 1024)] {
            assert_eq!(resized(100, Video { height: 576, aspect }, usual()).1, (width, 576));
        }
    }

    #[test]
    fn given_a_4k_video_when_25_percent_then_the_image_is_960_by_540() {
        let (rect, image, adapted) = resized(25, Video { height: 2160, aspect: (16, 9) }, usual());
        assert_eq!((image, adapted), ((960, 540), None));
        assert_eq!((rect.2, rect.3), (976, 775));
    }

    #[test]
    fn given_scaling_of_100_125_and_150_percent_when_100_percent_then_the_image_keeps_its_real_pixels() {
        for (dpi, size) in [(96, (1296, 955)), (120, (1298, 1012)), (144, (1302, 1070))] {
            let (rect, image, adapted) = resized(100, HD, window(dpi, (0, 0, 1200, 900), (0, 0, 2560, 1392)));
            assert_eq!((image, adapted, (rect.2, rect.3)), ((1280, 720), None, size), "{dpi} dpi");
        }
    }

    #[test]
    fn given_a_size_beyond_the_screen_when_asked_then_it_fits_the_work_area_and_says_the_real_percent() {
        let (rect, image, adapted) = resized(100, FULL_HD, usual());
        assert_eq!((image, adapted), ((1416, 797), Some(73)));
        assert_eq!((rect.1, rect.2, rect.3), (0, 1432, 1032));
        assert!(rect.0 >= 0 && rect.0 + 1432 <= 1920, "{rect:?}");
    }

    #[test]
    fn given_a_video_wider_than_the_screen_when_adapted_then_the_width_limits_it() {
        let (rect, image, adapted) = resized(200, Video { height: 800, aspect: (12, 5) }, usual());
        assert_eq!((image, adapted), ((1904, 793), Some(99)));
        assert_eq!((rect.0, rect.2), (0, 1920));
    }

    #[test]
    fn given_a_vertical_video_when_adapted_then_the_image_keeps_its_ratio_in_the_minimum_width() {
        let (rect, image, adapted) = resized(100, Video { height: 1920, aspect: (9, 16) }, usual());
        assert_eq!((image, adapted), ((448, 797), Some(41)));
        assert_eq!((rect.2, rect.3), (656, 1032));
    }

    #[test]
    fn given_a_window_in_the_middle_when_resized_then_its_center_does_not_move() {
        let (rect, ..) = resized(50, HD, window(96, (400, 100, 1016, 700), WORK));
        assert_eq!(rect, (580, 152, 656, 595));
    }

    #[test]
    fn given_a_window_near_a_border_when_it_grows_then_it_stays_inside_the_work_area() {
        let (rect, ..) = resized(100, HD, window(96, (1000, 40, 700, 600), WORK));
        assert_eq!(rect, (624, 0, 1296, 955));
    }

    #[test]
    fn given_a_window_stuck_to_edges_when_resized_then_it_stays_stuck_to_them() {
        // Bordure invisible de Windows : la fenêtre collée dépasse de 7 pixels.
        let (rect, ..) = resized(50, HD, window(96, (-7, 0, 1016, 700), WORK));
        assert_eq!((rect.0, rect.1), (-7, 0), "gauche et haut");
        let (rect, ..) = resized(50, HD, window(96, (1920 + 7 - 1016, 1032 + 7 - 700, 1016, 700), WORK));
        assert_eq!((rect.0 + 656, rect.1 + 595), (1927, 1039), "droite et bas");
    }

    #[test]
    fn given_a_screen_with_negative_coordinates_when_resized_then_the_window_stays_on_it() {
        let work = (-1920, -1080, 1920, 1032);
        let (rect, ..) = resized(100, HD, window(96, (-1900, -1000, 1000, 700), work));
        assert_eq!(rect, (-1920, -1080, 1296, 955));
        let (rect, ..) = resized(100, FULL_HD, window(96, (-1500, -900, 1000, 700), work));
        assert!(rect.0 >= -1920 && rect.0 + 1432 <= 0, "{rect:?}");
        assert_eq!((rect.1, rect.3), (-1080, 1032));
    }

    #[test]
    fn given_an_unknown_dimension_when_a_size_is_asked_then_the_window_is_kept_even_unmeasured() {
        for video in [Video { height: 0, aspect: (16, 9) }, Video { height: 720, aspect: (0, 0) }] {
            assert_eq!(step(100, video, Some(usual())), Step::Keep);
            assert_eq!(step(100, video, None), Step::Keep, "le plein écran n'est pas quitté");
        }
    }

    #[test]
    fn given_a_known_video_when_a_size_is_asked_then_an_unmeasured_window_is_distinct_from_a_refusal() {
        assert_eq!(step(100, HD, None), Step::Unmeasured);
        assert_eq!(step(25, HD, Some(window(144, (100, 100, 1200, 800), WORK))), Step::Refused);
        assert_eq!(step(50, HD, Some(usual())), Step::Resize { rect: resized(50, HD, usual()).0, adapted: None });
        let (rect, ..) = resized(200, FULL_HD, usual());
        assert_eq!(step(200, FULL_HD, Some(usual())), Step::Resize { rect, adapted: Some(73) });
    }

    #[test]
    fn given_an_unknown_dimension_when_asked_then_nothing_is_computed() {
        assert_eq!(plan(100, Video { height: 0, aspect: (16, 9) }, usual()), None);
        assert_eq!(plan(100, Video { height: 720, aspect: (0, 0) }, usual()), None);
    }
}
