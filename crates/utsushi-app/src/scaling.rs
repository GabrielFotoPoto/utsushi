//! Mesure et pose de la fenêtre pour les tailles en pourcentage de la vidéo (lot Z2). Le calcul est dans
//! [`window_scale`](crate::window_scale) ; ici, seulement les appels au système.
#![allow(unsafe_code)]

use std::mem::size_of;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowPlacement, GetWindowRect, IsZoomed, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER,
    SetWindowPlacement, SetWindowPos, WINDOWPLACEMENT,
};

use crate::factory::Rect;
use crate::placement::{self, Monitor};
use crate::window_scale::Window;

/// Ce que la fenêtre ajoute autour de la zone vidéo quand elle n'est pas en plein écran, et sa place normale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shape {
    /// Rectangle de la fenêtre dans son état normal (celui où elle reviendrait si elle est agrandie).
    rect: Rect,
    /// Cadre et barre de titre de Windows.
    frame: (u32, u32),
    /// Barres, liste de lecture et messages autour de la vidéo.
    layout: (u32, u32),
}

impl Shape {
    /// `None` : mesure impossible, ou zone vidéo pas encore placée.
    pub fn measure(main: HWND, video: HWND) -> Option<Shape> {
        let (mut window, mut zone, mut client) = (RECT::default(), RECT::default(), RECT::default());
        // SAFETY : fenêtres vivantes de ce processus ; les `RECT` sont locaux.
        unsafe {
            GetWindowRect(main, &mut window).ok()?;
            GetWindowRect(video, &mut zone).ok()?;
            GetClientRect(main, &mut client).ok()?;
        }
        let (window, zone, client) = (rect_of(window), rect_of(zone), rect_of(client));
        if zone.2 == 0 || zone.3 == 0 {
            return None;
        }
        let rect = if zoomed(main) { restored(main)? } else { window };
        Some(Shape {
            rect,
            frame: (window.2.checked_sub(client.2)?, window.3.checked_sub(client.3)?),
            layout: (client.2.checked_sub(zone.2)?, client.3.checked_sub(zone.3)?),
        })
    }

    /// La fenêtre à donner au calcul, sur l'écran qui porte `main`.
    pub fn window(self, main: HWND) -> Option<Window> {
        let less = |a: (u32, u32), b: (u32, u32)| (a.0.saturating_sub(b.0), a.1.saturating_sub(b.1));
        let client = less((self.rect.2, self.rect.3), self.frame);
        // SAFETY : fenêtre vivante de ce processus.
        let dpi = unsafe { GetDpiForWindow(main) };
        let work = placement::monitor_of(main)?.work;
        Some(Window { rect: self.rect, client, zone: less(client, self.layout), dpi, work })
    }
}

pub fn zoomed(main: HWND) -> bool {
    // SAFETY : fenêtre vivante de ce processus.
    unsafe { IsZoomed(main) }.as_bool()
}

/// Met la fenêtre en état normal à `rect`. Agrandie, elle y va d'un coup : sa place de retour est remplacée avant
/// qu'elle quitte cet état, sans passer par l'ancienne taille.
pub fn apply(main: HWND, rect: Rect) {
    let (x, y) = (rect.0, rect.1);
    let (width, height) = (i32::try_from(rect.2).unwrap_or(i32::MAX), i32::try_from(rect.3).unwrap_or(i32::MAX));
    if !zoomed(main) {
        // SAFETY : fenêtre vivante de ce processus.
        let _ = unsafe { SetWindowPos(main, None, x, y, width, height, SWP_NOZORDER | SWP_NOACTIVATE) };
        return;
    }
    let (Some(mut placed), Some(screen)) = (placement_of(main), placement::monitor_of(main)) else { return };
    let (dx, dy) = workspace_offset(screen);
    placed.showCmd = SW_SHOWNORMAL.0.cast_unsigned();
    placed.rcNormalPosition = RECT {
        left: x.saturating_sub(dx),
        top: y.saturating_sub(dy),
        right: x.saturating_sub(dx).saturating_add(width),
        bottom: y.saturating_sub(dy).saturating_add(height),
    };
    // SAFETY : fenêtre vivante de ce processus ; `placed` vient du système et sa taille est annoncée.
    let _ = unsafe { SetWindowPlacement(main, &placed) };
}

/// La place où reviendrait la fenêtre agrandie, en coordonnées d'écran.
fn restored(main: HWND) -> Option<Rect> {
    let normal = placement_of(main)?.rcNormalPosition;
    let (dx, dy) = workspace_offset(placement::monitor_of(main)?);
    let (x, y, width, height) = rect_of(normal);
    Some((x.saturating_add(dx), y.saturating_add(dy), width, height))
}

fn placement_of(main: HWND) -> Option<WINDOWPLACEMENT> {
    let mut placed =
        WINDOWPLACEMENT { length: u32::try_from(size_of::<WINDOWPLACEMENT>()).ok()?, ..Default::default() };
    // SAFETY : fenêtre vivante de ce processus ; `placed` est locale et sa taille annoncée.
    unsafe { GetWindowPlacement(main, &mut placed) }.ok()?;
    Some(placed)
}

/// Les places de retour de Windows sont comptées depuis la zone de travail : la barre des tâches en haut ou à gauche
/// les décale.
fn workspace_offset(screen: Monitor) -> (i32, i32) {
    (screen.work.0 - screen.bounds.0, screen.work.1 - screen.bounds.1)
}

fn rect_of(r: RECT) -> Rect {
    (r.left, r.top, u32::try_from(r.right - r.left).unwrap_or(0), u32::try_from(r.bottom - r.top).unwrap_or(0))
}
