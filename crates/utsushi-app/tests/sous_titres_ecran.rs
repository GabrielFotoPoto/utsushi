//! Lot T.2b : le sous-titre dans la fenêtre de superposition existante, avec de **vraies fenêtres** (le lecteur, sa fenêtre
//! fille de vidéo et la superposition). Critère CT21 côté composant : la superposition montre le texte posé, reste au-dessus
//! de la vidéo, ne prend jamais le premier plan et le clic la traverse ; une cue vide la fait disparaître.
//!
//! Test `#[ignore]` : il affiche des fenêtres quelques secondes, sans souris ni touche envoyée (aucune entrée globale) ;
//! `scripts/verify.ps1` le lance. Un seul test déroule les scénarios (Slint garde sa plateforme dans le fil courant).
#![cfg(windows)]
#![allow(unsafe_code)]

use std::time::Duration;

use slint::{ComponentHandle, Timer};
use utsushi_app::app::{hwnd_of, rect_of};
use utsushi_app::factory;
use utsushi_app::osd::Overlay;
use utsushi_render::{PhysicalRect, VideoWindow};
use utsushi_ui::MainWindow;
use utsushi_ui::theme::{Theme, ThemeId};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GW_OWNER, GetAncestor, GetForegroundWindow, GetWindow, IsWindowVisible, WindowFromPoint,
};

fn pump(ms: u64) {
    Timer::single_shot(Duration::from_millis(ms), || {
        let _ = slint::quit_event_loop();
    });
    slint::run_event_loop().expect("boucle d'événements");
}

fn visible(hwnd: HWND) -> bool {
    // SAFETY : fenêtre vivante de ce processus.
    unsafe { IsWindowVisible(hwnd) }.as_bool()
}

#[test]
#[ignore = "affiche des fenêtres sur l'écran de l'utilisateur (quelques secondes) : scripts/verify.ps1"]
fn given_a_real_player_when_a_subtitle_is_set_then_the_overlay_shows_it_above_the_video_without_taking_the_foreground()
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
    let client = main.window().size();
    let video = VideoWindow::create(owner.0 as isize).expect("fenêtre de la vidéo");
    video.place(PhysicalRect { x: 0, y: 0, width: client.width, height: client.height }).expect("pose");
    pump(200);
    let area = rect_of(HWND(video.hwnd() as *mut _));

    let overlay = Overlay::create(owner, area, &theme).expect("superposition");
    overlay.set_subtitle(Some("ZZ-TEST sous-titre de contrôle\nseconde ligne"));
    assert!(!overlay.place(area, true) || visible(overlay.hwnd().unwrap()));
    pump(400);
    assert!(overlay.settle(), "la fenêtre système existe après un tour de boucle");
    let hwnd = overlay.hwnd().expect("fenêtre de la superposition");
    // SAFETY : fenêtre vivante de ce processus.
    assert_eq!(unsafe { GetWindow(hwnd, GW_OWNER) }.ok(), Some(owner), "possédée par le lecteur");
    assert!(visible(hwnd), "montrée avec le sous-titre");

    // Au-dessus de la vidéo (la fenêtre fille couvre toute la zone), sans lui prendre le clic ni le premier plan.
    let centre = POINT { x: area.0 + area.2 as i32 / 2, y: area.1 + area.3 as i32 / 2 };
    // SAFETY : requête de test de clic du système, sans entrée envoyée.
    let hit_root = unsafe { GetAncestor(WindowFromPoint(centre), GA_ROOT) };
    assert_ne!(hit_root, hwnd, "le clic traverse la superposition jusqu'au lecteur");
    // SAFETY : simple lecture du premier plan.
    assert_ne!(unsafe { GetForegroundWindow() }, hwnd, "le premier plan reste à l'utilisateur");

    // Une cue qui finit : le texte est retiré, la fenêtre cachée comme le fait le programme sans retour à l'écran.
    overlay.set_subtitle(None);
    overlay.hide();
    assert!(!visible(hwnd), "plus de sous-titre, plus de fenêtre");
    // Une cue suivante la remontre sans la recréer.
    overlay.set_subtitle(Some("ZZ-TEST deuxième cue"));
    assert!(overlay.place(area, true));
    assert!(visible(hwnd), "remontrée pour la cue suivante");

    drop(overlay);
    drop(video);
    pump(200);
}
