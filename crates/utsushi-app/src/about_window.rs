//! Fenêtre flottante « À propos » (lot A1) : fenêtre Slint possédée par la fenêtre du lecteur, comme « Raccourcis
//! clavier » (`shortcuts_window.rs`). Son contenu et ses gestes sont ceux de `utsushi_ui::about` : ouvrir la fenêtre ne
//! lance aucun programme et n'ouvre aucune connexion.
//!
//! Les deux seules ouvertures, sur clic, passent par `ShellExecuteExW` (aucune ligne de commande, aucun paramètre) :
//! l'adresse fixe du dépôt, et le fichier des licences installé, forcé à s'ouvrir comme un texte (classe `.txt`) pour
//! qu'un fichier substitué ne soit jamais exécuté.
#![allow(unsafe_code)]

use std::cell::Cell;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use slint::ComponentHandle;
use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
use utsushi_ui::about::{self, AboutHost, AboutNotice};
use utsushi_ui::theme::Theme;
use utsushi_ui::{AboutWindow, apply_theme_to_about};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::UI::Shell::{SEE_MASK_CLASSNAME, SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::{
    IsWindow, SW_HIDE, SW_SHOWNOACTIVATE, SW_SHOWNORMAL, SetForegroundWindow, ShowWindow,
};

use crate::app::hwnd_of;
use crate::factory::{self, Rect, WindowError, WindowSpec};
use crate::osd::fit;
use crate::properties_window::copy_text_to_clipboard;
use windows::core::{PCWSTR, w};

/// Ce qui est passé à `ShellExecuteExW` : une cible et, au plus, la classe qui décide comment l'ouvrir.
struct Launch {
    file: Vec<u16>,
    class: Option<Vec<u16>>,
}

/// Chaîne terminée par zéro ; `None` si elle en contient un (le système la couperait).
fn wide(text: &OsStr) -> Option<Vec<u16>> {
    let mut units: Vec<u16> = text.encode_wide().collect();
    if units.contains(&0) {
        return None;
    }
    units.push(0);
    Some(units)
}

/// Seule l'adresse fixe du dépôt est acceptée : ni autre schéma, ni paramètre.
fn url_launch(url: &str) -> Option<Launch> {
    if url != about::REPOSITORY_URL {
        return None;
    }
    Some(Launch { file: wide(OsStr::new(url))?, class: None })
}

fn text_launch(file: &Path) -> Option<Launch> {
    if !about::is_plain_file(file) {
        return None;
    }
    Some(Launch { file: wide(file.as_os_str())?, class: Some(wide(OsStr::new(".txt"))?) })
}

/// Ouvre sans boîte d'erreur du système : l'échec (aucun programme associé) est dit dans la fenêtre.
fn launch(owner: HWND, target: &Launch) -> bool {
    let mut info = SHELLEXECUTEINFOW {
        cbSize: u32::try_from(size_of::<SHELLEXECUTEINFOW>()).unwrap_or(0),
        fMask: SEE_MASK_FLAG_NO_UI,
        hwnd: owner,
        lpVerb: w!("open"),
        lpFile: PCWSTR(target.file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    if let Some(class) = &target.class {
        info.fMask |= SEE_MASK_CLASSNAME;
        info.lpClass = PCWSTR(class.as_ptr());
    }
    // SAFETY : COM est initialisé pour ce fil (ou l'était déjà) ; les chaînes de `target` sont terminées par zéro et
    // vivent pendant l'appel ; `info` est locale.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        ShellExecuteExW(&mut info).is_ok()
    }
}

/// Ce que la fenêtre demande à Windows : le presse-papiers et le fichier installé à côté du programme.
struct System {
    owner: HWND,
}

impl AboutHost for System {
    fn copy(&self, text: &str) -> bool {
        copy_text_to_clipboard(self.owner, text).is_ok()
    }

    fn licenses(&self) -> Option<PathBuf> {
        about::licenses_beside(&std::env::current_exe().ok()?)
    }

    fn open_url(&self, url: &str) -> bool {
        url_launch(url).is_some_and(|target| launch(self.owner, &target))
    }

    fn open_text_file(&self, file: &Path) -> bool {
        text_launch(file).is_some_and(|target| launch(self.owner, &target))
    }
}

pub struct AboutPopup {
    window: AboutWindow,
    /// Rectangle voulu tant que la fenêtre est ouverte ; `None` : fermée.
    wanted: Rc<Cell<Option<Rect>>>,
    shown: Cell<bool>,
}

impl AboutPopup {
    /// Crée la fenêtre au-dessus de `owner`, cachée ; `close` est appelé par son bouton et par Échap.
    pub fn create(owner: HWND, theme: &Theme, close: impl Fn() + 'static) -> Result<AboutPopup, WindowError> {
        // SAFETY : `IsWindow` accepte n'importe quelle valeur de poignée.
        if !unsafe { IsWindow(Some(owner)) }.as_bool() {
            return Err(WindowError::Create("fenêtre propriétaire introuvable".into()));
        }
        let spec = WindowSpec { owner: Some(owner.0 as isize), rect: Some((0, 0, 600, 520)), transparent: false };
        let window = factory::create(spec, AboutWindow::new)?;
        apply_theme_to_about(&window, theme);
        about::wire(&window, Rc::new(System { owner }), close);
        window.show().map_err(|error| WindowError::Create(error.to_string()))?;
        let wanted = Rc::new(Cell::new(None));
        window.window().on_winit_window_event({
            let wanted = Rc::clone(&wanted);
            move |window, event| {
                if let WindowEvent::Resized(_) = event
                    && let (Some(hwnd), Some(rect)) = (hwnd_of(window), wanted.get())
                {
                    fit(hwnd, rect);
                }
                EventResult::Propagate
            }
        });
        Ok(AboutPopup { window, wanted, shown: Cell::new(false) })
    }

    fn hwnd(&self) -> Option<HWND> {
        hwnd_of(self.window.window())
    }

    pub fn has_failed(&self) -> bool {
        self.hwnd().is_none()
    }

    pub fn is_open(&self) -> bool {
        self.wanted.get().is_some()
    }

    pub fn set_theme(&self, theme: &Theme) {
        apply_theme_to_about(&self.window, theme);
    }

    /// Demande l'ouverture à `rect` : liste repliée et aucun ancien message.
    pub fn open(&self, rect: Rect) {
        self.window.set_notice(AboutNotice::None.code());
        self.window.set_components_open(false);
        self.wanted.set(Some(rect));
        self.shown.set(false);
    }

    /// Pose et montre la fenêtre, puis lui donne le clavier ; faux tant que sa fenêtre système n'existe pas.
    pub fn settle(&self) -> bool {
        let (Some(hwnd), Some(rect)) = (self.hwnd(), self.wanted.get()) else { return false };
        fit(hwnd, rect);
        if !self.shown.replace(true) {
            // SAFETY : fenêtre « À propos », vivante, de ce processus ; l'utilisateur vient de la demander.
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                let _ = SetForegroundWindow(hwnd);
            }
            self.window.invoke_take_focus();
        }
        true
    }

    pub fn hide(&self) {
        self.wanted.set(None);
        if let Some(hwnd) = self.hwnd() {
            // SAFETY : fenêtre « À propos », vivante, de ce processus.
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;

    fn text(wide: &[u16]) -> String {
        assert_eq!(wide.last(), Some(&0), "chaîne terminée");
        String::from_utf16(&wide[..wide.len() - 1]).expect("UTF-16")
    }

    /// Dossier de test sous `target`, laissé en place.
    fn test_dir(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp").join(name);
        fs::create_dir_all(&dir).expect("dossier");
        dir
    }

    #[test]
    fn given_the_license_file_is_a_link_when_launched_then_it_is_refused() {
        let dir = test_dir("ZZ-TEST-utsushi-licences-lien");
        let target = dir.join("ZZ-TEST-cible.txt");
        fs::write(&target, b"ZZ-TEST").expect("cible");
        let link = dir.join(about::LICENSES_FILE);
        if !link.is_symlink()
            && let Err(error) = std::os::windows::fs::symlink_file(&target, &link)
        {
            // Droit de créer un lien absent : la règle est couverte par `utsushi-ui/tests/a_propos.rs`.
            eprintln!("lien symbolique non créé, cas non joué : {error}");
            return;
        }

        assert!(text_launch(&link).is_none());
    }

    #[test]
    fn given_the_repository_button_when_launched_then_only_the_fixed_address_is_passed() {
        let launch = url_launch(about::REPOSITORY_URL).expect("adresse");
        assert_eq!(text(&launch.file), "https://github.com/GabrielFotoPoto/utsushi");
        assert!(launch.class.is_none());
    }

    #[test]
    fn given_anything_but_the_repository_address_when_launched_then_it_is_refused() {
        for other in [
            "",
            "https://exemple.test",
            "file:///C:/ZZ-TEST.exe",
            "calc.exe",
            "https://github.com/GabrielFotoPoto/utsushi?x=1",
        ] {
            assert!(url_launch(other).is_none(), "{other}");
        }
    }

    #[test]
    fn given_the_license_file_when_launched_then_it_is_forced_to_open_as_text() {
        let dir = test_dir("ZZ-TEST-utsushi-licences");
        let file = dir.join(about::LICENSES_FILE);
        fs::write(&file, b"ZZ-TEST").expect("fichier");
        let launch = text_launch(&file).expect("fichier présent");
        assert_eq!(PathBuf::from(text(&launch.file)), file);
        assert_eq!(launch.class.as_deref().map(text).as_deref(), Some(".txt"), "jamais exécuté");
    }

    #[test]
    fn given_no_file_or_a_folder_or_a_zero_in_the_path_when_launched_then_it_is_refused() {
        let dir = test_dir("ZZ-TEST-utsushi-licences-absentes");
        assert!(text_launch(&dir.join(about::LICENSES_FILE)).is_none(), "absent");
        assert!(text_launch(&dir).is_none(), "dossier");
        assert!(text_launch(&PathBuf::from("ZZ-TEST\0")).is_none(), "zéro");
    }
}
