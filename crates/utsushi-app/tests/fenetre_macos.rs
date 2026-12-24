//! La fenêtre du lecteur sur macOS, conduite au clavier comme par un utilisateur (CM15, CM16 de `docs/LOT-MACOS.md`), avec
//! les vrais fils, le vrai GPU et des vidéos de synthèse.
//!
//! AppKit exige le fil principal : pas de lanceur d'essais, `main` déroule le scénario. Sans `--ignored`, il ne fait rien :
//! il lui faut un écran et le décodeur matériel. Les touches sont remises à l'application seule, sans passer par le
//! système : rien n'est tapé dans une autre application, et celle de l'utilisateur garde le clavier.

#[cfg(target_os = "macos")]
mod macos_commun;

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    if std::env::args().any(|argument| argument == "--ignored") {
        scenario::run();
    } else {
        println!("fenetre_macos : ignoré (écran et décodeur matériel exigés), voir scripts/verify.sh");
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod scenario {
    use std::cell::RefCell;
    use std::future::poll_fn;
    use std::path::Path;
    use std::rc::Rc;
    use std::task::Poll;
    use std::time::{Duration, Instant};

    use objc2::MainThreadMarker;
    use objc2::rc::Retained;
    use objc2_app_kit::{
        NSApplication, NSEvent, NSEventModifierFlags, NSEventType, NSMenu, NSWindow, NSWindowStyleMask,
    };
    use objc2_foundation::{NSPoint, NSString};
    use objc2_media_player::{MPNowPlayingInfoCenter, MPRemoteCommandCenter};
    use slint::{ComponentHandle, Model as _, Timer};
    use utsushi_app::data::{Data, RecentItem};
    use utsushi_app::macos::app::{App, Launch, launch};
    use utsushi_app::macos::now_playing::SystemRequest;
    use utsushi_app::macos::storage;
    use utsushi_app::macos::window::view_of;
    use utsushi_app::media_controls::MediaCommand;
    use utsushi_ui::cmdline::Command;
    use utsushi_ui::{ErrorKind, MainWindow, Model, Screen};

    use super::macos_commun::{executable, film, film_of, fixture};

    const LIMIT: Duration = Duration::from_secs(10);

    pub fn run() {
        // Une assertion fausse dans un rappel d'AppKit ne se déroule pas : elle s'écrit, puis l'essai s'arrête.
        std::panic::set_hook(Box::new(|panic| {
            eprintln!("fenetre_macos : {panic}");
            let _ = std::fs::remove_dir_all(folder());
            let _ = std::fs::remove_dir_all(data_folder());
            std::process::exit(101);
        }));
        let children = executable("utsushi-decode").parent().unwrap().to_owned();
        let is_over = Rc::new(RefCell::new(false));
        let over = is_over.clone();
        let on_ready = move |app: &Rc<App>| {
            let driver = Driver { app: app.clone(), mtm: MainThreadMarker::new().unwrap() };
            let scenario = async move {
                driver.run().await;
                *over.borrow_mut() = true;
                driver.press("⌘Q");
            };
            slint::spawn_local(scenario).expect("boucle d'événements");
        };
        let command = Command::default();
        let data = Data::from_dir(Ok(data_folder()), storage::now());
        launch(Launch { command, data, children, is_background: true, on_ready: Some(Box::new(on_ready)) })
            .expect("lecteur");
        assert!(*is_over.borrow(), "le lecteur s'est fermé avant la fin de l'essai");
        assert!(stored().preferences().window.is_some(), "la place de la fenêtre est gardée en quittant");
        std::fs::remove_dir_all(data_folder()).expect("nettoyage");
        println!("fenetre_macos : ok");
    }

    struct Driver {
        app: Rc<App>,
        mtm: MainThreadMarker,
    }

    /// Le système affiche quelque chose dans « À l'écoute ».
    #[allow(unsafe_code)]
    /// Les touches multimédia arrivent-elles ici plutôt qu'à un autre lecteur ?
    fn takes_media_keys() -> bool {
        // SAFETY : simples lectures.
        unsafe { MPRemoteCommandCenter::sharedCommandCenter().togglePlayPauseCommand().isEnabled() }
    }

    fn is_published() -> bool {
        // SAFETY : simple lecture.
        unsafe { MPNowPlayingInfoCenter::defaultCenter().nowPlayingInfo() }.is_some()
    }

    impl Driver {
        fn window(&self) -> Retained<NSWindow> {
            view_of(self.main().window()).and_then(|view| view.window()).expect("fenêtre")
        }

        fn main(&self) -> &MainWindow {
            self.app.main_window()
        }

        /// Tape `keys`, écrites comme dans un menu (« ⇧⌘O ») ; AppKit choisit entre le menu et la fenêtre.
        fn press(&self, keys: &str) {
            let mut flags = NSEventModifierFlags::empty();
            let mut key = "";
            for (at, sign) in keys.char_indices() {
                flags |= match sign {
                    '⌃' => NSEventModifierFlags::Control,
                    '⌥' => NSEventModifierFlags::Option,
                    '⇧' => NSEventModifierFlags::Shift,
                    '⌘' => NSEventModifierFlags::Command,
                    _ => {
                        key = &keys[at..];
                        break;
                    }
                };
            }
            let (code, characters) = match key {
                "←" => (0x7b, "\u{f702}"),
                "→" => (0x7c, "\u{f703}"),
                "↓" => (0x7d, "\u{f701}"),
                "↑" => (0x7e, "\u{f700}"),
                "↖" => (0x73, "\u{f729}"),
                "↘" => (0x77, "\u{f72b}"),
                "↩" => (0x24, "\r"),
                "⎋" => (0x35, "\u{1b}"),
                "⇥" => (0x30, "\t"),
                "␣" => (0x31, " "),
                letter => (code_of(&letter.to_lowercase()), letter),
            };
            let is_arrow = ["←", "→", "↓", "↑", "↖", "↘"].contains(&key);
            if is_arrow {
                flags |= NSEventModifierFlags::Function | NSEventModifierFlags::NumericPad;
            }
            let window = self.key_window().windowNumber();
            let send = |event: Retained<NSEvent>| NSApplication::sharedApplication(self.mtm).sendEvent(&event);
            // Les modificateurs s'enfoncent avant la touche et se relâchent après.
            let modifiers = [
                (NSEventModifierFlags::Control, 0x3b),
                (NSEventModifierFlags::Option, 0x3a),
                (NSEventModifierFlags::Shift, 0x38),
                (NSEventModifierFlags::Command, 0x37),
            ];
            let held: Vec<_> = modifiers.into_iter().filter(|(flag, _)| flags.contains(*flag)).collect();
            let mut down = NSEventModifierFlags::empty();
            for (flag, code) in &held {
                down |= *flag;
                send(key_event(NSEventType::FlagsChanged, down, window, "", *code));
            }
            send(key_event(NSEventType::KeyDown, flags, window, characters, code));
            send(key_event(NSEventType::KeyUp, flags, window, characters, code));
            for (flag, code) in held.iter().rev() {
                down &= !*flag;
                send(key_event(NSEventType::FlagsChanged, down, window, "", *code));
            }
        }

        /// La fenêtre qui reçoit les touches ; celle du lecteur si l'application n'est pas au premier plan.
        fn key_window(&self) -> Retained<NSWindow> {
            NSApplication::sharedApplication(self.mtm).keyWindow().unwrap_or_else(|| self.window())
        }

        async fn until(&self, what: &str, is_true: impl Fn(&App) -> bool) {
            let end = Instant::now() + LIMIT;
            while !is_true(&self.app) {
                assert!(Instant::now() < end, "{what} : jamais, écran {:?}", self.app.model().screen());
                pause(20).await;
            }
        }

        async fn until_model(&self, what: &str, is_true: impl Fn(&Model) -> bool) {
            self.until(what, |app| is_true(&app.model())).await;
        }

        /// Tape `keys` et attend l'effet, qui ne doit pas déjà être là.
        async fn expect(&self, keys: &str, is_true: impl Fn(&Model) -> bool) {
            assert!(
                !is_true(&self.app.model()),
                "{keys} : l'effet était déjà là, écran {:?}, {:?}",
                self.app.model().screen(),
                self.app.model().status()
            );
            self.press(keys);
            self.until_model(keys, is_true).await;
        }

        async fn expect_osd(&self, keys: &str, text: &str) {
            self.press(keys);
            self.until(&format!("{keys} : « {text} »"), |app| {
                app.osd_text().is_some_and(|shown| shown.contains(text))
            })
            .await;
        }

        async fn run(&self) {
            self.check_menus();
            self.press("⌘B");
            assert!(self.main().get_first_use());
            assert!(!data_folder().exists(), "CM21 : rien à écrire, aucun dossier");
            assert!(self.app.model().marker_a_us().is_none(), "sans vidéo, rien ne se règle");

            let folder = Folder::new();
            self.app.open_path(folder.0.clone());
            self.until_model("lecture", Model::has_video).await;
            self.check_hidden_window().await;
            self.check_playback().await;
            self.check_panels().await;
            self.check_playlist().await;
            self.check_fullscreen().await;
            self.check_truncated_file().await;
            self.check_storage().await;
            self.check_sound().await;
            self.check_slow_opening().await;
        }

        /// Un fichier encore en cours d'ouverture se ferme, et cède la place à une demande refusée.
        async fn check_slow_opening(&self) {
            let film = folder().join("DEMO-1.mov");
            self.app.open_path(film.clone());
            self.expect("⌘W", |model| *model.screen() == Screen::Empty).await;
            pause(700).await;
            assert_eq!(*self.app.model().screen(), Screen::Empty, "le film fermé ne revient pas");

            let empty = folder().join("DEMO-vide");
            std::fs::create_dir(&empty).expect("dossier vide");
            self.app.open_path(film);
            self.app.open_path(empty);
            assert!(self.app.model().error().is_some());
            pause(700).await;
            assert!(self.app.model().error().is_some(), "le film précédent ne chasse pas l'erreur");
        }

        /// CM15 : « À propos », « Préférences » et « Quitter » sont là, et chaque menu a un nom.
        fn check_menus(&self) {
            let bar = NSApplication::sharedApplication(self.mtm).mainMenu().expect("barre des menus");
            assert_eq!(bar.numberOfItems(), 7);
            let menus: Vec<Retained<NSMenu>> = bar.itemArray().iter().filter_map(|item| item.submenu()).collect();
            assert_eq!(menus.len(), 7);
            assert!(menus.iter().all(|menu| !menu.title().to_string().is_empty()));
            let lines: Vec<String> = menus[0].itemArray().iter().map(|item| item.title().to_string()).collect();
            for wanted in [["À propos", "About"], ["Préférences", "Preferences"], ["Quitter", "Quit"]] {
                assert!(
                    lines.iter().any(|line| wanted.iter().any(|name| line.contains(name))),
                    "{wanted:?} : {lines:?}"
                );
            }
        }

        /// Recouverte ou réduite, la fenêtre n'arrête ni la lecture ni les commandes.
        async fn check_hidden_window(&self) {
            self.window().orderOut(None);
            self.until_model("lecture, fenêtre masquée", |model| model.position_us() > 1_000_000).await;
            self.window().makeKeyAndOrderFront(None);
            self.press("↖");
            self.until_model("retour au début", |model| model.position_us() < 500_000).await;
        }

        async fn check_playback(&self) {
            // ⌃ appartient au système : la touche seule n'agit pas.
            self.press("⌃␣");
            pause(200).await;
            assert!(self.app.model().is_playing());
            for (request, is_playing) in [
                (SystemRequest::PlayPause, false),
                (SystemRequest::Command(MediaCommand::Pause), false),
                (SystemRequest::Command(MediaCommand::Play), true),
                (SystemRequest::Command(MediaCommand::Play), true),
            ] {
                self.app.on_system_request(request);
                assert_eq!(self.app.model().is_playing(), is_playing, "{request:?}");
            }
            self.expect("␣", |model| !model.is_playing()).await;
            let paused_at = self.app.model().position_us();
            self.expect("⌘→", |model| model.position_us() > paused_at).await;
            self.press("↖");
            self.until_model("début", |model| model.position_us() < 40_000).await;
            for (keys, at_seconds) in [("→", 5.0), ("↖", 0.0), ("⇧→", 9.9), ("←", 4.9), ("⇧←", 0.0)] {
                self.press(keys);
                self.until_model(keys, |model| (model.position_us() as f64 / 1e6 - at_seconds).abs() < 0.1).await;
            }
            self.expect("⇧⌘→", |model| model.position_us() > 9_000_000).await;
            self.expect("⇧⌘←", |model| model.position_us() < 1_000_000).await;
            self.expect("⌘B", |model| model.marker_a_us().is_some()).await;
            self.press("→");
            self.until_model("→", |model| model.position_us() > 4_000_000).await;
            self.expect("⇧⌘B", |model| model.marker_b_us().is_some()).await;
            self.expect("⌥⌘B", |model| model.marker_a_us().is_none() && model.marker_b_us().is_none()).await;
            self.expect("⌘L", Model::file_loop).await;
            self.expect("⌘L", |model| !model.file_loop()).await;
            let end_action = self.app.model().end_action();
            self.expect("⇧⌘L", |model| model.end_action() != end_action).await;
            self.press("⇧⌘L");
            self.press("⇧⌘L");
            self.expect("⇧⌘F", Model::end_choice_open).await;
            self.expect("⎋", |model| !model.end_choice_open()).await;
            self.expect_osd("⇧⌘↑", "1").await;
            assert!(self.main().get_rate() > 100);
            self.press("⇧⌘↓");
            self.press("⇧⌘↓");
            self.until("ralenti", |app| app.main_window().get_rate() < 100).await;
            self.press("⇧⌘↩");
            self.until("vitesse normale", |app| app.main_window().get_rate() == 100).await;
            self.expect("⇧⌘T", Model::remaining).await;
            self.expect("⇧⌘T", |model| !model.remaining()).await;
            self.expect("⇧⌘V", Model::is_minimal).await;
            self.expect("⎋", |model| !model.is_minimal()).await;
            self.press("⇧⌘A");
            self.until("au-dessus", App::is_always_on_top).await;
            self.press("⇧⌘A");
            self.until("plus au-dessus", |app| !app.is_always_on_top()).await;
            self.expect("⌘T", Model::goto_open).await;
            let at = self.app.model().position_us();
            self.press("⇧⌘←");
            self.press("⌘→");
            pause(300).await;
            assert_eq!(self.app.model().position_us(), at, "les flèches vont au champ de saisie");
            self.expect("⎋", |model| !model.goto_open()).await;
            self.expect("␣", Model::is_playing).await;
            self.expect_osd("⇧⌘D", "/s").await;
            self.press("⌘,");
            pause(1_300).await;
            assert_eq!(self.app.osd_text(), None, "pas de débit par-dessus les préférences");
            self.press("⎋");
            // Ouvrir les préférences met en pause.
            self.expect("␣", Model::is_playing).await;
            self.until("débit de retour", |app| app.osd_text().is_some()).await;
            self.press("⇧⌘D");
            self.until("débit masqué", |app| app.osd_text().is_none()).await;
            self.check_dialogs().await;
            self.expect("↘", Model::is_ended).await;
        }

        /// Le dialogue est une feuille de la fenêtre ; l'annuler ne change rien à la lecture.
        async fn check_dialogs(&self) {
            for keys in ["⌘O", "⇧⌘O"] {
                self.press(keys);
                self.until(keys, |app| app.window().attachedSheet().is_some()).await;
                // ⌘W ferme ce qui est devant, pas la vidéo.
                self.press("⌘W");
                self.until("dialogue fermé", |app| app.window().attachedSheet().is_none()).await;
                assert!(self.app.model().is_playing());
            }
        }

        async fn check_panels(&self) {
            self.expect("⌘,", Model::preferences_open).await;
            self.expect("⎋", |model| !model.preferences_open()).await;
            self.expect("⇧?", Model::shortcuts_open).await;
            pause(300).await;
            self.expect("⎋", |model| !model.shortcuts_open()).await;
            pause(300).await;
            self.press("⌘I");
            self.until("⌘I", App::is_properties_visible).await;
            pause(300).await;
            self.press("⌘W");
            self.until("⌘W ferme les propriétés", |app| !app.is_properties_visible()).await;
            assert!(self.app.model().has_video(), "le fichier reste ouvert");
            pause(300).await;
            self.check_menus();
        }

        async fn check_playlist(&self) {
            // Ouvrir un dossier l'a montrée.
            self.expect("⇧⌘P", |model| !model.playlist().is_open()).await;
            self.expect("⇧⌘P", |model| model.playlist().is_open()).await;
            self.expect("⎋", |model| !model.playlist().is_open()).await;
            self.expect("⇧⌘S", |model| model.playlist().is_shuffled()).await;
            self.expect("⇧⌘S", |model| !model.playlist().is_shuffled()).await;
            self.expect("⌥⌘→", |model| model.playlist().current_index() == 1 && model.is_playing()).await;
            self.expect("⌥⌘←", |model| model.playlist().current_index() == 0 && model.is_playing()).await;
        }

        async fn check_fullscreen(&self) {
            self.expect("⌃⌘F", Model::is_fullscreen).await;
            if self.reaches_fullscreen().await {
                self.until("barre du plein écran", App::is_bar_visible).await;
                self.until("barre masquée sans activité", |app| !app.is_bar_visible()).await;
                self.expect("⎋", |model| !model.is_fullscreen()).await;
            } else {
                println!(
                    "fenetre_macos : NON VÉRIFIÉ, le plein écran et sa barre (refusé par macOS : écran verrouillé ou scénario en arrière-plan)"
                );
                self.until_model("fenêtre rétablie sans transition", |model| !model.is_fullscreen()).await;
            }
            // Le temps que macOS ramène la fenêtre sur son bureau.
            pause(1_500).await;
            self.expect("⌘W", |model| *model.screen() == Screen::Empty).await;
        }

        /// macOS peut refuser le plein écran à cette fenêtre : écran verrouillé, ou une autre application au premier plan.
        async fn reaches_fullscreen(&self) -> bool {
            let end = Instant::now() + Duration::from_secs(4);
            while !self.window().styleMask().contains(NSWindowStyleMask::FullScreen) {
                if Instant::now() > end {
                    return false;
                }
                pause(50).await;
            }
            true
        }

        /// CM21 : récents et reprise d'un fichier à l'autre, sans chemin dans la reprise ; rien en mode privé.
        async fn check_storage(&self) {
            self.main().invoke_acknowledge_first_use();
            assert!(!self.main().get_first_use());

            let long = folder().join("DEMO-long.mov");
            std::fs::write(&long, film_of(500)).expect("film");
            self.app.open_path(long.clone());
            self.until("récent", |_| is_first_recent(&long)).await;
            self.main().invoke_seek_to(9.0);
            self.until_model("saut", |model| model.position_us() >= 9_000_000).await;
            self.app.open_path(folder().join("DEMO-1.mov"));
            self.until("autre récent", |_| !is_first_recent(&long)).await;
            let resume = std::fs::read_to_string(data_folder().join("resume.dat")).expect("reprise");
            assert!(!resume.contains("DEMO") && resume.lines().count() == 2, "{resume}");

            assert!(takes_media_keys());
            self.expect("⌘W", |model| *model.screen() == Screen::Empty).await;
            assert!(!takes_media_keys(), "sans vidéo, les touches restent à un autre lecteur");
            assert!(self.main().get_recents().row_data(1).is_some_and(|row| row.name == "DEMO-long.mov"));
            self.main().invoke_open_recent(1);
            self.until_model("reprise", |model| model.has_video() && model.position_us() >= 9_000_000).await;
            assert!(self.main().get_notice_resume().contains("0:09"), "{}", self.main().get_notice_resume());

            // Quitté tout de suite après l'ouverture, avant ou après la première image, la reprise reste.
            self.expect("⌘W", |model| *model.screen() == Screen::Empty).await;
            let kept = resume_of(&long).expect("reprise gardée");
            self.app.open_path(long.clone());
            self.press("⌘W");
            assert_eq!(resume_of(&long), Some(kept), "fermé avant la première image");
            for other in [None, Some(folder().join("DEMO-1.mov"))] {
                self.app.open_path(long.clone());
                self.until_model("démarrage", Model::has_video).await;
                match other {
                    None => self.press("⌘W"),
                    Some(path) => self.app.open_path(path),
                }
                // La position gardée est en secondes entières : la lecture a pu avancer d'une.
                let after = resume_of(&long).expect("reprise après un départ immédiat");
                assert!((kept..=kept + 1_000_000).contains(&after), "{after} au lieu de {kept}");
            }
            self.app.open_path(long.clone());
            self.until_model("reprise", |model| model.has_video() && model.position_us() >= 9_000_000).await;

            // Préférences ouvertes pendant l'ouverture : la reprise attend leur fermeture.
            self.expect("⌘W", |model| *model.screen() == Screen::Empty).await;
            self.app.open_path(long.clone());
            self.expect("⌘,", Model::preferences_open).await;
            self.until_model("ouverture sous le panneau", Model::has_video).await;
            assert!(self.app.model().position_us() < 9_000_000);
            self.expect("⎋", |model| !model.preferences_open()).await;
            self.until_model("reprise retardée", |model| model.position_us() >= 9_000_000).await;

            // Coupée pendant ce temps, elle ne s'applique plus.
            self.expect("⌘W", |model| *model.screen() == Screen::Empty).await;
            self.app.open_path(long.clone());
            self.expect("⌘,", Model::preferences_open).await;
            self.until_model("ouverture sous le panneau", Model::has_video).await;
            self.main().invoke_pref_set("resume".into(), 0);
            self.expect("⎋", |model| !model.preferences_open()).await;
            pause(500).await;
            assert!(self.app.model().position_us() < 9_000_000, "la reprise est coupée");
            self.main().invoke_pref_set("resume".into(), 1);

            // Effacer vaut pour le fichier ouvert : le quitter ne réécrit rien.
            self.main().invoke_clear_resume();
            self.expect("⌘W", |model| *model.screen() == Screen::Empty).await;
            assert!(!data_folder().join("resume.dat").exists() && !data_folder().join("resume.key").exists());

            // Le même fichier par un chemin détourné : une seule ligne.
            let count = stored().recents().len();
            self.app.open_path(folder().join("..").join(folder().file_name().expect("nom")).join("DEMO-long.mov"));
            self.until_model("chemin détourné", |model| model.is_playing() && model.position_us() > 200_000).await;
            assert_eq!(stored().recents().len(), count, "{:?}", stored().recents());

            // Ce que macOS affiche suit tout de suite une exclusion et le mode privé.
            assert!(is_published());
            stored().add_exclusion(&folder());
            self.main().invoke_retry_excluded();
            assert!(!is_published(), "dossier exclu");
            stored().remove_exclusion(0);
            self.main().invoke_retry_excluded();
            assert!(is_published());
            self.main().invoke_pref_set("private".into(), 1);
            assert!(!is_published(), "mode privé");
            assert!(self.main().get_private_mode() && !self.main().get_recents_enabled());
            let before = stored().recents();
            self.app.open_path(folder().join("DEMO-2.mov"));
            self.until_model("lecture privée", |model| model.is_playing() && model.position_us() > 200_000).await;
            for request in [SystemRequest::PlayPause, SystemRequest::Command(MediaCommand::Pause)] {
                self.app.on_system_request(request);
                assert!(self.app.model().is_playing(), "aucune touche du système en mode privé");
            }
            assert_eq!(stored().recents(), before, "le mode privé n'écrit rien");
            self.main().invoke_pref_set("private".into(), 0);

            self.main().invoke_pref_set("theme".into(), 1);
            assert_eq!(stored().preferences().theme, utsushi_store::Theme::Light);
            self.main().invoke_erase_history();
            assert!(stored().recents().is_empty() && !data_folder().join("resume.key").exists());
        }

        /// CM19 : volume, muet et pistes, au clavier et dans le menu « Son ». Les fichiers d'essai sont à -40 dB.
        async fn check_sound(&self) {
            self.app.open_path(fixture("ZZ-TEST-m1-trois-pistes.mkv"));
            self.until_model("lecture avec du son", |model| model.position_us() > 400_000).await;
            self.expect_osd("↓", "95").await;
            self.expect_osd("M", "Muet").await;
            assert!(self.app.model().is_muted() && self.main().get_muted());
            self.expect_osd("↑", "100").await;
            assert!(!self.app.model().is_muted());
            for _ in 0..4 {
                self.press("↓");
            }
            self.until("volume écrit", |_| stored().preferences().volume == 80).await;
            self.press("↖");
            self.until_model("début", |model| model.position_us() < 500_000).await;
            self.until_model("lecture", |model| model.position_us() > 400_000).await;
            self.expect_osd("⇧⌘U", "3/3").await;
            let volume = self.app.model().volume();
            self.expect_osd("⇧⌘↑", "1,25").await;
            self.press("⇧⌘↑");
            self.press("⇧⌘↑");
            self.expect_osd("⇧⌘↑", "Son coupé").await;
            assert_eq!(self.main().get_rate(), 300, "le son n'est coupé qu'au-delà de 2x");
            assert_eq!(self.app.model().volume(), volume, "couper le son à 3x ne touche pas au volume");
            self.press("⇧⌘↩");
            self.until("vitesse normale", |app| app.main_window().get_rate() == 100).await;
            assert_eq!((self.main().get_audio_track_index(), self.main().get_audio_track_total()), (3, 3));
            assert_eq!(self.main().get_audio_notice_id(), "");

            self.app.open_path(fixture("ZZ-TEST-r4-opus-seul.mkv"));
            self.until("avis", |app| app.main_window().get_audio_notice_id() == "unsupported-audio").await;
            assert_eq!(self.main().get_audio_track_index(), 0, "la piste choisie valait pour l'autre fichier");
            self.until_model("vidéo sans son", |model| model.position_us() > 400_000).await;
            self.main().invoke_dismiss_audio_notice();
            assert_eq!(self.main().get_audio_notice_id(), "");
            self.app.open_path(folder().join("DEMO-1.mov"));
            self.until_model("retour au film", |model| model.is_playing() && model.duration_us() > 5_000_000).await;
        }

        /// CM16 : un message lisible, sans chemin, et la fenêtre répond.
        async fn check_truncated_file(&self) {
            // Dans le dossier de l'essai : effacé même s'il échoue.
            let cut = folder().join("DEMO-coupe.mov");
            std::fs::write(&cut, &film()[..film().len() / 2]).expect("film coupé");
            self.app.open_path(cut);
            self.until_model("erreur", |model| model.error().is_some()).await;
            assert_eq!(self.app.model().error().map(|error| error.kind), Some(ErrorKind::Corrupt));
            assert!(!self.window().title().to_string().contains("DEMO"));
            self.app.open_path(folder().join("DEMO-1.mov"));
            self.until_model("lecture après l'erreur", Model::is_playing).await;
        }
    }

    fn key_event(
        kind: NSEventType,
        flags: NSEventModifierFlags,
        window: isize,
        typed: &str,
        code: u16,
    ) -> Retained<NSEvent> {
        let build = |all: &str, base: &str| {
            let (all, base) = (NSString::from_str(all), NSString::from_str(base));
            let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                kind, NSPoint::ZERO, flags, 0.0, window, None, &all, &base, false, code,
            );
            event.expect("événement")
        };
        let plain = build(typed, typed);
        if !is_letter(typed) {
            return plain;
        }
        // Les textes d'une vraie frappe : tous ses modificateurs, puis Maj seule.
        let with = |flags| plain.charactersByApplyingModifiers(flags).map(|text| text.to_string()).unwrap_or_default();
        build(&with(flags), &with(flags & NSEventModifierFlags::Shift))
    }

    /// Une touche qui écrit, et non une flèche ou une touche de commande.
    fn is_letter(typed: &str) -> bool {
        !typed.is_empty() && typed.chars().all(|c| !c.is_control() && !('\u{f700}'..='\u{f8ff}').contains(&c))
    }

    /// La touche qui écrit `letter` sur le clavier en place, avec Maj pour « ? » : AppKit et winit se fient à son code.
    fn code_of(letter: &str) -> u16 {
        let flags = if letter == "?" { NSEventModifierFlags::Shift } else { NSEventModifierFlags::empty() };
        let writes = |code: &u16| {
            let event = key_event(NSEventType::KeyDown, flags, 0, letter, *code);
            event.charactersByApplyingModifiers(flags).is_some_and(|text| text.to_string() == letter)
        };
        (0..0x33).find(writes).unwrap_or_else(|| panic!("aucune touche n'écrit « {letter} »"))
    }

    fn folder() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("DEMO-utsushi-dossier-{}", std::process::id()))
    }

    fn data_folder() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("DEMO-utsushi-donnees-{}", std::process::id()))
    }

    /// Ce qu'une prochaine ouverture lirait sur le disque.
    fn stored() -> Data {
        Data::from_dir(Ok(data_folder()), storage::now())
    }

    /// La position où une prochaine ouverture reprendrait le film de 20 secondes.
    fn resume_of(path: &Path) -> Option<i64> {
        stored().resume_target(path, 20_000_000)
    }

    fn is_first_recent(path: &Path) -> bool {
        stored().recents().first().is_some_and(|item: &RecentItem| item.path == path)
    }

    /// Un dossier de deux films, effacé à la fin.
    struct Folder(std::path::PathBuf);

    impl Folder {
        fn new() -> Folder {
            let path = folder();
            std::fs::create_dir(&path).expect("dossier");
            let write = |name: &str| std::fs::write(Path::new(&path).join(name), film()).expect("film");
            write("DEMO-1.mov");
            write("DEMO-2.mov");
            Folder(path)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    async fn pause(milliseconds: u64) {
        let mut is_armed = false;
        let end = Instant::now() + Duration::from_millis(milliseconds);
        poll_fn(move |context| {
            if Instant::now() >= end {
                return Poll::Ready(());
            }
            if !is_armed {
                is_armed = true;
                let waker = context.waker().clone();
                Timer::single_shot(Duration::from_millis(milliseconds + 1), move || waker.wake());
            }
            Poll::Pending
        })
        .await;
    }
}
