//! La fenêtre de superposition des retours à l'écran (sous-lot 2.8, critères C61 à C65) : une fenêtre Slint possédée par
//! la fenêtre du lecteur, à fond transparent, posée sur la zone de la vidéo, qui ne prend jamais le focus et que le clic
//! traverse. Elle suit les conditions du spike S73 (`spikes/s73-superposition-transparente/RAPPORT.md`, GO sous six
//! conditions) :
//!
//! 1. fond transparent demandé à winit par la fabrique ([`WindowSpec::transparent`]) ;
//! 2. clic traversant par `set_cursor_hittest(false)`, posé **après** la création de la fenêtre système ;
//! 3. masquée et remontrée par `ShowWindow` (`SW_HIDE`, `SW_SHOWNOACTIVATE`), jamais par `hide()` et `show()` de Slint ;
//! 4. recalée sur la fenêtre fille de la vidéo à chaque changement de sa place (l'appelant donne le rectangle) ;
//! 5. un échec de création arrive dans la boucle d'événements, que l'appelant relance ([`crate::factory::run_resilient`]) ;
//! 6. pas de plein écran exclusif : le lecteur n'en a pas, la superposition resterait sinon invisible.
//!
//! Ce module ne décide ni du texte ni de la durée (`utsushi_ui::osd`) : il montre, cache et place.
#![allow(unsafe_code)]

use std::cell::Cell;
use std::rc::Rc;

use slint::ComponentHandle;
use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
use utsushi_ui::osd::OsdMessage;
use utsushi_ui::theme::Theme;
use utsushi_ui::{OsdWindow, SubtitleStyleView, apply_theme_to_osd};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    IsWindow, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, ShowWindow,
};

use crate::app::{hwnd_of, rect_of};
use crate::factory::{self, Rect, WindowError, WindowSpec};

/// Pose la fenêtre sur `rect` si elle n'y est pas déjà (ce que le système en dit, jamais une mémoire de la dernière
/// pose : Slint peut avoir changé la taille depuis). Ni activation ni changement d'ordre Z.
pub(crate) fn fit(hwnd: HWND, rect: Rect) {
    if rect_of(hwnd) == rect {
        return;
    }
    let (x, y, width, height) = rect;
    // SAFETY : fenêtre de la superposition, vivante, de ce processus.
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            None,
            x,
            y,
            i32::try_from(width).unwrap_or(i32::MAX),
            i32::try_from(height).unwrap_or(i32::MAX),
            SWP_NOACTIVATE | SWP_NOZORDER,
        )
    };
}

/// Ce que la fenêtre doit être : où, et visible ou non. Appliqué dès que la fenêtre système existe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Wanted {
    rect: Rect,
    visible: bool,
}

pub struct Overlay {
    window: OsdWindow,
    wanted: Rc<Cell<Wanted>>,
    /// Ce qui a été appliqué à la fenêtre système (rien n'est refait si rien n'a changé).
    applied: Cell<Option<Wanted>>,
    click_through: Cell<bool>,
}

impl Overlay {
    /// Crée la fenêtre de superposition au-dessus de `owner`, sur `rect` (pixels physiques), sans l'activer.
    ///
    /// Refusé sans rien créer si le propriétaire n'existe plus ou si le rectangle est vide : c'est le cas que le spike a
    /// vu échouer **dans la boucle**, et que ce contrôle évite. Un autre échec se voit plus tard (voir [`Overlay::has_failed`]).
    pub fn create(owner: HWND, rect: Rect, theme: &Theme) -> Result<Overlay, WindowError> {
        // SAFETY : `IsWindow` accepte n'importe quelle valeur de poignée.
        if !unsafe { IsWindow(Some(owner)) }.as_bool() {
            return Err(WindowError::Create("fenêtre propriétaire introuvable".into()));
        }
        if rect.2 == 0 || rect.3 == 0 {
            return Err(WindowError::Create("zone vidéo vide".into()));
        }
        let spec = WindowSpec { owner: Some(owner.0 as isize), rect: Some(rect), transparent: true };
        let window = factory::create(spec, OsdWindow::new)?;
        apply_theme_to_osd(&window, theme);
        window.show().map_err(|error| WindowError::Create(error.to_string()))?;
        let wanted = Rc::new(Cell::new(Wanted { rect, visible: false }));
        // Slint remet la fenêtre à sa taille préférée (640 x 360) au moment qui lui convient, parfois après notre pose :
        // chaque changement de taille est donc comparé à ce qui est demandé et corrigé (C61), sans attendre une durée.
        window.window().on_winit_window_event({
            let wanted = Rc::clone(&wanted);
            move |window, event| {
                if matches!(event, WindowEvent::Resized(_))
                    && let Some(hwnd) = hwnd_of(window)
                {
                    fit(hwnd, wanted.get().rect);
                }
                EventResult::Propagate
            }
        });
        Ok(Overlay { window, wanted, applied: Cell::new(None), click_through: Cell::new(false) })
    }

    /// La fenêtre système, une fois créée : elle n'existe qu'après un tour de la boucle d'événements.
    pub fn hwnd(&self) -> Option<HWND> {
        hwnd_of(self.window.window())
    }

    /// Vrai si la fenêtre système n'a pas pu être créée. À n'interroger qu'**après** une erreur de la boucle : avant le
    /// premier tour, l'absence de poignée est normale.
    pub fn has_failed(&self) -> bool {
        self.hwnd().is_none()
    }

    pub fn set_theme(&self, theme: &Theme) {
        apply_theme_to_osd(&self.window, theme);
    }

    /// Le retour à montrer, ou rien. Le texte se compose dans la fenêtre (`Texts.osd`), dans la langue courante.
    pub fn set_message(&self, message: Option<OsdMessage>) {
        self.window.set_kind(message.as_ref().map_or("", OsdMessage::kind).into());
        self.window.set_requested(message.as_ref().map_or(0, OsdMessage::requested));
        self.window.set_amount(message.as_ref().map_or(0, OsdMessage::amount));
        self.window.set_detail(message.as_ref().map_or("", OsdMessage::detail).into());
    }

    /// Le sous-titre courant (texte brut, jamais interprété), ou rien. Le texte est posé tel quel dans la fenêtre.
    pub fn set_subtitle(&self, text: Option<&str>) {
        self.window.set_subtitle(text.unwrap_or("").into());
    }

    /// Le style du sous-titre texte (taille, couleurs, fond, position, marge) choisi par l'utilisateur (lot ST.12).
    pub fn set_subtitle_style(&self, style: SubtitleStyleView) {
        self.window.set_subtitle_style(style);
    }

    /// Place la fenêtre sur `rect` et la montre (sans activation) ou la cache. Vrai si la fenêtre système existe et que
    /// c'est fait ; faux si elle n'existe pas encore : la demande est gardée et [`Overlay::settle`] la termine.
    pub fn place(&self, rect: Rect, visible: bool) -> bool {
        self.wanted.set(Wanted { rect, visible });
        self.settle()
    }

    /// Applique ce qui a été demandé dès que la fenêtre système existe. Vrai quand c'est fait.
    pub fn settle(&self) -> bool {
        let Some(hwnd) = self.hwnd() else { return false };
        self.make_click_through();
        let wanted = self.wanted.get();
        let applied = self.applied.get();
        fit(hwnd, wanted.rect);
        if applied.map(|a| a.visible) != Some(wanted.visible) {
            // SAFETY : même fenêtre ; `SW_SHOWNOACTIVATE` ne donne jamais le focus clavier (condition 3 du spike).
            let _ = unsafe { ShowWindow(hwnd, if wanted.visible { SW_SHOWNOACTIVATE } else { SW_HIDE }) };
        }
        self.applied.set(Some(wanted));
        true
    }

    /// Le clic traverse la superposition jusqu'à la fenêtre du lecteur (C64). Posé une seule fois, après la création de
    /// la fenêtre système.
    fn make_click_through(&self) {
        if self.click_through.get() {
            return;
        }
        let done = self.window.window().with_winit_window(|w| w.set_cursor_hittest(false).is_ok());
        self.click_through.set(done == Some(true));
    }

    /// Cache la fenêtre (retour échu, plus de vidéo). Sans effet tant que la fenêtre système n'existe pas.
    pub fn hide(&self) {
        let wanted = self.wanted.get();
        self.place(wanted.rect, false);
    }

    pub fn is_visible_wanted(&self) -> bool {
        self.wanted.get().visible
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        // Pas de `hide()` de Slint (styles perdus, condition 3) : la fenêtre est détruite avec le composant.
        let _ = self.window.hide();
    }
}
