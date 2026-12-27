//! La fenêtre du menu contextuel (lot M.0, spike de la « voie A » de la maquette) : une fenêtre Slint **possédée** par la
//! fenêtre du lecteur. La vidéo est une fenêtre fille DX12 posée au-dessus de la scène Slint (`docs/SUPERPOSITION.md`) :
//! un menu dessiné dans la fenêtre du lecteur passerait derrière elle ; une fenêtre possédée reste au-dessus de son
//! propriétaire et de ses enfants.
//!
//! Même fabrique que la barre du plein écran et la superposition de texte : créée sans activation, posée et montrée par
//! Win32 (`ShowWindow`, jamais `hide()` de Slint), jetée si sa création échoue. Elle prend ensuite le premier plan (le
//! clavier) quand l'appelant le demande, sur un geste de l'utilisateur dans ce processus.
//!
//! Ce module montre, cache, place et cale dans l'écran ; le contenu et les touches viennent de `utsushi_ui::menu`.
#![allow(unsafe_code)]

use std::cell::Cell;
use std::rc::Rc;

use slint::ComponentHandle;
use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
use utsushi_ui::menu::{ContextMenu, MenuLevel};
use utsushi_ui::theme::Theme;
use utsushi_ui::{MenuRow, MenuWindow, apply_theme_to_menu, set_menu_rows};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect};
use windows::Win32::UI::WindowsAndMessaging::{IsWindow, SW_HIDE, SW_SHOWNOACTIVATE, SetForegroundWindow, ShowWindow};

use crate::app::{hwnd_of, rect_of};
use crate::factory::{self, Rect, WindowError, WindowSpec};
use crate::osd::fit;

/// Où le menu se pose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    /// Le coin haut gauche au pointeur (clic droit) : le menu bascule de l'autre côté s'il déborde.
    Corner(i32, i32),
    /// Centré sur ce point (touche Menu ou Maj+F10 : le centre de la zone vidéo ou de l'accueil).
    Center(i32, i32),
}

impl Anchor {
    /// Le point d'ancrage, pour trouver l'écran qui le contient.
    pub fn point(self) -> (i32, i32) {
        match self {
            Anchor::Corner(x, y) | Anchor::Center(x, y) => (x, y),
        }
    }
}

/// La zone de travail d'un écran : gauche, haut, droite, bas (pixels physiques).
pub type Work = (i32, i32, i32, i32);

/// Le coin haut gauche du menu de taille `size` pour `anchor`, entièrement dans `work` (sauf si l'écran est plus petit
/// que le menu : le coin haut gauche reste alors visible).
pub fn place_in(work: Work, size: (u32, u32), anchor: Anchor) -> (i32, i32) {
    let (left, top, right, bottom) = work;
    let (width, height) = (i32::try_from(size.0).unwrap_or(i32::MAX), i32::try_from(size.1).unwrap_or(i32::MAX));
    let (mut x, mut y) = match anchor {
        Anchor::Center(cx, cy) => (cx.saturating_sub(width / 2), cy.saturating_sub(height / 2)),
        Anchor::Corner(px, py) => (
            if px.saturating_add(width) > right { px.saturating_sub(width) } else { px },
            if py.saturating_add(height) > bottom { py.saturating_sub(height) } else { py },
        ),
    };
    x = x.min(right.saturating_sub(width)).max(left);
    y = y.min(bottom.saturating_sub(height)).max(top);
    (x, y)
}

/// La zone de travail de l'écran le plus proche de `near` (barre des tâches exclue), ou `None` si le système n'en dit rien.
pub fn work_area_near(near: Rect) -> Option<Work> {
    let rect = RECT {
        left: near.0,
        top: near.1,
        right: near.0.saturating_add(i32::try_from(near.2).ok()?),
        bottom: near.1.saturating_add(i32::try_from(near.3).ok()?),
    };
    let mut info = MONITORINFO { cbSize: u32::try_from(size_of::<MONITORINFO>()).ok()?, ..Default::default() };
    // SAFETY : rectangle local, écran donné par le système, `info` locale et sa taille annoncée.
    let found = unsafe { GetMonitorInfoW(MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST), &mut info) };
    found.as_bool().then_some((info.rcWork.left, info.rcWork.top, info.rcWork.right, info.rcWork.bottom))
}

/// Ce que la fenêtre doit être : où, et visible ou non.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Wanted {
    rect: Rect,
    visible: bool,
}

pub struct MenuPopup {
    window: MenuWindow,
    wanted: Rc<Cell<Wanted>>,
    /// Ce qui a été appliqué à la fenêtre système.
    applied: Cell<Option<bool>>,
}

impl MenuPopup {
    /// Crée la fenêtre du menu au-dessus de `owner`, cachée. `on_blur` est appelé quand elle perd le premier plan
    /// (clic ailleurs, Alt+Tab) : le menu se ferme alors.
    pub fn create(owner: HWND, theme: &Theme, on_blur: impl Fn() + 'static) -> Result<MenuPopup, WindowError> {
        // SAFETY : `IsWindow` accepte n'importe quelle valeur de poignée.
        if !unsafe { IsWindow(Some(owner)) }.as_bool() {
            return Err(WindowError::Create("fenêtre propriétaire introuvable".into()));
        }
        let rect = (0, 0, 16, 16);
        let spec = WindowSpec { owner: Some(owner.0 as isize), rect: Some(rect), transparent: false };
        let window = factory::create(spec, MenuWindow::new)?;
        apply_theme_to_menu(&window, theme);
        window.show().map_err(|error| WindowError::Create(error.to_string()))?;
        let wanted = Rc::new(Cell::new(Wanted { rect, visible: false }));
        // Slint remet la fenêtre à sa taille préférée quand il veut : chaque changement de taille est comparé à ce qui est
        // demandé et corrigé, comme pour la superposition.
        window.window().on_winit_window_event({
            let wanted = Rc::clone(&wanted);
            move |window, event| {
                match event {
                    WindowEvent::Resized(_) => {
                        if let Some(hwnd) = hwnd_of(window) {
                            fit(hwnd, wanted.get().rect);
                        }
                    }
                    WindowEvent::Focused(false) if wanted.get().visible => on_blur(),
                    _ => {}
                }
                EventResult::Propagate
            }
        });
        Ok(MenuPopup { window, wanted, applied: Cell::new(None) })
    }

    pub fn window(&self) -> &MenuWindow {
        &self.window
    }

    pub fn hwnd(&self) -> Option<HWND> {
        hwnd_of(self.window.window())
    }

    /// Vrai si la fenêtre système n'a pas pu être créée (à n'interroger qu'après une erreur de la boucle).
    pub fn has_failed(&self) -> bool {
        self.hwnd().is_none()
    }

    pub fn set_theme(&self, theme: &Theme) {
        apply_theme_to_menu(&self.window, theme);
    }

    /// Les lignes et la ligne sélectionnée (`kind` est le nom de l'action : le texte vient de la fenêtre).
    pub fn set_content(&self, menu: &ContextMenu) {
        let rows: Vec<MenuRow> = menu
            .items()
            .iter()
            .map(|item| MenuRow {
                kind: item.kind().into(),
                shortcut: item.shortcut.as_str().into(),
                checked: item.checked,
                unavailable: item.unavailable,
                label: item.label.as_str().into(),
                reason: item
                    .reason
                    .map(|reason| reason.id())
                    .or(item.subtitle_reason.map(|reason| reason.id()))
                    .unwrap_or("")
                    .into(),
                detail: item.detail.as_str().into(),
                badge_default: item.badges.default,
                badge_forced: item.badges.forced,
                badge_sdh: item.badges.hearing_impaired,
                badge_preferred: item.badges.preferred,
                adapted: item.adapted,
            })
            .collect();
        // Les intitulés du début et la mention « sans effet sur ce fichier » sont longs : même largeur que les pastilles.
        self.window.set_with_badges(matches!(menu.level(), MenuLevel::Subtitles | MenuLevel::Intro | MenuLevel::Audio));
        set_menu_rows(&self.window, rows);
        self.set_selected(menu.selected());
    }

    pub fn set_selected(&self, index: usize) {
        self.window.set_selected(i32::try_from(index).unwrap_or(0));
    }

    /// La hauteur de la zone de travail (pixels physiques) : les lignes se serrent pour que le menu y tienne.
    pub fn set_available_height(&self, physical: i32, scale: f32) {
        self.window.set_available_height(physical as f32 / scale);
    }

    /// La taille voulue en pixels physiques, pour l'échelle `scale` de l'écran (la fenêtre la donne en pixels logiques).
    pub fn physical_size(&self, scale: f32) -> (u32, u32) {
        let to_physical = |logical: f32| (logical * scale).ceil().max(1.0) as u32;
        (to_physical(self.window.get_content_width()), to_physical(self.window.get_content_height()))
    }

    /// Place la fenêtre sur `rect` et la montre (sans activation) ou la cache. Vrai si c'est fait ; faux si la fenêtre
    /// système n'existe pas encore (la demande est gardée, [`MenuPopup::settle`] la termine).
    pub fn place(&self, rect: Rect, visible: bool) -> bool {
        self.wanted.set(Wanted { rect, visible });
        self.settle()
    }

    pub fn settle(&self) -> bool {
        let Some(hwnd) = self.hwnd() else { return false };
        let wanted = self.wanted.get();
        fit(hwnd, wanted.rect);
        if self.applied.get() != Some(wanted.visible) {
            // SAFETY : fenêtre du menu, vivante, de ce processus ; `SW_SHOWNOACTIVATE` ne vole pas le focus.
            let _ = unsafe { ShowWindow(hwnd, if wanted.visible { SW_SHOWNOACTIVATE } else { SW_HIDE }) };
        }
        self.applied.set(Some(wanted.visible));
        true
    }

    /// Le menu prend le premier plan (et donc le clavier) : à n'appeler que sur un geste de l'utilisateur dans ce processus.
    pub fn take_foreground(&self) {
        if let Some(hwnd) = self.hwnd() {
            // SAFETY : fenêtre du menu, vivante ; l'utilisateur vient d'agir dans ce processus.
            let _ = unsafe { SetForegroundWindow(hwnd) };
            self.window.invoke_take_focus();
        }
    }

    pub fn hide(&self) {
        let wanted = self.wanted.get();
        self.place(wanted.rect, false);
    }

    pub fn is_visible_wanted(&self) -> bool {
        self.wanted.get().visible
    }

    /// Le rectangle où la fenêtre est vraiment, lu sur le système.
    pub fn screen_rect(&self) -> Option<Rect> {
        self.hwnd().map(rect_of)
    }
}

impl Drop for MenuPopup {
    fn drop(&mut self) {
        // Pas de `hide()` de Slint (styles perdus) : la fenêtre est détruite avec le composant.
        let _ = self.window.hide();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORK: Work = (0, 0, 1920, 1040);
    const SIZE: (u32, u32) = (360, 180);

    #[test]
    fn given_room_when_the_corner_is_the_pointer_then_the_menu_opens_there() {
        assert_eq!(place_in(WORK, SIZE, Anchor::Corner(100, 200)), (100, 200));
    }

    #[test]
    fn given_the_pointer_near_the_right_or_bottom_edge_when_placing_then_the_menu_flips_to_the_other_side() {
        assert_eq!(place_in(WORK, SIZE, Anchor::Corner(1900, 200)), (1540, 200));
        assert_eq!(place_in(WORK, SIZE, Anchor::Corner(100, 1030)), (100, 850));
        assert_eq!(place_in(WORK, SIZE, Anchor::Corner(1919, 1039)), (1559, 859));
    }

    #[test]
    fn given_a_center_when_placing_then_the_menu_is_centered_and_kept_inside() {
        assert_eq!(place_in(WORK, SIZE, Anchor::Center(960, 520)), (780, 430));
        assert_eq!(place_in(WORK, SIZE, Anchor::Center(10, 10)), (0, 0));
        assert_eq!(place_in(WORK, SIZE, Anchor::Center(1915, 1035)), (1560, 860));
    }

    #[test]
    fn given_a_second_monitor_with_a_negative_origin_when_placing_then_the_menu_stays_on_it() {
        let work = (-1920, 0, 0, 1040);
        assert_eq!(place_in(work, SIZE, Anchor::Corner(-10, 300)), (-370, 300));
        assert_eq!(place_in(work, SIZE, Anchor::Corner(-1919, 300)), (-1919, 300));
    }

    #[test]
    fn given_a_screen_smaller_than_the_menu_when_placing_then_the_top_left_corner_stays_visible() {
        assert_eq!(place_in((0, 0, 200, 100), SIZE, Anchor::Corner(150, 50)), (0, 0));
        assert_eq!(place_in((0, 0, 200, 100), SIZE, Anchor::Center(100, 50)), (0, 0));
    }
}
