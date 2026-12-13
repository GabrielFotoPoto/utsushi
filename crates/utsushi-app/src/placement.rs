//! Position et taille de la fenêtre (sous-lot 2.6, C86 et C106) : où ouvrir la fenêtre selon ce qui a été retenu à la
//! dernière fermeture et les écrans présents, et ce qu'il faut retenir à la fermeture.
//!
//! Les préférences ne gardent **aucun identifiant d'écran** : le contrôle se fait sur la géométrie des écrans présents.
//! Une position retenue est reprise telle quelle seulement si la fenêtre entière tient sur les écrans ; sinon (écran
//! débranché, disposition changée, valeur éditée à la main) la fenêtre s'ouvre sur l'écran principal, entièrement
//! visible, à une taille dans les bornes. Le zoom n'est jamais retenu (C105) : l'image s'ouvre ajustée à la fenêtre.
#![allow(unsafe_code)]

use std::mem::size_of;

use utsushi_store::WindowPlacement;
use utsushi_store::prefs::MAX_WINDOW_COORD;
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
use windows::core::BOOL;

use crate::factory::Rect;

/// Taille minimale de la fenêtre, en pixels physiques (`lecteur.slint` : 640 x 420 pixels logiques).
pub const MIN_SIZE: (u32, u32) = (640, 420);

/// Ce que le cadre et la barre de titre ajoutent à la zone intérieure : une fenêtre ouverte de force sur l'écran
/// principal est réduite de cette marge pour que son cadre tienne aussi à l'écran (200 % de mise à l'échelle compris).
const FRAME_ALLOWANCE: (u32, u32) = (32, 96);

/// Windows range une fenêtre réduite à cette position : ce n'est pas un emplacement à retenir.
const MINIMIZED_SENTINEL: i32 = -32_000;

/// Un écran du bureau : son rectangle entier et sa zone de travail (sans la barre des tâches), en pixels physiques.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Monitor {
    pub bounds: Rect,
    pub work: Rect,
    pub primary: bool,
}

/// Où ouvrir la fenêtre. `None` : rien à imposer, le système la place (rien de retenu, ou aucun écran connu).
pub fn resolve(saved: Option<WindowPlacement>, monitors: &[Monitor]) -> Option<Rect> {
    let saved = saved?;
    let primary = monitors.iter().find(|monitor| monitor.primary).or_else(|| monitors.first())?;
    let (width, height) = (saved.width.max(MIN_SIZE.0), saved.height.max(MIN_SIZE.1));
    let kept = (saved.x, saved.y, width, height);
    if is_fully_visible(kept, monitors) {
        return Some(kept);
    }
    Some(centered_on(primary.work, (saved.width, saved.height)))
}

/// Au centre de `work`, à `size` bornée : au moins le minimum, au plus la zone de travail moins le cadre.
fn centered_on(work: Rect, size: (u32, u32)) -> Rect {
    let (x, y, work_width, work_height) = work;
    let width = size.0.min(work_width.saturating_sub(FRAME_ALLOWANCE.0)).max(MIN_SIZE.0);
    let height = size.1.min(work_height.saturating_sub(FRAME_ALLOWANCE.1)).max(MIN_SIZE.1);
    let left = i64::from(x) + (i64::from(work_width) - i64::from(width)) / 2;
    let top = i64::from(y) + (i64::from(work_height) - i64::from(height)) / 2;
    (clamp_i32(left), clamp_i32(top), width, height)
}

fn clamp_i32(value: i64) -> i32 {
    i32::try_from(value).unwrap_or(if value < 0 { i32::MIN } else { i32::MAX })
}

/// Chaque pixel du rectangle est sur un écran : la somme des surfaces communes avec les écrans (qui ne se
/// recouvrent pas sur le bureau Windows) égale la surface du rectangle.
fn is_fully_visible(rect: Rect, monitors: &[Monitor]) -> bool {
    let area = |(_, _, width, height): Rect| u128::from(width) * u128::from(height);
    let covered: u128 = monitors.iter().map(|monitor| intersection(rect, monitor.bounds).map_or(0, area)).sum();
    covered == area(rect)
}

fn intersection(a: Rect, b: Rect) -> Option<Rect> {
    let left = i64::from(a.0).max(i64::from(b.0));
    let top = i64::from(a.1).max(i64::from(b.1));
    let right = (i64::from(a.0) + i64::from(a.2)).min(i64::from(b.0) + i64::from(b.2));
    let bottom = (i64::from(a.1) + i64::from(a.3)).min(i64::from(b.1) + i64::from(b.3));
    if right <= left || bottom <= top {
        return None;
    }
    Some((clamp_i32(left), clamp_i32(top), u32::try_from(right - left).ok()?, u32::try_from(bottom - top).ok()?))
}

/// État de la fenêtre au moment de la fermeture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowState {
    pub fullscreen: bool,
    pub maximized: bool,
    pub minimized: bool,
}

/// Ce qu'il faut retenir : le coin haut gauche et la taille de la zone intérieure, seulement quand la fenêtre est
/// dans son état normal (ni plein écran, ni agrandie, ni réduite : ces rectangles ne sont pas ceux qu'on retrouve).
pub fn capture(position: (i32, i32), size: (u32, u32), state: WindowState) -> Option<WindowPlacement> {
    if state.fullscreen || state.maximized || state.minimized {
        return None;
    }
    if position == (MINIMIZED_SENTINEL, MINIMIZED_SENTINEL) {
        return None;
    }
    let placement = WindowPlacement { x: position.0, y: position.1, width: size.0, height: size.1 };
    (placement.in_bounds() && size.0 <= MAX_WINDOW_COORD && size.1 <= MAX_WINDOW_COORD).then_some(placement)
}

/// Les écrans du bureau, en pixels physiques ; vide si Windows ne les énumère pas (la fenêtre est alors placée par
/// le système).
pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn each(handle: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
        // SAFETY : `list` pointe sur le `Vec` de `monitors`, vivant pendant l'énumération.
        let list = unsafe { &mut *(list.0 as *mut Vec<Monitor>) };
        let mut info =
            MONITORINFO { cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(0), ..Default::default() };
        // SAFETY : écran donné par le système, `info` est locale et sa taille annoncée.
        if unsafe { GetMonitorInfoW(handle, &mut info) }.as_bool() {
            list.push(Monitor {
                bounds: rect_of(info.rcMonitor),
                work: rect_of(info.rcWork),
                primary: info.dwFlags & MONITORINFOF_PRIMARY != 0,
            });
        }
        BOOL(1)
    }
    let mut list: Vec<Monitor> = Vec::new();
    // SAFETY : le rappel ne touche que `list`, qui survit à l'appel.
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(each), LPARAM(std::ptr::from_mut(&mut list) as isize)) };
    list
}

/// `MONITORINFOF_PRIMARY` (winuser.h).
const MONITORINFOF_PRIMARY: u32 = 1;

fn rect_of(r: RECT) -> Rect {
    (r.left, r.top, u32::try_from(r.right - r.left).unwrap_or(0), u32::try_from(r.bottom - r.top).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NORMAL: WindowState = WindowState { fullscreen: false, maximized: false, minimized: false };

    fn monitor(bounds: Rect, primary: bool) -> Monitor {
        // 40 pixels de barre des tâches en bas.
        let work = (bounds.0, bounds.1, bounds.2, bounds.3 - 40);
        Monitor { bounds, work, primary }
    }

    /// Un seul écran 1920 x 1080 : le principal.
    fn single() -> Vec<Monitor> {
        vec![monitor((0, 0, 1920, 1080), true)]
    }

    /// Un écran à gauche du principal : ses coordonnées sont négatives.
    fn two_side_by_side() -> Vec<Monitor> {
        vec![monitor((0, 0, 1920, 1080), true), monitor((-1920, 0, 1920, 1080), false)]
    }

    fn at(x: i32, y: i32, width: u32, height: u32) -> Option<WindowPlacement> {
        Some(WindowPlacement { x, y, width, height })
    }

    /// Le rectangle tient entièrement dans la zone de travail de l'écran principal.
    fn inside_primary_work(rect: Rect, monitors: &[Monitor]) -> bool {
        let primary = monitors.iter().find(|m| m.primary).expect("un écran principal");
        let (x, y, w, h) = rect;
        let (px, py, pw, ph) = primary.work;
        x >= px
            && y >= py
            && i64::from(x) + i64::from(w) <= i64::from(px) + i64::from(pw)
            && i64::from(y) + i64::from(h) <= i64::from(py) + i64::from(ph)
    }

    // ----- Rien à imposer -----

    #[test]
    fn given_nothing_remembered_when_the_player_starts_then_the_system_places_the_window() {
        assert_eq!(resolve(None, &single()), None);
    }

    #[test]
    fn given_no_known_screen_when_the_player_starts_then_nothing_is_imposed() {
        assert_eq!(resolve(at(100, 100, 1000, 600), &[]), None);
    }

    // ----- C106 : position valide reprise telle quelle -----

    #[test]
    fn c106_given_a_position_still_valid_when_the_player_starts_then_it_is_taken_as_is() {
        assert_eq!(resolve(at(100, 80, 1000, 600), &single()), Some((100, 80, 1000, 600)));
    }

    #[test]
    fn c106_given_a_window_on_a_screen_left_of_the_main_one_when_it_is_still_there_then_the_negative_position_is_kept()
    {
        assert_eq!(resolve(at(-1800, 50, 1280, 720), &two_side_by_side()), Some((-1800, 50, 1280, 720)));
    }

    #[test]
    fn c106_given_a_window_across_two_adjacent_screens_when_both_are_there_then_it_is_kept() {
        assert_eq!(resolve(at(-400, 100, 800, 600), &two_side_by_side()), Some((-400, 100, 800, 600)));
    }

    // ----- C106 et C86 : écran absent ou position hors de tout écran -----

    #[test]
    fn c106_given_the_screen_of_the_window_unplugged_when_the_player_starts_then_it_opens_on_the_main_screen() {
        let monitors = single();
        let rect = resolve(at(-1800, 50, 1280, 720), &monitors).expect("placée");
        assert!(inside_primary_work(rect, &monitors), "{rect:?}");
        assert_eq!((rect.2, rect.3), (1280, 720), "la taille retenue est gardée quand elle tient");
    }

    #[test]
    fn c106_given_a_rearranged_layout_when_the_remembered_position_is_now_in_a_gap_then_the_main_screen_is_used() {
        // L'autre écran est maintenant au-dessus : la position retenue (à gauche) n'est plus sur aucun écran.
        let monitors = vec![monitor((0, 0, 1920, 1080), true), monitor((0, -1080, 1920, 1080), false)];
        let rect = resolve(at(-1800, 50, 1280, 720), &monitors).expect("placée");
        assert!(inside_primary_work(rect, &monitors), "{rect:?}");
    }

    #[test]
    fn c86_given_a_position_far_outside_every_screen_when_the_player_starts_then_it_opens_fully_visible_on_the_main_screen()
     {
        let monitors = two_side_by_side();
        for (x, y) in [(30_000, 30_000), (-30_000, 0), (0, -50_000), (99_999, -99_999)] {
            let rect = resolve(at(x, y, 1000, 600), &monitors).expect("placée");
            assert!(inside_primary_work(rect, &monitors), "({x}, {y}) -> {rect:?}");
        }
    }

    #[test]
    fn c86_given_a_window_half_outside_the_desktop_when_the_player_starts_then_the_main_screen_is_used() {
        let monitors = single();
        let rect = resolve(at(1500, 700, 1000, 600), &monitors).expect("placée");
        assert!(inside_primary_work(rect, &monitors), "{rect:?}");
        let rect = resolve(at(-300, 100, 1000, 600), &monitors).expect("placée");
        assert!(inside_primary_work(rect, &monitors), "{rect:?}");
    }

    // ----- Bornes de taille -----

    #[test]
    fn c86_given_a_size_below_the_minimum_when_the_player_starts_then_the_size_is_raised_to_640_by_420() {
        let monitors = single();
        let rect = resolve(at(100, 100, 100, 50), &monitors).expect("placée");
        assert_eq!((rect.2, rect.3), MIN_SIZE);
        assert!(inside_primary_work(rect, &monitors));
        let rect = resolve(at(30_000, 100, 639, 419), &monitors).expect("placée");
        assert_eq!((rect.2, rect.3), MIN_SIZE, "aussi quand la position est hors écran");
    }

    #[test]
    fn c86_given_a_size_larger_than_the_main_screen_when_the_player_starts_then_it_fits_the_work_area() {
        let monitors = single();
        let rect = resolve(at(30_000, 0, 5000, 4000), &monitors).expect("placée");
        assert_eq!((rect.2, rect.3), (1888, 944), "la zone de travail de l'écran principal, moins le cadre");
        assert!(inside_primary_work(rect, &monitors));
    }

    #[test]
    fn c86_given_a_main_screen_smaller_than_the_minimum_when_the_player_starts_then_the_minimum_wins() {
        let monitors = vec![monitor((0, 0, 600, 440), true)];
        let rect = resolve(at(30_000, 0, 1000, 700), &monitors).expect("placée");
        assert_eq!((rect.2, rect.3), MIN_SIZE, "mieux vaut déborder que passer sous le minimum");
    }

    // ----- L'écran principal -----

    #[test]
    fn c106_given_no_screen_marked_main_when_the_fallback_is_needed_then_the_first_screen_is_used() {
        let monitors = vec![monitor((-1920, 0, 1920, 1080), false), monitor((0, 0, 1920, 1080), false)];
        let rect = resolve(at(30_000, 0, 1000, 600), &monitors).expect("placée");
        assert!(rect.0 >= -1920 && i64::from(rect.0) + 1000 <= 0, "{rect:?}");
    }

    #[test]
    fn c106_given_a_fallback_when_it_is_computed_then_the_window_is_centered_in_the_work_area() {
        let rect = resolve(at(30_000, 30_000, 1000, 600), &single()).expect("placée");
        assert_eq!(rect, (460, 220, 1000, 600));
    }

    // ----- Les écrans de ce poste -----

    #[test]
    fn given_this_machine_when_the_screens_are_listed_then_exactly_one_is_the_main_one_and_its_work_area_is_inside_it()
    {
        let monitors = monitors();
        if monitors.is_empty() {
            return; // poste sans écran (intégration continue) : rien à vérifier
        }
        assert_eq!(monitors.iter().filter(|m| m.primary).count(), 1, "{monitors:?}");
        for monitor in &monitors {
            assert!(monitor.bounds.2 > 0 && monitor.bounds.3 > 0, "{monitor:?}");
            assert_eq!(intersection(monitor.work, monitor.bounds), Some(monitor.work), "{monitor:?}");
        }
    }

    // ----- Ce qu'on retient à la fermeture -----

    #[test]
    fn given_a_normal_window_when_closed_then_its_position_and_size_are_captured() {
        assert_eq!(capture((-1800, 40), (1280, 720), NORMAL), at(-1800, 40, 1280, 720));
    }

    #[test]
    fn given_a_fullscreen_maximized_or_minimized_window_when_closed_then_nothing_is_captured() {
        for state in [
            WindowState { fullscreen: true, ..NORMAL },
            WindowState { maximized: true, ..NORMAL },
            WindowState { minimized: true, ..NORMAL },
        ] {
            assert_eq!(capture((0, 0), (1920, 1080), state), None, "{state:?}");
        }
    }

    #[test]
    fn given_an_empty_or_absurd_size_or_position_when_closed_then_nothing_is_captured() {
        for (position, size) in
            [((0, 0), (0, 0)), ((0, 0), (800, 0)), ((-32_000, -32_000), (800, 600)), ((0, 0), (900_000, 600))]
        {
            assert_eq!(capture(position, size, NORMAL), None, "{position:?} {size:?}");
        }
    }
}
