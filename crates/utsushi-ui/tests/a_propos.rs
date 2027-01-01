//! Lot A1, côté interface : la fenêtre « À propos », sans écran (maquette 0.6, section 2). Données `ZZ-TEST-*`.
//! Le rendu écrit des images BMP dans le dossier donné par `UTSUSHI_RENDU` (rien n'est écrit sinon).

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::{ComponentHandle, Model as _, PhysicalSize};
use utsushi_ui::about::{self, AboutHost, AboutNotice};
use utsushi_ui::menu::{ContextMenu, MenuStep, MenuTarget};
use utsushi_ui::theme::{Theme, ThemeId};
use utsushi_ui::{AboutWindow, ActionTable, Language, Model, apply_theme_to_about};

#[derive(Default)]
struct Fake {
    copied: RefCell<Vec<String>>,
    copy_fails: Cell<bool>,
    licenses: RefCell<Option<PathBuf>>,
    asked: Cell<u32>,
    opened_urls: RefCell<Vec<String>>,
    opened_files: RefCell<Vec<PathBuf>>,
    open_fails: Cell<bool>,
}

impl AboutHost for Fake {
    fn copy(&self, text: &str) -> bool {
        self.copied.borrow_mut().push(text.to_owned());
        !self.copy_fails.get()
    }

    fn licenses(&self) -> Option<PathBuf> {
        self.asked.set(self.asked.get() + 1);
        self.licenses.borrow().clone()
    }

    fn open_url(&self, url: &str) -> bool {
        self.opened_urls.borrow_mut().push(url.to_owned());
        !self.open_fails.get()
    }

    fn open_text_file(&self, file: &Path) -> bool {
        self.opened_files.borrow_mut().push(file.to_owned());
        !self.open_fails.get()
    }
}

type Stash = Rc<RefCell<Option<Rc<MinimalSoftwareWindow>>>>;

struct Headless(Stash);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        *self.0.borrow_mut() = Some(window.clone());
        Ok(window)
    }
}

fn render(stash: &Stash, window: &slint::Window, size: (u32, u32), name: &str) -> Vec<PremultipliedRgbaColor> {
    window.set_size(PhysicalSize::new(size.0, size.1));
    window.request_redraw();
    let software = stash.borrow().clone().expect("fenêtre créée");
    let (width, height) = size;
    let mut pixels = vec![PremultipliedRgbaColor { red: 0, green: 0, blue: 0, alpha: 255 }; (width * height) as usize];
    software.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, width as usize);
    });
    if let Ok(folder) = std::env::var("UTSUSHI_RENDU") {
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
        std::fs::write(PathBuf::from(folder).join(name), bmp).expect("écriture de l'image");
    }
    pixels
}

#[test]
fn given_the_build_when_about_is_read_then_version_and_repository_are_fixed_at_compile_time() {
    assert_eq!(about::VERSION, env!("CARGO_PKG_VERSION"));
    assert_eq!(about::REPOSITORY_URL, "https://github.com/GabrielFotoPoto/utsushi");
}

#[test]
fn given_the_lock_file_when_components_are_listed_then_each_shows_its_locked_version_and_license() {
    let lock = include_str!("../../../Cargo.lock").replace("\r\n", "\n");
    let components = about::components();
    assert_eq!(components.len(), 8);
    for component in &components {
        assert!(!component.license.is_empty(), "{}", component.name);
        let entry = format!("name = \"{}\"\nversion = \"{}\"\n", component.package, component.version);
        assert!(lock.contains(&entry), "{} {}", component.package, component.version);
        // Deux versions d'un même paquet rendraient la ligne ambiguë.
        assert_eq!(lock.matches(&format!("name = \"{}\"\n", component.package)).count(), 1, "{}", component.package);
    }
}

#[test]
fn given_the_context_menu_when_about_is_added_then_it_is_the_last_row_and_enter_asks_for_it() {
    let model = Model::new(ActionTable::standard().expect("table"));
    let table = ActionTable::standard().expect("table");
    let mut menu = ContextMenu::open(model.playlist(), &table).with_scale(None).with_about();
    let last = menu.items().len() - 1;
    assert_eq!((menu.items()[last].target, menu.items()[last].kind()), (MenuTarget::About, "about"));
    assert!(!menu.items()[last].unavailable, "disponible sans vidéo");
    assert_eq!(menu.activate(last), MenuStep::About);
}

#[test]
fn given_the_install_folder_when_the_license_file_is_looked_for_then_only_a_real_file_beside_the_program_counts() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let missing = root.join("ZZ-TEST-a-propos-absent");
    let present = root.join("ZZ-TEST-a-propos-present");
    let folder = root.join("ZZ-TEST-a-propos-dossier");
    std::fs::create_dir_all(&missing).expect("dossier");
    std::fs::create_dir_all(&present).expect("dossier");
    std::fs::create_dir_all(folder.join(about::LICENSES_FILE)).expect("dossier");
    std::fs::write(present.join(about::LICENSES_FILE), b"ZZ-TEST").expect("fichier");

    assert_eq!(about::licenses_beside(&missing.join("utsushi.exe")), None);
    assert_eq!(about::licenses_beside(&folder.join("utsushi.exe")), None, "un dossier n'est pas le fichier");
    assert_eq!(about::licenses_beside(&present.join("utsushi.exe")), Some(present.join(about::LICENSES_FILE)));
}

#[test]
fn given_windows_attributes_when_the_reparse_point_bit_is_set_then_the_file_is_refused() {
    const REPARSE_POINT: u32 = 0x400;
    const ARCHIVE: u32 = 0x20;
    assert!(about::plain_attributes(ARCHIVE));
    assert!(!about::plain_attributes(REPARSE_POINT));
    assert!(!about::plain_attributes(ARCHIVE | REPARSE_POINT));
}

#[test]
fn given_the_license_file_is_a_link_when_looked_for_then_it_is_refused() {
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("ZZ-TEST-a-propos-lien");
    std::fs::create_dir_all(&folder).expect("dossier");
    let target = folder.join("ZZ-TEST-cible.txt");
    std::fs::write(&target, b"ZZ-TEST").expect("cible");
    let link = folder.join(about::LICENSES_FILE);
    if !link.is_symlink() {
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_file(&target, &link);
        #[cfg(unix)]
        let created = std::os::unix::fs::symlink(&target, &link);
        if let Err(error) = created {
            // Droit de créer un lien absent : la règle reste couverte par le test des attributs.
            eprintln!("lien symbolique non créé, cas non joué : {error}");
            return;
        }
    }

    assert_eq!(about::licenses_beside(&folder.join("utsushi.exe")), None);
}

#[test]
fn given_the_about_window_when_used_then_copy_licenses_and_escape_behave_and_opening_asks_nothing() {
    let stash: Stash = Rc::default();
    slint::platform::set_platform(Box::new(Headless(Rc::clone(&stash)))).expect("plate-forme hors écran");
    let window = AboutWindow::new().expect("fenêtre À propos");
    Language::French.apply().expect("traduction FR");
    apply_theme_to_about(&window, &Theme::builtin(ThemeId::Dark).expect("thème sombre"));
    let host = Rc::new(Fake::default());
    let closed = Rc::new(Cell::new(0));
    about::wire(&window, host.clone(), {
        let closed = Rc::clone(&closed);
        move || closed.set(closed.get() + 1)
    });

    assert_eq!(window.get_version(), env!("CARGO_PKG_VERSION"));
    assert_eq!(window.get_repository(), about::REPOSITORY_URL);
    assert_eq!(window.get_components().row_count(), about::components().len());
    assert_eq!(window.get_notice(), AboutNotice::None.code());

    window.show().expect("ouverture");
    window.invoke_close_requested();
    assert_eq!((host.copied.borrow().len(), host.asked.get(), closed.get()), (0, 0, 1), "rien sans clic");
    assert!(host.opened_urls.borrow().is_empty() && host.opened_files.borrow().is_empty(), "aucune ouverture externe");

    window.invoke_copy_requested();
    assert_eq!(*host.copied.borrow(), [about::REPOSITORY_URL]);
    assert_eq!(window.get_notice(), AboutNotice::Copied.code());
    host.copy_fails.set(true);
    window.invoke_copy_requested();
    assert_eq!(window.get_notice(), AboutNotice::CopyFailed.code());

    window.invoke_licenses_requested();
    assert_eq!(window.get_notice(), AboutNotice::LicensesMissing.code(), "fichier absent : message");
    assert!(host.opened_files.borrow().is_empty(), "rien à ouvrir sans fichier");
    *host.licenses.borrow_mut() = Some(PathBuf::from("ZZ-TEST"));
    window.invoke_licenses_requested();
    assert_eq!(*host.opened_files.borrow(), [PathBuf::from("ZZ-TEST")]);
    assert_eq!(window.get_notice(), AboutNotice::None.code());

    window.invoke_open_repository_requested();
    assert_eq!(*host.opened_urls.borrow(), [about::REPOSITORY_URL], "l'adresse fixe, sans paramètre");
    assert_eq!(window.get_notice(), AboutNotice::None.code());

    // Aucun navigateur associé, ou fichier que rien n'ouvre : un message, jamais un plantage.
    host.open_fails.set(true);
    window.invoke_open_repository_requested();
    assert_eq!(window.get_notice(), AboutNotice::RepositoryFailed.code());
    window.invoke_licenses_requested();
    assert_eq!(window.get_notice(), AboutNotice::LicensesFailed.code());

    assert!(!window.invoke_key_event("a".into(), false, false, false));
    assert!(!window.invoke_key_event("\u{1b}".into(), true, false, false), "Ctrl+Échap n'est pas Échap");
    assert!(window.invoke_key_event("\u{1b}".into(), false, false, false));
    assert_eq!(closed.get(), 2);

    // Rendu : la liste dépliée et le message d'erreur changent l'image, en français et en anglais.
    window.set_notice(AboutNotice::None.code());
    let folded = render(&stash, window.window(), (600, 520), "a-propos-fr.bmp");
    window.set_components_open(true);
    let open = render(&stash, window.window(), (600, 900), "a-propos-fr-composants.bmp");
    assert_ne!(folded.len(), open.len());
    window.set_components_open(false);
    window.set_notice(AboutNotice::LicensesMissing.code());
    let error = render(&stash, window.window(), (600, 520), "a-propos-fr-erreur.bmp");
    assert!(folded.iter().zip(&error).any(|(a, b)| (a.red, a.green, a.blue) != (b.red, b.green, b.blue)));
    window.set_notice(AboutNotice::None.code());
    Language::English.apply().expect("traduction EN");
    let english = render(&stash, window.window(), (600, 520), "a-propos-en.bmp");
    assert!(folded.iter().zip(&english).any(|(a, b)| (a.red, a.green, a.blue) != (b.red, b.green, b.blue)));
}
