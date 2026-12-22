//! Fenetre Proprietes (lot T2) : construction depuis [`ProbeInfo`] existant (sans re-sonder),
//! copie en texte brut via l'API Win32 du presse-papiers, et fenetre Slint **possedee** (`WS_POPUP`)
//! restant au-dessus de la video fille DX12, y compris en plein ecran.
//!
//! Sur le modele de `menu_window.rs` : creee sans activation via [`factory::create`], posee et montree
//! par Win32 (`ShowWindow`, jamais `hide()` de Slint pour la masquer), jetee si sa creation echoue.
#![allow(unsafe_code)]

use std::cell::Cell;
use std::rc::Rc;

use slint::ComponentHandle;
use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
use utsushi_ui::properties::FileProperties;
use utsushi_ui::theme::Theme;
use utsushi_ui::{PropertiesWindow, apply_theme_to_properties};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::UI::WindowsAndMessaging::{IsWindow, SW_HIDE, SW_SHOWNOACTIVATE, SetForegroundWindow, ShowWindow};

use crate::app::hwnd_of;
use crate::factory::{self, Rect, WindowError, WindowSpec};
use crate::menu_window::{Anchor, place_in, work_area_near};
use crate::osd::fit;
use crate::panels;

/// Erreur de copie dans le presse-papiers Windows (aucune donnee personnelle ni contenu du texte).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardError {
    OpenFailed,
    EmptyFailed,
    AllocFailed,
    LockFailed,
    SetFailed,
}

/// Format Windows `CF_UNICODETEXT` (texte UTF-16LE termine par NUL).
const CF_UNICODETEXT: u32 = 13;

/// Copie `text` en texte brut UTF-16 dans le presse-papiers Windows, sans nouvelle dependance.
pub fn copy_text_to_clipboard(owner: HWND, text: &str) -> Result<(), ClipboardError> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let byte_len = wide.len().saturating_mul(size_of::<u16>());

    // SAFETY : `owner` est une fenetre valide ou nulle (acceptee par Win32).
    if unsafe { OpenClipboard(Some(owner)) }.is_err() {
        return Err(ClipboardError::OpenFailed);
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            // SAFETY : le presse-papiers a ete ouvert avec succes juste avant.
            let _ = unsafe { CloseClipboard() };
        }
    }
    let _guard = Guard;

    // SAFETY : presse-papiers ouvert par ce fil.
    if unsafe { EmptyClipboard() }.is_err() {
        return Err(ClipboardError::EmptyFailed);
    }

    // SAFETY : allocation de `byte_len` octets mobiles pour le presse-papiers.
    let mem: HGLOBAL = unsafe { GlobalAlloc(GMEM_MOVEABLE, byte_len) }.map_err(|_| ClipboardError::AllocFailed)?;
    // SAFETY : verrouillage du bloc memoire tout juste alloue.
    let ptr = unsafe { GlobalLock(mem) };
    if ptr.is_null() {
        // SAFETY : `SetClipboardData` n'a pas pris possession de `mem`.
        let _ = unsafe { GlobalFree(Some(mem)) };
        return Err(ClipboardError::LockFailed);
    }
    // SAFETY : `ptr` est valide pour `byte_len` octets et ne chevauche pas `wide`.
    unsafe {
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr.cast::<u16>(), wide.len());
        let _ = GlobalUnlock(mem);
    }

    // SAFETY : presse-papiers ouvert ; en cas de succes, Windows devient proprietaire de `mem`.
    if unsafe { SetClipboardData(CF_UNICODETEXT, Some(HANDLE(mem.0))) }.is_err() {
        // SAFETY : `SetClipboardData` a echoue, nous liberons donc `mem`.
        let _ = unsafe { GlobalFree(Some(mem)) };
        return Err(ClipboardError::SetFailed);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Wanted {
    rect: Rect,
    visible: bool,
}

/// Fenetre Slint possedee affichant les proprietes d'un fichier au-dessus de la video DX12.
pub struct PropertiesPopup {
    window: PropertiesWindow,
    wanted: Rc<Cell<Wanted>>,
    applied: Cell<Option<bool>>,
}

impl PropertiesPopup {
    pub fn create(owner: HWND, theme: &Theme) -> Result<PropertiesPopup, WindowError> {
        // SAFETY : `IsWindow` accepte n'importe quelle valeur de poignee.
        if !unsafe { IsWindow(Some(owner)) }.as_bool() {
            return Err(WindowError::Create("fenetre proprietaire introuvable".into()));
        }
        let rect = (0, 0, 16, 16);
        let spec = WindowSpec { owner: Some(owner.0 as isize), rect: Some(rect), transparent: false };
        let window = factory::create(spec, PropertiesWindow::new)?;
        apply_theme_to_properties(&window, theme);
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
        Ok(PropertiesPopup { window, wanted, applied: Cell::new(None) })
    }

    pub fn window(&self) -> &PropertiesWindow {
        &self.window
    }

    pub fn hwnd(&self) -> Option<HWND> {
        hwnd_of(self.window.window())
    }

    pub fn has_failed(&self) -> bool {
        self.hwnd().is_none()
    }

    pub fn set_theme(&self, theme: &Theme) {
        apply_theme_to_properties(&self.window, theme);
    }

    /// Met a jour le contenu affiche (`None` affiche « Aucun fichier ouvert » sans plantage).
    pub fn set_content(&self, props: Option<&FileProperties>) {
        panels::show_properties(&self.window, props);
    }

    pub fn set_copy_state(&self, state: i32) {
        self.window.set_copy_state(state);
    }

    pub fn physical_size(&self, scale: f32) -> (u32, u32) {
        let to_physical = |logical: f32| (logical * scale).ceil().max(1.0) as u32;
        (to_physical(self.window.get_content_width()), to_physical(self.window.get_content_height()))
    }

    /// Place et affiche la fenetre centree sur `owner_rect`, bornee a la zone de travail de l'ecran.
    pub fn show_centered(&self, owner_rect: Rect, scale: f32) -> bool {
        let size = self.physical_size(scale);
        let center_x = owner_rect.0.saturating_add(i32::try_from(owner_rect.2 / 2).unwrap_or(0));
        let center_y = owner_rect.1.saturating_add(i32::try_from(owner_rect.3 / 2).unwrap_or(0));
        let work = work_area_near(owner_rect).unwrap_or((
            owner_rect.0,
            owner_rect.1,
            owner_rect.0.saturating_add(i32::try_from(owner_rect.2).unwrap_or(i32::MAX)),
            owner_rect.1.saturating_add(i32::try_from(owner_rect.3).unwrap_or(i32::MAX)),
        ));
        let (x, y) = place_in(work, size, Anchor::Center(center_x, center_y));
        self.wanted.set(Wanted { rect: (x, y, size.0, size.1), visible: true });
        self.settle()
    }

    pub fn settle(&self) -> bool {
        let Some(hwnd) = self.hwnd() else { return false };
        let wanted = self.wanted.get();
        fit(hwnd, wanted.rect);
        if self.applied.get() != Some(wanted.visible) {
            // SAFETY : fenetre possedee vivante de ce processus.
            let _ = unsafe { ShowWindow(hwnd, if wanted.visible { SW_SHOWNOACTIVATE } else { SW_HIDE }) };
        }
        self.applied.set(Some(wanted.visible));
        true
    }

    pub fn take_foreground(&self) {
        if let Some(hwnd) = self.hwnd() {
            // SAFETY : fenetre possedee vivante ; geste explicite de l'utilisateur dans ce processus.
            let _ = unsafe { SetForegroundWindow(hwnd) };
            self.window.invoke_take_focus();
        }
    }

    pub fn hide(&self) {
        let wanted = self.wanted.get();
        self.wanted.set(Wanted { rect: wanted.rect, visible: false });
        self.settle();
    }

    pub fn is_visible_wanted(&self) -> bool {
        self.wanted.get().visible
    }
}

impl Drop for PropertiesPopup {
    fn drop(&mut self) {
        let _ = self.window.hide();
    }
}
