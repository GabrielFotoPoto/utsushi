//! Grammaire de la ligne de commande (C42) : `utsushi.exe [--fullscreen] [--new-window] [--] [fichier]`.
//!
//! Analyseur écrit à la main, fonction pure : aucun accès au système, aucune dépendance. Le chemin reçu est une
//! entrée non fiable (association de fichier, comme un glisser-déposer) : il n'apparaît **jamais** dans un message
//! d'erreur ni dans un journal (C29), et n'est jamais transmis aux fils (C14).

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

/// Longueur maximale d'un chemin Windows, en unités UTF-16 (C42).
pub const MAX_PATH_UNITS: usize = 32_767;

/// Code de sortie d'une ligne de commande invalide (C42).
pub const USAGE_EXIT_CODE: i32 = 2;

/// Ce que demande une ligne de commande. C'est la commande que l'instance unique (2.2) envoie à l'instance déjà
/// lancée, et rien d'autre (D13) : la grammaire est figée ici.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Command {
    /// Fichier à ouvrir et à lire ; `None` : une fenêtre vide.
    pub open: Option<PathBuf>,
    /// Entrer en plein écran à l'ouverture.
    pub fullscreen: bool,
    /// Démarrer une instance indépendante au lieu de confier la commande à l'instance déjà ouverte (instance unique,
    /// 2.2). Ce drapeau ne voyage jamais dans le canal : un lancement `--new-window` ne l'utilise pas.
    pub new_window: bool,
}

/// Pourquoi une ligne est refusée. Aucune variante ne porte l'argument fautif : un nom de fichier n'a rien à faire
/// dans un message (C29).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageError {
    UnknownOption,
    RepeatedOption,
    TooManyFiles,
    EmptyPath,
    PathTooLong,
}

impl fmt::Display for UsageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let why = match self {
            UsageError::UnknownOption => "option inconnue",
            UsageError::RepeatedOption => "option répétée",
            UsageError::TooManyFiles => "un seul fichier peut être ouvert",
            UsageError::EmptyPath => "le chemin du fichier est vide",
            UsageError::PathTooLong => "le chemin du fichier est trop long",
        };
        write!(f, "Utsushi : ligne de commande invalide ({why}).\n{USAGE}")
    }
}

impl std::error::Error for UsageError {}

/// Texte d'usage affiché après tout refus.
pub const USAGE: &str = "Usage : utsushi.exe [--fullscreen] [--new-window] [--] [fichier]\n  --fullscreen   ouvrir en plein écran\n  --new-window   ouvrir une instance indépendante (sans passer par l'instance déjà ouverte)\n  --             tout ce qui suit est un nom de fichier (même s'il commence par un tiret)";

/// Analyse les arguments (sans le nom du programme).
pub fn parse<I>(args: I) -> Result<Command, UsageError>
where
    I: IntoIterator<Item = OsString>,
{
    let mut command = Command::default();
    let mut options_ended = false;
    let mut file: Option<OsString> = None;
    for arg in args {
        let is_option = !options_ended && arg.to_str().is_some_and(|text| text.starts_with('-') && text != "-");
        if is_option {
            match arg.to_str() {
                Some("--") => options_ended = true,
                Some("--fullscreen") => set_once(&mut command.fullscreen)?,
                Some("--new-window") => set_once(&mut command.new_window)?,
                _ => return Err(UsageError::UnknownOption),
            }
        } else if file.replace(arg).is_some() {
            return Err(UsageError::TooManyFiles);
        }
    }
    if let Some(path) = file {
        command.open = Some(checked_path(path)?);
    }
    Ok(command)
}

fn set_once(flag: &mut bool) -> Result<(), UsageError> {
    if std::mem::replace(flag, true) { Err(UsageError::RepeatedOption) } else { Ok(()) }
}

/// Contrôle commun à la ligne de commande, au glisser-déposer et au dialogue d'ouverture (C42) : un chemin vide ou de plus
/// de 32 767 unités UTF-16 est refusé, sans jamais l'écrire dans un message.
pub fn checked_path(path: OsString) -> Result<PathBuf, UsageError> {
    if path.is_empty() {
        return Err(UsageError::EmptyPath);
    }
    if utf16_len(&path) > MAX_PATH_UNITS {
        return Err(UsageError::PathTooLong);
    }
    Ok(PathBuf::from(path))
}

#[cfg(windows)]
fn utf16_len(path: &OsString) -> usize {
    use std::os::windows::ffi::OsStrExt;
    path.encode_wide().count()
}

#[cfg(not(windows))]
fn utf16_len(path: &OsString) -> usize {
    path.to_string_lossy().encode_utf16().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> Result<Command, UsageError> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn given_no_argument_when_parsed_then_an_empty_window_is_requested() {
        assert_eq!(run(&[]), Ok(Command::default()));
    }

    #[test]
    fn given_a_file_when_parsed_then_it_is_to_be_opened() {
        let command = run(&["DEMO-essai.mp4"]).unwrap();
        assert_eq!(command.open, Some(PathBuf::from("DEMO-essai.mp4")));
        assert!(!command.fullscreen && !command.new_window);
    }

    #[test]
    fn given_the_two_options_and_a_file_when_parsed_then_all_are_set_in_any_order() {
        for args in [
            ["--fullscreen", "--new-window", "DEMO.mp4"],
            ["DEMO.mp4", "--new-window", "--fullscreen"],
            ["--new-window", "DEMO.mp4", "--fullscreen"],
        ] {
            let command = run(&args).unwrap();
            assert!(command.fullscreen && command.new_window, "{args:?}");
            assert_eq!(command.open, Some(PathBuf::from("DEMO.mp4")));
        }
    }

    #[test]
    fn given_options_without_a_file_when_parsed_then_the_window_is_empty_but_fullscreen_is_kept() {
        let command = run(&["--fullscreen"]).unwrap();
        assert!(command.fullscreen && command.open.is_none());
    }

    #[test]
    fn given_a_file_named_with_a_leading_dash_after_the_separator_when_parsed_then_it_is_opened() {
        let command = run(&["--fullscreen", "--", "-DEMO.mp4"]).unwrap();
        assert_eq!(command.open, Some(PathBuf::from("-DEMO.mp4")));
        assert!(command.fullscreen);
        // Après `--`, même un nom qui ressemble à une option est un fichier.
        assert_eq!(run(&["--", "--fullscreen"]).unwrap().open, Some(PathBuf::from("--fullscreen")));
        assert!(!run(&["--", "--fullscreen"]).unwrap().fullscreen);
    }

    #[test]
    fn given_a_file_with_a_leading_dash_without_separator_when_parsed_then_it_is_an_unknown_option() {
        assert_eq!(run(&["-DEMO.mp4"]), Err(UsageError::UnknownOption));
    }

    #[test]
    fn given_a_lone_dash_when_parsed_then_it_is_taken_as_a_file_name() {
        assert_eq!(run(&["-"]).unwrap().open, Some(PathBuf::from("-")));
    }

    #[test]
    fn given_an_association_file_name_with_shell_metacharacters_when_parsed_then_it_is_a_literal_file() {
        for name in [
            "ZZ-TEST--fullscreen & 100%.mp4",
            "ZZ-TEST-espaces et accents é.mp4",
            r"\\serveur\partage\ZZ-TEST-video.mkv",
            "--",
        ] {
            let command = run(&["--", name]).unwrap();
            assert_eq!(command.open, Some(PathBuf::from(name)), "{name}");
            assert!(!command.fullscreen && !command.new_window, "{name}");
        }
    }

    #[test]
    fn given_an_unknown_option_when_parsed_then_it_is_refused() {
        for args in
            [&["--inconnue"][..], &["--Fullscreen"], &["--fullscreen=1"], &["-f"], &["--", "a", "--fullscreen", "b"]]
        {
            assert!(run(args).is_err(), "{args:?}");
        }
        assert_eq!(run(&["--inconnue"]), Err(UsageError::UnknownOption));
    }

    #[test]
    fn given_a_repeated_option_when_parsed_then_it_is_refused() {
        assert_eq!(run(&["--fullscreen", "--fullscreen"]), Err(UsageError::RepeatedOption));
        assert_eq!(run(&["--new-window", "x.mp4", "--new-window"]), Err(UsageError::RepeatedOption));
    }

    #[test]
    fn given_two_files_when_parsed_then_it_is_refused() {
        assert_eq!(run(&["a.mp4", "b.mp4"]), Err(UsageError::TooManyFiles));
        assert_eq!(run(&["--", "a.mp4", "b.mp4"]), Err(UsageError::TooManyFiles));
    }

    #[test]
    fn given_an_empty_path_when_parsed_then_it_is_refused() {
        assert_eq!(run(&[""]), Err(UsageError::EmptyPath));
        assert_eq!(run(&["--", ""]), Err(UsageError::EmptyPath));
    }

    #[test]
    fn given_a_path_over_the_limit_when_parsed_then_it_is_refused_and_the_limit_itself_is_accepted() {
        let at_limit = "a".repeat(MAX_PATH_UNITS);
        assert!(run(&[&at_limit]).is_ok());
        let over = "a".repeat(MAX_PATH_UNITS + 1);
        assert_eq!(run(&[&over]), Err(UsageError::PathTooLong));
        // La limite compte des unités UTF-16 : un caractère hors du plan de base en vaut deux.
        let astral = "\u{1F3A5}".repeat(MAX_PATH_UNITS / 2 + 1);
        assert_eq!(run(&[&astral]), Err(UsageError::PathTooLong));
    }

    #[test]
    fn given_any_refusal_when_displayed_then_the_path_never_appears() {
        let secret = "ZZ-TEST-chemin-secret.mp4";
        let failures = [
            parse([OsString::from(secret), OsString::from("autre.mp4")]).unwrap_err(),
            parse([OsString::from("--fullscreen"), OsString::from("--fullscreen"), OsString::from(secret)])
                .unwrap_err(),
            parse([OsString::from(format!("-{secret}"))]).unwrap_err(),
            parse([OsString::from("a".repeat(MAX_PATH_UNITS + 1))]).unwrap_err(),
        ];
        for failure in failures {
            let text = format!("{failure} {failure:?}");
            assert!(!text.contains("secret") && !text.contains(".mp4") && !text.contains("aaaa"), "{text}");
            assert!(text.contains("Usage"), "{text}");
        }
    }

    #[test]
    fn given_a_path_from_a_drop_or_the_dialog_when_checked_then_the_same_rules_as_the_command_line_apply() {
        assert_eq!(checked_path(OsString::from("DEMO.mp4")), Ok(PathBuf::from("DEMO.mp4")));
        assert_eq!(checked_path(OsString::new()), Err(UsageError::EmptyPath));
        assert_eq!(checked_path(OsString::from("a".repeat(MAX_PATH_UNITS + 1))), Err(UsageError::PathTooLong));
        assert!(checked_path(OsString::from("a".repeat(MAX_PATH_UNITS))).is_ok());
    }

    #[test]
    fn the_exit_code_of_a_refusal_is_two() {
        assert_eq!(USAGE_EXIT_CODE, 2);
    }
}
