//! Fenêtre flottante « À propos » (lot A1) : fenêtre Slint possédée par la fenêtre du lecteur, comme « Raccourcis
//! clavier » (`shortcuts_window.rs`). Son contenu et ses gestes sont ceux de `utsushi_ui::about` : ouvrir la fenêtre ne
//! lance aucun programme et n'ouvre aucune connexion.
#![allow(unsafe_code)]

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use slint::ComponentHandle;
use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
use utsushi_ui::about::{self, AboutHost, AboutNotice};
use utsushi_ui::theme::Theme;
use utsushi_ui::{AboutWindow, apply_theme_to_about};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{IsWindow, SW_HIDE, SW_SHOWNOACTIVATE, SetForegroundWindow, ShowWindow};

use crate::app::hwnd_of;
use crate::factory::{self, Rect, WindowError, WindowSpec};
use crate::osd::fit;
use crate::properties_window::copy_text_to_clipboard;

/// Ce que la fenêtre demande à Windows : le presse-papiers et le fichier installé à côté du programme.
struct System {
    owner: HWND,
}

impl AboutHost for System {
    fn copy(&self, text: &str) -> bool {
        copy_text_to_clipboard(self.owner, text).is_ok()
    }

    fn licenses(&self) -> Option<PathBuf> {
        about::licenses_beside(&std::env::current_exe().ok()?)
    }
}

pub struct AboutPopup {
    window: AboutWindow,
    /// Rectangle voulu tant que la fenêtre est ouverte ; `None` : fermée.
    wanted: Rc<Cell<Option<Rect>>>,
    shown: Cell<bool>,
}

impl AboutPopup {
    /// Crée la fenêtre au-dessus de `owner`, cachée ; `close` est appelé par son bouton et par Échap.
    pub fn create(owner: HWND, theme: &Theme, close: impl Fn() + 'static) -> Result<AboutPopup, WindowError> {
        // SAFETY : `IsWindow` accepte n'importe quelle valeur de poignée.
        if !unsafe { IsWindow(Some(owner)) }.as_bool() {
            return Err(WindowError::Create("fenêtre propriétaire introuvable".into()));
        }
        let spec = WindowSpec { owner: Some(owner.0 as isize), rect: Some((0, 0, 600, 520)), transparent: false };
        let window = factory::create(spec, AboutWindow::new)?;
        apply_theme_to_about(&window, theme);
        about::wire(&window, Rc::new(System { owner }), close);
        window.show().map_err(|error| WindowError::Create(error.to_string()))?;
        let wanted = Rc::new(Cell::new(None));
        window.window().on_winit_window_event({
            let wanted = Rc::clone(&wanted);
            move |window, event| {
                if let WindowEvent::Resized(_) = event
                    && let (Some(hwnd), Some(rect)) = (hwnd_of(window), wanted.get())
                {
                    fit(hwnd, rect);
                }
                EventResult::Propagate
            }
        });
        Ok(AboutPopup { window, wanted, shown: Cell::new(false) })
    }

    fn hwnd(&self) -> Option<HWND> {
        hwnd_of(self.window.window())
    }

    pub fn has_failed(&self) -> bool {
        self.hwnd().is_none()
    }

    pub fn is_open(&self) -> bool {
        self.wanted.get().is_some()
    }

    pub fn set_theme(&self, theme: &Theme) {
        apply_theme_to_about(&self.window, theme);
    }

    /// Demande l'ouverture à `rect` : liste repliée et aucun ancien message.
    pub fn open(&self, rect: Rect) {
        self.window.set_notice(AboutNotice::None.code());
        self.window.set_components_open(false);
        self.wanted.set(Some(rect));
        self.shown.set(false);
    }

    /// Pose et montre la fenêtre, puis lui donne le clavier ; faux tant que sa fenêtre système n'existe pas.
    pub fn settle(&self) -> bool {
        let (Some(hwnd), Some(rect)) = (self.hwnd(), self.wanted.get()) else { return false };
        fit(hwnd, rect);
        if !self.shown.replace(true) {
            // SAFETY : fenêtre « À propos », vivante, de ce processus ; l'utilisateur vient de la demander.
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                let _ = SetForegroundWindow(hwnd);
            }
            self.window.invoke_take_focus();
        }
        true
    }

    pub fn hide(&self) {
        self.wanted.set(None);
        if let Some(hwnd) = self.hwnd() {
            // SAFETY : fenêtre « À propos », vivante, de ce processus.
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        }
    }
}
