//! La vraie fenêtre de superposition (`ui/osd.slint`, sous-lot 2.8), dessinée sans écran par le moteur logiciel dans un
//! tampon : C63 (bandeau borné en largeur, texte remplacé sans empiler), C65 (fond opaque aux couleurs de chacun des trois
//! thèmes, transparent partout ailleurs) et C104 (le texte vient de `Texts.osd`, dans la langue courante).
//!
//! Slint garde sa plateforme dans le fil courant et ne l'accepte qu'une fois : un seul test déroule les scénarios.

use std::cell::RefCell;
use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::{ComponentHandle, PhysicalSize};
use utsushi_ui::theme::{Rgb, Theme, ThemeId};
use utsushi_ui::{Language, OsdWindow, Texts, apply_theme_to_osd};

/// Plateforme sans fenêtre système : garde la dernière fenêtre créée pour la dessiner.
struct Headless(Rc<RefCell<Option<Rc<MinimalSoftwareWindow>>>>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        *self.0.borrow_mut() = Some(window.clone());
        Ok(window)
    }
}

/// Un tampon dessiné : alpha prémultiplié, comme celui que Windows reçoit de la fenêtre réelle (spike S73).
struct Canvas {
    width: usize,
    height: usize,
    pixels: Vec<PremultipliedRgbaColor>,
}

impl Canvas {
    fn at(&self, x: usize, y: usize) -> PremultipliedRgbaColor {
        self.pixels[y * self.width + x]
    }

    fn alpha(&self, x: usize, y: usize) -> u8 {
        self.at(x, y).alpha
    }

    fn is_empty(&self) -> bool {
        self.pixels.iter().all(|pixel| pixel.alpha == 0)
    }

    /// Le dernier pixel non transparent de la ligne `y`.
    fn right_edge(&self, y: usize) -> Option<usize> {
        (0..self.width).rev().find(|&x| self.alpha(x, y) != 0)
    }

    /// La hauteur du bandeau : le dernier pixel non transparent de la colonne `x`.
    fn bottom_edge(&self, x: usize) -> Option<usize> {
        (0..self.height).rev().find(|&y| self.alpha(x, y) != 0)
    }
}

fn draw(osd: &OsdWindow, stash: &Rc<RefCell<Option<Rc<MinimalSoftwareWindow>>>>, width: u32, height: u32) -> Canvas {
    osd.window().set_size(PhysicalSize::new(width, height));
    osd.window().request_redraw();
    let window = stash.borrow().clone().expect("fenêtre créée");
    let (w, h) = (width as usize, height as usize);
    let mut pixels = vec![PremultipliedRgbaColor { red: 0, green: 0, blue: 0, alpha: 0 }; w * h];
    assert!(
        window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, w);
        }),
        "la fenêtre devait être redessinée"
    );
    Canvas { width: w, height: h, pixels }
}

fn rgb(pixel: PremultipliedRgbaColor) -> Rgb {
    [pixel.red, pixel.green, pixel.blue]
}

#[test]
fn given_the_overlay_window_when_drawn_without_a_screen_then_the_banner_is_opaque_bounded_and_the_rest_transparent() {
    let stash = Rc::new(RefCell::new(None));
    slint::platform::set_platform(Box::new(Headless(stash.clone()))).expect("plateforme");
    let osd = OsdWindow::new().expect("fenêtre de superposition");
    osd.show().expect("affichage");
    Language::French.apply().expect("langue");

    // Aucun genre : aucun bandeau, tout est transparent (la fenêtre est cachée par Win32 dans ce cas, mais elle ne doit
    // de toute façon rien dessiner). Un genre inconnu ne dessine rien non plus (jamais un bandeau vide).
    apply_theme_to_osd(&osd, &Theme::builtin(ThemeId::Dark).unwrap());
    assert!(draw(&osd, &stash, 640, 360).is_empty(), "sans genre : aucun pixel");
    osd.set_kind("inconnu".into());
    osd.set_amount(5);
    assert!(draw(&osd, &stash, 640, 360).is_empty(), "genre inconnu : aucun pixel");

    // C65 : fond opaque aux couleurs du thème (trois thèmes), liseré d'accent, transparent au centre et aux coins.
    for id in [ThemeId::Dark, ThemeId::Light, ThemeId::HighContrast] {
        let theme = Theme::builtin(id).unwrap();
        apply_theme_to_osd(&osd, &theme);
        osd.set_kind("forward".into());
        osd.set_amount(5);
        let canvas = draw(&osd, &stash, 640, 360);
        let middle = 12 + (canvas.bottom_edge(20).expect("bandeau") - 12) / 2;
        let fill = canvas.at(18, middle);
        assert_eq!((fill.alpha, rgb(fill)), (255, theme.colors.surface_raised), "{id:?} : fond opaque du thème");
        let edge = canvas.at(12, middle);
        assert_eq!((edge.alpha, rgb(edge)), (255, theme.colors.accent), "{id:?} : liseré d'accent");
        assert_eq!(canvas.alpha(320, 180), 0, "{id:?} : centre transparent");
        assert_eq!(canvas.alpha(630, 350), 0, "{id:?} : coin transparent");
        assert_eq!(canvas.alpha(5, 5), 0, "{id:?} : marge de 12 px transparente");
    }
    let theme = Theme::builtin(ThemeId::Dark).unwrap();
    apply_theme_to_osd(&osd, &theme);

    // C63 : deux retours rapprochés remplacent le texte, la fenêtre reste la même et le bandeau ne s'empile pas.
    osd.set_kind("forward".into());
    osd.set_amount(5);
    let first = draw(&osd, &stash, 640, 360);
    osd.set_kind("back".into());
    let second = draw(&osd, &stash, 640, 360);
    assert!(first.right_edge(20).is_some() && second.right_edge(20).is_some());
    assert_eq!(first.bottom_edge(20), second.bottom_edge(20), "même bandeau, pas de deuxième ligne");

    // C63 : un texte trop long est borné à 62 % de la largeur de l'image (en plus de la marge de 12 px).
    osd.set_kind("forward".into());
    osd.set_amount(1_000_000);
    for width in [640u32, 200] {
        let canvas = draw(&osd, &stash, width, 120);
        let edge = canvas.right_edge(20).expect("bandeau");
        let limit = 12 + (f64::from(width) * 0.62).round() as usize;
        assert!(edge <= limit, "largeur {width} : bandeau jusqu'à {edge} px, limite {limit} px");
    }
    let narrow = draw(&osd, &stash, 200, 120);
    let natural = draw(&osd, &stash, 2000, 120);
    assert!(
        narrow.right_edge(20).unwrap() < natural.right_edge(20).unwrap(),
        "dans une image étroite, le bandeau est plus court que son texte entier (coupé par « ... »)"
    );
    let wide = draw(&osd, &stash, 640, 360);
    osd.set_amount(5);
    let short = draw(&osd, &stash, 640, 360);
    assert!(short.right_edge(20).unwrap() < wide.right_edge(20).unwrap(), "le bandeau suit la longueur du texte");

    // C104 : le texte vient du catalogue et suit la langue (français : « +5 s », anglais : « +5 sec »).
    let texts = osd.global::<Texts>();
    assert_eq!(texts.invoke_osd("forward".into(), 5), "+5 s");
    assert_eq!(texts.invoke_osd("back".into(), 30), "-30 s");
    assert_eq!(texts.invoke_osd("muted".into(), 0), "Muet");
    assert_eq!(texts.invoke_osd("inconnu".into(), 5), "");
    assert_eq!(texts.invoke_osd("subtitle-loading".into(), 0), "Chargement des sous-titres...");
    Language::English.apply().expect("langue");
    assert_eq!(texts.invoke_osd("subtitle-loading".into(), 0), "Loading subtitles...");
    assert_eq!(texts.invoke_osd("forward".into(), 5), "+5 sec");
    assert_eq!(texts.invoke_osd("back".into(), 30), "-30 sec");
    assert_eq!(texts.invoke_osd("muted".into(), 0), "Muted");
    Language::French.apply().expect("langue");

    // C104 (2.11) : la vitesse est écrite avec la virgule en français et le point en anglais, jusque dans les neuf
    // boutons de choix, le bouton de la barre et le message « vitesse réelle » de C72.
    let rates = [25, 50, 75, 100, 125, 150, 200, 300, 400];
    let french = ["0,25x", "0,5x", "0,75x", "1x", "1,25x", "1,5x", "2x", "3x", "4x"];
    let english = ["0.25x", "0.5x", "0.75x", "1x", "1.25x", "1.5x", "2x", "3x", "4x"];
    for (rate, expected) in rates.into_iter().zip(french) {
        assert_eq!(texts.invoke_speed_choice(rate), expected, "français, {rate} %");
    }
    assert_eq!(texts.invoke_speed_button(25), "Vitesse : 0,25x");
    assert_eq!(texts.invoke_osd("rate".into(), 150), "Vitesse 1,5x");
    assert_eq!(texts.invoke_osd("bound".into(), 400), "Limite de vitesse : 4x");
    assert_eq!(texts.invoke_osd("sound-off".into(), 150), "1,5x - Son coupé à cette vitesse");
    assert_eq!(texts.invoke_limited(137, 400), "Vitesse réelle 1,37x (4x demandée)");
    assert_eq!(texts.invoke_limited(205, 400), "Vitesse réelle 2,05x (4x demandée)");
    Language::English.apply().expect("langue");
    for (rate, expected) in rates.into_iter().zip(english) {
        assert_eq!(texts.invoke_speed_choice(rate), expected, "anglais, {rate} %");
    }
    assert_eq!(texts.invoke_speed_button(25), "Speed: 0.25x");
    assert_eq!(texts.invoke_osd("rate".into(), 150), "Speed 1.5x");
    assert_eq!(texts.invoke_osd("bound".into(), 25), "Speed limit: 0.25x");
    assert_eq!(texts.invoke_osd("sound-off".into(), 150), "1.5x - Sound off at this speed");
    assert_eq!(texts.invoke_limited(137, 400), "Actual speed 1.37x (4x requested)");
    assert_eq!(texts.invoke_limited(205, 400), "Actual speed 2.05x (4x requested)");
    // La fenêtre de superposition compose ce même texte : un genre « limited » dessine un bandeau, plus long que « rate ».
    osd.set_kind("rate".into());
    osd.set_amount(200);
    let plain = draw(&osd, &stash, 640, 360);
    osd.set_kind("limited".into());
    osd.set_requested(400);
    let limited = draw(&osd, &stash, 640, 360);
    assert!(
        limited.right_edge(20).unwrap() > plain.right_edge(20).unwrap(),
        "le message « vitesse réelle » est montré, et plus long que « vitesse »"
    );
    Language::French.apply().expect("langue");

    // Lot D-b : « début passé » tient sur deux lignes, dans les deux langues.
    let french = texts.invoke_osd("intro-skipped".into(), 42);
    assert_eq!(french, "Début passé : 0:42\nTouche Début : revenir à 0:00");
    assert_eq!(texts.invoke_osd("intro-skipped".into(), 300).lines().next(), Some("Début passé : 5:00"));
    Language::English.apply().expect("langue");
    assert_eq!(texts.invoke_osd("intro-skipped".into(), 65), "Opening skipped: 1:05\nHome key: back to 0:00");
    Language::French.apply().expect("langue");
    // Lot D-b3 : confirmations du sous-menu.
    assert_eq!(texts.invoke_osd("intro-set".into(), 42), "Vidéos de ce dossier : début à 0:42");
    assert_eq!(texts.invoke_osd("intro-set-session".into(), 42), "Début à 0:42\nPour cette session seulement");
    assert_eq!(texts.invoke_osd("intro-cleared".into(), 0), "Vidéos de ce dossier : début à 0:00");
    assert_eq!(texts.invoke_osd("intro-cleared-session".into(), 0), "Début à 0:00\nPour cette session seulement");
    Language::English.apply().expect("langue");
    assert_eq!(texts.invoke_osd("intro-set".into(), 42), "Videos in this folder: start at 0:42");
    assert_eq!(texts.invoke_osd("intro-set-session".into(), 42), "Start at 0:42\nFor this session only");
    Language::French.apply().expect("langue");
    osd.set_kind("rate".into());
    let one_line = draw(&osd, &stash, 640, 360);
    osd.set_kind("intro-skipped".into());
    let two_lines = draw(&osd, &stash, 640, 360);
    assert!(two_lines.bottom_edge(20) > one_line.bottom_edge(20), "le bandeau grandit d'une ligne");
}
