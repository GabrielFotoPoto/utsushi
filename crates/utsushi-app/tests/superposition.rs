//! La superposition des retours à l'écran avec de **vraies fenêtres** (sous-lot 2.8) : une fenêtre de lecteur réelle et la
//! superposition posée dessus. Couvre C61 (suit la fenêtre, ne prend jamais le premier plan), C62 (échec de création : le
//! lecteur continue), C64 (le clic traverse, pas d'entrée dans la barre des tâches) et la condition 3 du spike S73
//! (masquée et remontrée par Win32 sans perdre ses styles).
//!
//! Test `#[ignore]` : il affiche des fenêtres sur l'écran de l'utilisateur, quelques secondes, sans souris ni touche
//! envoyée (aucune entrée globale) ; `scripts/verify.ps1` le lance. Slint garde sa plateforme dans le fil courant : un
//! seul test déroule les scénarios, la boucle d'événements tournant par tranches entre deux vérifications.
#![cfg(windows)]
#![allow(unsafe_code)]

use std::time::Duration;

use slint::{ComponentHandle, Timer};
use utsushi_app::app::{hwnd_of, rect_of};
use utsushi_app::factory::{self, WindowSpec};
use utsushi_app::osd::Overlay;
use utsushi_ui::osd::OsdMessage;
use utsushi_ui::theme::{Theme, ThemeId};
use utsushi_ui::{MainWindow, OsdWindow};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::UI::WindowsAndMessaging::{
    GW_OWNER, GWL_EXSTYLE, GetForegroundWindow, GetWindow, GetWindowLongPtrW, GetWindowRect, IsWindow, IsWindowVisible,
    WS_EX_LAYERED, WS_EX_TRANSPARENT, WindowFromPoint,
};

/// Laisse tourner la boucle d'événements `ms` millisecondes (Slint reçoit les messages de ses fenêtres).
fn pump(ms: u64) {
    Timer::single_shot(Duration::from_millis(ms), || {
        let _ = slint::quit_event_loop();
    });
    slint::run_event_loop().expect("boucle d'événements");
}

fn ex_style(hwnd: HWND) -> u32 {
    // SAFETY : fenêtre vivante de ce processus.
    unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 }
}

fn window_rect(hwnd: HWND) -> (i32, i32, u32, u32) {
    let mut r = RECT::default();
    // SAFETY : fenêtre vivante de ce processus ; `r` est locale.
    let _ = unsafe { GetWindowRect(hwnd, &mut r) };
    (r.left, r.top, (r.right - r.left) as u32, (r.bottom - r.top) as u32)
}

fn visible(hwnd: HWND) -> bool {
    // SAFETY : fenêtre vivante de ce processus.
    unsafe { IsWindowVisible(hwnd) }.as_bool()
}

#[test]
#[ignore = "affiche des fenêtres sur l'écran de l'utilisateur (quelques secondes) : scripts/verify.ps1"]
fn given_a_real_player_window_when_the_overlay_is_used_then_it_follows_it_never_takes_the_foreground_and_clicks_pass_through()
 {
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .with_winit_window_attributes_hook(factory::window_attributes)
        .select()
        .expect("moteur logiciel");
    let theme = Theme::builtin(ThemeId::Dark).unwrap();
    let main = MainWindow::new().expect("fenêtre du lecteur");
    main.show().expect("affichage");
    pump(400);
    let owner = hwnd_of(main.window()).expect("fenêtre système du lecteur");
    let area = rect_of(owner);

    // C62 : un propriétaire qui n'existe plus ou une zone vide sont refusés tout de suite, sans fenêtre ni erreur de boucle.
    assert!(Overlay::create(HWND(std::ptr::null_mut()), area, &theme).is_err(), "propriétaire inexistant");
    assert!(Overlay::create(owner, (0, 0, 0, 120), &theme).is_err(), "zone vide");

    // Création : la fenêtre système n'existe qu'après un tour de boucle ; la demande de pose est gardée jusque-là.
    let overlay = Overlay::create(owner, area, &theme).expect("superposition");
    overlay.set_message(Some(OsdMessage::skip(5_000_000).unwrap()));
    overlay.place(area, true);
    pump(400);
    assert!(overlay.settle(), "la fenêtre système existe après un tour de boucle");
    assert!(!overlay.has_failed());
    let hwnd = overlay.hwnd().expect("fenêtre de la superposition");
    assert_ne!(hwnd, owner);

    // C64 : possédée par le lecteur, clic traversant (`WS_EX_TRANSPARENT` avec `WS_EX_LAYERED`), visible.
    // SAFETY : fenêtre vivante de ce processus.
    assert_eq!(unsafe { GetWindow(hwnd, GW_OWNER) }.ok(), Some(owner), "possédée par la fenêtre du lecteur");
    let style = ex_style(hwnd);
    assert!(style & WS_EX_TRANSPARENT.0 != 0 && style & WS_EX_LAYERED.0 != 0, "clic traversant : {style:#x}");
    assert!(visible(hwnd), "montrée");
    assert_eq!(window_rect(hwnd), area, "posée exactement sur la zone vidéo");
    let centre = POINT { x: area.0 + area.2 as i32 / 2, y: area.1 + area.3 as i32 / 2 };
    // SAFETY : requête de test de clic du système, sans entrée envoyée.
    assert_ne!(unsafe { WindowFromPoint(centre) }, hwnd, "le point sous la superposition ne lui appartient pas");

    // C61 : vingt retours d'affilée, et le premier plan n'est jamais la superposition.
    for amount in 1..=20 {
        overlay.set_message(OsdMessage::skip(i64::from(amount) * 1_000_000));
        pump(15);
        // SAFETY : simple lecture du premier plan.
        assert_ne!(unsafe { GetForegroundWindow() }, hwnd, "retour {amount} : le premier plan reste à l'utilisateur");
    }

    // C61 : elle suit la fenêtre quand sa zone change (déplacement et redimensionnement).
    let moved = (area.0 + 40, area.1 + 30, area.2 - 100, area.3 - 80);
    assert!(overlay.place(moved, true));
    assert_eq!(window_rect(hwnd), moved, "recalée sur la nouvelle zone");
    pump(100);
    assert_eq!(window_rect(hwnd), moved, "et elle y reste");

    // Condition 3 du spike : masquée puis remontrée par Win32, sans perdre ses styles ni le clic traversant.
    overlay.hide();
    assert!(!visible(hwnd), "cachée");
    assert!(!overlay.is_visible_wanted());
    assert!(overlay.place(area, true));
    assert!(visible(hwnd), "remontrée");
    assert_eq!(ex_style(hwnd) & (WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0), WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0);
    // SAFETY : simple lecture du premier plan.
    assert_ne!(unsafe { GetForegroundWindow() }, hwnd, "remontrée sans activation");

    // Fermeture : la fenêtre part avec la superposition, celle du lecteur reste.
    drop(overlay);
    pump(200);
    assert!(!visible(hwnd), "plus de superposition à l'écran");
    // SAFETY : `IsWindow` accepte une poignée détruite.
    assert!(unsafe { IsWindow(Some(owner)) }.as_bool(), "le lecteur est toujours là");

    // C62 : une fenêtre dont le propriétaire disparaît entre le contrôle et la création échoue **dans la boucle** (spike S73,
    // section 6) : la boucle rend l'erreur, la fenêtre est jetée, la boucle est relancée et le lecteur continue.
    let doomed = factory::create(
        WindowSpec { owner: Some(0x00DE_AD00), rect: Some((0, 0, 200, 100)), transparent: true },
        OsdWindow::new,
    )
    .expect("la construction réussit");
    doomed.show().expect("show() rend Ok : l'erreur arrive plus tard, dans la boucle");
    let mut doomed = Some(doomed);
    let (mut runs, mut dropped) = (0, 0);
    Timer::single_shot(Duration::from_millis(500), || {
        let _ = slint::quit_event_loop();
    });
    let result = factory::run_resilient(
        || {
            runs += 1;
            slint::run_event_loop()
        },
        || {
            let failed = doomed.take().is_some_and(|window| hwnd_of(window.window()).is_none());
            dropped += u32::from(failed);
            failed
        },
    );
    assert!(result.is_ok(), "le lecteur continue : {result:?}");
    assert_eq!((runs, dropped), (2, 1), "une relance après l'échec, la fenêtre fautive jetée une fois");
    // SAFETY : `IsWindow` accepte n'importe quelle poignée.
    assert!(unsafe { IsWindow(Some(owner)) }.as_bool(), "la fenêtre du lecteur a survécu à l'échec");
    pump(100);
}
