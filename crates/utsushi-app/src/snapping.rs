//! Branchement de `snap` sur `WM_ENTERSIZEMOVE`, `WM_MOVING` et `WM_EXITSIZEMOVE` :
//! pendant le deplacement a la souris, la fenetre s'aimante aux zones de travail (`rcWork`)
//! des ecrans et aux bords visibles des fenetres tierces ; Alt maintenue laisse le deplacement libre.
//!
//! Privacy by design : aucun titre ni classe de fenetre n'est lu (uniquement `HWND`, `RECT`, PID,
//! visibilite, style et attributs DWM). L'instantane est pris une seule fois a `WM_ENTERSIZEMOVE`
//! et vide a `WM_EXITSIZEMOVE` (et `WM_NCDESTROY`).
#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;

use windows::Win32::Foundation::{FALSE, HWND, LPARAM, LRESULT, RECT, TRUE, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetDesktopWindow, GetShellWindow, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_MOVING, WM_NCDESTROY,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};
use windows::core::BOOL;

use utsushi_ui::actions::ALT_CODE;

use crate::snap::{
    Edges, Margins, MonitorArea, SnapContext, WindowCandidate, is_valid_target, shadow_margins, should_refresh_margins,
    snap_rect, visible_rect_or_fallback,
};

/// Identifiant de notre sous-classe, distinct de `sizing::SUBCLASS_ID` (0x0128).
const SUBCLASS_ID: usize = 0x0129;

/// Borne superieure sur le nombre de fenetres cibles retenues dans un instantane.
const MAX_TARGET_WINDOWS: usize = 256;

/// Borne superieure sur le nombre de fenetres visitees lors d'un `EnumWindows` (temps borne).
const MAX_VISITED_WINDOWS: usize = 2048;

struct Snapshot {
    window_dpi: u32,
    margins: Margins,
    monitors: Vec<MonitorArea>,
    targets: Vec<Edges>,
}

struct State {
    enabled: bool,
    fullscreen: bool,
    snapshot: Option<Snapshot>,
}

impl State {
    const fn new() -> Self {
        Self { enabled: true, fullscreen: false, snapshot: None }
    }
}

thread_local! {
    // Le fil de l'interface est le seul a recevoir les messages de la fenetre et a modifier l'etat.
    static STATE: RefCell<State> = const { RefCell::new(State::new()) };
}

/// Branche la sous-classe d'aimantation sur la fenetre principale.
pub fn install(main: HWND, enabled: bool) {
    STATE.with(|state| state.borrow_mut().enabled = enabled);
    // SAFETY : `main` est la fenetre principale, vivante et creee sur ce fil ; `subclass_proc` est une
    // `extern "system"` de ce module et n'utilise aucune donnee de reference. Un echec laisse le deplacement libre.
    let _ = unsafe { SetWindowSubclass(main, Some(subclass_proc), SUBCLASS_ID, 0) };
}

/// Active ou desactive l'aimantation en direct depuis les preferences.
pub fn set_enabled(enabled: bool) {
    STATE.with(|state| state.borrow_mut().enabled = enabled);
}

/// Indique si la fenetre est en plein ecran (aimantation desactivee en plein ecran).
pub fn set_fullscreen(fullscreen: bool) {
    STATE.with(|state| state.borrow_mut().fullscreen = fullscreen);
}

unsafe extern "system" fn subclass_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    match message {
        WM_ENTERSIZEMOVE => {
            on_enter_size_move(hwnd);
        }
        WM_MOVING => {
            // SAFETY : pour `WM_MOVING`, `lparam` pointe sur le `RECT` propose par Windows pendant ce message.
            if unsafe { on_moving(hwnd, lparam) } {
                return LRESULT(1);
            }
        }
        WM_EXITSIZEMOVE => {
            STATE.with(|state| state.borrow_mut().snapshot = None);
        }
        WM_NCDESTROY => {
            STATE.with(|state| state.borrow_mut().snapshot = None);
            // SAFETY : la sous-classe est retiree avant la destruction de la fenetre, avec les memes identifiants.
            let _ = unsafe { RemoveWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID) };
        }
        _ => {}
    }
    // SAFETY : on passe le message inchange a la procedure suivante de la chaine.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

fn on_enter_size_move(hwnd: HWND) {
    let active = STATE.with(|state| {
        let s = state.borrow();
        s.enabled && !s.fullscreen
    });
    if !active {
        STATE.with(|state| state.borrow_mut().snapshot = None);
        return;
    }
    let snapshot = capture_snapshot(hwnd);
    STATE.with(|state| state.borrow_mut().snapshot = Some(snapshot));
}

/// Ajuste le rectangle propose pendant `WM_MOVING` ; vrai s'il a ete modifie.
///
/// # Safety
/// `lparam` doit pointer sur le `RECT` d'un `WM_MOVING` en cours.
unsafe fn on_moving(hwnd: HWND, lparam: LPARAM) -> bool {
    let proposed_ptr = lparam.0 as *mut RECT;
    if proposed_ptr.is_null() {
        return false;
    }
    // SAFETY : lecture de l'etat de Alt, sans effet de bord.
    let alt_held = unsafe { GetKeyState(ALT_CODE) } < 0;
    // SAFETY : fenetre vivante de ce processus ; 0 est traite comme 96 DPI par `snap`.
    let current_dpi = unsafe { GetDpiForWindow(hwnd) };
    let needs_refresh = STATE.with(|cell| {
        cell.borrow().snapshot.as_ref().is_some_and(|snapshot| should_refresh_margins(snapshot.window_dpi, current_dpi))
    });
    if needs_refresh {
        let refreshed_margins = read_window_margins(hwnd);
        STATE.with(|cell| {
            if let Some(snapshot) = cell.borrow_mut().snapshot.as_mut() {
                snapshot.margins = refreshed_margins;
                snapshot.window_dpi = current_dpi;
            }
        });
    }
    // SAFETY : voir la section Safety de la fonction.
    let rect = unsafe { &mut *proposed_ptr };

    let next = STATE.with(|cell| {
        let state = cell.borrow();
        let snapshot = state.snapshot.as_ref()?;
        let ctx = SnapContext {
            enabled: state.enabled,
            fullscreen: state.fullscreen,
            alt_held,
            margins: snapshot.margins,
            fallback_dpi: current_dpi,
            monitors: &snapshot.monitors,
            targets: &snapshot.targets,
        };
        Some(snap_rect(rect_to_edges(*rect), &ctx))
    });

    let Some((left, top, right, bottom)) = next else { return false };
    let changed = (left, top, right, bottom) != rect_to_edges(*rect);
    if changed {
        *rect = RECT { left, top, right, bottom };
    }
    changed
}

fn read_window_margins(hwnd: HWND) -> Margins {
    let mut win_rect = RECT::default();
    // SAFETY : `hwnd` est la fenetre principale vivante ; `win_rect` est local.
    if unsafe { GetWindowRect(hwnd, &mut win_rect) }.is_ok() {
        shadow_margins(rect_to_edges(win_rect), dwm_extended_frame_bounds(hwnd))
    } else {
        Margins::default()
    }
}

fn capture_snapshot(hwnd: HWND) -> Snapshot {
    // SAFETY : `hwnd` est la fenetre principale vivante de ce processus.
    let window_dpi = unsafe { GetDpiForWindow(hwnd) };
    let margins = read_window_margins(hwnd);
    let (monitors, monitor_rects) = collect_monitors();
    let targets = collect_target_windows(hwnd, &monitor_rects);
    Snapshot { window_dpi, margins, monitors, targets }
}

struct MonitorCollector {
    areas: Vec<MonitorArea>,
    bounds: Vec<Edges>,
}

fn collect_monitors() -> (Vec<MonitorArea>, Vec<Edges>) {
    let mut collector = MonitorCollector { areas: Vec::new(), bounds: Vec::new() };
    let param = LPARAM((&raw mut collector) as isize);
    // SAFETY : `EnumDisplayMonitors` est synchrone ; `collector` vit pendant toute l'enumeration.
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(enum_monitor_proc), param) };
    (collector.areas, collector.bounds)
}

unsafe extern "system" fn enum_monitor_proc(hmon: HMONITOR, _hdc: HDC, _rect: *mut RECT, lparam: LPARAM) -> BOOL {
    let ptr = lparam.0 as *mut MonitorCollector;
    if ptr.is_null() {
        return FALSE;
    }
    // SAFETY : `lparam` pointe sur le `MonitorCollector` local de `collect_monitors`.
    let collector = unsafe { &mut *ptr };
    let Ok(cb_size) = u32::try_from(size_of::<MONITORINFO>()) else { return TRUE };
    let mut info = MONITORINFO { cbSize: cb_size, ..Default::default() };
    // SAFETY : `hmon` vient de `EnumDisplayMonitors`, `info` est local avec sa taille exacte.
    if !unsafe { GetMonitorInfoW(hmon, &mut info) }.as_bool() {
        return TRUE;
    }
    let (mut dpi_x, mut dpi_y) = (96_u32, 96_u32);
    // SAFETY : `hmon` est valide pendant le rappel ; en cas d'echec on garde 96 DPI.
    if unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_err() || dpi_x == 0 {
        dpi_x = 96;
    }
    collector.areas.push(MonitorArea { work: rect_to_edges(info.rcWork), dpi: dpi_x });
    collector.bounds.push(rect_to_edges(info.rcMonitor));
    TRUE
}

struct WindowCollector<'a> {
    self_hwnd: HWND,
    shell_hwnd: HWND,
    desktop_hwnd: HWND,
    self_pid: u32,
    monitor_rects: &'a [Edges],
    visited: usize,
    targets: Vec<Edges>,
}

fn collect_target_windows(self_hwnd: HWND, monitor_rects: &[Edges]) -> Vec<Edges> {
    // SAFETY : lecture du PID courant et des poignees du bureau/shell, sans effet de bord.
    let self_pid = unsafe { GetCurrentProcessId() };
    let shell_hwnd = unsafe { GetShellWindow() };
    let desktop_hwnd = unsafe { GetDesktopWindow() };
    let mut collector = WindowCollector {
        self_hwnd,
        shell_hwnd,
        desktop_hwnd,
        self_pid,
        monitor_rects,
        visited: 0,
        targets: Vec::new(),
    };
    let param = LPARAM((&raw mut collector) as isize);
    // SAFETY : `EnumWindows` est synchrone ; `collector` vit pendant toute l'enumeration.
    let _ = unsafe { EnumWindows(Some(enum_window_proc), param) };
    collector.targets
}

unsafe extern "system" fn enum_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ptr = lparam.0 as *mut WindowCollector<'_>;
    if ptr.is_null() {
        return FALSE;
    }
    // SAFETY : `lparam` pointe sur le `WindowCollector` local de `collect_target_windows`.
    let collector = unsafe { &mut *ptr };
    if collector.visited >= MAX_VISITED_WINDOWS || collector.targets.len() >= MAX_TARGET_WINDOWS {
        return FALSE;
    }
    collector.visited += 1;

    if hwnd == collector.self_hwnd {
        return TRUE;
    }
    let shell_or_desktop = (!collector.shell_hwnd.0.is_null() && hwnd == collector.shell_hwnd)
        || (!collector.desktop_hwnd.0.is_null() && hwnd == collector.desktop_hwnd);
    if shell_or_desktop {
        return TRUE;
    }
    // SAFETY : lecture en lecture seule de la visibilite, de l'etat reduit, du style et du PID.
    let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
    if !visible {
        return TRUE;
    }
    let iconic = unsafe { IsIconic(hwnd) }.as_bool();
    if iconic {
        return TRUE;
    }
    let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
    let tool_window = (ex_style & WS_EX_TOOLWINDOW.0) != 0;
    let no_activate = (ex_style & WS_EX_NOACTIVATE.0) != 0;
    let transparent = (ex_style & WS_EX_TRANSPARENT.0) != 0;
    if tool_window || no_activate || transparent {
        return TRUE;
    }
    let mut pid = 0_u32;
    let thread_id = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if thread_id == 0 || pid == 0 {
        return TRUE;
    }
    let same_pid = pid == collector.self_pid;
    if same_pid {
        return TRUE;
    }
    let cloaked = is_dwm_cloaked(hwnd);
    if cloaked {
        return TRUE;
    }
    let mut win_rect = RECT::default();
    // SAFETY : `win_rect` est local ; en cas d'echec (fenetre fermee entre-temps), on l'ignore.
    if unsafe { GetWindowRect(hwnd, &mut win_rect) }.is_err() {
        return TRUE;
    }
    let visible_edges = visible_rect_or_fallback(rect_to_edges(win_rect), dwm_extended_frame_bounds(hwnd));
    let candidate = WindowCandidate {
        visible,
        iconic,
        tool_window,
        no_activate,
        transparent,
        shell_or_desktop,
        cloaked,
        same_pid,
        rect: visible_edges,
    };
    if is_valid_target(candidate, collector.monitor_rects) {
        collector.targets.push(visible_edges);
    }
    TRUE
}

fn dwm_extended_frame_bounds(hwnd: HWND) -> Option<Edges> {
    let mut rect = RECT::default();
    let size = u32::try_from(size_of::<RECT>()).ok()?;
    // SAFETY : `rect` est local et `size` est sa taille exacte en octets.
    unsafe {
        DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, (&raw mut rect).cast::<c_void>(), size).ok()?;
    }
    Some(rect_to_edges(rect))
}

fn is_dwm_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0_u32;
    let Ok(size) = u32::try_from(size_of::<u32>()) else { return false };
    // SAFETY : `cloaked` est un `u32` local et `size` est sa taille exacte en octets.
    let ok = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast::<c_void>(), size) }.is_ok();
    ok && cloaked != 0
}

fn rect_to_edges(rect: RECT) -> Edges {
    (rect.left, rect.top, rect.right, rect.bottom)
}
