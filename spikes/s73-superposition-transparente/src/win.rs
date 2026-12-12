//! Helpers Win32 du spike S73 : styles, ordre Z, essais de clic, PrintWindow d'UNE fenetre (jamais le bureau),
//! composition hors ligne, mise a jour d'une fenetre en couches.
#![allow(unsafe_code)]

use std::time::{Duration, Instant};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBITMAP, HDC, ReleaseDC, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::Shell::DefSubclassProc;
use windows::Win32::UI::WindowsAndMessaging::{
    ChildWindowFromPointEx, GW_HWNDNEXT, GWL_EXSTYLE, GWL_STYLE, GetForegroundWindow, GetWindow, GetWindowLongPtrW,
    GetWindowRect, GetWindowThreadProcessId, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SendMessageW, SetWindowLongPtrW, SetWindowPos, ULW_ALPHA, UpdateLayeredWindow, WM_NCHITTEST, WindowFromPoint,
};

pub fn hwnd(v: isize) -> HWND {
    HWND(v as *mut _)
}

pub fn rect_of(h: HWND) -> RECT {
    let mut r = RECT::default();
    // SAFETY : lecture de la geometrie d'une fenetre ; `r` est locale (un HWND invalide laisse zero).
    unsafe { GetWindowRect(h, &mut r).ok() };
    r
}

pub fn rect_text(r: RECT) -> String {
    format!("{},{} {}x{}", r.left, r.top, r.right - r.left, r.bottom - r.top)
}

pub fn ex_style(h: HWND) -> u32 {
    // SAFETY : lecture d'un style de fenetre.
    unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) as u32 }
}

pub fn style(h: HWND) -> u32 {
    // SAFETY : lecture d'un style de fenetre.
    unsafe { GetWindowLongPtrW(h, GWL_STYLE) as u32 }
}

/// Ajoute et retire des bits du style etendu, puis fait relire le style au systeme.
pub fn change_ex_style(h: HWND, add: u32, remove: u32) {
    let new = (ex_style(h) | add) & !remove;
    // SAFETY : fenetre de ce processus ; SWP_FRAMECHANGED applique le style sans toucher a la place ni au focus.
    unsafe {
        SetWindowLongPtrW(h, GWL_EXSTYLE, new as isize);
        let _ = SetWindowPos(h, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// Noms des bits de style etendu qui nous interessent.
pub fn ex_style_names(ex: u32) -> String {
    const NAMES: [(u32, &str); 8] = [
        (0x0008_0000, "LAYERED"),
        (0x0000_0020, "TRANSPARENT"),
        (0x0800_0000, "NOACTIVATE"),
        (0x0000_0080, "TOOLWINDOW"),
        (0x0000_0008, "TOPMOST"),
        (0x0004_0000, "APPWINDOW"),
        (0x0020_0000, "NOREDIRECTIONBITMAP"),
        (0x0000_0100, "WINDOWEDGE"),
    ];
    NAMES.iter().filter(|(bit, _)| ex & bit != 0).map(|(_, n)| *n).collect::<Vec<_>>().join("|")
}

pub fn foreground() -> isize {
    // SAFETY : lecture du premier plan.
    unsafe { GetForegroundWindow().0 as isize }
}

pub fn process_of(h: isize) -> u32 {
    let mut pid = 0u32;
    // SAFETY : lecture ; `pid` est locale.
    unsafe { GetWindowThreadProcessId(hwnd(h), Some(&mut pid)) };
    pid
}

/// `a` est au-dessus de `b` dans l'ordre Z (on descend depuis `a` jusqu'a trouver `b`).
pub fn is_above(a: HWND, b: HWND) -> bool {
    // SAFETY : parcours de l'ordre Z, lecture seule.
    unsafe {
        let mut cur = a;
        for _ in 0..4096 {
            match GetWindow(cur, GW_HWNDNEXT) {
                Ok(next) if !next.is_invalid() => {
                    if next == b {
                        return true;
                    }
                    cur = next;
                }
                _ => return false,
            }
        }
    }
    false
}

/// Resultats des essais de clic a un point d'ecran (aucune souris, aucun clic reel : seulement les requetes
/// que le systeme fait pour trouver la cible d'un clic).
pub struct Hits {
    /// `WindowFromPoint` : la fenetre que le systeme choisit sous le point.
    pub window_from_point: isize,
    /// `WM_NCHITTEST` envoye a la superposition (-1 = HTTRANSPARENT, 1 = HTCLIENT).
    pub nchit_overlay: isize,
    /// `WM_NCHITTEST` envoye a la fenetre fille de la video.
    pub nchit_child: isize,
    /// `ChildWindowFromPointEx(principal, CWP_SKIPTRANSPARENT)`.
    pub child_skip_transparent: isize,
}

pub fn hit_tests(main: HWND, child: HWND, overlay: HWND, screen: POINT) -> Hits {
    let lparam = LPARAM(((screen.y as u32 as isize) << 16 | (screen.x as u32 as isize & 0xffff)) as _);
    let mut client = screen;
    // SAFETY : requetes de hit-test sur des fenetres de ce processus ; `client` est locale.
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::ScreenToClient(main, &mut client);
        Hits {
            window_from_point: WindowFromPoint(screen).0 as isize,
            nchit_overlay: SendMessageW(overlay, WM_NCHITTEST, Some(WPARAM(0)), Some(lparam)).0,
            nchit_child: SendMessageW(child, WM_NCHITTEST, Some(WPARAM(0)), Some(lparam)).0,
            child_skip_transparent: ChildWindowFromPointEx(main, client, windows::Win32::UI::WindowsAndMessaging::CWP_SKIPTRANSPARENT).0
                as isize,
        }
    }
}

/// Procedure de sous-classement : la fenetre repond « transparente » au test de clic (variante sans WS_EX_LAYERED).
pub unsafe extern "system" fn http_transparent(h: HWND, msg: u32, w: WPARAM, l: LPARAM, _id: usize, _data: usize) -> LRESULT {
    if msg == WM_NCHITTEST {
        return LRESULT(-1);
    }
    // SAFETY : transmission inchangee du message.
    unsafe { DefSubclassProc(h, msg, w, l) }
}

/// Image 32 bits (octets B, G, R, A), du haut vers le bas.
#[derive(Clone)]
pub struct Img {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
}

impl Img {
    pub fn at(&self, x: i32, y: i32) -> u32 {
        if x < 0 || y < 0 || x >= self.w || y >= self.h { 0 } else { self.px[(y * self.w + x) as usize] }
    }
    pub fn alpha(&self, x: i32, y: i32) -> u8 {
        (self.at(x, y) >> 24) as u8
    }
    /// Nombre de pixels dont l'alpha vaut 0, 255 et entre les deux.
    pub fn alpha_histogram(&self) -> (usize, usize, usize) {
        let (mut zero, mut full, mut partial) = (0, 0, 0);
        for p in &self.px {
            match p >> 24 {
                0 => zero += 1,
                255 => full += 1,
                _ => partial += 1,
            }
        }
        (zero, full, partial)
    }
    /// Fichier brut : largeur et hauteur (u32 petit-boutiste) puis les octets BGRA (converti en PNG par `tools/vers-png.ps1`).
    pub fn save_raw(&self, path: &std::path::Path) {
        let mut bytes = Vec::with_capacity(8 + self.px.len() * 4);
        bytes.extend_from_slice(&(self.w as u32).to_le_bytes());
        bytes.extend_from_slice(&(self.h as u32).to_le_bytes());
        for p in &self.px {
            bytes.extend_from_slice(&p.to_le_bytes());
        }
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, bytes);
    }
}

/// DIB 32 bits de travail (alpha prerempli par `fill`), a liberer avec `Dib::drop`.
pub struct Dib {
    dc: HDC,
    bitmap: HBITMAP,
    old: windows::Win32::Graphics::Gdi::HGDIOBJ,
    pixels: *mut u32,
    pub w: i32,
    pub h: i32,
}

impl Dib {
    pub fn new(w: i32, h: i32, fill: u32) -> Option<Dib> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels: *mut core::ffi::c_void = core::ptr::null_mut();
        // SAFETY : objets GDI crees ici et liberes dans `Drop` ; `pixels` pointe sur w*h*4 octets valides.
        unsafe {
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut pixels, None, 0).ok()?;
            ReleaseDC(None, screen);
            let old = SelectObject(dc, bitmap.into());
            let pixels = pixels.cast::<u32>();
            core::slice::from_raw_parts_mut(pixels, (w * h) as usize).fill(fill);
            Some(Dib { dc, bitmap, old, pixels, w, h })
        }
    }
    pub fn dc(&self) -> HDC {
        self.dc
    }
    pub fn slice(&self) -> &[u32] {
        // SAFETY : la section DIB vit autant que `self` et fait w*h pixels.
        unsafe { core::slice::from_raw_parts(self.pixels, (self.w * self.h) as usize) }
    }
    pub fn slice_mut(&mut self) -> &mut [u32] {
        // SAFETY : idem, acces exclusif par `&mut self`.
        unsafe { core::slice::from_raw_parts_mut(self.pixels, (self.w * self.h) as usize) }
    }
    pub fn to_img(&self) -> Img {
        Img { w: self.w, h: self.h, px: self.slice().to_vec() }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        // SAFETY : on libere ce que `new` a cree.
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// `PrintWindow(PW_RENDERFULLCONTENT)` d'UNE fenetre (jamais le bureau). `fill` : valeur de depart des pixels, pour
/// voir si l'alpha est reellement ecrit (deux essais avec 0 et 0xffffffff).
pub fn print_window(h: HWND, fill: u32) -> Option<Img> {
    let r = rect_of(h);
    let (w, ht) = (r.right - r.left, r.bottom - r.top);
    if w <= 0 || ht <= 0 {
        return None;
    }
    let dib = Dib::new(w, ht, fill)?;
    // SAFETY : une seule fenetre de ce processus est dessinee dans un DIB prive ; flag 2 = PW_RENDERFULLCONTENT.
    let ok = unsafe { PrintWindow(h, dib.dc(), PRINT_WINDOW_FLAGS(2)) };
    ok.as_bool().then(|| dib.to_img())
}

/// Composition « source sur destination » hors ligne : `overlay` est lu en alpha PREMULTIPLIE (ce que Slint ecrit),
/// `video` est opaque. Contrepartie de ce que fait DWM, controlee par ailleurs (styles, ordre Z), pas verifiee a l'ecran.
pub fn compose_over(video: &Img, overlay: &Img) -> Img {
    let mut out = Vec::with_capacity(video.px.len());
    for y in 0..video.h {
        for x in 0..video.w {
            let (v, o) = (video.at(x, y), overlay.at(x, y));
            let a = (o >> 24) & 0xff;
            let blend = |shift: u32| -> u32 {
                let (vc, oc) = ((v >> shift) & 0xff, (o >> shift) & 0xff);
                (oc + vc * (255 - a) / 255).min(255)
            };
            out.push(0xff00_0000 | (blend(16) << 16) | (blend(8) << 8) | blend(0));
        }
    }
    Img { w: video.w, h: video.h, px: out }
}

/// Mise a jour d'une fenetre en couches (`UpdateLayeredWindow`, alpha par pixel) depuis des pixels RGBA non
/// premultiplies (ce que rend `Window::take_snapshot`) ; renvoie la duree de l'appel.
pub fn update_layered(h: HWND, w: u32, ht: u32, rgba: &[u8], origin: (i32, i32)) -> Option<Duration> {
    let started = Instant::now();
    let mut dib = Dib::new(w as i32, ht as i32, 0)?;
    for (dst, src) in dib.slice_mut().iter_mut().zip(rgba.as_chunks::<4>().0) {
        let a = u32::from(src[3]);
        let pm = |c: u8| u32::from(c) * a / 255;
        *dst = (a << 24) | (pm(src[0]) << 16) | (pm(src[1]) << 8) | pm(src[2]);
    }
    let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
    let (pos, size, src) = (POINT { x: origin.0, y: origin.1 }, SIZE { cx: w as i32, cy: ht as i32 }, POINT::default());
    // SAFETY : fenetre de ce processus, DC et DIB valides pendant l'appel.
    let result = unsafe {
        let screen = GetDC(None);
        let r = UpdateLayeredWindow(h, Some(screen), Some(&pos), Some(&size), Some(dib.dc()), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
        ReleaseDC(None, screen);
        r
    };
    result.ok().map(|()| started.elapsed())
}

/// Periode de composition de DWM : mediane de `n` retours de `DwmFlush`, en ms.
pub fn dwm_flush_period_ms(n: usize) -> f64 {
    let mut gaps = Vec::new();
    // SAFETY : attend la prochaine composition de DWM.
    unsafe {
        let _ = DwmFlush();
        let mut last = Instant::now();
        for _ in 0..n {
            let _ = DwmFlush();
            let now = Instant::now();
            gaps.push(now.duration_since(last).as_secs_f64() * 1000.0);
            last = now;
        }
    }
    median(&mut gaps)
}

pub fn median(v: &mut [f64]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    v[v.len() / 2]
}
