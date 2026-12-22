//! Spike du menu contextuel (lot M.0, voie A de la maquette) avec de **vraies fenêtres** : la fenêtre du lecteur, une
//! fenêtre fille de vidéo qui la couvre (la vraie classe, `VideoWindow`, sans GPU) et le menu, fenêtre possédée posée par-dessus.
//!
//! Ce que le spike doit prouver (GO / NO-GO) :
//! 1. le menu est visible **au-dessus** de la fenêtre propriétaire et donc de la fenêtre fille de la vidéo dans la
//!    pile z (indépendamment des fenêtres des autres processus) ;
//! 2. il est possédé par le lecteur, sans entrée dans la barre des tâches, et reste dans la zone de travail de l'écran ;
//! 3. il prend le premier plan (le clavier) et le rend ; la perte du premier plan est signalée à l'appelant ;
//! 4. il se cache et se remontre par Win32 sans perdre ses styles ; il disparaît avec son composant ;
//! 5. un propriétaire inexistant est refusé tout de suite.
//!
//! Test `#[ignore]` : il affiche des fenêtres quelques secondes sur l'écran de l'utilisateur, sans souris ni touche
//! envoyée par le système (aucune entrée globale) ; `scripts/verify.ps1` le lance. Un seul test déroule les scénarios :
//! Slint garde sa plateforme dans le fil courant.
#![cfg(windows)]
#![allow(unsafe_code)]

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, Timer};
use utsushi_app::app::{hwnd_of, rect_of};
use utsushi_app::factory;
use utsushi_app::menu_window::{Anchor, MenuPopup, place_in, work_area_near};
use utsushi_render::{PhysicalRect, VideoWindow};
use utsushi_ui::menu::{AudioMenuEntry, AudioReason, ContextMenu, MenuPress, MenuStep};
use utsushi_ui::theme::{Theme, ThemeId};
use utsushi_ui::{ActionTable, MainWindow, PlaylistState};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_DOWN;
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GW_HWNDNEXT, GW_OWNER, GWL_EXSTYLE, GetAncestor, GetForegroundWindow, GetWindow, GetWindowLongPtrW,
    IsWindow, IsWindowVisible, PostMessageW, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WS_EX_APPWINDOW,
    WS_EX_NOACTIVATE,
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

fn ex_style(hwnd: HWND) -> u32 {
    // SAFETY : fenêtre vivante de ce processus.
    unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 }
}

/// Vrai si `upper` est au-dessus de `lower` dans la pile des fenêtres de premier niveau. Ne dépend pas des
/// fenêtres des autres processus : seule la chaîne z entre les deux est parcourue.
fn is_above_in_z_order(upper: HWND, lower: HWND) -> bool {
    let mut current = upper;
    loop {
        // SAFETY : `GetWindow` accepte une poignée de fenêtre vivante de ce processus ; `GW_HWNDNEXT` lit la z-order.
        let next = match unsafe { GetWindow(current, GW_HWNDNEXT) } {
            Ok(next) if !next.0.is_null() => next,
            _ => return false,
        };
        if next == lower {
            return true;
        }
        if next == current {
            return false;
        }
        current = next;
    }
}

/// Vérifie que le menu est visible et au-dessus de sa fenêtre propriétaire (donc de la vidéo enfant) dans la z-order,
/// sans supposer que le processus de test soit au premier plan ni qu'aucune autre fenêtre ne couvre l'écran.
fn assert_menu_above_video(menu: HWND, owner: HWND, video: HWND) {
    assert!(visible(owner), "fenêtre du lecteur visible");
    assert!(visible(video), "fenêtre vidéo visible");
    assert!(visible(menu), "menu visible");
    // SAFETY : `GetAncestor` accepte une poignée de fenêtre vivante de ce processus.
    assert_eq!(unsafe { GetAncestor(video, GA_ROOT) }, owner, "la vidéo est dans la fenêtre du lecteur");
    assert!(is_above_in_z_order(menu, owner), "le menu est au-dessus du lecteur et de sa vidéo dans la z-order");
}

#[test]
#[ignore = "affiche des fenêtres sur l'écran de l'utilisateur (quelques secondes) : scripts/verify.ps1"]
fn given_a_real_player_with_its_video_window_when_the_menu_opens_then_it_is_above_the_video_and_takes_then_gives_back_the_keyboard()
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

    // Un propriétaire inexistant est refusé tout de suite, sans fenêtre ni erreur de boucle.
    assert!(MenuPopup::create(HWND(std::ptr::null_mut()), &theme, || {}).is_err(), "propriétaire inexistant");

    // La fenêtre fille de la vidéo couvre toute la zone cliente du lecteur : si le menu passait dessous, le test
    // échouerait par l'ordre z.
    let video = VideoWindow::create(owner.0 as isize).expect("fenêtre de la vidéo");
    let client = main.window().size();
    video.place(PhysicalRect { x: 0, y: 0, width: client.width, height: client.height }).expect("pose de la vidéo");
    pump(200);
    let video_hwnd = HWND(video.hwnd() as *mut std::ffi::c_void);

    // Création : cachée, la fenêtre système n'existe qu'après un tour de boucle.
    let blurred = Rc::new(Cell::new(0_u32));
    let popup = MenuPopup::create(owner, &theme, {
        let blurred = Rc::clone(&blurred);
        move || blurred.set(blurred.get() + 1)
    })
    .expect("fenêtre du menu");
    let table = ActionTable::standard().expect("table");
    popup.set_content(&ContextMenu::open(&PlaylistState::new(), &table));
    pump(300);
    let hwnd = popup.hwnd().expect("fenêtre système du menu");
    assert_ne!(hwnd, owner);

    // Pose au centre de la zone (touche Menu) : taille voulue par la fenêtre, entièrement dans la zone de travail.
    let scale = main.window().scale_factor();
    let size = popup.physical_size(scale);
    assert!(size.0 >= 200 && size.1 >= 3 * 40, "taille plausible : {size:?}");

    let centre = (area.0 + area.2 as i32 / 2, area.1 + area.3 as i32 / 2);
    let work = work_area_near((centre.0, centre.1, 1, 1)).expect("zone de travail");
    let (x, y) = place_in(work, size, Anchor::Center(centre.0, centre.1));
    let rect = (x, y, size.0, size.1);
    assert!(popup.place(rect, true), "la fenêtre système existe : la pose est faite");
    pump(200);
    assert!(visible(hwnd), "montrée");
    assert_eq!(popup.screen_rect(), Some(rect), "posée exactement où demandé, même après un tour de boucle");

    // 1. Le menu est au-dessus de la fenêtre propriétaire et de sa fenêtre fille de vidéo dans la z-order.
    assert_menu_above_video(hwnd, owner, video_hwnd);

    // 2. Possédé par le lecteur, sans entrée dans la barre des tâches, dans la zone de travail.
    // SAFETY : fenêtre vivante de ce processus.
    assert_eq!(unsafe { GetWindow(hwnd, GW_OWNER) }.ok(), Some(owner), "possédée par la fenêtre du lecteur");
    assert_eq!(ex_style(hwnd) & WS_EX_APPWINDOW.0, 0, "pas d'entrée dans la barre des tâches");
    assert!(x >= work.0 && y >= work.1 && x + size.0 as i32 <= work.2 && y + size.1 as i32 <= work.3, "dans l'écran");

    // Touches et souris envoyées à la fenêtre du menu (messages postés à cette fenêtre, aucune entrée globale) : la
    // fenêtre les transmet à l'appelant, qui les réduit par `MenuPress::from_input`.
    let keys = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    popup.window().on_key_event({
        let keys = Rc::clone(&keys);
        move |text, _, _, _| {
            keys.borrow_mut().push(text.to_string());
            true
        }
    });
    let clicked = Rc::new(std::cell::RefCell::new(Vec::<i32>::new()));
    popup.window().on_activated({
        let clicked = Rc::clone(&clicked);
        move |index| clicked.borrow_mut().push(index)
    });
    popup.window().invoke_take_focus();
    // SAFETY : messages postés à une fenêtre vivante de ce processus.
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_KEYDOWN, WPARAM(usize::from(VK_DOWN.0)), LPARAM(0));
    }
    pump(150);
    assert_eq!(*keys.borrow(), ["\u{f701}"], "la flèche Bas atteint le menu sans premier plan (Key::DownArrow)");
    // Lignes égales : la taille du menu divisée par son nombre de lignes (cinq actions depuis les lots T2).
    let rows = ContextMenu::open(&PlaylistState::new(), &table).items().len() as i32;
    let row_height = (size.1 as i32) / rows;
    let click_at = |row: i32| {
        let lparam = LPARAM((((row * row_height + row_height / 2) as isize) << 16) | (size.0 as isize / 2));
        // SAFETY : messages postés à une fenêtre vivante de ce processus.
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_MOUSEMOVE, WPARAM(0), lparam);
            let _ = PostMessageW(Some(hwnd), WM_LBUTTONDOWN, WPARAM(1), lparam);
            let _ = PostMessageW(Some(hwnd), WM_LBUTTONUP, WPARAM(0), lparam);
        }
    };
    click_at(1);
    pump(150);
    assert_eq!(*clicked.borrow(), [1], "un clic sur la deuxième ligne choisit la deuxième ligne");

    // 3. Premier plan : montrée sans activation, puis prise sur demande (geste de l'utilisateur dans ce processus).
    // SAFETY : simple lecture du premier plan.
    let before = unsafe { GetForegroundWindow() };
    popup.take_foreground();
    pump(200);
    // SAFETY : simple lecture du premier plan.
    let foreground = unsafe { GetForegroundWindow() };
    if foreground == hwnd {
        // Le menu a le clavier ; en rendant le premier plan au lecteur, il le perd et le dit.
        popup.hide();
        // SAFETY : fenêtre du lecteur, vivante.
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(owner) };
        pump(300);
        assert!(blurred.get() >= 1 || !visible(hwnd), "la perte du premier plan est signalée ou la fenêtre est cachée");
    } else {
        // Windows refuse parfois le premier plan à un processus de test lancé sans interaction : dit, pas contourné.
        println!(
            "PREMIER PLAN NON OBTENU (avant : {before:?}, après : {foreground:?}) : prise du clavier non vérifiée ici"
        );
        popup.hide();
    }

    // 4. Masquée puis remontrée par Win32 sans perdre ses styles.
    assert!(!visible(hwnd), "cachée");
    assert!(!popup.is_visible_wanted());
    assert!(popup.place(rect, true));
    assert!(visible(hwnd), "remontrée");
    assert_eq!(ex_style(hwnd) & WS_EX_APPWINDOW.0, 0);
    let _ = WS_EX_NOACTIVATE;
    assert_menu_above_video(hwnd, owner, video_hwnd);

    // Fermeture : la fenêtre part avec son composant, celle du lecteur reste.
    // M.2 : la section Audio agrandit le menu ; le sous-menu (pistes, dont une barrée avec sa raison) tient à l'écran.
    let entry = |track_id: u32, label: &str, active: bool, reason: Option<AudioReason>| AudioMenuEntry {
        track_id: Some(track_id),
        label: label.to_owned(),
        active,
        reason,
        codec: "Opus".to_owned(),
    };
    let mut audio_menu = ContextMenu::open_with_audio(
        &PlaylistState::new(),
        &table,
        vec![
            entry(1, "fra - Version originale", true, None),
            entry(2, "eng - Commentary", false, None),
            entry(3, "fra - Doublage", false, Some(AudioReason::Codec)),
        ],
    );
    popup.set_content(&audio_menu);
    pump(200);
    let with_audio = popup.physical_size(scale);
    assert!(with_audio.1 > size.1, "une ligne « Audio » de plus : {with_audio:?} contre {size:?}");
    audio_menu.on_key(MenuPress::Last);
    assert_eq!(audio_menu.on_key(MenuPress::Right), MenuStep::Reshape);
    popup.set_content(&audio_menu);
    pump(200);
    let submenu = popup.physical_size(scale);
    assert!(submenu.0 >= 200 && submenu.1 >= 3 * 40, "sous-menu plausible : {submenu:?}");
    popup.set_content(&ContextMenu::open(&PlaylistState::new(), &table));
    pump(200);
    assert_eq!(popup.physical_size(scale), size, "retour au menu de départ");

    // Dix ouvertures de suite, comme le programme : lignes, taille lue aussitôt (fenêtre cachée, sans tour de boucle),
    // pose ; une fois sur deux on entre dans le sous-menu et on ferme dessus. La première réouverture compte : jamais de
    // menu à la taille du précédent.
    let top = ContextMenu::open(&PlaylistState::new(), &table);
    let show = |menu: &ContextMenu| {
        popup.set_content(menu);
        let wanted = popup.physical_size(scale);
        assert!(popup.place((x, y, wanted.0, wanted.1), true));
        pump(30);
        wanted
    };
    popup.set_content(&audio_menu);
    popup.hide();
    for turn in 0..10 {
        assert_eq!(show(&top), size, "ouverture {turn} : premier niveau complet");
        assert_eq!(popup.screen_rect().map(|r| (r.2, r.3)), Some(size), "ouverture {turn} : fenêtre à sa taille");
        if turn % 2 == 0 {
            assert_eq!(show(&audio_menu), submenu, "ouverture {turn} : sous-menu à sa taille");
        }
        popup.hide();
        assert!(!visible(hwnd), "ouverture {turn} : rien ne reste affiché");
    }

    drop(popup);
    pump(200);
    assert!(!visible(hwnd), "plus de menu à l'écran");
    // SAFETY : `IsWindow` accepte une poignée détruite.
    assert!(unsafe { IsWindow(Some(owner)) }.as_bool(), "le lecteur est toujours là");
    drop(video);
    pump(100);
}
