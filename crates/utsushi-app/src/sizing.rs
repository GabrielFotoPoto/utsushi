//! Branchement de `ratio` sur `WM_SIZING` (issue #128) : pendant un glissement à la souris, la fenêtre garde le ratio
//! de la vidéo ; Maj maintenue, la forme est libre (l'image garde son ratio, avec des bandes noires).
//!
//! Aucune touche n'est envoyée et aucun focus n'est pris : l'état de Maj est lu (`GetKeyState`), rien n'est simulé.
//! Sans vidéo, en plein écran ou en vue minimale, le message passe tel quel. Windows seulement (le crate l'est déjà).
#![allow(unsafe_code)]

use std::cell::Cell;
use std::mem::size_of;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowRect, SWP_NOMOVE, SWP_NOSIZE, WINDOWPOS, WM_NCDESTROY, WM_SIZING, WM_WINDOWPOSCHANGING,
};

use utsushi_ui::actions::SHIFT_CODE;

use crate::factory::Rect;
use crate::placement::MIN_SIZE;
use crate::ratio::{Constraint, Edge, constrain, physical_min};

/// Identifiant de notre sous-classe, propre à ce module.
const SUBCLASS_ID: usize = 0x0128;

#[derive(Debug, Clone, Copy)]
struct State {
    /// Ratio d'affichage de la vidéo ouverte (largeur, hauteur), `None` sans vidéo.
    aspect: Option<(u32, u32)>,
    /// Plein écran ou vue minimale : le ratio n'est pas imposé.
    suspended: bool,
    /// La fenêtre fille de la vidéo : sa taille donne la zone vidéo, donc ce que la fenêtre ajoute autour.
    video: isize,
    /// Place imposée à tout déplacement de la fenêtre, le temps de quitter le plein écran (lot Z2).
    held: Option<Rect>,
}

thread_local! {
    // Le fil de l'interface est le seul à recevoir `WM_SIZING` et à mettre à jour l'état.
    static STATE: Cell<State> = const { Cell::new(State { aspect: None, suspended: false, video: 0, held: None }) };
}

/// Branche la sous-classe sur la fenêtre principale ; `video` est la fenêtre fille de la vidéo.
pub fn install(main: HWND, video: isize) {
    STATE.with(|state| state.set(State { video, ..state.get() }));
    // SAFETY : `main` est la fenêtre principale, vivante et créée sur ce fil ; la procédure est une `extern "system"`
    // de ce module et n'utilise aucune donnée de référence. Un échec laisse le redimensionnement libre.
    let _ = unsafe { SetWindowSubclass(main, Some(subclass_proc), SUBCLASS_ID, 0) };
}

/// Le ratio de la vidéo ouverte (`None` : plus de vidéo, redimensionnement libre).
pub fn set_aspect(aspect: Option<(u32, u32)>) {
    let aspect = aspect.filter(|(width, height)| *width > 0 && *height > 0);
    STATE.with(|state| state.set(State { aspect, ..state.get() }));
}

/// Plein écran ou vue minimale : le ratio n'est pas imposé.
pub fn set_suspended(suspended: bool) {
    STATE.with(|state| state.set(State { suspended, ..state.get() }));
}

/// Tant que `held` est donnée, la fenêtre ne peut aller qu'à cette place : la sortie du plein écran, qui remettrait
/// l'ancienne taille, mène alors droit à la taille demandée (lot Z2). `None` : la fenêtre redevient libre.
pub fn hold_rect(held: Option<Rect>) {
    STATE.with(|state| state.set(State { held, ..state.get() }));
}

unsafe extern "system" fn subclass_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    if message == WM_SIZING {
        // SAFETY : pour `WM_SIZING`, `lparam` pointe sur le `RECT` de la fenêtre, valide pendant ce message.
        if unsafe { adjust(hwnd, wparam, lparam) } {
            // Rectangle modifié : le message est traité (TRUE), sans le déléguer.
            return LRESULT(1);
        }
    } else if message == WM_WINDOWPOSCHANGING
        && let Some((x, y, width, height)) = STATE.with(Cell::get).held
    {
        // SAFETY : pour `WM_WINDOWPOSCHANGING`, `lparam` pointe sur le `WINDOWPOS` en cours, modifiable.
        if let Some(position) = unsafe { (lparam.0 as *mut WINDOWPOS).as_mut() } {
            (position.x, position.y) = (x, y);
            (position.cx, position.cy) =
                (i32::try_from(width).unwrap_or(i32::MAX), i32::try_from(height).unwrap_or(i32::MAX));
            position.flags &= !(SWP_NOMOVE | SWP_NOSIZE);
        }
    } else if message == WM_NCDESTROY {
        // SAFETY : la sous-classe est retirée avant la destruction de la fenêtre, avec les mêmes identifiants.
        let _ = unsafe { RemoveWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID) };
    }
    // SAFETY : on passe le message inchangé à la procédure suivante de la chaîne.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

/// Ajuste le rectangle proposé ; vrai s'il a été modifié. Toute lecture qui échoue laisse le rectangle tel que
/// Windows l'a proposé.
///
/// # Safety
/// `lparam` doit pointer sur le `RECT` d'un `WM_SIZING` en cours.
unsafe fn adjust(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> bool {
    let state = STATE.with(Cell::get);
    let Some(aspect) = state.aspect.filter(|_| !state.suspended) else { return false };
    // SAFETY : lecture de l'état de Maj, sans effet de bord (rien n'est envoyé à une autre fenêtre).
    if unsafe { GetKeyState(SHIFT_CODE) } < 0 {
        return false;
    }
    let Some(edge) = Edge::from_wmsz(wparam.0) else { return false };
    let proposed = lparam.0 as *mut RECT;
    if proposed.is_null() {
        return false;
    }
    // SAFETY : voir la section Safety de la fonction.
    let rect = unsafe { &mut *proposed };
    let Some(constraint) = constraint_for(hwnd, &state, aspect, *rect) else { return false };
    let (left, top, right, bottom) = constrain((rect.left, rect.top, rect.right, rect.bottom), edge, constraint);
    let adjusted = RECT { left, top, right, bottom };
    let changed = (adjusted.left, adjusted.top, adjusted.right, adjusted.bottom)
        != (rect.left, rect.top, rect.right, rect.bottom);
    *rect = adjusted;
    changed
}

/// Ce que la fenêtre ajoute autour de la zone vidéo, le minimum et la zone de travail de l'écran voisin.
fn constraint_for(hwnd: HWND, state: &State, aspect: (u32, u32), proposed: RECT) -> Option<Constraint> {
    let video = HWND(state.video as *mut _);
    let (mut window, mut zone, mut client) = (RECT::default(), RECT::default(), RECT::default());
    // SAFETY : fenêtres vivantes de ce processus ; les `RECT` sont locaux.
    unsafe {
        GetWindowRect(hwnd, &mut window).ok()?;
        GetWindowRect(video, &mut zone).ok()?;
        GetClientRect(hwnd, &mut client).ok()?;
    }
    let size = |rect: RECT| (rect.right - rect.left, rect.bottom - rect.top);
    let (window_size, zone_size, client_size) = (size(window), size(zone), size(client));
    // Zone vidéo non placée (taille nulle) : on ne sait pas ce qui l'entoure, pas de ratio.
    if zone_size.0 <= 0 || zone_size.1 <= 0 {
        return None;
    }
    let chrome = (u32::try_from(window_size.0 - zone_size.0).ok()?, u32::try_from(window_size.1 - zone_size.1).ok()?);
    // La taille minimale de `placement` est en pixels logiques, celle de la zone intérieure : on la convertit avec
    // l'échelle de la fenêtre, puis on y ajoute le cadre (physique).
    let frame =
        (u32::try_from(window_size.0 - client_size.0).ok()?, u32::try_from(window_size.1 - client_size.1).ok()?);
    // SAFETY : fenêtre vivante de ce processus ; 0 (échec) est traité comme 96 DPI par `physical_min`.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let min = physical_min(MIN_SIZE, dpi, frame);
    let mut info = MONITORINFO { cbSize: u32::try_from(size_of::<MONITORINFO>()).ok()?, ..Default::default() };
    // SAFETY : rectangle local, écran donné par le système, `info` locale et sa taille annoncée.
    let found = unsafe { GetMonitorInfoW(MonitorFromRect(&proposed, MONITOR_DEFAULTTONEAREST), &mut info) };
    if !found.as_bool() {
        return None;
    }
    let work = (info.rcWork.left, info.rcWork.top, info.rcWork.right, info.rcWork.bottom);
    Some(Constraint { aspect, chrome, min, work })
}
