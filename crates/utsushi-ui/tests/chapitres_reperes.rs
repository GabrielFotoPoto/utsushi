//! Tests headless Slint des repères de chapitres sur la barre (#76, lot Navigation L1, critères 1 à 7).

use std::cell::RefCell;
use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, ModelRc, PhysicalSize, VecModel};
use utsushi_ui::model::Chapter;
use utsushi_ui::temps::{chapter_marker_ratios, seek_hover_label, seek_target_seconds, seek_time_label};
use utsushi_ui::view::SeekTime;
use utsushi_ui::{BarWindow, MainWindow, wire_seek_time_bar, wire_seek_time_main};

const DURATION_S: f32 = 1200.0;
const DURATION_US: i64 = 1_200_000_000;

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
    let pos = LogicalPosition::new(x, y);
    window.dispatch_event(WindowEvent::PointerMoved { position: pos });
    window.dispatch_event(WindowEvent::PointerPressed { position: pos, button: PointerEventButton::Left });
    window.dispatch_event(WindowEvent::PointerReleased { position: pos, button: PointerEventButton::Left });
    settle();
}

fn exit(window: &slint::Window) {
    window.dispatch_event(WindowEvent::PointerExited);
    settle();
}

struct Bubble {
    text: String,
    x: f32,
    y: f32,
    width: f32,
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
        }
    }};
}

fn find_seek(window: &slint::Window, read: &dyn Fn() -> Bubble, width: f32, height: f32) -> (f32, f32, f32) {
    let mut y = height - 1.0;
    loop {
        assert!(y > 0.0, "barre introuvable");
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
    (left, right - left + 1.0, y)
}

#[test]
fn given_chapters_when_rendered_in_main_and_fullscreen_then_l1_criteria_hold() {
    slint::platform::set_platform(Box::new(Headless)).expect("plateforme sans écran");

    let chapters = vec![
        Chapter { start_us: 0, title: "ZZ-TEST-Ouverture".into() },
        Chapter { start_us: 300_000_000, title: "".into() },
        Chapter {
            start_us: 600_000_000,
            title: "ZZ-TEST-Titre\u{0007}\u{2066} vraiment tres tres long qui depasse largement la largeur".into(),
        },
        Chapter { start_us: 1_500_000_000, title: "ZZ-TEST-Hors-duree".into() },
    ];

    // Critère 1 : rien au-delà de la durée.
    let ratios = chapter_marker_ratios(&chapters, DURATION_US);
    assert_eq!(ratios.len(), 3);
    assert!((ratios[0] - 0.0).abs() < 1e-4);
    assert!((ratios[1] - 0.25).abs() < 1e-4);
    assert!((ratios[2] - 0.5).abs() < 1e-4);

    let main = MainWindow::new().expect("MainWindow");
    wire_seek_time_main(&main);
    let ch_model = chapters.clone();
    main.global::<SeekTime>()
        .on_bubble_label(move |seconds| seek_hover_label(seconds, &ch_model, DURATION_US, true, "Chapitre").into());
    main.window().set_size(PhysicalSize::new(500, 420));
    main.show().expect("show");
    main.set_screen(2);
    main.set_duration_seconds(DURATION_S);
    main.set_chapter_markers(ModelRc::new(VecModel::from(ratios.clone())));
    main.set_pref_show_chapter_markers(true);
    settle();

    let read_main = || read_bubble!(main);
    let (left, width, y) = find_seek(main.window(), &read_main, 500.0, 420.0);

    // Critère 3 : bulle = heure arrondie à la seconde + titre.
    let x1 = left + width * 0.10;
    move_to(main.window(), x1, y);
    let b1 = read_main();
    let expected_s = seek_target_seconds((x1 - left) / width, DURATION_S);
    assert_eq!(b1.text, format!("{} - ZZ-TEST-Ouverture", seek_time_label(expected_s)));

    // Critère 4 : titre vide -> « Chapitre 2 ».
    let x2 = left + width * 0.30;
    move_to(main.window(), x2, y);
    let b2 = read_main();
    assert!(b2.text.ends_with(" - Chapitre 2"), "obtenu : {}", b2.text);

    // Critère 4 : titre long + contrôle/bidi nettoyé, bulle contenue dans la fenêtre de 500 px.
    let x3 = left + width * 0.70;
    move_to(main.window(), x3, y);
    let b3 = read_main();
    assert!(!b3.text.contains('\u{0007}') && !b3.text.contains('\u{2066}'), "{}", b3.text);
    assert!(b3.x >= 0.0 && b3.x + b3.width <= 500.5, "x={} w={}", b3.x, b3.width);

    // Critère 5 : désactivé -> heure seule dans la bulle.
    main.set_pref_show_chapter_markers(false);
    move_to(main.window(), x1, y);
    let b_off = read_main();
    assert_eq!(b_off.text, seek_time_label(expected_s));

    // Critère 2 : durée inconnue -> aucune bulle.
    main.set_pref_show_chapter_markers(true);
    main.set_duration_seconds(0.0);
    move_to(main.window(), x1, y);
    assert_eq!(read_main().text, "");

    // Critère 2 : sans chapitres avec une durée connue -> aucun repère, bulle avec heure seule.
    assert!(chapter_marker_ratios(&[], DURATION_US).is_empty());
    main.set_duration_seconds(DURATION_S);
    main.set_chapter_markers(ModelRc::new(VecModel::from(Vec::<f32>::new())));
    settle();
    move_to(main.window(), x1, y);
    assert_eq!(read_main().text, seek_time_label(expected_s));

    // Critère 6 : plein écran (BarWindow, 500x72) : bulle jamais rognée en haut.
    let bar = BarWindow::new().expect("BarWindow");
    wire_seek_time_bar(&bar);
    let bar_ch = chapters.clone();
    bar.global::<SeekTime>()
        .on_bubble_label(move |seconds| seek_hover_label(seconds, &bar_ch, DURATION_US, true, "Chapitre").into());
    bar.window().set_size(PhysicalSize::new(500, 72));
    bar.show().expect("show");
    bar.set_duration_seconds(DURATION_S);
    bar.set_chapter_markers(ModelRc::new(VecModel::from(ratios)));
    bar.set_show_chapter_markers(true);
    settle();

    let read_bar = || read_bubble!(bar);
    let (bleft, bwidth, by) = find_seek(bar.window(), &read_bar, 500.0, 72.0);
    let bx = bleft + bwidth * 0.70;
    move_to(bar.window(), bx, by);
    let bb = read_bar();
    assert!(bb.y >= 0.0, "bulle rognée en haut : {}", bb.y);
    assert!(bb.x >= 0.0 && bb.x + bb.width <= 500.5, "x={} w={}", bb.x, bb.width);

    // Critère 7 : 128 chapitres -> clic et glissement toujours opérationnels.
    let many: Vec<Chapter> =
        (0..128).map(|i| Chapter { start_us: i * 9_000_000, title: format!("ZZ-TEST-{i}") }).collect();
    let many_ratios = chapter_marker_ratios(&many, DURATION_US);
    assert_eq!(many_ratios.len(), 128);
    bar.set_chapter_markers(ModelRc::new(VecModel::from(many_ratios)));
    settle();
    let jumps = Rc::new(RefCell::new(Vec::new()));
    let sink = jumps.clone();
    bar.on_seek_to(move |s| sink.borrow_mut().push(s));
    click_at(bar.window(), bleft + bwidth * 0.5, by);
    assert!(!jumps.borrow().is_empty());
    let start = LogicalPosition::new(bleft + bwidth * 0.2, by);
    bar.window().dispatch_event(WindowEvent::PointerMoved { position: start });
    bar.window().dispatch_event(WindowEvent::PointerPressed { position: start, button: PointerEventButton::Left });
    move_to(bar.window(), bleft + bwidth * 0.8, by);
    bar.window().dispatch_event(WindowEvent::PointerReleased {
        position: LogicalPosition::new(bleft + bwidth * 0.8, by),
        button: PointerEventButton::Left,
    });
    settle();
    assert!(jumps.borrow().len() >= 2);
}
