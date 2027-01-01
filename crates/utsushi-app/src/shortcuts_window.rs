//! Fenêtres flottantes possédées par la fenêtre du lecteur : « Raccourcis clavier » et « Égaliseur ».
//!
//! La vidéo est une fenêtre fille DX12 posée au-dessus de la scène Slint (`docs/SUPERPOSITION.md`) : une fenêtre
//! possédée reste au-dessus de son propriétaire et de ses enfants, y compris en plein écran. La lecture continue
//! derrière, sans pause. Le contenu vient de `utsushi_ui::shortcuts::entries_from_table`.
#![allow(unsafe_code)]

use std::cell::Cell;
use std::rc::Rc;

use slint::ComponentHandle;
use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
use utsushi_ui::actions::ActionTable;
use utsushi_ui::shortcuts::entries_from_table;
use utsushi_ui::theme::Theme;
use utsushi_ui::{EqualizerWindow, ShortcutsWindow, apply_theme_to_equalizer, apply_theme_to_shortcuts};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{IsWindow, SW_HIDE, SW_SHOWNOACTIVATE, SetForegroundWindow, ShowWindow};

use crate::app::hwnd_of;
use crate::factory::{self, Rect, WindowError, WindowSpec};
use crate::menu_window::{Anchor, Work, place_in};
use crate::osd::fit;
use crate::panels;

/// Largeur et hauteur logiques cibles du panneau (bornées à la zone de travail de l'écran).
const LOGICAL_WIDTH: f32 = 600.0;
const LOGICAL_HEIGHT: f32 = 520.0;
const SCREEN_MARGIN: u32 = 40;

/// Calcule le rectangle physique centré sur `owner_rect` et borné dans `work`.
pub fn centered_rect(owner_rect: Rect, work: Work, scale: f32) -> Rect {
    let max_w = u32::try_from(work.2.saturating_sub(work.0)).unwrap_or(600).saturating_sub(SCREEN_MARGIN).max(200);
    let max_h = u32::try_from(work.3.saturating_sub(work.1)).unwrap_or(520).saturating_sub(SCREEN_MARGIN).max(200);
    let w = ((LOGICAL_WIDTH * scale).ceil().max(1.0) as u32).min(max_w);
    let h = ((LOGICAL_HEIGHT * scale).ceil().max(1.0) as u32).min(max_h);
    let cx = owner_rect.0.saturating_add(i32::try_from(owner_rect.2 / 2).unwrap_or(0));
    let cy = owner_rect.1.saturating_add(i32::try_from(owner_rect.3 / 2).unwrap_or(0));
    let (x, y) = place_in(work, (w, h), Anchor::Center(cx, cy));
    (x, y, w, h)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Wanted {
    rect: Rect,
    visible: bool,
}

/// Ce qu'une fenêtre flottante sait faire d'elle-même.
pub trait PopupContent: ComponentHandle + 'static {
    fn theme(&self, theme: &Theme);
    fn focus_first(&self);
}

impl PopupContent for ShortcutsWindow {
    fn theme(&self, theme: &Theme) {
        apply_theme_to_shortcuts(self, theme);
    }
    fn focus_first(&self) {
        self.invoke_take_focus();
    }
}

impl PopupContent for EqualizerWindow {
    fn theme(&self, theme: &Theme) {
        apply_theme_to_equalizer(self, theme);
    }
    fn focus_first(&self) {
        self.invoke_take_focus();
    }
}

pub type ShortcutsPopup = Popup<ShortcutsWindow>;
pub type EqualizerPopup = Popup<EqualizerWindow>;

pub struct Popup<W: PopupContent> {
    window: W,
    wanted: Rc<Cell<Wanted>>,
    applied: Cell<Option<bool>>,
}

impl ShortcutsPopup {
    /// Crée la fenêtre des raccourcis au-dessus de `owner`, cachée.
    pub fn create(owner: HWND, theme: &Theme, table: &ActionTable) -> Result<ShortcutsPopup, WindowError> {
        let popup = Popup::owned_by(owner, theme, ShortcutsWindow::new)?;
        panels::show_shortcuts(&popup.window, entries_from_table(table));
        Ok(popup)
    }
}

impl EqualizerPopup {
    /// Crée la fenêtre de l'égaliseur au-dessus de `owner`, cachée.
    pub fn create_equalizer(owner: HWND, theme: &Theme) -> Result<EqualizerPopup, WindowError> {
        Popup::owned_by(owner, theme, EqualizerWindow::new)
    }
}

impl<W: PopupContent> Popup<W> {
    fn owned_by(
        owner: HWND,
        theme: &Theme,
        build: impl FnOnce() -> Result<W, slint::PlatformError>,
    ) -> Result<Self, WindowError> {
        // SAFETY : `IsWindow` accepte n'importe quelle valeur de poignée.
        if !unsafe { IsWindow(Some(owner)) }.as_bool() {
            return Err(WindowError::Create("fenêtre propriétaire introuvable".into()));
        }
        let rect = (0, 0, 600, 520);
        let spec = WindowSpec { owner: Some(owner.0 as isize), rect: Some(rect), transparent: false };
        let window = factory::create(spec, build)?;
        window.theme(theme);
        window.show().map_err(|error| WindowError::Create(error.to_string()))?;
        let wanted = Rc::new(Cell::new(Wanted { rect, visible: false }));
        window.window().on_winit_window_event({
            let wanted = Rc::clone(&wanted);
            move |window, event| {
                if let WindowEvent::Resized(_) = event
                    && let Some(hwnd) = hwnd_of(window)
                {
                    fit(hwnd, wanted.get().rect);
                }
                EventResult::Propagate
            }
        });
        Ok(Popup { window, wanted, applied: Cell::new(None) })
    }

    pub fn window(&self) -> &W {
        &self.window
    }

    pub fn hwnd(&self) -> Option<HWND> {
        hwnd_of(self.window.window())
    }

    pub fn has_failed(&self) -> bool {
        self.hwnd().is_none()
    }

    pub fn set_theme(&self, theme: &Theme) {
        self.window.theme(theme);
    }

    pub fn place(&self, rect: Rect, visible: bool) -> bool {
        self.wanted.set(Wanted { rect, visible });
        self.settle()
    }

    pub fn settle(&self) -> bool {
        let Some(hwnd) = self.hwnd() else { return false };
        let wanted = self.wanted.get();
        fit(hwnd, wanted.rect);
        if self.applied.get() != Some(wanted.visible) {
            // SAFETY : fenêtre des raccourcis, vivante, de ce processus.
            let _ = unsafe { ShowWindow(hwnd, if wanted.visible { SW_SHOWNOACTIVATE } else { SW_HIDE }) };
        }
        self.applied.set(Some(wanted.visible));
        true
    }

    pub fn take_foreground(&self) {
        if let Some(hwnd) = self.hwnd() {
            // SAFETY : fenêtre des raccourcis, vivante ; l'utilisateur vient d'agir dans ce processus.
            let _ = unsafe { SetForegroundWindow(hwnd) };
            self.window.focus_first();
        }
    }

    pub fn hide(&self) {
        let mut wanted = self.wanted.get();
        wanted.visible = false;
        self.wanted.set(wanted);
        if let Some(hwnd) = self.hwnd() {
            // SAFETY : fenêtre des raccourcis, vivante, de ce processus.
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
            self.applied.set(Some(false));
        }
    }
}
