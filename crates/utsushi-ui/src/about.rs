//! Fenêtre « À propos » (lot A1) : version, licence, composants, adresse du dépôt et engagement « aucun réseau ».
//!
//! Rien ici n'ouvre de connexion, et rien n'est ouvert sans un clic : la fenêtre ne demande à son hôte que ce que
//! [`AboutHost`] énumère. La version vient de la compilation, celles des composants du `Cargo.lock` embarqué : aucune n'est saisie
//! à la main.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::view::{AboutComponent, AboutWindow};

/// Adresse du dépôt, fixe : jamais construite depuis une entrée.
pub const REPOSITORY_URL: &str = "https://github.com/GabrielFotoPoto/utsushi";

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Nom du fichier des licences tierces, posé à côté de l'exécutable par le zip et l'installeur.
pub const LICENSES_FILE: &str = "THIRD-PARTY-LICENSES";

const LOCK: &str = include_str!("../../../Cargo.lock");

/// (nom affiché, paquet du `Cargo.lock`, licence retenue en identifiant SPDX).
const COMPONENTS: [(&str, &str, &str); 8] = [
    ("Slint", "slint", "GPL-3.0-only"),
    ("wgpu", "wgpu", "MIT OR Apache-2.0"),
    ("windows, windows-core", "windows", "MIT OR Apache-2.0"),
    ("cpal", "cpal", "Apache-2.0"),
    ("rubato", "rubato", "MIT OR Apache-2.0"),
    ("Symphonia", "symphonia", "MPL-2.0"),
    ("oxideav-ac3 (fork)", "oxideav-ac3", "MIT"),
    ("oxideav-core (fork)", "oxideav-core", "MIT"),
];

/// Un composant principal tel que la fenêtre le montre.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Component {
    pub name: &'static str,
    pub package: &'static str,
    pub version: &'static str,
    pub license: &'static str,
}

fn locked_version(package: &str) -> Option<&'static str> {
    let wanted = format!("name = \"{package}\"");
    let mut lines = LOCK.lines();
    lines.find(|line| *line == wanted)?;
    lines.next()?.strip_prefix("version = \"")?.strip_suffix('"')
}

pub fn components() -> Vec<Component> {
    COMPONENTS
        .into_iter()
        .map(|(name, package, license)| Component {
            name,
            package,
            version: locked_version(package).unwrap_or_default(),
            license,
        })
        .collect()
}

/// Le fichier des licences à côté de `executable`, seulement s'il y est : aucun autre emplacement n'est essayé.
pub fn licenses_beside(executable: &Path) -> Option<PathBuf> {
    let file = executable.parent()?.join(LICENSES_FILE);
    is_plain_file(&file).then_some(file)
}

/// Un fichier ordinaire, sans rien suivre : un lien (vers un autre fichier ou un partage réseau) est refusé.
pub fn is_plain_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(path) else { return false };
    #[cfg(windows)]
    if !plain_attributes(std::os::windows::fs::MetadataExt::file_attributes(&metadata)) {
        return false;
    }
    metadata.is_file()
}

/// `FILE_ATTRIBUTE_REPARSE_POINT` absent des attributs Windows : aucun point de réanalyse, quel qu'il soit.
pub fn plain_attributes(attributes: u32) -> bool {
    const REPARSE_POINT: u32 = 0x400;
    attributes & REPARSE_POINT == 0
}

/// Le message montré en haut de la fenêtre (`ui/apropos.slint` lit le même code).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AboutNotice {
    None,
    Copied,
    CopyFailed,
    LicensesMissing,
    LicensesFailed,
    RepositoryFailed,
}

impl AboutNotice {
    pub fn code(self) -> i32 {
        match self {
            AboutNotice::None => 0,
            AboutNotice::Copied => 1,
            AboutNotice::CopyFailed => 2,
            AboutNotice::LicensesMissing => 3,
            AboutNotice::LicensesFailed => 4,
            AboutNotice::RepositoryFailed => 5,
        }
    }
}

/// Tout ce que la fenêtre peut demander au programme.
pub trait AboutHost {
    /// Place `text` dans le presse-papiers ; faux si le système l'a refusé.
    fn copy(&self, text: &str) -> bool;
    /// Le fichier des licences installé, s'il est là.
    fn licenses(&self) -> Option<PathBuf>;
    /// Confie l'adresse au navigateur ; faux si le système n'a pas pu.
    fn open_url(&self, url: &str) -> bool;
    /// Ouvre `file` comme un texte ; faux si le système n'a pas pu.
    fn open_text_file(&self, file: &Path) -> bool;
}

/// Remplit la fenêtre et branche ses gestes ; `close` la ferme (bouton ou Échap).
pub fn wire(window: &AboutWindow, host: Rc<dyn AboutHost>, close: impl Fn() + 'static) {
    window.set_version(VERSION.into());
    window.set_repository(REPOSITORY_URL.into());
    let rows: Vec<AboutComponent> = components()
        .into_iter()
        .map(|c| AboutComponent { name: c.name.into(), version: c.version.into(), license: c.license.into() })
        .collect();
    window.set_components(ModelRc::new(VecModel::from(rows)));
    let close = Rc::new(close);
    window.on_close_requested({
        let close = Rc::clone(&close);
        move || close()
    });
    window.on_key_event(move |text, ctrl, alt, shift| {
        let escape = text.as_str() == "\u{1b}" && !ctrl && !alt && !shift;
        if escape {
            close();
        }
        escape
    });
    window.on_copy_requested({
        let (weak, host) = (window.as_weak(), Rc::clone(&host));
        move || {
            let done = host.copy(REPOSITORY_URL);
            let notice = if done { AboutNotice::Copied } else { AboutNotice::CopyFailed };
            if let Some(window) = weak.upgrade() {
                window.set_notice(notice.code());
            }
        }
    });
    window.on_open_repository_requested({
        let (weak, host) = (window.as_weak(), Rc::clone(&host));
        move || {
            let opened = host.open_url(REPOSITORY_URL);
            let notice = if opened { AboutNotice::None } else { AboutNotice::RepositoryFailed };
            if let Some(window) = weak.upgrade() {
                window.set_notice(notice.code());
            }
        }
    });
    window.on_licenses_requested({
        let weak = window.as_weak();
        move || {
            let notice = match host.licenses() {
                Some(file) if host.open_text_file(&file) => AboutNotice::None,
                Some(_) => AboutNotice::LicensesFailed,
                None => AboutNotice::LicensesMissing,
            };
            if let Some(window) = weak.upgrade() {
                window.set_notice(notice.code());
            }
        }
    });
}
