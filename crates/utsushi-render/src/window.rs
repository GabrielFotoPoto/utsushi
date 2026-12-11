//! Fenêtre fille Win32 qui porte la surface wgpu de la vidéo (D1, option b). Classe système `STATIC` : aucune
//! procédure de fenêtre à écrire, et la souris la traverse (`HTTRANSPARENT`), donc l'interface qui la
//! recouvre garde ses clics (mesuré par `spikes/s4-composition`). Une fenêtre fille se dessine toujours
//! au-dessus de la scène de la fenêtre parente : rien de l'interface ne se superpose à la vidéo en fenêtre ;
//! en plein écran, la barre passe par une fenêtre possédée (C37, `docs/RENDU.md`).
#![allow(unsafe_code)]

use crate::error::RenderError;
use crate::geometry::PhysicalRect;
use std::marker::PhantomData;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, WINDOW_EX_STYLE, WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

/// Fenêtre fille de la vidéo. Se crée, se place et se détruit sur le fil de la fenêtre parente (celui de
/// l'interface) : le type n'est donc pas `Send`. Le fil de rendu ne reçoit que [`VideoWindow::hwnd`].
pub struct VideoWindow {
    hwnd: HWND,
    _not_send: PhantomData<*const ()>,
}

impl VideoWindow {
    /// `parent` : HWND de la fenêtre du lecteur (entier, tel que le donne `raw-window-handle`).
    pub fn create(parent: isize) -> Result<VideoWindow, RenderError> {
        // SAFETY : classe système `STATIC` ; `parent` est un HWND fourni par l'appelant, qui répond de sa
        // validité (un HWND invalide fait échouer la création, sans autre effet).
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                None,
                WS_CHILD | WS_VISIBLE,
                0,
                0,
                16,
                16,
                Some(HWND(parent as *mut _)),
                None,
                None,
                None,
            )
        }
        .map_err(|e| RenderError::Gpu(format!("fenêtre de la vidéo : {e}")))?;
        Ok(VideoWindow { hwnd, _not_send: PhantomData })
    }

    /// HWND à confier à [`crate::Renderer::new`] (cible fenêtre). La fenêtre doit survivre au rendu.
    pub fn hwnd(&self) -> isize {
        self.hwnd.0 as isize
    }

    /// Place la fenêtre sur la zone vidéo, en pixels physiques de la fenêtre parente. Sans activation :
    /// le focus clavier ne bouge pas.
    pub fn place(&self, rect: PhysicalRect) -> Result<(), RenderError> {
        let to_i32 = |v: u32| i32::try_from(v).unwrap_or(i32::MAX);
        // SAFETY : `self.hwnd` est notre fenêtre, créée sur ce fil et détruite seulement dans `Drop`.
        unsafe {
            SetWindowPos(
                self.hwnd,
                None,
                rect.x,
                rect.y,
                to_i32(rect.width),
                to_i32(rect.height),
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
        }
        .map_err(|e| RenderError::Gpu(format!("placement de la vidéo : {e}")))
    }
}

impl Drop for VideoWindow {
    fn drop(&mut self) {
        // SAFETY : fenêtre à nous. L'échec (autre fil, parent déjà détruit, qui détruit ses filles) est sans suite.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
