//! Bulle de survol de la barre de position (lot T.1), sur les vraies fenêtres Slint (celles du programme), sans écran :
//! le survol affiche le temps visé, le clic y saute exactement, la bulle reste dans la barre, au-dessous de la vidéo
//! (la fenêtre fille de la vidéo recouvre tout ce qui dépasse au-dessus), et disparaît quand la souris sort.
//!
//! Slint garde sa plateforme dans le fil courant : un seul test, qui déroule les scénarios dans l'ordre.

use std::cell::RefCell;
use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, PhysicalSize};
use utsushi_ui::temps::{seek_target_seconds, seek_time_label};
use utsushi_ui::view::{SeekTime, Theme};
use utsushi_ui::{BarWindow, MainWindow, wire_seek_time_bar, wire_seek_time_main};

const DURATION: f32 = 3600.0;

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

fn settle() {
    slint::platform::update_timers_and_animations();
}

fn move_to(window: &slint::Window, x: f32, y: f32) {
    window.dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(x, y) });
    settle();
}

fn click_at(window: &slint::Window, x: f32, y: f32) {
    let position = LogicalPosition::new(x, y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
    settle();
}

fn exit(window: &slint::Window) {
    window.dispatch_event(WindowEvent::PointerExited);
    settle();
}

/// Ce que la barre dessine, lu dans le global de la fenêtre (texte vide : bulle cachée).
struct Bubble {
    text: String,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

macro_rules! read_bubble {
    ($window:expr) => {{
        settle();
        let seek = $window.global::<SeekTime>();
        Bubble {
            text: seek.get_hover_text().to_string(),
            x: seek.get_bubble_x(),
            y: seek.get_bubble_y(),
            width: seek.get_bubble_width(),
            height: seek.get_bubble_height(),
        }
    }};
}

/// Rectangle de la barre de position, trouvé en balayant la souris : la bulle n'existe que sur la barre.
struct Seek {
    left: f32,
    width: f32,
    y: f32,
}

fn seek_extent(window: &slint::Window, read: &dyn Fn() -> Bubble, width: f32, height: f32) -> Seek {
    let mut y = height - 1.0;
    loop {
        assert!(y > 0.0, "la barre de position n'a pas été trouvée");
        move_to(window, width / 2.0, y);
        if !read().text.is_empty() {
            break;
        }
        y -= 2.0;
    }
    let (mut left, mut right) = (width / 2.0, width / 2.0);
    while left > 0.0 {
        move_to(window, left - 1.0, y);
        if read().text.is_empty() {
            break;
        }
        left -= 1.0;
    }
    while right < width {
        move_to(window, right + 1.0, y);
        if read().text.is_empty() {
            break;
        }
        right += 1.0;
    }
    exit(window);
    // `left` et `right` sont les derniers pixels dans la barre : sa largeur compte un pixel de plus.
    Seek { left, width: right - left + 1.0, y }
}

fn ratio_at(seek: &Seek, x: f32) -> f32 {
    (x - seek.left) / seek.width
}

fn label_at(seek: &Seek, x: f32) -> String {
    seek_time_label(seek_target_seconds(ratio_at(seek, x), DURATION))
}

fn record_jumps(register: impl FnOnce(Box<dyn Fn(f32)>)) -> Rc<RefCell<Vec<f32>>> {
    let jumps = Rc::new(RefCell::new(Vec::<f32>::new()));
    let sink = jumps.clone();
    register(Box::new(move |seconds| sink.borrow_mut().push(seconds)));
    jumps
}

#[test]
fn given_the_real_windows_without_a_screen_when_the_mouse_points_the_position_bar_then_the_t1_bubble_holds() {
    slint::platform::set_platform(Box::new(Headless)).expect("plateforme sans écran");

    let main = MainWindow::new().expect("fenêtre du lecteur");
    wire_seek_time_main(&main);
    main.window().set_size(PhysicalSize::new(1000, 640));
    main.show().expect("show");
    main.set_screen(2);
    main.set_duration_seconds(DURATION);
    settle();

    let read_main = || read_bubble!(main);
    let seek = seek_extent(main.window(), &read_main, 1000.0, 640.0);
    assert!(seek.width > 300.0, "la barre est large : {}", seek.width);
    let video_bottom = main.get_vy() + main.get_vh();

    // Critère 1 : au milieu, la bulle dit environ « 30:00 », centrée sur la souris et au-dessus de la piste.
    let mid = seek.left + (seek.width / 2.0).floor();
    move_to(main.window(), mid, seek.y);
    let bubble = read_main();
    assert_eq!(bubble.text, label_at(&seek, mid));
    let seconds = seek_target_seconds(ratio_at(&seek, mid), DURATION);
    assert!((seconds - 1800.0).abs() <= 8.0, "au milieu : {seconds} s");
    // `seek.y` est le bas de la barre (44 px) : la piste est à mi-hauteur, la bulle doit être au-dessus d'elle.
    assert!(bubble.y + bubble.height <= seek.y - 22.0 - 4.0 + 2.0, "la bulle est au-dessus de la piste");
    assert!(bubble.y >= video_bottom, "sans recouvrir la vidéo");
    assert!((bubble.x + bubble.width / 2.0 - mid).abs() <= 1.0, "centrée sur la souris");

    // Critère 2 : le clic au même endroit saute exactement au temps lu, seconde entière.
    let jumps = record_jumps(|callback| main.on_seek_to(callback));
    click_at(main.window(), mid, seek.y);
    let jump = *jumps.borrow().last().expect("un saut demandé");
    assert_eq!(seek_time_label(jump), bubble.text, "la bulle annonçait le temps du saut");
    assert_eq!(jump, jump.floor(), "le saut tombe sur une seconde entière");
    assert_eq!(jump, seconds);

    // Critère 3 : au bord droit, jamais « 1:00:00 » : la bulle et le saut restent avant la garde de fin.
    let right = seek.left + seek.width - 1.0;
    move_to(main.window(), right, seek.y);
    let bubble = read_main();
    assert_eq!(bubble.text, label_at(&seek, right));
    click_at(main.window(), right, seek.y);
    let jump = *jumps.borrow().last().expect("saut");
    assert!(jump <= DURATION - 0.1, "saut {jump}");
    assert_eq!(seek_time_label(jump), bubble.text);

    // Critère 4 : aux bords gauche et droit, la bulle reste entièrement dans la barre, sous la vidéo (la fenêtre fille de
    // la vidéo masquerait ce qui la déborde).
    for x in [seek.left, seek.left + 1.0, seek.left + seek.width - 1.0] {
        move_to(main.window(), x, seek.y);
        let bubble = read_main();
        assert!(!bubble.text.is_empty());
        assert!(bubble.x >= seek.left - 0.5, "bord gauche : {} < {}", bubble.x, seek.left);
        assert!(bubble.x + bubble.width <= seek.left + seek.width + 0.5, "bord droit");
        assert!(bubble.y >= video_bottom, "la bulle ({}) dépasse sur la vidéo ({video_bottom})", bubble.y);
    }

    // Critère 5 : un glisser garde la bulle, même hors de la barre, et elle suit ; la souris qui sort la fait disparaître.
    let position = LogicalPosition::new(seek.left + 10.0, seek.y);
    main.window().dispatch_event(WindowEvent::PointerMoved { position });
    main.window().dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    let dragged = seek.left + seek.width * 0.75;
    move_to(main.window(), dragged, seek.y - 80.0);
    assert_eq!(read_main().text, label_at(&seek, dragged), "pendant le glisser");
    main.window().dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
    settle();
    move_to(main.window(), mid, seek.y);
    assert!(!read_main().text.is_empty());
    exit(main.window());
    assert_eq!(read_main().text, "", "souris sortie de la fenêtre");
    move_to(main.window(), mid, seek.y);
    move_to(main.window(), mid, video_bottom - 40.0);
    assert_eq!(read_main().text, "", "souris montée sur la vidéo");

    // Critère 6 : une durée inconnue (0) ou un écran sans vidéo : barre inactive, aucune bulle.
    main.set_duration_seconds(0.0);
    move_to(main.window(), mid, seek.y);
    assert_eq!(read_main().text, "", "durée inconnue");
    main.set_duration_seconds(DURATION);
    for screen in [1, 3] {
        main.set_screen(screen);
        move_to(main.window(), mid, seek.y);
        assert_eq!(read_main().text, "", "écran {screen} : ouverture ou erreur");
    }
    main.set_screen(2);
    move_to(main.window(), mid, seek.y);
    assert!(!read_main().text.is_empty(), "retour à la lecture");
    exit(main.window());

    // Critère 7 : thèmes de police 16, 20 et 40 : la bulle ne recouvre jamais la zone de la vidéo ; si la place manque
    // au-dessus de la piste, elle passe dessous.
    for (font, spacing, control, expected_above) in
        [(16.0, 12.0, 44.0, true), (20.0, 16.0, 56.0, true), (40.0, 48.0, 96.0, true), (40.0, 12.0, 44.0, false)]
    {
        let theme = main.global::<Theme>();
        theme.set_font_size(font);
        theme.set_spacing(spacing);
        theme.set_control_height(control);
        settle();
        let video_bottom = main.get_vy() + main.get_vh();
        let seek = seek_extent(main.window(), &read_main, 1000.0, 640.0);
        move_to(main.window(), seek.left + seek.width / 2.0, seek.y);
        let bubble = read_main();
        assert!(!bubble.text.is_empty(), "police {font}");
        assert!(
            bubble.y >= video_bottom,
            "police {font} : bulle à {} sous la vidéo qui finit à {video_bottom}",
            bubble.y
        );
        assert!(bubble.y + bubble.height <= 640.0, "police {font} : bulle hors fenêtre");
        // Les thèmes fournis (police 16 et 20) gardent la bulle au-dessus de la piste (milieu de la barre) ; une police de
        // 40 px dans une barre de 44 px (thème personnalisé) n'y tient plus : repli sous la piste, jamais sur la vidéo.
        let above_track = bubble.y + bubble.height <= seek.y - control / 2.0 - 4.0 + 2.0;
        assert_eq!(
            above_track, expected_above,
            "police {font}/{control} : bulle {} (haut) {} (bas de la barre {})",
            bubble.y, bubble.height, seek.y
        );
        exit(main.window());
    }
    let theme = main.global::<Theme>();
    theme.set_font_size(16.0);
    theme.set_spacing(12.0);
    theme.set_control_height(44.0);
    settle();

    // Critère 8 : au clavier seul, jamais de bulle (le temps de gauche suit déjà les flèches).
    main.window().dispatch_event(WindowEvent::KeyPressed { text: Key::RightArrow.into() });
    main.window().dispatch_event(WindowEvent::KeyReleased { text: Key::RightArrow.into() });
    assert_eq!(read_main().text, "");

    // Critère 9 : la barre du plein écran, fenêtre à part, a la même bulle dans sa hauteur (fenêtre de 72 px).
    let bar = BarWindow::new().expect("barre du plein écran");
    wire_seek_time_bar(&bar);
    bar.window().set_size(PhysicalSize::new(900, 72));
    bar.show().expect("show");
    bar.set_duration_seconds(DURATION);
    settle();
    let read_bar = || read_bubble!(bar);
    let seek = seek_extent(bar.window(), &read_bar, 900.0, 72.0);
    let mid = seek.left + (seek.width / 2.0).floor();
    move_to(bar.window(), mid, seek.y);
    let bubble = read_bar();
    assert_eq!(bubble.text, label_at(&seek, mid));
    assert!(bubble.y >= 0.0, "la bulle reste dans la fenêtre de la barre : {}", bubble.y);
    assert!(bubble.y + bubble.height <= 72.0);
    let bar_jumps = record_jumps(|callback| bar.on_seek_to(callback));
    click_at(bar.window(), mid, seek.y);
    assert_eq!(seek_time_label(*bar_jumps.borrow().last().expect("saut")), bubble.text);
    exit(bar.window());
    assert_eq!(read_bar().text, "");
}
