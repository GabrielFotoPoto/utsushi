//! Les vraies fenêtres Slint (celles du programme), sans écran : une plateforme logicielle sans fenêtre système
//! reçoit les touches et rend les textes. Couvre C21 (ordre de focus, focus jamais perdu ni pris par la vidéo,
//! toutes les fonctions au clavier) et C23 (langue du système, repli, changement de langue à chaud, texte jamais
//! vide), sur les composants de `ui/*.slint`, pas sur une copie.
//!
//! Slint garde sa plateforme et sa langue dans le fil courant : un seul test, qui déroule les scénarios dans
//! l'ordre (la langue choisie par l'un est rétablie avant le suivant).

use std::cell::RefCell;
use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PlatformError, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, PhysicalSize, SharedString};
use utsushi_ui::actions::{ActionTable, Modifiers, input_from_slint};
use utsushi_ui::view::Focus;
use utsushi_ui::{BarWindow, ErrorKind, Language, MainWindow, Model, Status, Texts, UserError};

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

fn press(window: &slint::Window, key: impl Into<SharedString>) {
    let text = key.into();
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
}

/// Maj+Tab : Slint le reconnaît à la touche Tab avec la touche Maj enfoncée (ou au code Backtab).
fn press_back_tab(window: &slint::Window) {
    press(window, Key::Backtab);
}

/// Laisse Slint exécuter les gestionnaires `changed` (retour du focus à la fenêtre) : en vrai, c'est la boucle d'événements.
fn settle() {
    slint::platform::update_timers_and_animations();
}

fn focused_main(main: &MainWindow) -> String {
    settle();
    main.global::<Focus>().get_current().to_string()
}

fn focused_bar(bar: &BarWindow) -> String {
    settle();
    bar.global::<Focus>().get_current().to_string()
}

/// Les touches reçues par la fenêtre, comme `app.rs` les traite : seule la table décide, un événement non lié
/// remonte à Slint (qui s'en sert pour Tab).
struct Wiring {
    model: Rc<RefCell<Model>>,
    received: Rc<RefCell<Vec<String>>>,
}

impl Wiring {
    fn new() -> Wiring {
        let table = ActionTable::standard().expect("table standard");
        Wiring { model: Rc::new(RefCell::new(Model::new(table))), received: Rc::default() }
    }

    fn key_handler(&self, window: &MainWindow) -> impl Fn(SharedString, bool, bool, bool, bool) -> bool + 'static {
        let (model, received) = (self.model.clone(), self.received.clone());
        let weak = window.as_weak();
        move |text, ctrl, alt, shift, repeat| {
            received.borrow_mut().push(text.to_string());
            let Some(input) = input_from_slint(&text, Modifiers { ctrl, alt, shift }) else { return false };
            if let Some(window) = weak.upgrade() {
                let mut m = model.borrow_mut();
                m.set_control_focused(window.get_arrows_owned_by_control());
                m.set_capture_prompt_open(window.get_capture_prompt() != 0);
            }
            let bound = model.borrow().is_bound(input);
            if bound {
                let effects = model.borrow_mut().handle_key(input, repeat, std::time::Duration::ZERO);
                if effects.contains(&utsushi_ui::Effect::CancelCapturePrompt)
                    && let Some(window) = weak.upgrade()
                {
                    window.invoke_capture_prompt_cancel();
                }
                if effects.contains(&utsushi_ui::Effect::CycleCapturePromptFocus)
                    && let Some(window) = weak.upgrade()
                {
                    window.invoke_cycle_capture_prompt_focus();
                }
            }
            bound
        }
    }
}

fn show_main() -> (MainWindow, Wiring) {
    let main = MainWindow::new().expect("fenêtre du lecteur");
    main.window().set_size(PhysicalSize::new(1000, 640));
    main.show().expect("show");
    main.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
    let wiring = Wiring::new();
    main.on_key_event(wiring.key_handler(&main));
    (main, wiring)
}

/// Les arrêts de focus rencontrés par Tab, en repartant de la fenêtre, jusqu'au retour au point de départ.
fn tab_cycle(main: &MainWindow, limit: usize) -> Vec<String> {
    main.invoke_focus_window();
    let mut stops = Vec::new();
    for _ in 0..limit {
        press(main.window(), Key::Tab);
        let now = focused_main(main);
        if now == "window" {
            break;
        }
        stops.push(now);
    }
    stops
}

#[test]
fn given_the_real_windows_without_a_screen_when_driven_by_keys_and_languages_then_c21_and_c23_hold() {
    slint::platform::set_platform(Box::new(Headless)).expect("plateforme sans écran");

    let (main, wiring) = show_main();
    // Slint choisit de lui-même la langue du système à la création de la première fenêtre (anglais sur le poste de
    // la CI, français ici) : l'application la fixe donc explicitement, et le test aussi.
    Language::French.apply().expect("français");
    texts_start_in_french(&main);
    focus_order_of_the_main_window(&main);
    keyboard_reaches_every_function(&main, &wiring);
    focus_survives_the_disappearance_of_a_control(&main, &wiring);
    the_video_area_is_never_a_focus_stop(&main);
    clearing_the_recents_asks_first(&main);
    the_excluded_folders_section_is_driven_by_keys(&main);
    volume_arrows_follow_focus_and_leave_controls_their_keys(&main, &wiring);
    the_goto_row_takes_the_keyboard_and_gives_it_back(&main, &wiring);
    the_end_choice_row_takes_the_keyboard_and_gives_it_back(&main, &wiring);
    the_fullscreen_bar_is_walkable_by_tab(&main, &wiring);
    the_minimal_view_shows_the_video_alone_and_keeps_the_error_reachable(&main);
    languages_switch_hot_and_never_show_an_empty_text(&main);
    the_goto_texts_follow_the_language(&main);
    the_loop_texts_follow_the_language(&main);
    the_volume_is_displayed_in_the_bars(&main);
    capture_prompt_keyboard_and_visibility(&main, &wiring);
}

/// Ecran de choix de capture (etats 4 et 6) : focus sur le bouton principal a l'ouverture, Tab entre les deux
/// boutons, Echap annule la capture sans quitter le plein ecran ni la vue minimale, focus rendu au lecteur ensuite,
/// et la zone video se reduit pour ne pas le recouvrir (en plein ecran et en vue minimale).
fn capture_prompt_keyboard_and_visibility(main: &MainWindow, wiring: &Wiring) {
    let cancelled = Rc::new(std::cell::Cell::new(0usize));
    let weak = main.as_weak();
    let cancelled_cb = cancelled.clone();
    main.on_capture_prompt_cancel(move || {
        cancelled_cb.set(cancelled_cb.get() + 1);
        if let Some(w) = weak.upgrade() {
            w.set_capture_prompt(0);
        }
    });

    // Mise en lecture plein ecran.
    {
        let mut model = wiring.model.borrow_mut();
        model.opening();
        model.started(60_000_000);
        let _ = model.perform(utsushi_ui::actions::ActionId::ToggleFullscreen);
        assert!(model.is_fullscreen());
    }
    main.set_prefs_open(false);
    main.set_screen(2);
    main.set_minimal(false);
    main.set_fullscreen(true);
    main.set_capture_prompt(0);
    main.window().dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(1.0, 1.0) });
    settle();

    let vh_fullscreen_idle = main.get_vh();
    assert!(vh_fullscreen_idle > 0.0, "zone video active en plein ecran");

    // Ouverture etat 1 (premier usage) en plein ecran.
    main.set_capture_prompt_sample("utsushi-capture-20261230-020000.png".into());
    main.set_capture_prompt(1);
    // Sans ecran, rien ne dessine : un evenement de pointeur fait creer le composant conditionnel.
    main.window().dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(1.0, 1.0) });
    settle();

    assert_eq!(focused_main(main), "capture-prompt-choose", "focus sur le bouton principal en plein ecran");
    assert!(
        main.get_vh() < vh_fullscreen_idle,
        "en plein ecran, la zone video doit se reduire sous l'ecran de choix ({} < {})",
        main.get_vh(),
        vh_fullscreen_idle
    );

    // Tab atteint le bouton secondaire meme en plein ecran (sans etre vole par la barre).
    press(main.window(), Key::Tab);
    assert_eq!(focused_main(main), "capture-prompt-cancel", "Tab atteint le bouton Annuler en plein ecran");

    // Echap annule la capture SANS quitter le plein ecran et rend le focus au lecteur.
    press(main.window(), Key::Escape);
    main.window().dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(1.0, 1.0) });
    settle();
    assert_eq!(cancelled.get(), 1, "Echap doit annuler la capture");
    assert_eq!(main.get_capture_prompt(), 0);
    assert!(wiring.model.borrow().is_fullscreen(), "Echap sur l'ecran de capture ne doit pas quitter le plein ecran");
    assert!(main.get_fullscreen(), "la fenetre reste en plein ecran");
    assert_eq!(focused_main(main), "window", "focus rendu au lecteur apres annulation");
    assert_eq!(main.get_vh(), vh_fullscreen_idle, "la zone video reprend toute la hauteur");

    // Passage en vue minimale (hors plein ecran).
    {
        let mut model = wiring.model.borrow_mut();
        let _ = model.perform(utsushi_ui::actions::ActionId::ExitFullscreen);
        let _ = model.perform(utsushi_ui::actions::ActionId::ToggleMinimal);
        assert!(!model.is_fullscreen() && model.is_minimal());
    }
    main.set_fullscreen(false);
    main.set_minimal(true);
    main.window().dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(1.0, 1.0) });
    settle();

    let vh_minimal_idle = main.get_vh();
    assert!(vh_minimal_idle > 0.0);

    // Ouverture etat 2 (dossier disparu) en vue minimale.
    main.set_capture_prompt(2);
    main.window().dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(1.0, 1.0) });
    settle();
    assert_eq!(focused_main(main), "capture-prompt-choose", "focus sur le bouton principal en vue minimale");
    assert!(
        main.get_vh() < vh_minimal_idle,
        "en vue minimale, la zone video doit se reduire sous l'ecran de choix ({} < {})",
        main.get_vh(),
        vh_minimal_idle
    );

    // Echap annule la capture SANS quitter la vue minimale et rend le focus au lecteur.
    press(main.window(), Key::Escape);
    settle();
    assert_eq!(cancelled.get(), 2, "Echap doit annuler la capture en vue minimale");
    assert_eq!(main.get_capture_prompt(), 0);
    assert!(wiring.model.borrow().is_minimal(), "Echap sur l'ecran de capture ne doit pas quitter la vue minimale");
    assert_eq!(focused_main(main), "window", "focus rendu au lecteur en vue minimale");

    // Nettoyage de l'etat pour ne pas perturber la suite.
    main.set_minimal(false);
    let _ = wiring.model.borrow_mut().perform(utsushi_ui::actions::ActionId::ToggleMinimal);
    settle();
}

fn the_volume_is_displayed_in_the_bars(main: &MainWindow) {
    main.set_volume(40);
    main.set_muted(false);
    settle();
    assert_eq!(main.get_volume_text(), "Volume 40 %", "la barre affiche le volume restauré");
    main.set_muted(true);
    settle();
    assert_eq!(main.get_volume_text(), "Muet");
    main.set_muted(false);

    let bar = BarWindow::new().expect("barre");
    bar.set_volume(40);
    bar.set_muted(false);
    settle();
    assert_eq!(bar.get_volume_text(), "Volume 40 %", "la barre plein écran affiche le volume");
    bar.set_muted(true);
    settle();
    assert_eq!(bar.get_volume_text(), "Muet");
    bar.hide().expect("hide");
}

// --- C21 ---------------------------------------------------------------------------------------------------------

fn focus_order_of_the_main_window(main: &MainWindow) {
    // Aucun fichier : le bouton du centre, puis « Ouvrir » et « Préférences » de la barre du bas ; lecture, position
    // et plein écran sont désactivés, donc hors de l'ordre (jamais un arrêt qui ne fait rien).
    main.set_screen(0);
    assert_eq!(
        tab_cycle(main, 10),
        ["open-file", "open-folder", "home-shortcuts", "open", "preferences", "shortcuts"],
        "état vide"
    );

    // Une vidéo : l'ordre de lecture, de haut en bas puis de gauche à droite.
    main.set_screen(2);
    assert_eq!(
        tab_cycle(main, 14),
        [
            "position",
            "open",
            "play-pause",
            "preferences",
            "fullscreen",
            "shortcuts",
            "speed",
            "marker-a",
            "marker-b",
            "file-loop",
            "end-action"
        ],
        "vidéo"
    );

    // Maj+Tab parcourt le même ordre à l'envers, depuis la fenêtre jusqu'au dernier arrêt.
    main.invoke_focus_window();
    let mut backwards = Vec::new();
    for _ in 0..6 {
        press_back_tab(main.window());
        backwards.push(focused_main(main));
    }
    assert_eq!(backwards, ["end-action", "file-loop", "marker-b", "marker-a", "speed", "shortcuts"], "Maj+Tab");

    // Une erreur : les deux boutons de l'erreur, puis la barre du bas.
    main.set_screen(3);
    assert_eq!(tab_cycle(main, 10), ["open-other", "dismiss-error", "open", "preferences", "shortcuts"], "erreur");

    // L'ordre est stable : deux tours donnent la même suite.
    main.set_screen(2);
    assert_eq!(tab_cycle(main, 14), tab_cycle(main, 14));
    main.set_screen(0);
}

fn keyboard_reaches_every_function(main: &MainWindow, wiring: &Wiring) {
    // Sur chaque arrêt de focus, les touches de la table arrivent encore à la fenêtre : lecture et pause (Espace),
    // seek (flèches, Début, Fin), plein écran (F11), ouvrir (Ctrl+O), préférences (Ctrl+virgule).
    main.set_screen(2);
    wiring.model.borrow_mut().started(60_000_000);
    for stop in [
        "position",
        "open",
        "play-pause",
        "preferences",
        "fullscreen",
        "speed",
        "marker-a",
        "marker-b",
        "file-loop",
        "end-action",
    ] {
        main.invoke_focus_window();
        while focused_main(main) != stop {
            press(main.window(), Key::Tab);
        }
        for (text, ctrl) in [
            (SharedString::from(Key::LeftArrow), false),
            (SharedString::from(Key::RightArrow), false),
            (SharedString::from(Key::Home), false),
            (SharedString::from(Key::End), false),
            (SharedString::from(Key::F11), false),
            (SharedString::from(Key::F11), false),
            (SharedString::from(","), true),
        ] {
            wiring.received.borrow_mut().clear();
            if ctrl {
                main.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
            }
            press(main.window(), text.clone());
            if ctrl {
                main.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
            }
            assert!(
                wiring.received.borrow().iter().any(|received| *received == text.as_str()),
                "arrêt « {stop} » : la touche {text:?} n'est pas arrivée à la table"
            );
        }
    }
    wiring.model.borrow_mut().closed();
    main.set_screen(0);
}

fn focus_survives_the_disappearance_of_a_control(main: &MainWindow, wiring: &Wiring) {
    // Une erreur s'affiche, Tab jusqu'à « Fermer », le bouton la ferme : ses boutons disparaissent. Le focus doit
    // revenir à la fenêtre (sinon plus aucune touche n'atteindrait la table : ni Ctrl+O ni Espace).
    main.set_error_kind(ErrorKind::Corrupt.id().into());
    main.set_screen(3);
    main.invoke_focus_window();
    while focused_main(main) != "dismiss-error" {
        press(main.window(), Key::Tab);
    }
    main.set_screen(0);
    settle();
    assert_eq!(focused_main(main), "window", "le focus doit revenir à la fenêtre après la fermeture de l'erreur");
    wiring.received.borrow_mut().clear();
    press(main.window(), Key::Space);
    assert_eq!(wiring.received.borrow().len(), 1, "la touche doit encore arriver à la table");

    // Même chose quand le plein écran masque la barre du bas alors que « Plein écran » avait le focus.
    main.set_screen(2);
    main.invoke_focus_window();
    while focused_main(main) != "fullscreen" {
        press(main.window(), Key::Tab);
    }
    main.set_fullscreen(true);
    settle();
    assert_eq!(focused_main(main), "window", "le focus doit revenir à la fenêtre en plein écran");
    wiring.received.borrow_mut().clear();
    press(main.window(), Key::Escape);
    assert_eq!(wiring.received.borrow().len(), 1, "Échap doit encore arriver à la table en plein écran");
    main.set_fullscreen(false);
    main.set_screen(0);
}

fn the_video_area_is_never_a_focus_stop(main: &MainWindow) {
    // La zone vidéo n'est ni un contrôle ni un arrêt de focus : aucun état ne l'expose dans l'ordre de Tab.
    for screen in 0..=3 {
        main.set_screen(screen);
        for stop in tab_cycle(main, 12) {
            assert!(!stop.contains("video"), "écran {screen} : arrêt « {stop} »");
        }
    }
    main.set_screen(0);
}

/// « Effacer la liste » (écran vide) est une action destructrice : elle demande confirmation, comme le panneau.
fn clearing_the_recents_asks_first(main: &MainWindow) {
    let cleared = Rc::new(std::cell::Cell::new(0));
    let counter = cleared.clone();
    main.on_clear_recents(move || counter.set(counter.get() + 1));
    let rows = [("a.mkv", "hier"), ("b.mkv", "aujourd'hui")]
        .map(|(name, when)| utsushi_ui::RecentRow { name: name.into(), when: when.into() });
    main.set_recents(slint::ModelRc::new(slint::VecModel::from(rows.to_vec())));
    main.set_screen(0);

    let go_to = |stop: &str| {
        main.invoke_focus_window();
        for _ in 0..12 {
            if focused_main(main) == stop {
                return;
            }
            press(main.window(), Key::Tab);
        }
        panic!("arrêt « {stop} » introuvable");
    };
    // Un appui sur le bouton ne vide rien : la confirmation apparaît.
    go_to("clear-recents");
    press(main.window(), Key::Return);
    assert_eq!(cleared.get(), 0, "effacé sans confirmation");
    // Annuler ne vide rien non plus, et le bouton revient.
    go_to("clear-cancel");
    press(main.window(), Key::Return);
    assert_eq!(cleared.get(), 0, "effacé après « Annuler »");
    go_to("clear-recents");
    press(main.window(), Key::Return);
    // Confirmer vide, une seule fois.
    go_to("clear-confirm");
    press(main.window(), Key::Return);
    assert_eq!(cleared.get(), 1, "« Effacer » n'a pas vidé la liste");
    go_to("clear-recents");

    main.set_recents(slint::ModelRc::default());
}

/// Sous-lot 2.7 : la section « dossiers exclus » du panneau se parcourt au clavier, chaque geste arrive au programme
/// (ajouter, retirer le dossier de tel rang, effacer la reprise, réessayer) et un fichier illisible retire « Ajouter ».
fn the_excluded_folders_section_is_driven_by_keys(main: &MainWindow) {
    use std::cell::Cell;
    let counts = Rc::new([Cell::new(0), Cell::new(0), Cell::new(0), Cell::new(0), Cell::new(0)]);
    let removed = Rc::new(Cell::new(-1));
    let c = counts.clone();
    main.on_add_excluded(move || c[0].set(c[0].get() + 1));
    let c = counts.clone();
    main.on_clear_resume(move || c[1].set(c[1].get() + 1));
    let c = counts.clone();
    main.on_retry_excluded(move || c[2].set(c[2].get() + 1));
    let c = counts.clone();
    main.on_open_data_folder(move || c[3].set(c[3].get() + 1));
    let r = removed.clone();
    main.on_remove_excluded(move |index| r.set(index));

    let rows = [r"C:\DEMO\Prive", r"D:\DEMO\Famille"].map(slint::SharedString::from);
    main.set_excluded(slint::ModelRc::new(slint::VecModel::from(rows.to_vec())));
    main.set_prefs_open(true);
    settle();
    let go_to = |stop: &str| {
        main.invoke_focus_window();
        for _ in 0..80 {
            if focused_main(main) == stop {
                return;
            }
            press(main.window(), Key::Tab);
        }
        panic!("arrêt « {stop} » introuvable");
    };
    go_to("add-excluded");
    press(main.window(), Key::Return);
    assert_eq!(counts[0].get(), 1, "« Ajouter un dossier » n'a pas atteint le programme");
    go_to("remove-excluded-1");
    press(main.window(), Key::Return);
    assert_eq!(removed.get(), 1, "« Supprimer » doit désigner le deuxième dossier");
    go_to("remove-excluded-0");
    press(main.window(), Key::Space);
    assert_eq!(removed.get(), 0);

    // La reprise ne se purge pas dossier par dossier : le bouton n'apparaît qu'après un ajout (notes 1, 2, 10).
    main.set_excluded_note(0);
    assert!(!tab_cycle(main, 80).contains(&"clear-resume".to_owned()));
    for note in [1, 2, 10] {
        main.set_excluded_note(note);
        go_to("clear-resume");
        press(main.window(), Key::Return);
    }
    assert_eq!(counts[1].get(), 3);
    main.set_excluded_note(3);
    assert!(
        !tab_cycle(main, 80).contains(&"clear-resume".to_owned()),
        "une erreur ne propose pas d'effacer la reprise"
    );
    main.set_excluded_note(0);

    // Fichier illisible (C102) : on ne peut plus ajouter, seulement ouvrir le dossier des données ou réessayer.
    main.set_excluded_unreadable(true);
    let stops = tab_cycle(main, 80);
    assert!(!stops.contains(&"add-excluded".to_owned()), "ajout possible sur une liste illisible : {stops:?}");
    go_to("retry-excluded");
    press(main.window(), Key::Return);
    go_to("open-data-folder");
    press(main.window(), Key::Return);
    assert_eq!((counts[2].get(), counts[3].get()), (1, 1));

    main.set_excluded_unreadable(false);
    main.set_excluded(slint::ModelRc::default());
    main.set_prefs_open(false);
    settle();
}

/// Flèches Haut/Bas : volume en lecture sans menu, liste ni champ au focus ; Ctrl+Haut/Bas et Ctrl+Maj+Haut/Bas
/// inchangés ; un champ, un choix de fin ou le menu de vitesse gardent leurs flèches sans toucher au volume.
fn volume_arrows_follow_focus_and_leave_controls_their_keys(main: &MainWindow, wiring: &Wiring) {
    main.invoke_focus_window();
    main.set_screen(2);
    wiring.model.borrow_mut().started(60_000_000);
    settle();
    assert!(!main.get_arrows_owned_by_control(), "fenêtre de lecture sans menu : le volume prend Haut/Bas");
    press(main.window(), Key::DownArrow);
    assert_eq!(wiring.model.borrow().volume(), 95);
    press(main.window(), Key::UpArrow);
    assert_eq!(wiring.model.borrow().volume(), 100);

    // Un bouton de la barre garde le volume aux flèches : seuls les menus, listes et champs le prennent.
    main.invoke_focus_window();
    while focused_main(main) != "open" {
        press(main.window(), Key::Tab);
    }
    press(main.window(), Key::DownArrow);
    assert_eq!(wiring.model.borrow().volume(), 95, "bouton ordinaire : Haut/Bas règle encore le volume");

    // Champ « Aller à un temps » : les flèches restent dans le champ et le volume ne bouge pas.
    main.invoke_focus_window();
    wiring.model.borrow_mut().perform(utsushi_ui::ActionId::GotoTime);
    main.set_goto_open(true);
    main.window().dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(1.0, 1.0) });
    settle();
    assert_eq!(focused_main(main), "goto-field");
    assert!(main.get_arrows_owned_by_control());
    wiring.received.borrow_mut().clear();
    press(main.window(), Key::UpArrow);
    press(main.window(), Key::DownArrow);
    assert!(wiring.received.borrow().is_empty(), "le champ consomme Haut/Bas : {:?}", wiring.received.borrow());
    assert_eq!(wiring.model.borrow().volume(), 95);
    main.set_goto_open(false);
    wiring.model.borrow_mut().perform(utsushi_ui::ActionId::CloseGoto);
    settle();

    // Choix de fin : menu ouvert, les flèches ne règlent pas le volume.
    wiring.model.borrow_mut().perform(utsushi_ui::ActionId::OpenEndChoice);
    main.set_end_choice_open(true);
    main.set_end_choice_index(0);
    main.window().dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(1.0, 1.0) });
    settle();
    assert_eq!(focused_main(main), "end-choice-0");
    assert!(main.get_arrows_owned_by_control());
    press(main.window(), Key::UpArrow);
    press(main.window(), Key::DownArrow);
    assert_eq!(wiring.model.borrow().volume(), 95);
    main.set_end_choice_open(false);
    wiring.model.borrow_mut().perform(utsushi_ui::ActionId::CloseEndChoice);
    settle();

    // Menu de vitesse ouvert : les flèches ne règlent pas le volume, y compris sur ses options.
    main.invoke_focus_window();
    while focused_main(main) != "speed" {
        press(main.window(), Key::Tab);
    }
    press(main.window(), Key::Return);
    settle();
    assert!(main.get_arrows_owned_by_control(), "menu de vitesse ouvert");
    press(main.window(), Key::DownArrow);
    press(main.window(), Key::UpArrow);
    assert_eq!(wiring.model.borrow().volume(), 95);
    // Entrer en vue minimale masque la barre et son menu de vitesse : le menu doit se fermer et Haut/Bas
    // redeviennent le volume, sans rester bloqués par un menu invisible.
    main.set_minimal(true);
    settle();
    assert!(!main.get_arrows_owned_by_control(), "la vue minimale ferme le menu de vitesse");
    press(main.window(), Key::DownArrow);
    assert_eq!(wiring.model.borrow().volume(), 90, "Haut/Bas règle de nouveau le volume en vue minimale");
    press(main.window(), Key::UpArrow);
    assert_eq!(wiring.model.borrow().volume(), 95);
    main.set_minimal(false);
    settle();
    assert!(!main.get_arrows_owned_by_control(), "le menu de vitesse reste fermé après la vue minimale");

    // Panneau des préférences : les flèches ne changent pas le volume.
    wiring.model.borrow_mut().perform(utsushi_ui::ActionId::Preferences);
    main.set_prefs_open(true);
    settle();
    assert!(main.get_arrows_owned_by_control());
    press(main.window(), Key::UpArrow);
    assert_eq!(wiring.model.borrow().volume(), 95);
    main.set_prefs_open(false);
    wiring.model.borrow_mut().perform(utsushi_ui::ActionId::ClosePreferences);
    settle();

    wiring.model.borrow_mut().closed();
    main.set_screen(0);
    settle();
}

/// Boîte « Aller à un temps » (2.3, C21) : le champ prend le focus à l'ouverture, Tab parcourt le champ, « Aller » et
/// « Annuler » avant le reste de la barre, Entrée envoie la saisie, Échap et Ctrl+T remontent à la table, un chiffre
/// tapé reste dans le champ, et la fermeture rend le focus à la position.
fn the_goto_row_takes_the_keyboard_and_gives_it_back(main: &MainWindow, wiring: &Wiring) {
    let submitted = Rc::new(RefCell::new(Vec::<String>::new()));
    let sink = submitted.clone();
    main.on_goto_submit(move |text| sink.borrow_mut().push(text.to_string()));
    main.set_screen(2);
    // `changed screen` rend le focus à la fenêtre : la boîte s'ouvre après, comme dans l'application.
    assert_eq!(focused_main(main), "window");
    main.set_goto_open(true);
    // Sans écran, rien ne dessine : un événement de pointeur fait créer la rangée (en vrai, c'est l'image suivante).
    main.window().dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(1.0, 1.0) });
    assert_eq!(focused_main(main), "goto-field", "le champ prend le focus à l'ouverture");

    // Les touches de saisie restent dans le champ : la table ne les voit pas.
    wiring.received.borrow_mut().clear();
    for text in ["0", "1", ":", "3", "0"] {
        press(main.window(), text);
    }
    assert!(wiring.received.borrow().is_empty(), "la saisie ne doit pas arriver à la table : {:?}", wiring.received);
    // Entrée valide : la saisie part au programme.
    press(main.window(), Key::Return);
    assert_eq!(*submitted.borrow(), ["01:30"]);

    // Échap et Ctrl+T ne sont pas lus par le champ : ils remontent à la table d'actions.
    for (text, ctrl) in [(SharedString::from(Key::Escape), false), (SharedString::from("t"), true)] {
        wiring.received.borrow_mut().clear();
        if ctrl {
            main.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
        }
        press(main.window(), text.clone());
        if ctrl {
            main.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
        }
        assert!(
            wiring.received.borrow().iter().any(|received| *received == text.as_str()),
            "{text:?} doit arriver à la table"
        );
    }

    // L'ordre de Tab : la position, puis la boîte, puis le reste de la barre.
    assert_eq!(
        tab_cycle(main, 16),
        [
            "position",
            "goto-field",
            "goto-go",
            "goto-cancel",
            "open",
            "play-pause",
            "preferences",
            "fullscreen",
            "shortcuts",
            "speed",
            "marker-a",
            "marker-b",
            "file-loop",
            "end-action"
        ]
    );

    // « Annuler » ferme par l'action de la table, jamais par une touche lue ici.
    let actions = Rc::new(RefCell::new(Vec::<String>::new()));
    let seen = actions.clone();
    main.on_action(move |name| seen.borrow_mut().push(name.to_string()));
    main.invoke_focus_window();
    while focused_main(main) != "goto-cancel" {
        press(main.window(), Key::Tab);
    }
    press(main.window(), Key::Return);
    assert_eq!(*actions.borrow(), ["close-goto"]);

    // La boîte se ferme : le focus revient à la position (jamais perdu).
    main.set_goto_open(false);
    assert_eq!(focused_main(main), "position", "le focus revient à la position");
    assert_eq!(
        tab_cycle(main, 14),
        [
            "position",
            "open",
            "play-pause",
            "preferences",
            "fullscreen",
            "shortcuts",
            "speed",
            "marker-a",
            "marker-b",
            "file-loop",
            "end-action"
        ]
    );
    main.set_screen(0);
}

/// Choix de l'action de fin (2.5, C21, maquette 3d) : l'option courante prend le focus à l'ouverture, Tab parcourt
/// les quatre options, les flèches et Échap remontent à la table, Entrée et le clic appliquent par le même chemin,
/// et la fermeture rend le focus à la position.
fn the_end_choice_row_takes_the_keyboard_and_gives_it_back(main: &MainWindow, wiring: &Wiring) {
    let picked = Rc::new(RefCell::new(Vec::<i32>::new()));
    let sink = picked.clone();
    let model = wiring.model.clone();
    main.on_end_choice_pick(move |index| {
        sink.borrow_mut().push(index);
        model.borrow_mut().pick_end_choice(usize::try_from(index).unwrap_or(0));
    });
    wiring.model.borrow_mut().started(60_000_000);
    main.set_screen(2);
    wiring.model.borrow_mut().perform(utsushi_ui::ActionId::OpenEndChoice);
    main.set_end_choice_open(true);
    main.set_end_choice_index(0);
    // Sans écran, rien ne dessine : un événement de pointeur fait créer la rangée (comme dans la boîte de 2.3).
    main.window().dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(1.0, 1.0) });
    assert_eq!(focused_main(main), "end-choice-0", "l'option courante prend le focus à l'ouverture");

    // L'ordre de Tab : la barre, puis les quatre options.
    assert_eq!(
        tab_cycle(main, 20),
        [
            "position",
            "open",
            "play-pause",
            "preferences",
            "fullscreen",
            "shortcuts",
            "speed",
            "marker-a",
            "marker-b",
            "file-loop",
            "end-action",
            "end-choice-0",
            "end-choice-1",
            "end-choice-2",
            "end-choice-3"
        ]
    );

    // Flèche droite : la sélection bouge et le focus la suit ; Entrée applique et ferme.
    press(main.window(), Key::RightArrow);
    assert_eq!(wiring.model.borrow().end_choice_index(), 1);
    main.set_end_choice_index(1);
    assert_eq!(focused_main(main), "end-choice-1", "le focus suit la sélection");
    press(main.window(), Key::Return);
    assert_eq!(wiring.model.borrow().end_action(), utsushi_ui::EndAction::NextFile);
    assert!(!wiring.model.borrow().end_choice_open());
    main.set_end_choice_open(false);
    assert_eq!(focused_main(main), "position", "le focus revient à la position");

    // Échap ferme sans changer l'action.
    wiring.model.borrow_mut().perform(utsushi_ui::ActionId::OpenEndChoice);
    main.set_end_choice_open(true);
    main.window().dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(1.0, 1.0) });
    press(main.window(), Key::RightArrow);
    main.set_end_choice_index(i32::try_from(wiring.model.borrow().end_choice_index()).unwrap_or(0));
    press(main.window(), Key::Escape);
    assert!(!wiring.model.borrow().end_choice_open());
    assert_eq!(wiring.model.borrow().end_action(), utsushi_ui::EndAction::NextFile, "Échap ne change rien");
    main.set_end_choice_open(false);
    assert_eq!(focused_main(main), "position");

    // Le clic (ou Espace/Entrée sur l'option qui a le focus) passe par le programme, comme les touches.
    picked.borrow_mut().clear();
    wiring.model.borrow_mut().perform(utsushi_ui::ActionId::OpenEndChoice);
    main.set_end_choice_open(true);
    main.window().dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(1.0, 1.0) });
    main.invoke_focus_window();
    while focused_main(main) != "end-choice-3" {
        press(main.window(), Key::Tab);
    }
    // Ctrl+Maj+Entrée est une action de la table (2.11) : le bouton qui a le focus ne l'avale pas.
    wiring.received.borrow_mut().clear();
    for modifier in [Key::Control, Key::Shift] {
        main.window().dispatch_event(WindowEvent::KeyPressed { text: modifier.into() });
    }
    press(main.window(), Key::Return);
    for modifier in [Key::Shift, Key::Control] {
        main.window().dispatch_event(WindowEvent::KeyReleased { text: modifier.into() });
    }
    assert!(picked.borrow().is_empty(), "Ctrl+Maj+Entrée n'active pas l'option");
    assert!(
        wiring.received.borrow().iter().any(|received| *received == SharedString::from(Key::Return).as_str()),
        "Ctrl+Maj+Entrée arrive à la table"
    );
    press(main.window(), Key::Return);
    assert_eq!(*picked.borrow(), [3]);
    assert_eq!(wiring.model.borrow().end_action(), utsushi_ui::EndAction::Quit);
    main.set_end_choice_open(false);
    wiring.model.borrow_mut().closed();
    main.set_screen(0);
}

fn the_loop_texts_follow_the_language(main: &MainWindow) {
    let texts = main.global::<Texts>();
    Language::French.apply().expect("français");
    assert_eq!(texts.get_file_loop(), "Boucle");
    assert_eq!(texts.get_file_loop_badge(), "Boucle du fichier");
    assert_eq!(texts.invoke_end_action_label(0), "Fin : Rien");
    assert_eq!(texts.invoke_end_action_label(3), "Fin : Quitter");
    assert_eq!(texts.invoke_ab_state("00:10".into(), "00:20".into(), true, true), "Boucle A-B : 00:10 à 00:20");
    assert_eq!(texts.invoke_ab_state("00:10".into(), "".into(), true, false), "A : 00:10, B pas encore posé");
    assert_eq!(texts.invoke_ab_state("".into(), "".into(), false, false), "");
    assert_eq!(
        texts.invoke_marker_error(1, "00:08".into(), "00:10".into()),
        "B (00:08) doit être après A (00:10). Les repères n'ont pas changé."
    );
    assert_eq!(
        texts.invoke_marker_error(3, "00:59".into(), "01:00".into()),
        "A (00:59) est trop près de la fin (01:00) : la boucle ne peut pas y reprendre. Les repères n'ont pas changé."
    );
    Language::English.apply().expect("anglais");
    assert_eq!(
        texts.invoke_marker_error(3, "00:59".into(), "01:00".into()),
        "A (00:59) is too close to the end (01:00): the loop cannot restart there. Markers unchanged."
    );
    assert_eq!(texts.get_file_loop(), "Loop");
    assert_eq!(texts.invoke_end_action_label(3), "End: Quit");
    assert_eq!(texts.invoke_ab_state("00:10".into(), "00:20".into(), true, true), "A-B loop: 00:10 to 00:20");
    assert_eq!(
        texts.invoke_marker_error(1, "00:08".into(), "00:10".into()),
        "B (00:08) must be after A (00:10). Markers unchanged."
    );
    assert_eq!(texts.invoke_marker_error(0, "".into(), "".into()), "");
    Language::French.apply().expect("français");
}

fn the_goto_texts_follow_the_language(main: &MainWindow) {
    let texts = main.global::<Texts>();
    Language::French.apply().expect("français");
    assert_eq!(texts.get_goto_label(), "Aller à");
    assert_eq!(texts.invoke_goto_hint("02:30".into()), "Durée : 02:30");
    assert_eq!(
        texts.invoke_goto_error(1, "abc".into(), "02:30".into()),
        "« abc » n'est pas un temps. Saisissez mm:ss (par exemple 01:30) ou h:mm:ss."
    );
    assert_eq!(
        texts.invoke_goto_error(2, "99:00".into(), "02:30".into()),
        "« 99:00 » dépasse la durée du fichier (02:30). Saisissez un temps entre 00:00 et 02:30."
    );
    Language::English.apply().expect("anglais");
    assert_eq!(texts.get_goto_label(), "Go to");
    assert_eq!(texts.invoke_goto_hint("02:30".into()), "Duration: 02:30");
    for code in [1, 2] {
        let english = texts.invoke_goto_error(code, "99:00".into(), "02:30".into());
        assert!(english.contains("99:00") && !english.contains('«') && !english.contains('{'), "{english}");
    }
    assert!(texts.invoke_goto_error(2, "99:00".into(), "02:30".into()).contains("02:30"));
    for text in [
        texts.get_goto_go(),
        texts.get_goto_field(),
        texts.get_goto_placeholder(),
        texts.get_show_remaining(),
        texts.get_show_duration(),
    ] {
        assert!(!text.trim().is_empty());
    }
    Language::French.apply().expect("français");
}

fn the_fullscreen_bar_is_walkable_by_tab(main: &MainWindow, wiring: &Wiring) {
    // La barre du plein écran : Tab la parcourt de bout en bout (lecture, position, quitter) sans retomber sur le
    // premier contrôle, Échap quitte le plein écran. C'est la table qui décide si Tab est « lié » : dans la barre,
    // elle le laisse à Slint.
    let bar = BarWindow::new().expect("barre");
    bar.window().set_size(PhysicalSize::new(900, 72));
    bar.show().expect("show");
    bar.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
    let model = wiring.model.clone();
    {
        let mut model = model.borrow_mut();
        model.started(60_000_000);
        model.perform(utsushi_ui::ActionId::ToggleFullscreen);
    }
    let handler = wiring.key_handler(main);
    let bar_weak = bar.as_weak();
    let sync = model.clone();
    bar.on_key_event(move |text, ctrl, alt, shift, repeat| {
        if let Some(bar) = bar_weak.upgrade() {
            sync.borrow_mut().set_bar_focused(bar.get_controls_focused());
        }
        handler(text, ctrl, alt, shift, repeat)
    });

    bar.invoke_focus_first();
    assert_eq!(focused_bar(&bar), "bar-play-pause");
    let mut stops = vec![focused_bar(&bar)];
    for _ in 0..3 {
        press(bar.window(), Key::Tab);
        stops.push(focused_bar(&bar));
    }
    assert_eq!(stops, ["bar-play-pause", "bar-position", "bar-shortcuts", "bar-exit-fullscreen"], "Tab dans la barre");
    press_back_tab(bar.window());
    assert_eq!(focused_bar(&bar), "bar-shortcuts", "Maj+Tab dans la barre");

    press(bar.window(), Key::Escape);
    assert!(!model.borrow().is_fullscreen(), "Échap dans la barre quitte le plein écran");

    // #70 : un appui maintenu sur M (KeyPressRepeated) ne doit alterner ni dans la barre ni dans la fenetre principale.
    let mute_test = |window: &slint::Window, label: &str| {
        let was_muted = model.borrow().is_muted();
        window.dispatch_event(WindowEvent::KeyPressed { text: "m".into() });
        assert_eq!(model.borrow().is_muted(), !was_muted, "{label} : premier appui bascule le muet");
        window.dispatch_event(WindowEvent::KeyPressRepeated { text: "m".into() });
        window.dispatch_event(WindowEvent::KeyPressRepeated { text: "m".into() });
        assert_eq!(model.borrow().is_muted(), !was_muted, "{label} : repetition ignoree pour M");
        window.dispatch_event(WindowEvent::KeyReleased { text: "m".into() });
    };
    mute_test(bar.window(), "barre plein ecran");
    bar.hide().expect("hide");
    main.invoke_focus_window();
    mute_test(main.window(), "fenetre principale");
    wiring.model.borrow_mut().closed();
}

// --- C23 ---------------------------------------------------------------------------------------------------------

/// C90 : la vue minimale n'a ni barre ni ligne d'état (aucun arrêt de focus), le focus revient à la fenêtre quand
/// elle s'active, et une erreur garde ses boutons avec « Quitter la vue minimale » en plus.
fn the_minimal_view_shows_the_video_alone_and_keeps_the_error_reachable(main: &MainWindow) {
    main.set_screen(2);
    main.invoke_focus_window();
    while focused_main(main) != "play-pause" {
        press(main.window(), Key::Tab);
    }
    main.set_minimal(true);
    settle();
    assert_eq!(focused_main(main), "window", "le contrôle de la barre disparaît : le focus revient à la fenêtre");
    assert!(tab_cycle(main, 10).is_empty(), "vue minimale : ni barre ni panneau, aucun arrêt de focus");

    main.set_error_kind(ErrorKind::Corrupt.id().into());
    main.set_screen(3);
    assert_eq!(
        tab_cycle(main, 10),
        ["open-other", "dismiss-error", "exit-minimal"],
        "une erreur reste affichée avec ses boutons et celui qui quitte la vue"
    );

    main.set_minimal(false);
    assert_eq!(
        tab_cycle(main, 10),
        ["open-other", "dismiss-error", "open", "preferences", "shortcuts"],
        "vue normale rétablie"
    );
    main.set_screen(0);
}

fn texts_start_in_french(main: &MainWindow) {
    let texts = main.global::<Texts>();
    assert_eq!(texts.get_open(), "Ouvrir");
    assert_eq!(texts.get_empty_title(), "Aucun fichier ouvert");
    // Le numéro d'état que le modèle donne désigne le bon texte.
    let expected = [
        "Aucun fichier ouvert",
        "Ouverture du fichier...",
        "Lecture en cours",
        "Lecture terminée",
        "En pause",
        "Erreur",
    ];
    for (status, text) in Status::ALL.iter().zip(expected) {
        assert_eq!(texts.invoke_status(status.code()), text, "{status:?}");
    }
}

fn every_text(main: &MainWindow) -> Vec<String> {
    let texts = main.global::<Texts>();
    let mut all: Vec<String> = [
        texts.get_app_title(),
        texts.get_empty_title(),
        texts.get_empty_hint(),
        texts.get_empty_shortcut(),
        texts.get_open_file(),
        texts.get_opening(),
        texts.get_open_other(),
        texts.get_close(),
        texts.get_open(),
        texts.get_play(),
        texts.get_pause(),
        texts.get_fullscreen(),
        texts.get_exit_fullscreen(),
        texts.get_position(),
        texts.get_dialog_videos(),
        texts.get_dialog_all_files(),
    ]
    .iter()
    .map(ToString::to_string)
    .collect();
    for status in 0..=6 {
        all.push(texts.invoke_status(status).to_string());
    }
    all.push(texts.invoke_matrix_notice("BT.709".into(), 1080).to_string());
    for kind in ErrorKind::ALL {
        all.push(texts.invoke_error_title(kind.id().into()).to_string());
        all.push(texts.invoke_error_detail(kind.id().into()).to_string());
    }
    all.push(texts.invoke_error_title("genre-inconnu".into()).to_string());
    all.push(texts.invoke_error_detail("".into()).to_string());
    all
}

/// Le panneau des préférences, les messages de données et la note de reprise (1.9) suivent la langue, à chaud.
fn panel_texts_follow_the_language(main: &MainWindow) {
    let texts = main.global::<Texts>();
    // Les noms des langues s'écrivent dans leur propre langue, quelle que soit celle de l'interface.
    assert_eq!((texts.get_language_french().as_str(), texts.get_language_english().as_str()), ("Français", "English"));
    assert_eq!(texts.get_preferences(), "Preferences");
    assert_eq!(texts.invoke_notice("".into(), 0, "".into()), "");
    assert_eq!(texts.invoke_notice("".into(), 0, "00:08".into()), "Playback resumed at 00:08.");
    let both = texts.invoke_notice("BT.601".into(), 480, "00:08".into());
    assert!(both.contains("BT.601") && both.ends_with(" Playback resumed at 00:08."), "{both}");
    // Chaque code de panneau et de faute dit quelque chose de différent (le dernier sert de repli).
    let notes: Vec<_> = (1..=5).map(|code| texts.invoke_pref_note(code).to_string()).collect();
    let faults: Vec<_> = (1..=10).map(|code| texts.invoke_fault(code).to_string()).collect();
    for list in [&notes, &faults] {
        let distinct: std::collections::BTreeSet<_> = list.iter().collect();
        assert_eq!(distinct.len(), list.len(), "{list:?}");
        assert!(list.iter().all(|text| !text.trim().is_empty()));
    }
    // Sous-lot 2.7 : les onze retours de la section « dossiers exclus » sont distincts, traduits, sans chemin.
    let excluded: Vec<_> = (1..=11).map(|code| texts.invoke_excluded_note(code).to_string()).collect();
    let distinct: std::collections::BTreeSet<_> = excluded.iter().collect();
    assert_eq!(distinct.len(), excluded.len(), "{excluded:?}");
    assert!(excluded.iter().all(|text| !text.trim().is_empty() && !text.contains('{') && !text.contains('\\')));
    assert!(excluded[0].starts_with("Folder added"), "{}", excluded[0]);
    let named = texts.invoke_remove_folder_named(r"C:\DEMO\Prive".into());
    assert!(named.contains("DEMO") && named.starts_with("Remove"), "{named}");
    // Aucun chemin ni contenu de fichier : ces textes sont ceux du catalogue, sans paramètre.
    assert!(notes.iter().chain(&faults).all(|text| !text.contains('{') && !text.contains('\\')));
    Language::French.apply().expect("français");
    assert_eq!(texts.get_preferences(), "Préférences");
    assert_eq!(texts.invoke_notice("".into(), 0, "00:08".into()), "Lecture reprise à 00:08.");
    Language::English.apply().expect("anglais");
}

fn languages_switch_hot_and_never_show_an_empty_text(main: &MainWindow) {
    let bar = BarWindow::new().expect("barre");
    let french = every_text(main);
    assert!(french.iter().all(|text| !text.trim().is_empty()), "texte vide en français");

    // Changement à chaud : la fenêtre déjà affichée change de langue sans être recréée, la barre aussi.
    Language::English.apply().expect("anglais");
    let english = every_text(main);
    assert_eq!(main.global::<Texts>().get_open(), "Open");
    assert_eq!(bar.global::<Texts>().get_exit_fullscreen(), "Exit full screen");
    assert!(english.iter().all(|text| !text.trim().is_empty()), "texte vide en anglais");
    let same = french.iter().zip(&english).filter(|(f, e)| f == e).count();
    assert!(same <= 4, "trop de textes identiques en anglais ({same}) : traduction manquante ?");
    assert_eq!(
        main.global::<Texts>().invoke_matrix_notice("BT.709".into(), 1080).as_str(),
        "Colours: BT.709 matrix chosen from the picture size (1080 lines), the file does not declare one."
    );

    panel_texts_follow_the_language(main);

    // Un genre d'erreur inconnu retombe sur l'erreur interne, lisible dans les deux langues.
    let unknown = main.global::<Texts>().invoke_error_title("genre-inconnu".into());
    assert_eq!(unknown, main.global::<Texts>().invoke_error_title(ErrorKind::Internal.id().into()));

    // Retour au français à chaud : les textes d'origine reviennent à l'identique.
    Language::French.apply().expect("français");
    assert_eq!(every_text(main), french);

    // Une langue inconnue de Slint est refusée et ne change rien (la langue système autre que fr ou en donne
    // l'anglais avant d'arriver ici : `Language::from_tag`).
    assert!(slint::select_bundled_translation("de").is_err());
    assert_eq!(every_text(main), french);

    // Langue du système : français ou anglais, sinon anglais ; appliquée au démarrage.
    for (tag, expected_open) in
        [("fr-FR", "Ouvrir"), ("en-US", "Open"), ("de-DE", "Open"), ("", "Open"), ("fr_CA", "Ouvrir")]
    {
        Language::from_tag(tag).apply().expect("langue du système");
        assert_eq!(main.global::<Texts>().get_open(), expected_open, "{tag:?}");
    }
    Language::French.apply().expect("français");

    // Les erreurs de l'interface (UserError) gardent leur texte source français, la traduction passe par l'identifiant.
    assert_eq!(UserError::new(ErrorKind::Missing).kind.id(), "missing");
}
