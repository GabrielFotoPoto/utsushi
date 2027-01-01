//! Ce que la fenêtre montre des données locales, et ce que ses boutons leur font. Les règles sont dans `data`, commun avec
//! Windows ; rien ici ne connaît la lecture.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use slint::{ModelRc, SharedString, VecModel};
use utsushi_render::ColorSetting;
use utsushi_store::{ColorChoice, Theme, WindowPlacement};
use utsushi_ui::{Language, MainWindow, RecentRow, ThemeId};

use super::system;
use crate::data::{Change, Data, ExclusionNote, PanelNote, fault_code};

/// Les réglages que la fenêtre et le moteur appliquent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    pub language: Language,
    pub theme: ThemeId,
    pub color: ColorSetting,
    pub is_always_on_top: bool,
}

/// Un message de l'écran d'accueil que l'utilisateur a fermé pour cette session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    FirstUse,
    FaultyFile,
    NoFolder,
}

pub struct Storage {
    data: RefCell<Data>,
    note: Cell<PanelNote>,
    exclusion_note: Cell<ExclusionNote>,
    hidden: RefCell<Vec<Notice>>,
    /// Les fichiers des lignes montrées, dans leur ordre.
    recents: RefCell<Vec<PathBuf>>,
}

/// Secondes Unix ; 0 si l'horloge est avant 1970.
pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs())
}

impl Storage {
    pub fn new(data: Data) -> Storage {
        Storage {
            data: RefCell::new(data),
            note: Cell::new(PanelNote::None),
            exclusion_note: Cell::new(ExclusionNote::None),
            hidden: RefCell::default(),
            recents: RefCell::default(),
        }
    }

    pub fn settings(&self) -> Settings {
        let stored = self.data.borrow().preferences();
        let language = match stored.language {
            utsushi_store::Language::Auto => None,
            utsushi_store::Language::French => Some(Language::French),
            utsushi_store::Language::English => Some(Language::English),
        };
        Settings {
            language: Language::resolve(language, system::language()),
            theme: match stored.theme {
                Theme::Dark => ThemeId::Dark,
                Theme::Light => ThemeId::Light,
                Theme::HighContrast => ThemeId::HighContrast,
            },
            color: match stored.color_matrix {
                ColorChoice::Auto => ColorSetting::Auto,
                ColorChoice::Bt601 => ColorSetting::Bt601,
                ColorChoice::Bt709 => ColorSetting::Bt709,
            },
            is_always_on_top: stored.always_on_top,
        }
    }

    pub fn is_private(&self) -> bool {
        self.data.borrow().is_private()
    }

    /// Une liste d'exclusion illisible exclut tout : elle ne dit plus quels dossiers taire (C102).
    pub fn is_excluded(&self, path: &Path) -> bool {
        let data = self.data.borrow();
        data.exclusions_unreadable() || data.is_excluded(path)
    }

    /// De 0 à 100.
    pub fn volume(&self) -> i32 {
        self.data.borrow().preferences().volume.into()
    }

    pub fn remember_volume(&self, percent: i32) {
        self.data.borrow_mut().remember_volume(percent);
    }

    pub fn starts_fullscreen(&self, is_asked: bool) -> bool {
        crate::data::starts_fullscreen(is_asked, &self.data.borrow().preferences())
    }

    pub fn window(&self) -> Option<WindowPlacement> {
        self.data.borrow().preferences().window
    }

    pub fn folder(&self) -> Option<PathBuf> {
        self.data.borrow().data_dir()
    }

    // --- Lecture --------------------------------------------------------------------------------------------------

    pub fn resume_target(&self, path: &Path, duration_us: i64) -> Option<i64> {
        self.data.borrow().resume_target(path, duration_us)
    }

    /// Une première image a été montrée : le fichier entre dans les récents.
    pub fn note_presented(&self, path: &Path) {
        self.data.borrow_mut().note_presented(path, now());
    }

    pub fn on_leave(&self, path: &Path, position_us: i64, duration_us: i64, is_ended: bool) {
        self.data.borrow_mut().on_leave(path, position_us, duration_us, is_ended, now());
    }

    pub fn remember_window(&self, placement: WindowPlacement) {
        self.data.borrow_mut().remember_window(placement);
    }

    pub fn recent(&self, index: i32) -> Option<PathBuf> {
        self.recents.borrow().get(usize::try_from(index).ok()?).cloned()
    }

    // --- Panneau et messages --------------------------------------------------------------------------------------

    /// Un réglage du panneau. Faux si son nom ou sa valeur est inconnu.
    pub fn change(&self, name: &str, value: i32) -> bool {
        let Some(change) = Change::from_panel(name, value) else { return false };
        let saved = self.data.borrow_mut().apply(change);
        self.tell(saved.into(), ExclusionNote::None);
        true
    }

    pub fn reset(&self) {
        let is_done = self.data.borrow_mut().reset(now());
        self.tell(if is_done { PanelNote::Reset } else { PanelNote::SaveFailed }, ExclusionNote::None);
    }

    /// Efface une partie de ce qui est gardé ; `erase` dit si tout a pu l'être.
    pub fn erase(&self, erase: impl FnOnce(&mut Data) -> bool) {
        let is_done = erase(&mut self.data.borrow_mut());
        self.tell(if is_done { PanelNote::Erased } else { PanelNote::SaveFailed }, ExclusionNote::None);
    }

    pub fn change_exclusions(&self, change: impl FnOnce(&mut Data) -> ExclusionNote) {
        let note = change(&mut self.data.borrow_mut());
        self.tell(PanelNote::None, note);
    }

    pub fn capture_dir(&self) -> Option<PathBuf> {
        self.data.borrow().preferences().capture_dir.clone()
    }

    pub fn set_capture_dir(&self, dir: Option<PathBuf>) -> crate::data::Saved {
        let saved = self.data.borrow_mut().set_capture_dir(dir);
        self.tell(PanelNote::from(saved), ExclusionNote::None);
        saved
    }

    pub fn replace_faulty_file(&self) {
        self.data.borrow_mut().replace_faulty_file(now());
    }

    pub fn dismiss(&self, notice: Notice) {
        if notice == Notice::FirstUse {
            self.data.borrow_mut().acknowledge_first_use();
        }
        // Même si rien n'a pu être écrit (mode privé), le message se tait pour cette session.
        self.hidden.borrow_mut().push(notice);
    }

    fn tell(&self, note: PanelNote, exclusion: ExclusionNote) {
        self.note.set(note);
        self.exclusion_note.set(exclusion);
    }

    /// Le panneau s'ouvre : ce qu'il disait la dernière fois n'est plus vrai.
    pub fn open_panel(&self, main: &MainWindow) {
        self.tell(PanelNote::None, ExclusionNote::None);
        self.show(main);
    }

    /// Recopie l'état des données dans la fenêtre.
    pub fn show(&self, main: &MainWindow) {
        let data = self.data.borrow();
        let stored = data.preferences();
        main.set_pref_language(match stored.language {
            utsushi_store::Language::Auto => 0,
            utsushi_store::Language::French => 1,
            utsushi_store::Language::English => 2,
        });
        main.set_pref_theme(match stored.theme {
            Theme::Dark => 0,
            Theme::Light => 1,
            Theme::HighContrast => 2,
        });
        main.set_pref_matrix(match stored.color_matrix {
            ColorChoice::Auto => 0,
            ColorChoice::Bt601 => 1,
            ColorChoice::Bt709 => 2,
        });
        main.set_pref_resume(stored.resume);
        main.set_pref_recents(stored.recents);
        main.set_pref_always_on_top(stored.always_on_top);
        main.set_pref_start_fullscreen(stored.start_fullscreen);
        main.set_pref_show_chapter_markers(stored.show_chapter_markers);
        main.set_pref_capture_dir(
            stored.capture_dir.as_ref().map_or_else(String::new, |p| p.to_string_lossy().into_owned()).into(),
        );
        main.set_private_mode(data.is_private());
        main.set_prefs_note(self.note.get().code());

        let is_hidden = |notice| self.hidden.borrow().contains(&notice);
        main.set_storage_unavailable(data.storage_unavailable() && !is_hidden(Notice::NoFolder));
        main.set_first_use(data.first_use_pending() && !is_hidden(Notice::FirstUse));
        main.set_fault_code(fault_code(data.fault().filter(|_| !is_hidden(Notice::FaultyFile))));

        let excluded: Vec<SharedString> = data.exclusions().into_iter().map(Into::into).collect();
        main.set_excluded(ModelRc::new(VecModel::from(excluded)));
        main.set_excluded_note(self.exclusion_note.get().code());
        main.set_excluded_unreadable(data.exclusions_unreadable());

        let recents = data.recents();
        let row = |item: &crate::data::RecentItem| RecentRow {
            name: utsushi_ui::sanitize_display_name(&item.name).into(),
            when: system::short_date(item.opened_at).into(),
        };
        main.set_recents_enabled(data.recents_enabled());
        main.set_recents(ModelRc::new(VecModel::from(recents.iter().map(row).collect::<Vec<_>>())));
        *self.recents.borrow_mut() = recents.into_iter().map(|item| item.path).collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn une_liste_d_exclusion_illisible_exclut_tous_les_fichiers() {
        let folder = std::env::temp_dir().join(format!("DEMO-utsushi-exclusions-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let is_excluded =
            || Storage::new(Data::from_dir(Ok(folder.clone()), now())).is_excluded(Path::new("/DEMO/film.mov"));
        let before = is_excluded();
        std::fs::write(folder.join("exclusions.dat"), "corrompu").unwrap();
        let after = is_excluded();
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!((before, after), (false, true));
    }
}
