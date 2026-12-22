//! Filtre d'exclusion de vie privée (sous-lot 2.7) : des dossiers dont les fichiers ne laissent aucune trace.
//!
//! La liste est la seule autre donnée de la crate qui porte des chemins en clair (avec les récents) : elle vit dans
//! son propre fichier, jamais dans `preferences.toml` (format sans chemin par construction). Fichier texte :
//! en-tête `utsushi-exclusions 1`, puis un dossier par ligne, sous sa forme canonique (liens, jonctions, noms
//! courts 8.3, lettres de lecteur substituées et casse résolus par Windows au moment de l'ajout).
//!
//! La comparaison ne se fait jamais sur le chemin tel qu'il est écrit : elle regarde le chemin absolu **et chacun
//! de ses dossiers parents résolus par le système**, de sorte qu'un fichier est exclu s'il est atteint par un
//! sous-dossier, un `..`, une autre casse, une jonction, un lien symbolique, un nom court ou une lettre substituée.
//! Aucun chemin n'entre dans une erreur ni dans le journal (C29).

use std::fmt;
use std::fs;
use std::io;
use std::path::{Component, Path};

use crate::recent;

/// Nombre maximal de dossiers exclus.
pub const MAX_ENTRIES: usize = 64;
/// Longueur maximale d'un chemin enregistrable, en caractères (même borne que les récents).
pub const MAX_PATH_CHARS: usize = recent::MAX_PATH_CHARS;
/// Taille maximale du fichier, en octets.
pub const MAX_FILE_BYTES: usize = 64 * 1024;

const SEPARATOR: char = std::path::MAIN_SEPARATOR;
const HEADER: &str = "utsushi-exclusions 1";
const HEADER_PREFIX: &str = "utsushi-exclusions ";

/// Pourquoi le fichier d'exclusion n'a pas pu être lu : il est alors **gardé tel quel** et rien n'est enregistré.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExclusionFault {
    TooLarge,
    Unreadable,
    NotText,
    /// En-tête absent, ligne vide, chemin relatif, trop long ou avec un caractère de contrôle.
    Malformed,
    /// En-tête d'une autre version : le fichier vient d'un autre Utsushi.
    UnknownVersion,
    TooManyEntries,
}

/// Pourquoi un dossier n'a pas été ajouté ou retiré. Aucune variante ne porte de chemin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExclusionError {
    /// Chemin relatif ou incomplet (sans lecteur ou sans racine).
    Relative,
    /// Le dossier n'existe pas, n'est pas un dossier ou n'est pas accessible.
    NotAFolder,
    /// Plus de 1 024 caractères.
    TooLong,
    /// Vide, avec un caractère de contrôle ou qui n'est pas du texte (UTF-8).
    Invalid,
    /// 64 dossiers sont déjà exclus.
    Full,
    /// Le fichier d'exclusion est illisible : il n'est jamais écrasé (C102).
    FaultyFile,
    /// Aucune entrée à ce rang.
    NoSuchEntry,
    /// Échec d'écriture (la nature seule).
    Io(io::ErrorKind),
}

impl fmt::Display for ExclusionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Relative => f.write_str("chemin relatif"),
            Self::NotAFolder => f.write_str("dossier introuvable ou inaccessible"),
            Self::TooLong => f.write_str("chemin trop long"),
            Self::Invalid => f.write_str("chemin non valide"),
            Self::Full => f.write_str("liste pleine"),
            Self::FaultyFile => f.write_str("fichier d'exclusion illisible"),
            Self::NoSuchEntry => f.write_str("entrée inconnue"),
            Self::Io(kind) => write!(f, "erreur d'entree-sortie ({kind})"),
        }
    }
}

impl std::error::Error for ExclusionError {}

impl From<crate::StoreError> for ExclusionError {
    fn from(error: crate::StoreError) -> Self {
        match error {
            crate::StoreError::Io(kind) => Self::Io(kind),
            _ => Self::Io(io::ErrorKind::Other),
        }
    }
}

/// Les dossiers exclus, sous leur forme canonique.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ExclusionList {
    entries: Vec<String>,
}

/// Un chemin texte enregistrable : non vide, sans caractère de contrôle, 1 024 caractères au plus.
fn text_of(path: &Path) -> Result<&str, ExclusionError> {
    let text = path.to_str().ok_or(ExclusionError::Invalid)?;
    if text.is_empty() || text.chars().any(char::is_control) {
        return Err(ExclusionError::Invalid);
    }
    if text.chars().count() > MAX_PATH_CHARS {
        return Err(ExclusionError::TooLong);
    }
    Ok(text)
}

impl ExclusionList {
    pub(crate) fn entries(&self) -> &[String] {
        &self.entries
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Valide et résout `dir` ; rend sa forme canonique sans l'ajouter.
    pub(crate) fn resolve(dir: &Path) -> Result<String, ExclusionError> {
        text_of(dir)?;
        if !dir.is_absolute() {
            return Err(ExclusionError::Relative);
        }
        let canonical = fs::canonicalize(dir).map_err(|_| ExclusionError::NotAFolder)?;
        if !fs::metadata(&canonical).is_ok_and(|m| m.is_dir()) {
            return Err(ExclusionError::NotAFolder);
        }
        let shown = without_verbatim(&canonical.to_string_lossy());
        text_of(Path::new(&shown))?;
        Ok(shown)
    }

    /// Ajoute une entrée déjà résolue. `Ok(false)` : elle y était déjà (casse et barre finale ignorées).
    pub(crate) fn add(&mut self, resolved: String) -> Result<bool, ExclusionError> {
        let key = key_of(&resolved);
        if self.entries.iter().any(|e| key_of(e) == key) {
            return Ok(false);
        }
        if self.entries.len() >= MAX_ENTRIES {
            return Err(ExclusionError::Full);
        }
        // Ce qui s'écrit doit se relire : la lecture refuse plus de `MAX_FILE_BYTES` octets, or un caractère en pèse
        // jusqu'à 4 (la borne en caractères par chemin ne suffit pas).
        if self.render().len() + resolved.len() + 1 > MAX_FILE_BYTES {
            return Err(ExclusionError::Full);
        }
        self.entries.push(resolved);
        Ok(true)
    }

    pub(crate) fn remove(&mut self, index: usize) -> Result<(), ExclusionError> {
        if index >= self.entries.len() {
            return Err(ExclusionError::NoSuchEntry);
        }
        self.entries.remove(index);
        Ok(())
    }

    /// Ce fichier est-il dans un dossier exclu ? Sans entrée, aucun accès au disque.
    ///
    /// Un chemin que le système ne sait pas rendre absolu ou résoudre (fichier ou dossier parent introuvable ou
    /// inaccessible) est **exclu** : en cas de doute, rien n'est enregistré.
    pub(crate) fn excludes(&self, path: &Path) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        // macOS garde les `..`, que Windows retire : un dossier seulement traversé ne contient pas le fichier.
        let climbs = cfg!(target_os = "macos") && path.components().any(|part| part == Component::ParentDir);
        let absolute = if climbs { fs::canonicalize(path) } else { std::path::absolute(path) };
        let Ok(absolute) = absolute else { return true };
        let mut roots: Vec<String> = Vec::with_capacity(self.entries.len() * 2);
        for entry in &self.entries {
            roots.push(key_of(entry));
            // Une jonction ou une lettre substituée a pu changer de cible depuis l'ajout.
            if let Ok(now) = fs::canonicalize(entry) {
                roots.push(key_of(&now.to_string_lossy()));
            }
        }
        #[cfg(target_os = "macos")]
        let places: Vec<_> = self.entries.iter().filter_map(|entry| place_of(Path::new(entry))).collect();
        absolute.ancestors().any(|ancestor| {
            #[cfg(target_os = "macos")]
            if place_of(ancestor).is_some_and(|place| places.contains(&place)) {
                return true;
            }
            let lexical = key_of(&ancestor.to_string_lossy());
            // Le fichier et chacun de ses dossiers doivent être résolus : sinon on ne sait pas où le chemin mène.
            let Ok(real) = fs::canonicalize(ancestor) else { return true };
            let resolved = key_of(&real.to_string_lossy());
            roots.iter().any(|root| within(&lexical, root) || within(&resolved, root))
        })
    }

    /// Texte du fichier : en-tête, puis un dossier par ligne.
    pub(crate) fn render(&self) -> String {
        let mut text = String::from(HEADER);
        text.push('\n');
        for entry in &self.entries {
            text.push_str(entry);
            text.push('\n');
        }
        text
    }

    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, ExclusionFault> {
        if bytes.len() > MAX_FILE_BYTES {
            return Err(ExclusionFault::TooLarge);
        }
        let text = std::str::from_utf8(bytes).map_err(|_| ExclusionFault::NotText)?;
        let mut lines = text.lines();
        match lines.next() {
            Some(HEADER) => {}
            Some(other) if other.starts_with(HEADER_PREFIX) => return Err(ExclusionFault::UnknownVersion),
            _ => return Err(ExclusionFault::Malformed),
        }
        let mut list = Self::default();
        for line in lines {
            let path = Path::new(line);
            if text_of(path).is_err() || !path.is_absolute() {
                return Err(ExclusionFault::Malformed);
            }
            if list.entries.len() == MAX_ENTRIES {
                return Err(ExclusionFault::TooManyEntries);
            }
            if !list.entries.iter().any(|e| key_of(e) == key_of(line)) {
                list.entries.push(line.to_owned());
            }
        }
        Ok(list)
    }
}

/// `\\?\C:\x` devient `C:\x` et `\\?\UNC\h\s` devient `\\h\s` : la forme que l'utilisateur reconnaît.
fn without_verbatim(text: &str) -> String {
    if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{unc}");
    }
    text.strip_prefix(r"\\?\").or_else(|| text.strip_prefix(r"\\.\")).unwrap_or(text).to_owned()
}

/// Forme comparable d'un chemin, sans barre finale (la racine du disque devient vide).
#[cfg(target_os = "macos")]
fn key_of(text: &str) -> String {
    crate::identity::normalize(Path::new(text)).trim_end_matches(SEPARATOR).to_owned()
}

/// Forme comparable d'un chemin : sans préfixe étendu, barres inverses, partage administratif de la machine ramené
/// à son lecteur, minuscules, sans barre finale (la racine d'un lecteur devient `c:`).
#[cfg(windows)]
fn key_of(text: &str) -> String {
    let flat = without_verbatim(text).replace('/', "\\");
    let local = local_share_as_drive(&flat).unwrap_or(flat);
    let mut key = local.to_lowercase();
    while key.len() > 1 && key.ends_with('\\') {
        key.pop();
    }
    key
}

/// `\\localhost\C$\x`, `\\127.0.0.1\C$\x` et `\\<cet ordinateur>\C$\x` désignent `C:\x`.
#[cfg(windows)]
fn local_share_as_drive(path: &str) -> Option<String> {
    let rest = path.strip_prefix(r"\\")?;
    let (host, after) = rest.split_once('\\')?;
    let is_here = host.eq_ignore_ascii_case("localhost")
        || host == "127.0.0.1"
        || std::env::var("COMPUTERNAME").is_ok_and(|name| !name.is_empty() && name.eq_ignore_ascii_case(host));
    if !is_here {
        return None;
    }
    let (share, tail) = after.split_once('\\').unwrap_or((after, ""));
    let mut letters = share.chars();
    let (letter, dollar) = (letters.next()?, letters.next()?);
    if !letter.is_ascii_alphabetic() || dollar != '$' || letters.next().is_some() {
        return None;
    }
    Some(format!("{}:\\{tail}", letter.to_ascii_uppercase()))
}

/// `candidate` est `root` ou dans `root` (les deux au format de [`key_of`]) : `d2` n'est pas dans `d`.
fn within(candidate: &str, root: &str) -> bool {
    candidate.strip_prefix(root).is_some_and(|tail| tail.is_empty() || tail.starts_with(SEPARATOR))
}

/// Le même dossier du disque, quel que soit le chemin écrit. macOS donne plusieurs chemins au même dossier sans lien
/// symbolique (`/Users` et `/System/Volumes/Data/Users`).
#[cfg(target_os = "macos")]
fn place_of(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).ok().map(|meta| (meta.dev(), meta.ino()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Chemin fictif de `chars` caractères (racine comprise), distinct par `n`.
    fn entry(n: usize, chars: usize, filler: char) -> String {
        let root = if cfg!(windows) { r"C:\" } else { "/DE" };
        let head = format!("{root}{n:03}");
        format!("{head}{}", filler.to_string().repeat(chars - head.chars().count()))
    }

    #[test]
    fn la_liste_ecrite_ne_depasse_jamais_la_borne_en_octets_de_la_lecture() {
        // 1 000 caractères de 3 octets : 21 lignes tiennent dans 64 Kio, la 22e est refusée bien avant 64 entrées.
        let mut list = ExclusionList::default();
        let mut refused_at = None;
        for n in 0..MAX_ENTRIES {
            match list.add(entry(n, 1000, 'あ')) {
                Ok(true) => {}
                Err(error) => {
                    refused_at = Some((n, error));
                    break;
                }
                Ok(false) => unreachable!("entrées distinctes"),
            }
            assert!(list.render().len() <= MAX_FILE_BYTES);
        }
        let (n, error) = refused_at.expect("la borne en octets doit refuser");
        assert!(n < MAX_ENTRIES && error == ExclusionError::Full, "refus à {n} : {error:?}");
        assert_eq!(ExclusionList::parse(list.render().as_bytes()), Ok(list), "le lecteur relit ce qui est écrit");
    }

    #[test]
    fn la_borne_en_octets_est_exacte() {
        let mut list = ExclusionList::default();
        // En-tête (21 octets) + 63 lignes de 1 024 caractères + une 64e qui complète à 65 536 exactement.
        for n in 0..63 {
            assert_eq!(list.add(entry(n, 1024, 'a')), Ok(true));
        }
        let used = list.render().len();
        let room = MAX_FILE_BYTES - used;
        assert_eq!(list.add(entry(63, room - 1, 'a')), Ok(true), "exactement la borne : accepté");
        assert_eq!(list.render().len(), MAX_FILE_BYTES);
        assert!(ExclusionList::parse(list.render().as_bytes()).is_ok());

        let mut one_more = ExclusionList::default();
        for n in 0..63 {
            one_more.add(entry(n, 1024, 'a')).expect("ligne");
        }
        assert_eq!(one_more.add(entry(63, room, 'a')), Err(ExclusionError::Full), "un octet de trop : refusé");
        assert_eq!(one_more.entries().len(), 63, "la liste n'a pas changé");
    }
}
