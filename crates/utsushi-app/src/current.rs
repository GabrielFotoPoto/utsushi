//! Le chemin du fichier affiché (sous-lot 2.0), que lisent « fichier suivant » et « ouvrir l'emplacement » (2.4) et le
//! filtre d'exclusion (2.7).
//!
//! `App::current` ne convient pas : il sert à la reprise et se vide à la fin du flux, alors que le fichier reste affiché
//! (image figée) et que c'est justement là qu'on demande le suivant. Ici, le chemin vit de la première image jusqu'à
//! l'ouverture d'un autre fichier, un échec ou une fermeture. Règle C29 : un chemin n'est jamais journalisé, donc
//! `Debug` ne l'écrit pas, et rien d'autre ne l'affiche.

use std::fmt;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct CurrentFile(Option<PathBuf>);

impl CurrentFile {
    /// Un autre fichier est demandé : l'ancien n'est plus le fichier courant, même si l'ouverture échoue.
    pub fn opening(&mut self) {
        self.0 = None;
    }

    /// La première image du fichier est affichée.
    pub fn started(&mut self, path: PathBuf) {
        self.0 = Some(path);
    }

    /// L'ouverture ou la lecture a échoué, ou le fichier est fermé : plus de fichier courant.
    pub fn closed(&mut self) {
        self.0 = None;
    }

    /// Le fichier affiché ; il reste connu après la fin du flux.
    pub fn path(&self) -> Option<&Path> {
        self.0.as_deref()
    }
}

impl fmt::Debug for CurrentFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shown = if self.0.is_some() { "chemin masqué" } else { "aucun fichier" };
        write!(f, "CurrentFile({shown})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video() -> PathBuf {
        PathBuf::from(r"C:\Exemple\ZZ-TEST-film.mp4")
    }

    #[test]
    fn given_a_started_file_when_the_stream_ends_then_the_path_is_still_known() {
        let mut file = CurrentFile::default();
        assert_eq!(file.path(), None);
        file.started(video());
        // La fin du flux n'appelle rien ici : le chemin reste pour « fichier suivant ».
        assert_eq!(file.path(), Some(video().as_path()));
    }

    #[test]
    fn given_a_file_when_another_is_requested_then_the_old_path_is_gone_even_if_the_open_fails() {
        let mut file = CurrentFile::default();
        file.started(video());
        file.opening();
        assert_eq!(file.path(), None);
        file.started(PathBuf::from(r"C:\Exemple\ZZ-TEST-autre.mp4"));
        assert_eq!(file.path(), Some(Path::new(r"C:\Exemple\ZZ-TEST-autre.mp4")));
    }

    #[test]
    fn given_a_failure_or_a_close_when_signalled_then_there_is_no_current_file() {
        let mut file = CurrentFile::default();
        file.started(video());
        file.closed();
        assert_eq!(file.path(), None);
    }

    #[test]
    fn given_a_current_file_when_formatted_for_a_log_then_the_path_never_appears() {
        let mut file = CurrentFile::default();
        file.started(video());
        for text in [format!("{file:?}"), format!("{file:#?}")] {
            assert!(!text.contains("ZZ-TEST") && !text.contains("Exemple") && !text.contains(".mp4"), "{text}");
        }
        assert_eq!(format!("{:?}", CurrentFile::default()), "CurrentFile(aucun fichier)");
    }
}
