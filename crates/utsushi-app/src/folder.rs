//! Le fichier qui suit ou précède celui qui est affiché, dans son dossier (sous-lot 2.4, C81, C82, C85).
//!
//! Une « liste de lecture implicite » : les fichiers du dossier que le lecteur sait lire, dans l'ordre naturel du nom
//! (2 avant 10), sans boucle ni sous-dossier. Les noms de fichiers sont des entrées non fiables : seuls des fichiers
//! ordinaires dont le nom est propre sont retenus, l'énumération est bornée et rien n'est écrit ni journalisé (C29 :
//! aucun chemin dans une erreur). La liste des extensions sera élargie par le lot son ; la liste de lecture
//! proprement dite (dossier ouvert comme liste, panneau) est hors de ce sous-lot (D20).

use std::cmp::Ordering;
use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf, Prefix};

use utsushi_ui::{ErrorKind, sanitize_display_name};

/// Nombre d'entrées de dossier lues au plus (C85) : un dossier de 100 000 entrées ne fige pas l'interface. Au-delà, les
/// entrées en trop sont ignorées, le fichier affiché restant toujours dans la liste.
pub const MAX_ENTRIES: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Next,
    Previous,
}

/// Pourquoi le voisin n'a pas pu être trouvé (jamais avec un chemin : C29).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderError {
    /// Le dossier ne peut pas être lu (supprimé, déconnecté, sans droit).
    Unreadable,
    /// Le fichier affiché n'est plus dans son dossier (supprimé ou déplacé).
    Missing,
}

impl FolderError {
    /// L'erreur lisible qui l'annonce (C82, C11).
    pub fn kind(self) -> ErrorKind {
        match self {
            FolderError::Unreadable => ErrorKind::FolderUnreadable,
            FolderError::Missing => ErrorKind::Missing,
        }
    }
}

/// Resultat de l'ouverture d'un dossier comme liste de lecture (S.7 video, D20).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderListing {
    /// Nom du dossier assaini (jamais un chemin complet).
    pub folder_name: String,
    /// Chemins des fichiers video pris en charge, tries dans l'ordre naturel.
    pub files: Vec<PathBuf>,
    /// Nombre de fichiers ordinaires ignores (format non pris en charge).
    pub ignored: usize,
    /// Vrai si le dossier contient plus de `MAX_ENTRIES` entrees.
    pub truncated: bool,
}

/// Pourquoi un dossier n'a pas pu etre ouvert comme liste de lecture (jamais avec un chemin : C29).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListError {
    /// Chemin reseau UNC refuse par securite (CS23, C18).
    NetworkPath,
    /// Dossier illisible, absent ou sans droit d'acces.
    Unreadable,
    /// Dossier lisible mais sans aucun fichier video pris en charge.
    Empty { ignored: usize },
}

impl ListError {
    pub fn kind(self) -> ErrorKind {
        match self {
            ListError::NetworkPath => ErrorKind::FolderNetworkRefused,
            ListError::Unreadable => ErrorKind::FolderUnreadable,
            ListError::Empty { .. } => ErrorKind::FolderEmpty,
        }
    }

    pub fn ignored_count(self) -> usize {
        match self {
            ListError::Empty { ignored } => ignored,
            _ => 0,
        }
    }
}

/// Vrai si `path` designe un partage reseau UNC (`\\serveur\partage`, `\\?\UNC\...`, `\\.\UNC\...` ou `//serveur/partage`).
/// Les chemins locaux etendus (`\\?\C:\...`) et de peripherique hors UNC (`\\.\COM1`) ne sont pas des chemins reseau.
pub fn is_unc_path(path: &Path) -> bool {
    if let Some(Component::Prefix(prefix)) = path.components().next()
        && matches!(prefix.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..))
    {
        return true;
    }
    let text = path.to_string_lossy();
    let bytes = text.as_bytes();
    if bytes.len() >= 4
        && matches!(bytes[0], b'\\' | b'/')
        && matches!(bytes[1], b'\\' | b'/')
        && matches!(bytes[2], b'?' | b'.')
        && matches!(bytes[3], b'\\' | b'/')
    {
        let rest = &bytes[4..];
        return rest.len() >= 4 && rest[..3].eq_ignore_ascii_case(b"UNC") && matches!(rest[3], b'\\' | b'/');
    }
    bytes.len() >= 2 && matches!(bytes[0], b'\\' | b'/') && matches!(bytes[1], b'\\' | b'/')
}

/// Pourquoi un chemin local est refuse par la liste d'autorises avant toute ouverture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalPathError {
    /// Chemin reseau UNC (`\\serveur\...`, `\\?\UNC\...`, `\\.\UNC\...`, `//serveur/...`).
    Network,
    /// Prefixe special Windows hors liste d'autorises (`\\?\GLOBALROOT\...`, `\\.\...`, `\\?\C:`, etc.).
    DisallowedPrefix,
}

/// Vrai si `bytes` est un identifiant de volume GUID au format `8-4-4-4-12` en hexadecimal ASCII.
fn is_volume_guid(bytes: &[u8]) -> bool {
    if bytes.len() != 36 {
        return false;
    }
    bytes.iter().enumerate().all(|(i, &b)| match i {
        8 | 13 | 18 | 23 => b == b'-',
        _ => b.is_ascii_hexdigit(),
    })
}

/// Liste d'autorises partagee pour les chemins locaux avant toute ouverture (dossiers, sous-titres externes,
/// pistes audio externes) :
/// - chemin ordinaire avec lettre de lecteur (`X:\...`) ou relatif (pas de `\\` ou `//` initial),
/// - chemin local etendu `\\?\X:\...`,
/// - chemin de volume local `\\?\Volume{<guid>}\...` (deja accepte par `main`, y compris en retour de
///   `GetFinalPathNameByHandleW` pour un volume monte sans lettre).
///
/// Tout chemin reseau UNC renvoie `Err(LocalPathError::Network)` ; tout autre prefixe `\\?\` ou `\\.\`
/// (dont `\\?\GLOBALROOT\...`, `\\.\GLOBALROOT\...`, `\\.\PhysicalDrive0`, `\\.\NUL`, `\\?\pipe\...`,
/// `\\?\C:` sans `\`) renvoie `Err(LocalPathError::DisallowedPrefix)` avant toute ouverture.
pub fn check_local_path_allowed(path: &Path) -> Result<(), LocalPathError> {
    if is_unc_path(path) {
        return Err(LocalPathError::Network);
    }
    let text = path.to_string_lossy();
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && matches!(bytes[0], b'\\' | b'/') && matches!(bytes[1], b'\\' | b'/') {
        // Seul le prefixe verbatim exact `\\?\` suivi de `X:\` ou `Volume{<guid>}\` est autorise.
        let Some(rest) = bytes.strip_prefix(br"\\?\") else {
            return Err(LocalPathError::DisallowedPrefix);
        };
        let is_verbatim_drive = rest.len() >= 3 && rest[0].is_ascii_alphabetic() && rest[1] == b':' && rest[2] == b'\\';
        let is_verbatim_volume = rest.len() >= 45
            && rest[..7].eq_ignore_ascii_case(b"Volume{")
            && is_volume_guid(&rest[7..43])
            && rest[43] == b'}'
            && rest[44] == b'\\';
        if is_verbatim_drive || is_verbatim_volume {
            return Ok(());
        }
        return Err(LocalPathError::DisallowedPrefix);
    }
    if let Some(Component::Prefix(prefix)) = path.components().next()
        && !matches!(prefix.kind(), Prefix::Disk(_))
    {
        return Err(LocalPathError::DisallowedPrefix);
    }
    Ok(())
}

/// Liste les fichiers video pris en charge d'un dossier, dans l'ordre naturel, sans recursion ni lien symbolique.
/// Refuse les chemins reseau UNC et prefixes speciaux hors liste d'autorises avant tout acces disque.
pub fn list_folder(dir: &Path) -> Result<FolderListing, ListError> {
    list_folder_within(dir, MAX_ENTRIES)
}

/// Comme [`list_folder`], en lisant au plus `limit` entrees du dossier.
pub fn list_folder_within(dir: &Path, limit: usize) -> Result<FolderListing, ListError> {
    if let Err(err) = check_local_path_allowed(dir) {
        return Err(match err {
            LocalPathError::Network => ListError::NetworkPath,
            LocalPathError::DisallowedPrefix => ListError::Unreadable,
        });
    }
    if dir.as_os_str().is_empty() {
        return Err(ListError::Unreadable);
    }
    let mut entries = fs::read_dir(dir).map_err(|_| ListError::Unreadable)?;
    let mut names: Vec<OsString> = Vec::new();
    let mut ignored: usize = 0;
    for entry in entries.by_ref().take(limit) {
        let Ok(entry) = entry else { continue };
        let Ok(kind) = entry.file_type() else { continue };
        // Pas de recursion, et les liens symboliques restent exclus (file_type ne les suit pas).
        if kind.is_symlink() || !kind.is_file() {
            continue;
        }
        let name = entry.file_name();
        if is_playable_name(&name) {
            names.push(name);
        } else {
            ignored = ignored.saturating_add(1);
        }
    }
    let truncated = entries.next().is_some();
    if names.is_empty() {
        return Err(ListError::Empty { ignored });
    }
    names.sort_by(|a, b| {
        let (a_text, b_text) = (a.to_string_lossy(), b.to_string_lossy());
        natural_cmp(&a_text, &b_text).then_with(|| a_text.cmp(&b_text))
    });
    let folder_name = dir.file_name().map(|n| sanitize_display_name(&n.to_string_lossy())).unwrap_or_default();
    let files = names.into_iter().map(|name| dir.join(name)).collect();
    Ok(FolderListing { folder_name, files, ignored, truncated })
}

/// Le voisin de `current` dans son dossier : `Ok(None)` au bout de la liste (pas de boucle, pas d'erreur).
pub fn neighbor(current: &Path, direction: Direction) -> Result<Option<PathBuf>, FolderError> {
    neighbor_within(current, direction, MAX_ENTRIES)
}

/// Comme [`neighbor`], en lisant au plus `limit` entrées du dossier.
pub fn neighbor_within(current: &Path, direction: Direction, limit: usize) -> Result<Option<PathBuf>, FolderError> {
    let dir = current.parent().filter(|dir| !dir.as_os_str().is_empty()).ok_or(FolderError::Unreadable)?;
    let current_name = current.file_name().ok_or(FolderError::Missing)?;
    let mut entries = fs::read_dir(dir).map_err(|_| FolderError::Unreadable)?;
    let mut names: Vec<OsString> = Vec::new();
    let mut found_current = false;
    for entry in entries.by_ref().take(limit) {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name();
        if same_name(&name, current_name) {
            found_current = true;
            names.push(name);
        } else if is_playable_name(&name) && entry.file_type().is_ok_and(|kind| kind.is_file()) {
            names.push(name);
        }
    }
    if !found_current {
        // Au-delà de la borne le fichier affiché peut exister sans avoir été lu : il garde sa place dans la liste.
        let truncated = entries.next().is_some();
        if truncated && fs::metadata(current).is_ok_and(|meta| meta.is_file()) {
            names.push(current_name.to_owned());
        } else {
            return Err(FolderError::Missing);
        }
    }
    names.sort_by(|a, b| {
        let (a_text, b_text) = (a.to_string_lossy(), b.to_string_lossy());
        natural_cmp(&a_text, &b_text).then_with(|| a_text.cmp(&b_text))
    });
    let at = names.iter().position(|name| same_name(name, current_name)).ok_or(FolderError::Missing)?;
    let next = match direction {
        Direction::Next => at.checked_add(1).filter(|i| *i < names.len()),
        Direction::Previous => at.checked_sub(1),
    };
    Ok(next.map(|i| dir.join(&names[i])))
}

/// Ni Windows ni macOS (par défaut) ne distinguent les majuscules dans un nom de fichier.
fn same_name(a: &OsString, b: &std::ffi::OsStr) -> bool {
    a == b || comparable(a) == comparable(b)
}

#[cfg(not(target_os = "macos"))]
fn comparable(name: &std::ffi::OsStr) -> String {
    name.to_string_lossy().to_lowercase()
}

/// macOS ouvre le même fichier que son « é » soit écrit en un caractère ou en deux.
#[cfg(target_os = "macos")]
fn comparable(name: &std::ffi::OsStr) -> String {
    let name = name.to_string_lossy().to_lowercase();
    if name.is_ascii() {
        return name;
    }
    objc2_foundation::NSString::from_str(&name).precomposedStringWithCanonicalMapping().to_string()
}

/// Un nom de fichier que la liste accepte : extension prise en charge (table unique `formats`), aucun caractère de
/// contrôle (entrée non fiable).
pub fn is_playable_name(name: &std::ffi::OsStr) -> bool {
    // Sur un disque exFAT, macOS double chaque « film.mp4 » d'un « ._film.mp4 » caché, qui n'est pas une vidéo.
    let is_hidden = cfg!(target_os = "macos") && name.as_encoded_bytes().starts_with(b".");
    !is_hidden && crate::formats::is_playable_name(name)
}

/// Ordre naturel : les suites de chiffres se comparent par leur valeur (2 avant 10), le reste sans tenir compte de la
/// casse. Les chiffres ne sont jamais convertis en nombre : aucune suite, si longue soit-elle, ne déborde.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut left, mut right) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (left.peek().copied(), right.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let (x, y) = (take_digits(&mut left), take_digits(&mut right));
                let (x, y) = (x.trim_start_matches('0'), y.trim_start_matches('0'));
                let order = x.len().cmp(&y.len()).then_with(|| x.cmp(y));
                if order != Ordering::Equal {
                    return order;
                }
            }
            (Some(c), Some(d)) => {
                let order = lower(c).cmp(&lower(d));
                if order != Ordering::Equal {
                    return order;
                }
                left.next();
                right.next();
            }
        }
    }
}

fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn take_digits(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> String {
    let mut digits = String::new();
    while let Some(c) = chars.next_if(char::is_ascii_digit) {
        digits.push(c);
    }
    digits
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dossier de test jetable (aucune donnée réelle), supprimé à la fin.
    struct Folder(PathBuf);

    impl Folder {
        fn new(label: &str) -> Folder {
            let dir = std::env::temp_dir().join(format!("utsushi-dossier-test-{}-{label}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("dossier de test");
            Folder(dir)
        }

        fn file(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, b"").expect("fichier de test");
            path
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn name_of(path: Option<PathBuf>) -> Option<String> {
        path.map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
    }

    fn next(current: &Path) -> Result<Option<String>, FolderError> {
        neighbor(current, Direction::Next).map(name_of)
    }

    fn previous(current: &Path) -> Result<Option<String>, FolderError> {
        neighbor(current, Direction::Previous).map(name_of)
    }

    #[test]
    fn given_three_files_when_next_is_repeated_then_the_order_is_natural_and_the_last_has_no_next() {
        // C81 : 2, 3, 10 (et non 10, 2, 3), sans boucle.
        let folder = Folder::new("naturel");
        let ten = folder.file("ZZ-TEST-10.mp4");
        let two = folder.file("ZZ-TEST-2.mp4");
        folder.file("ZZ-TEST-3.mp4");
        assert_eq!(next(&two), Ok(Some("ZZ-TEST-3.mp4".into())));
        assert_eq!(next(&folder.path("ZZ-TEST-3.mp4")), Ok(Some("ZZ-TEST-10.mp4".into())));
        assert_eq!(next(&ten), Ok(None), "pas de boucle : le dernier n'a pas de suivant");
    }

    #[test]
    fn given_three_files_when_previous_is_repeated_then_the_first_has_no_previous() {
        let folder = Folder::new("precedent");
        let ten = folder.file("ZZ-TEST-10.mp4");
        let two = folder.file("ZZ-TEST-2.mp4");
        folder.file("ZZ-TEST-3.mp4");
        assert_eq!(previous(&ten), Ok(Some("ZZ-TEST-3.mp4".into())));
        assert_eq!(previous(&folder.path("ZZ-TEST-3.mp4")), Ok(Some("ZZ-TEST-2.mp4".into())));
        assert_eq!(previous(&two), Ok(None), "pas de boucle : le premier n'a pas de précédent");
    }

    #[test]
    fn given_a_single_file_when_next_or_previous_then_nothing_happens_without_error() {
        let folder = Folder::new("seul");
        let only = folder.file("ZZ-TEST-seul.mp4");
        assert_eq!((next(&only), previous(&only)), (Ok(None), Ok(None)));
    }

    #[test]
    fn given_other_files_and_folders_when_listed_then_only_supported_files_count() {
        let folder = Folder::new("filtre");
        let a = folder.file("ZZ-TEST-a.mp4");
        folder.file("ZZ-TEST-b.webm");
        folder.file("ZZ-TEST-c.txt");
        folder.file("ZZ-TEST-sans-extension");
        fs::create_dir(folder.path("ZZ-TEST-d.mp4")).expect("sous-dossier nommé comme une vidéo");
        folder.file("ZZ-TEST-e.MP4");
        assert_eq!(next(&a), Ok(Some("ZZ-TEST-e.MP4".into())), "extension en majuscules acceptée, dossier ignoré");
        assert_eq!(next(&folder.path("ZZ-TEST-e.MP4")), Ok(None));
    }

    #[test]
    fn given_names_with_spaces_ampersands_and_accents_when_listed_then_they_are_ordered_and_returned_as_they_are() {
        let folder = Folder::new("noms");
        let first = folder.file("ZZ-TEST a & b (1).mp4");
        folder.file("ZZ-TEST é à ü.mp4");
        assert_eq!(next(&first), Ok(Some("ZZ-TEST é à ü.mp4".into())));
    }

    #[test]
    fn given_the_current_path_in_another_case_when_listed_then_it_is_still_found() {
        let folder = Folder::new("casse");
        folder.file("ZZ-TEST-1.mp4");
        folder.file("ZZ-TEST-2.mp4");
        assert_eq!(next(&folder.path("zz-test-1.MP4")), Ok(Some("ZZ-TEST-2.mp4".into())));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn sur_macos_les_doubles_caches_sont_ignores_et_les_accents_reconnus() {
        let folder = Folder::new("macos");
        for name in ["ZZ-TEST-e\u{301}te\u{301}-1.mp4", "ZZ-TEST-e\u{301}te\u{301}-2.mp4", "._ZZ-TEST-1.mp4"] {
            folder.file(name);
        }
        let listing = list_folder(folder.path("x").parent().unwrap()).unwrap();
        assert_eq!(listing.files.len(), 2);
        let typed = folder.path("ZZ-TEST-\u{e9}t\u{e9}-1.mp4");
        assert_eq!(next(&typed), Ok(Some("ZZ-TEST-e\u{301}te\u{301}-2.mp4".into())));
        assert_eq!(previous(&typed), Ok(None));
    }

    #[test]
    fn given_the_current_file_deleted_when_next_then_the_error_says_it_is_missing() {
        // C82 : fichier supprimé entre-temps.
        let folder = Folder::new("supprime");
        let gone = folder.file("ZZ-TEST-1.mp4");
        folder.file("ZZ-TEST-2.mp4");
        fs::remove_file(&gone).expect("suppression");
        assert_eq!(next(&gone), Err(FolderError::Missing));
        assert_eq!(previous(&gone), Err(FolderError::Missing));
        assert_eq!(FolderError::Missing.kind(), ErrorKind::Missing);
    }

    #[test]
    fn given_a_folder_that_is_gone_when_next_then_the_error_says_the_folder_is_unreadable() {
        // C82 : dossier devenu illisible.
        let folder = Folder::new("dossier-disparu");
        let inside = folder.file("ZZ-TEST-1.mp4");
        drop(folder);
        assert_eq!(next(&inside), Err(FolderError::Unreadable));
        assert_eq!(FolderError::Unreadable.kind(), ErrorKind::FolderUnreadable);
        assert_eq!(neighbor(Path::new("ZZ-TEST-sans-dossier.mp4"), Direction::Next), Err(FolderError::Unreadable));
        assert_eq!(neighbor(Path::new(""), Direction::Next), Err(FolderError::Unreadable));
    }

    #[test]
    fn given_a_folder_with_more_entries_than_the_limit_when_listed_then_the_reading_is_bounded_and_the_current_file_stays()
     {
        // C85 : la borne (10 000 en production) s'applique aux entrées lues, pas seulement aux vidéos.
        let folder = Folder::new("borne");
        for index in 0..50 {
            folder.file(&format!("ZZ-TEST-{index:02}.mp4"));
        }
        let beyond = folder.path("ZZ-TEST-45.mp4");
        // Seules les 10 premières entrées comptent, dans l'ordre du système : alphabétique sous Windows, quelconque ailleurs.
        let entries = fs::read_dir(beyond.parent().unwrap()).unwrap().take(10);
        let mut read: Vec<String> = entries.map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        read.sort();
        let near = |direction| name_of(neighbor_within(&beyond, direction, 10).expect("le fichier affiché reste"));
        let before = read.iter().rev().find(|name| name.as_str() < "ZZ-TEST-45.mp4");
        let after = read.iter().find(|name| name.as_str() > "ZZ-TEST-45.mp4");
        assert_eq!(near(Direction::Previous).as_ref(), before);
        assert_eq!(near(Direction::Next).as_ref(), after);
        // Une borne qui ne coupe rien donne la liste complète.
        assert_eq!(name_of(neighbor_within(&beyond, Direction::Previous, 100).unwrap()).unwrap(), "ZZ-TEST-44.mp4");
    }

    #[test]
    fn given_a_current_file_beyond_the_limit_and_deleted_when_listed_then_it_is_reported_missing() {
        let folder = Folder::new("borne-supprime");
        for index in 0..20 {
            folder.file(&format!("ZZ-TEST-{index:02}.mp4"));
        }
        assert_eq!(neighbor_within(&folder.path("ZZ-TEST-99.mp4"), Direction::Next, 5), Err(FolderError::Missing));
    }

    #[test]
    fn given_the_production_limit_when_read_then_it_is_ten_thousand_entries() {
        assert_eq!(MAX_ENTRIES, 10_000);
    }

    #[test]
    fn given_untrusted_names_when_checked_then_control_characters_and_other_extensions_are_refused() {
        for name in ["a.mp4", "A.MP4", "a b & c.Mp4", "é.mp4", "a.mov", "A.MOV", "a.mkv", "A.MKV", "a.avi", "A.AVI"] {
            assert!(is_playable_name(std::ffi::OsStr::new(name)), "{name}");
        }
        for name in ["a.webm", "a", "a.mp4.txt", ".mp4x", "", "a\u{85}.mp4", "a\u{7}.mp4", "a\n.mp4", "a\u{0}.mp4"] {
            assert!(!is_playable_name(std::ffi::OsStr::new(name)), "{name:?}");
        }
    }

    #[test]
    fn given_names_with_numbers_when_compared_then_the_numbers_compare_by_value_and_the_letters_ignore_case() {
        let ordered = ["a", "a1", "a2", "a10", "a10b", "a11", "b", "B1", "c"];
        for pair in ordered.windows(2) {
            assert_eq!(natural_cmp(pair[0], pair[1]), Ordering::Less, "{} < {}", pair[0], pair[1]);
            assert_eq!(natural_cmp(pair[1], pair[0]), Ordering::Greater);
        }
        assert_eq!(natural_cmp("ZZ-TEST-A", "zz-test-a"), Ordering::Equal);
        assert_eq!(natural_cmp("x007", "x7"), Ordering::Equal, "les zéros de tête ne comptent pas");
    }

    #[test]
    fn given_absurdly_long_digit_runs_when_compared_then_nothing_overflows() {
        let long = "9".repeat(5_000);
        let longer = format!("1{}", "0".repeat(5_000));
        assert_eq!(natural_cmp(&long, &longer), Ordering::Less);
        assert_eq!(natural_cmp(&format!("a{long}"), &format!("a{long}")), Ordering::Equal);
    }

    #[test]
    fn given_24_demo_episodes_when_listed_then_all_are_returned_in_natural_order() {
        let folder = Folder::new("demo-24");
        for i in (1..=24).rev() {
            folder.file(&format!("DEMO-Serie.S01E{i:03}.Titre.mkv"));
        }
        let listing = list_folder(&folder.0).expect("liste valide");
        assert_eq!(listing.files.len(), 24);
        assert_eq!(listing.ignored, 0);
        assert!(!listing.truncated);
        assert_eq!(listing.files[0].file_name().unwrap(), "DEMO-Serie.S01E001.Titre.mkv");
        assert_eq!(listing.files[23].file_name().unwrap(), "DEMO-Serie.S01E024.Titre.mkv");
    }

    #[test]
    fn given_e2_e10_e11_when_listed_then_order_is_natural() {
        let folder = Folder::new("demo-naturel");
        folder.file("DEMO-Serie.E11.mkv");
        folder.file("DEMO-Serie.E2.mkv");
        folder.file("DEMO-Serie.E10.mkv");
        let listing = list_folder(&folder.0).expect("liste valide");
        let names: Vec<_> =
            listing.files.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, vec!["DEMO-Serie.E2.mkv", "DEMO-Serie.E10.mkv", "DEMO-Serie.E11.mkv"]);
    }

    #[test]
    fn given_unsupported_files_and_subfolders_when_listed_then_only_supported_files_are_kept_and_ignored_counted() {
        let folder = Folder::new("demo-ignores");
        folder.file("DEMO-E01.mkv");
        folder.file("DEMO-notes.txt");
        folder.file("DEMO-autre.webm");
        let sub = folder.path("sous-dossier");
        fs::create_dir(&sub).expect("sous-dossier");
        fs::write(sub.join("DEMO-cache.mkv"), b"").expect("fichier dans sous-dossier");
        let listing = list_folder(&folder.0).expect("liste valide");
        assert_eq!(listing.files.len(), 1);
        assert_eq!(listing.files[0].file_name().unwrap(), "DEMO-E01.mkv");
        assert_eq!(listing.ignored, 2, "txt et webm ignores, sous-dossier non parcouru");
    }

    #[test]
    fn given_empty_or_unplayable_folder_when_listed_then_empty_error_reports_ignored_count() {
        let folder = Folder::new("demo-vide");
        assert_eq!(list_folder(&folder.0), Err(ListError::Empty { ignored: 0 }));
        folder.file("DEMO-a.txt");
        folder.file("DEMO-b.webm");
        assert_eq!(list_folder(&folder.0), Err(ListError::Empty { ignored: 2 }));
        assert_eq!(ListError::Empty { ignored: 2 }.kind(), ErrorKind::FolderEmpty);
    }

    #[test]
    fn given_unreadable_or_missing_folder_when_listed_then_unreadable_error_is_returned() {
        let folder = Folder::new("demo-absent");
        let missing = folder.0.clone();
        drop(folder);
        assert_eq!(list_folder(&missing), Err(ListError::Unreadable));
        assert_eq!(list_folder(Path::new("")), Err(ListError::Unreadable));
        let file_folder = Folder::new("demo-fichier-comme-dossier");
        let not_a_dir = file_folder.file("ZZ-TEST-pas-un-dossier.mp4");
        assert_eq!(list_folder(&not_a_dir), Err(ListError::Unreadable));
        assert_eq!(ListError::Unreadable.kind(), ErrorKind::FolderUnreadable);
    }

    #[test]
    fn given_unc_paths_when_checked_or_listed_then_network_paths_are_refused_without_disk_access() {
        for unc in
            [r"\\serveur\partage", r"\\serveur\partage\DEMO-Serie", r"\\?\UNC\serveur\partage", "//serveur/partage"]
        {
            let path = Path::new(unc);
            assert!(is_unc_path(path), "{unc}");
            assert_eq!(list_folder(path), Err(ListError::NetworkPath));
        }
        for local in [r"C:\DEMO-Serie", r"\\?\C:\DEMO-Serie", r"D:\Videos\DEMO"] {
            assert!(!is_unc_path(Path::new(local)), "{local}");
        }
        assert_eq!(ListError::NetworkPath.kind(), ErrorKind::FolderNetworkRefused);
    }

    #[test]
    fn given_device_namespace_unc_variants_when_checked_then_network_is_detected() {
        for unc in [
            r"\\.\UNC\serveur\partage\ZZ-TEST.flac",
            r"\\.\unc\serveur\partage\ZZ-TEST.flac",
            "//./UNC/serveur/partage/ZZ-TEST.flac",
            r"\\.\UNC/serveur/partage/ZZ-TEST.flac",
            "//?/unc/serveur/partage/ZZ-TEST.flac",
            r"\\?\unc\serveur\partage\ZZ-TEST.flac",
        ] {
            let path = Path::new(unc);
            assert!(is_unc_path(path), "{unc}");
            assert_eq!(list_folder(path), Err(ListError::NetworkPath), "{unc}");
        }
        for non_unc in [r"\\.\NUL", r"\\.\COM1", r"\\.\C:\DEMO-Serie", "//./NUL"] {
            assert!(!is_unc_path(Path::new(non_unc)), "{non_unc}");
        }
    }

    #[test]
    fn given_webdav_wsl_admin_share_and_mixed_separator_paths_when_checked_or_listed_then_they_are_refused_as_network()
    {
        // #216 point 3 : formes UNC moins courantes. Le refus precede tout acces disque : aucun reseau n'est touche.
        for unc in [
            r"\\serveur@SSL\DavWWWRoot\ZZ-TEST",
            r"\\serveur@8080\DavWWWRoot\ZZ-TEST",
            r"\\wsl.localhost\ZZ-TEST",
            r"\\wsl$\ZZ-TEST",
            r"\\localhost\c$\ZZ-TEST",
            r"\\127.0.0.1\c$\ZZ-TEST",
            r"\/serveur/partage",
            r"/\serveur\partage",
        ] {
            let path = Path::new(unc);
            assert!(is_unc_path(path), "{unc}");
            assert_eq!(check_local_path_allowed(path), Err(LocalPathError::Network), "{unc}");
            assert_eq!(list_folder(path), Err(ListError::NetworkPath), "{unc}");
            assert_eq!(list_folder_within(path, 0), Err(ListError::NetworkPath), "{unc}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn given_a_folder_without_read_permission_when_listed_then_unreadable_is_returned() {
        // #216 point 1 : dossier present mais illisible. Les droits sont rendus avant la suppression du dossier de test.
        use std::os::unix::fs::PermissionsExt;

        let folder = Folder::new("demo-sans-droit");
        let inside = folder.file("ZZ-TEST-1.mp4");
        fs::set_permissions(&folder.0, fs::Permissions::from_mode(0o000)).expect("retrait des droits");
        let listed = list_folder(&folder.0);
        let neighbor_of_inside = neighbor(&inside, Direction::Next);
        fs::set_permissions(&folder.0, fs::Permissions::from_mode(0o700)).expect("droits rendus");
        assert_eq!(listed, Err(ListError::Unreadable));
        assert_eq!(neighbor_of_inside, Err(FolderError::Unreadable));
    }

    #[test]
    fn given_globalroot_or_device_prefix_folder_when_listed_then_refused_before_open() {
        for disallowed in [
            r"\\?\GLOBALROOT\Device\Mup\serveur\partage\ZZ-TEST",
            r"\\.\GLOBALROOT\Device\Mup\serveur\partage\ZZ-TEST",
            r"\\.\PhysicalDrive0",
            r"\\.\NUL",
            r"\\.\C:\ZZ-TEST",
            "//./NUL",
            r"\\?\pipe\ZZ-TEST",
            r"\\?\C:",
            r"\\?\Volume{pas-un-guid}\ZZ-TEST",
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}",
        ] {
            assert_eq!(
                check_local_path_allowed(Path::new(disallowed)),
                Err(LocalPathError::DisallowedPrefix),
                "{disallowed}"
            );
            assert_eq!(list_folder(Path::new(disallowed)), Err(ListError::Unreadable), "{disallowed}");
        }
        for allowed in [
            r"C:\ZZ-TEST\video.mkv",
            r"\\?\C:\ZZ-TEST\video.mkv",
            "console.flac",
            r"sous-dossier\ZZ-TEST.mkv",
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\ZZ-TEST\video.mkv",
        ] {
            assert_eq!(check_local_path_allowed(Path::new(allowed)), Ok(()), "{allowed}");
        }
        for unc in [
            r"\\serveur\partage\ZZ-TEST",
            r"\\?\UNC\serveur\partage\ZZ-TEST",
            r"\\.\UNC\serveur\partage\ZZ-TEST",
            "//serveur/partage/ZZ-TEST",
        ] {
            assert_eq!(check_local_path_allowed(Path::new(unc)), Err(LocalPathError::Network), "{unc}");
        }
    }

    #[test]
    fn given_folder_over_limit_when_listed_then_entries_are_bounded_and_truncated_flagged() {
        let folder = Folder::new("demo-limite");
        for i in 1..=25 {
            folder.file(&format!("DEMO-E{i:03}.mkv"));
        }
        let listing = list_folder_within(&folder.0, 10).expect("liste bornee");
        assert_eq!(listing.files.len(), 10);
        assert!(listing.truncated);
    }

    #[test]
    fn given_ignored_entries_filling_the_limit_when_listed_then_they_count_toward_the_limit() {
        // Documente le comportement de #216 point 2 : la borne s'applique a toutes les entrees lues,
        // y compris les sous-dossiers et fichiers ignores, sans dependre de l'ordre de read_dir.
        let folder = Folder::new("demo-limite-ignores");
        folder.file("ZZ-TEST-z-video.mkv");
        for i in 1..=6 {
            folder.file(&format!("ZZ-TEST-{i:02}.txt"));
        }
        fs::create_dir(folder.path("ZZ-TEST-sous-dossier")).expect("sous-dossier");
        match list_folder_within(&folder.0, 4) {
            Ok(listing) => {
                assert!(listing.truncated);
                assert!(listing.files.len() + listing.ignored <= 4);
            }
            Err(ListError::Empty { ignored }) => {
                // Quand la borne est atteinte avant de voir une video, Empty est retourne sans drapeau truncated.
                assert!(ignored <= 4);
            }
            Err(other) => panic!("resultat inattendu : {other:?}"),
        }
    }

    #[test]
    #[ignore = "exige le privilege de lien symbolique ou le mode developpeur sous Windows"]
    fn given_a_symlink_file_in_folder_when_listed_then_symlink_is_excluded() {
        let folder = Folder::new("demo-symlink");
        let real = folder.file("DEMO-E01.mkv");
        let target = folder.file("DEMO-cible.txt");
        let link = folder.path("DEMO-E02.mkv");
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_file(&target, &link);
        #[cfg(unix)]
        let created = std::os::unix::fs::symlink(&target, &link);
        created.expect("creation du lien symbolique (lancer avec --ignored sur un poste autorise)");
        let listing = list_folder(&folder.0).expect("liste valide");
        assert_eq!(listing.files, vec![real], "le lien symbolique est exclu de la liste");
        assert_eq!(listing.ignored, 1, "seul DEMO-cible.txt est compte comme ignore");
    }

    #[cfg(windows)]
    #[test]
    fn given_a_junction_to_another_folder_when_listed_then_junction_is_excluded() {
        let folder = Folder::new("demo-jonction");
        let target_folder = Folder::new("demo-jonction-cible");
        let target_file = target_folder.file("ZZ-TEST-cache.mkv");
        let real = folder.file("ZZ-TEST-E01.mkv");
        let junction = folder.path("ZZ-TEST-E02.mkv");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&target_folder.0)
            .output()
            .expect("execution de mklink /J");
        assert!(status.status.success(), "mklink /J a echoue : {}", String::from_utf8_lossy(&status.stderr));
        let listing = list_folder(&folder.0).expect("liste valide");
        assert_eq!(listing.files, vec![real], "la jonction est exclue meme avec une extension video");
        assert_eq!(listing.ignored, 0, "la jonction n'est pas comptee comme fichier ignore");
        drop(folder);
        assert!(target_file.exists(), "la suppression du dossier de test ne doit pas supprimer la cible");
    }

    #[cfg(windows)]
    #[test]
    fn given_a_non_utf8_file_name_when_checked_or_listed_then_it_is_refused_without_panic() {
        use std::os::windows::ffi::OsStringExt;

        let mut units: Vec<u16> = "ZZ-TEST-".encode_utf16().collect();
        units.push(0xD800); // surrogate isole invalide en UTF-8
        let mut mp4_units = units.clone();
        mp4_units.extend(".mp4".encode_utf16());
        let mp4_name = OsString::from_wide(&mp4_units);
        let mut txt_units = units;
        txt_units.extend(".txt".encode_utf16());
        let txt_name = OsString::from_wide(&txt_units);

        // `formats::extract_clean_extension` exige un nom UTF-8 valide (`to_str()?`) : refus propre.
        assert!(!is_playable_name(&mp4_name));
        assert!(!is_playable_name(&txt_name));
        assert!(same_name(&mp4_name, &mp4_name));

        let folder = Folder::new("demo-non-utf8");
        let real = folder.file("ZZ-TEST-ok.mp4");
        let non_utf8_mp4 = folder.0.join(&mp4_name);
        let non_utf8_txt = folder.0.join(&txt_name);
        if fs::write(&non_utf8_mp4, b"").is_ok() && fs::write(&non_utf8_txt, b"").is_ok() {
            let listing = list_folder(&folder.0).expect("liste valide");
            assert_eq!(listing.files, vec![real], "les noms non UTF-8 sont exclus sans panique");
            assert_eq!(listing.ignored, 2, "les deux fichiers non UTF-8 sont comptes comme ignores");
        }
    }
}
