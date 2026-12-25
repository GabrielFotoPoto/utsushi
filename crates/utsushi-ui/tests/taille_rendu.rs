//! Lot Z3 : le menu et le message de taille, rendus sans écran sur les vrais `ui/*.slint`, en thème clair et en contraste
//! élevé. Les images s'écrivent dans le dossier donné par `UTSUSHI_RENDU` (rien n'est écrit sinon).

use std::cell::RefCell;
use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::{ComponentHandle, PhysicalSize};
use utsushi_ui::theme::{Theme, ThemeId};
use utsushi_ui::{
    Language, MenuRow, MenuWindow, OsdWindow, Texts, apply_theme_to_menu, apply_theme_to_osd, set_menu_rows,
};

type Stash = Rc<RefCell<Option<Rc<MinimalSoftwareWindow>>>>;

struct Headless(Stash);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        *self.0.borrow_mut() = Some(window.clone());
        Ok(window)
    }
}

/// Le rectangle des pixels de la couleur `ink` (le cadre du bandeau) : gauche, haut, droite, bas.
fn bounds(pixels: &[PremultipliedRgbaColor], width: u32, ink: [u8; 3]) -> (u32, u32, u32, u32) {
    let mut found = (u32::MAX, u32::MAX, 0, 0);
    for (index, pixel) in pixels.iter().enumerate() {
        if [pixel.red, pixel.green, pixel.blue] == ink {
            let (x, y) = (index as u32 % width, index as u32 / width);
            found = (found.0.min(x), found.1.min(y), found.2.max(x), found.3.max(y));
        }
    }
    assert!(found.0 <= found.2, "aucun cadre dessiné");
    found
}

/// Rend la fenêtre créée en dernier, l'écrit en BMP 24 bits sous `name` et rend ses pixels.
fn capture(stash: &Stash, window: &slint::Window, size: (u32, u32), name: &str) -> Vec<PremultipliedRgbaColor> {
    window.set_size(PhysicalSize::new(size.0, size.1));
    window.request_redraw();
    let software = stash.borrow().clone().expect("fenêtre créée");
    let (width, height) = size;
    let mut pixels = vec![PremultipliedRgbaColor { red: 0, green: 0, blue: 0, alpha: 255 }; (width * height) as usize];
    software.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, width as usize);
    });
    let Ok(folder) = std::env::var("UTSUSHI_RENDU") else { return pixels };
    let stride = (width * 3).div_ceil(4) * 4;
    let mut bmp = b"BM".to_vec();
    for value in [54 + stride * height, 0, 54, 40, width, height] {
        bmp.extend_from_slice(&value.to_le_bytes());
    }
    bmp.extend_from_slice(&1u16.to_le_bytes());
    bmp.extend_from_slice(&24u16.to_le_bytes());
    for value in [0, stride * height, 2835, 2835, 0, 0] {
        bmp.extend_from_slice(&u32::to_le_bytes(value));
    }
    for y in (0..height).rev() {
        let start = bmp.len();
        for x in 0..width {
            let pixel = pixels[(y * width + x) as usize];
            bmp.extend_from_slice(&[pixel.blue, pixel.green, pixel.red]);
        }
        bmp.resize(start + stride as usize, 0);
    }
    std::fs::write(std::path::Path::new(&folder).join(name), bmp).expect("écriture de l'image");
    pixels
}

fn row(kind: &str, shortcut: &str, unavailable: bool, adapted: bool) -> MenuRow {
    MenuRow { kind: kind.into(), shortcut: shortcut.into(), unavailable, adapted, ..MenuRow::default() }
}

/// Le rectangle des pixels qui diffèrent entre deux rendus de même taille.
fn changed(a: &[PremultipliedRgbaColor], b: &[PremultipliedRgbaColor], width: u32) -> Option<(u32, u32)> {
    let columns =
        a.iter().zip(b).enumerate().filter(|(_, (a, b))| (a.red, a.green, a.blue) != (b.red, b.green, b.blue));
    let columns: Vec<u32> = columns.map(|(index, _)| index as u32 % width).collect();
    Some((*columns.iter().min()?, *columns.iter().max()?))
}

/// Chaque touche du sous-menu est dessinée en entier, y compris à côté de « adapté à l'écran » : ce que retirer la
/// touche d'une ligne change à l'image a la largeur et le bord droit de celle d'une ligne sans mention.
fn assert_keys_are_drawn(stash: &Stash, menu: &MenuWindow, what: &str) {
    set_menu_rows(menu, scale_rows());
    let size = (menu.get_content_width().ceil() as u32, menu.get_content_height().ceil() as u32);
    let shown = capture(stash, menu.window(), size, &format!("menu-taille-{what}.bmp"));
    let key = |line: usize| {
        let mut rows = scale_rows();
        rows[line].shortcut = "".into();
        set_menu_rows(menu, rows);
        let without = capture(stash, menu.window(), size, "sans-touche.bmp");
        changed(&shown, &without, size.0).unwrap_or_else(|| panic!("{what} : touche de la ligne {line} invisible"))
    };
    let plain = key(2);
    for line in [3, 4] {
        let adapted = key(line);
        assert!(adapted.1.abs_diff(plain.1) <= 3, "{what} : ligne {line} coupée à droite ({adapted:?}, {plain:?})");
        let widths = (adapted.1 - adapted.0, plain.1 - plain.0);
        assert!(widths.0.abs_diff(widths.1) <= 4, "{what} : ligne {line} coupée ({widths:?})");
    }
}

/// Les neuf lignes d'une vidéo avec pistes, et une dixième (le lot P).
fn main_rows() -> Vec<MenuRow> {
    let kinds = [
        "open",
        "open-folder",
        "toggle-playlist",
        "properties",
        "shortcuts",
        "audio-submenu",
        "subtitles-submenu",
        "intro-submenu",
        "scale-submenu",
        "properties",
    ];
    // Sans dossier ouvert, la ligne de la liste est barrée, sur deux lignes : le cas le plus haut avec une vidéo.
    kinds.iter().map(|kind| row(kind, "", *kind == "toggle-playlist", false)).collect()
}

fn scale_rows() -> Vec<MenuRow> {
    vec![
        row("window-scale-quarter", "Alt+1", true, false),
        row("window-scale-half", "Alt+2", true, false),
        row("window-scale-original", "Alt+3", false, false),
        row("window-scale-larger", "Alt+4", false, true),
        row("window-scale-double", "Alt+5", false, true),
    ]
}

#[test]
fn given_the_real_windows_when_rendered_then_the_menu_fits_and_the_message_is_not_cut() {
    let stash = Stash::default();
    slint::platform::set_platform(Box::new(Headless(stash.clone()))).expect("plateforme sans écran");

    let menu = MenuWindow::new().expect("fenêtre du menu");
    Language::French.apply().expect("français");
    menu.show().expect("affichage");
    for (id, label) in [(ThemeId::Light, "clair"), (ThemeId::HighContrast, "contraste")] {
        apply_theme_to_menu(&menu, &Theme::builtin(id).expect("thème"));
        menu.set_available_height(10_000.0);
        for (language, code) in [(Language::French, ""), (Language::English, "-en")] {
            language.apply().expect("langue");
            assert_keys_are_drawn(&stash, &menu, &format!("{label}{code}"));
        }
        Language::French.apply().expect("français");

        // 492 pixels logiques : Windows à 200 % sur un écran de 1080 lignes, barre des tâches retirée.
        let free = {
            set_menu_rows(&menu, main_rows());
            menu.get_content_height()
        };
        menu.set_available_height(492.0);
        let tight = menu.get_content_height();
        assert!(tight <= 492.0, "{label} : dix lignes tiennent dans 492 px ({tight})");
        assert!(tight <= free);
        assert!(tight >= 10.0 * 44.0, "{label} : jamais sous 44");
        let size = (menu.get_content_width().ceil() as u32, tight.ceil() as u32);
        capture(&stash, menu.window(), size, &format!("menu-dix-lignes-{label}.bmp"));
        set_menu_rows(&menu, main_rows()[..9].to_vec());
        let nine = menu.get_content_height();
        assert!(nine <= 492.0, "{label} : neuf lignes aussi ({nine})");
        let size = (menu.get_content_width().ceil() as u32, nine.ceil() as u32);
        capture(&stash, menu.window(), size, &format!("menu-principal-{label}.bmp"));

        // Écran trop petit : les lignes gardent leur hauteur normale de 44.
        menu.set_available_height(100.0);
        assert!(menu.get_content_height() >= 9.0 * 44.0);
    }
    menu.hide().expect("fermeture");

    let osd = OsdWindow::new().expect("superposition");
    osd.show().expect("affichage");
    for (id, label) in [(ThemeId::Light, "clair"), (ThemeId::HighContrast, "contraste")] {
        let theme = Theme::builtin(id).expect("thème");
        apply_theme_to_osd(&osd, &theme);
        let accent = theme.colors.accent;
        for (kind, requested, amount, name) in
            [("scale-adapted", 200, 79, "adapte"), ("scale-refused", 0, 50, "refuse")]
        {
            osd.set_kind(kind.into());
            osd.set_requested(requested);
            osd.set_amount(amount);
            // La largeur minimale de la fenêtre, pour une vidéo verticale (Z2 quater), puis une vidéo ordinaire.
            let mut heights = Vec::new();
            for (width, height, shape) in [(448, 797, "etroit"), (960, 540, "large")] {
                let file = format!("message-{name}-{shape}-{label}.bmp");
                let pixels = capture(&stash, osd.window(), (width, height), &file);
                let (left, top, right, bottom) = bounds(&pixels, width, accent);
                assert!(right - left < width * 9 / 10 + 1 && right < width && bottom < height, "{file}");
                heights.push(bottom - top);
            }
            assert!(heights[0] >= heights[1], "{name} {label} : à l'étroit, le texte passe à la ligne ({heights:?})");
        }
    }

    let texts = osd.global::<Texts>();
    for (language, adapted, refused) in [
        (
            Language::French,
            "200 % dépasse l'écran\nTaille adaptée automatiquement : 79 %",
            "50 % : plus petit que la fenêtre minimale",
        ),
        (
            Language::English,
            "200% does not fit the screen\nSize adjusted automatically: 79%",
            "50%: smaller than the minimum window",
        ),
    ] {
        language.apply().expect("langue");
        assert_eq!(texts.invoke_scale_adapted(200, 79).as_str(), adapted);
        assert_eq!(texts.invoke_scale_refused(50).as_str(), refused);
    }
    Language::French.apply().expect("français");
}
