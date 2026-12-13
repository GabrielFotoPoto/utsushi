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
use std::path::{Path, PathBuf};

use utsushi_ui::ErrorKind;

/// Nombre d'entrées de dossier lues au plus (C85) : un dossier de 100 000 entrées ne fige pas l'interface. Au-delà, les
/// entrées en trop sont ignorées, le fichier affiché restant toujours dans la liste.
pub const MAX_ENTRIES: usize = 10_000;

/// Les extensions que le lecteur sait lire (MP4 aujourd'hui), en minuscules.
const EXTENSIONS: [&str; 1] = ["mp4"];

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
            names.push(current_name.to_owned());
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

/// Windows ne distingue pas les majuscules des minuscules dans un nom de fichier.
fn same_name(a: &OsString, b: &std::ffi::OsStr) -> bool {
    a == b || a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

/// Un nom de fichier que la liste accepte : extension prise en charge, aucun caractère de contrôle (entrée non fiable).
pub fn is_playable_name(name: &std::ffi::OsStr) -> bool {
    let text = name.to_string_lossy();
    if text.chars().any(char::is_control) {
        return false;
    }
    Path::new(&*text)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| EXTENSIONS.contains(&extension.to_lowercase().as_str()))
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
        folder.file("ZZ-TEST-b.mkv");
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
        let previous =
            neighbor_within(&beyond, Direction::Previous, 10).expect("le fichier affiché reste dans la liste");
        let previous = name_of(previous).expect("un précédent existe");
        assert_ne!(previous, "ZZ-TEST-44.mp4", "les entrées au-delà de la borne ne sont pas lues");
        assert_eq!(neighbor_within(&beyond, Direction::Next, 10), Ok(None));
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
        for name in ["a.mp4", "A.MP4", "a b & c.Mp4", "é.mp4"] {
            assert!(is_playable_name(std::ffi::OsStr::new(name)), "{name}");
        }
        for name in ["a.mkv", "a", "a.mp4.txt", ".mp4x", "", "a\u{85}.mp4", "a\u{7}.mp4", "a\n.mp4", "a\u{0}.mp4"] {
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
}
