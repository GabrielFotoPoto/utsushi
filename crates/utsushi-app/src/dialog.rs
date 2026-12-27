//! Dialogue d'ouverture natif de Windows (D6) : `IFileOpenDialog`, sans crate de dialogue.
//!
//! L'option `FOS_DONTADDTORECENT` est indispensable : sans elle Windows alimente sa liste « Documents récents » avec
//! chaque fichier choisi, ce qui ruine C26 (aucune trace hors du dossier de l'application quand la reprise et les
//! récents sont désactivés). Le chemin choisi reste une entrée non fiable : il n'est ni journalisé ni transmis aux fils.
#![allow(unsafe_code)]

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FILEOPENDIALOGOPTIONS, FOS_DONTADDTORECENT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST,
    FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH,
};
use windows::core::{HRESULT, HSTRING, PCWSTR, w};

/// Options ajoutées à celles du système : jamais dans la liste des documents récents de Windows, uniquement des
/// fichiers du système de fichiers qui existent.
pub const REQUIRED_OPTIONS: FILEOPENDIALOGOPTIONS =
    FILEOPENDIALOGOPTIONS(FOS_DONTADDTORECENT.0 | FOS_FORCEFILESYSTEM.0 | FOS_FILEMUSTEXIST.0 | FOS_PATHMUSTEXIST.0);

/// Options du dialogue de dossier (sous-lot 2.7) : un dossier du système de fichiers, qui existe, et jamais la liste des
/// documents récents de Windows (le dossier choisi est justement un dossier dont on ne veut aucune trace).
pub const FOLDER_OPTIONS: FILEOPENDIALOGOPTIONS =
    FILEOPENDIALOGOPTIONS(FOS_DONTADDTORECENT.0 | FOS_FORCEFILESYSTEM.0 | FOS_PATHMUSTEXIST.0 | FOS_PICKFOLDERS.0);

/// Pourquoi le dialogue n'a pas pu s'ouvrir (jamais pour une annulation, qui n'est pas une erreur).
#[derive(Debug)]
pub struct DialogError(pub windows::core::Error);

impl std::fmt::Display for DialogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "le dialogue d'ouverture n'a pas pu s'afficher ({})", self.0.code())
    }
}

impl std::error::Error for DialogError {}

/// Les noms des deux filtres du dialogue, dans la langue de l'interface (`Texts` de `ui/texts.slint`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterNames {
    pub videos: String,
    pub all_files: String,
}

/// Affiche le dialogue, modal par rapport à `owner`. `Ok(None)` : l'utilisateur a annulé.
pub fn pick_file(owner: Option<HWND>, names: &FilterNames) -> Result<Option<PathBuf>, DialogError> {
    // SAFETY : COM est initialisé (ou l'était déjà, S_FALSE ; ou l'est autrement, RPC_E_CHANGED_MODE : sans suite
    // ici) pour ce fil, qui est celui de l'interface. Les objets COM sont locaux ; la chaîne rendue par le système
    // est copiée puis libérée.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).map_err(DialogError)?;
        let current = dialog.GetOptions().map_err(DialogError)?;
        dialog.SetOptions(FILEOPENDIALOGOPTIONS(current.0 | REQUIRED_OPTIONS.0)).map_err(DialogError)?;
        let (videos, all_files) = (HSTRING::from(names.videos.as_str()), HSTRING::from(names.all_files.as_str()));
        let playable_spec = HSTRING::from(crate::formats::playable_dialog_spec());
        let filters = [
            COMDLG_FILTERSPEC { pszName: PCWSTR(videos.as_ptr()), pszSpec: PCWSTR(playable_spec.as_ptr()) },
            COMDLG_FILTERSPEC { pszName: PCWSTR(all_files.as_ptr()), pszSpec: w!("*.*") },
        ];
        dialog.SetFileTypes(&filters).map_err(DialogError)?;
        dialog.SetFileTypeIndex(1).map_err(DialogError)?;
        show_and_read(&dialog, owner)
    }
}

/// Les noms des filtres du dialogue de piste audio externe, dans la langue de l'interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioFilterNames {
    pub audio: String,
    pub all_files: String,
}

/// Spécification du filtre audio du dialogue : uniquement les extensions que le fils `utsushi-audio` sait
/// réellement ouvrir (`crates/utsushi-audio/Cargo.toml:25-35`, `decode.rs:101-116,660-725`, `formats.rs:45-51`),
/// sans `.ac3`/`.eac3` bruts (explicitement refusés par `detect_unsupported_raw_header`).
pub fn audio_dialog_spec() -> String {
    crate::formats::dialog_spec_for(crate::formats::MediaKind::Audio)
}

/// Affiche le dialogue de choix d'un fichier audio externe (lot Son 0.5) : extensions audio lues par le fils
/// d'abord, puis tous les fichiers. Mêmes options que `pick_file` (`FOS_DONTADDTORECENT`, fichier local existant).
pub fn pick_audio_file(owner: Option<HWND>, names: &AudioFilterNames) -> Result<Option<PathBuf>, DialogError> {
    // SAFETY : mêmes garanties que `pick_file` (COM initialisé sur ce fil d'interface, objets COM locaux,
    // chaîne du système copiée puis libérée une seule fois dans `show_and_read`).
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).map_err(DialogError)?;
        let current = dialog.GetOptions().map_err(DialogError)?;
        dialog.SetOptions(FILEOPENDIALOGOPTIONS(current.0 | REQUIRED_OPTIONS.0)).map_err(DialogError)?;
        let (audio, all_files) = (HSTRING::from(names.audio.as_str()), HSTRING::from(names.all_files.as_str()));
        let audio_spec = HSTRING::from(audio_dialog_spec());
        let filters = [
            COMDLG_FILTERSPEC { pszName: PCWSTR(audio.as_ptr()), pszSpec: PCWSTR(audio_spec.as_ptr()) },
            COMDLG_FILTERSPEC { pszName: PCWSTR(all_files.as_ptr()), pszSpec: w!("*.*") },
        ];
        dialog.SetFileTypes(&filters).map_err(DialogError)?;
        dialog.SetFileTypeIndex(1).map_err(DialogError)?;
        show_and_read(&dialog, owner)
    }
}

/// Les noms des filtres du dialogue de sous-titres, dans la langue de l'interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleFilterNames {
    pub subtitles: String,
    pub all_files: String,
}

/// Affiche le dialogue de choix d'un fichier de sous-titres (lot T.2b) : filtre « .srt » d'abord, puis tous les fichiers.
/// Mêmes options que `pick_file` (fichier existant du système de fichiers, jamais dans les documents récents).
pub fn pick_subtitle_file(owner: Option<HWND>, names: &SubtitleFilterNames) -> Result<Option<PathBuf>, DialogError> {
    // SAFETY : mêmes garanties que `pick_file` (COM de ce fil, objets locaux, chaîne du système copiée puis libérée).
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).map_err(DialogError)?;
        let current = dialog.GetOptions().map_err(DialogError)?;
        dialog.SetOptions(FILEOPENDIALOGOPTIONS(current.0 | REQUIRED_OPTIONS.0)).map_err(DialogError)?;
        let (subtitles, all_files) = (HSTRING::from(names.subtitles.as_str()), HSTRING::from(names.all_files.as_str()));
        let filters = [
            COMDLG_FILTERSPEC { pszName: PCWSTR(subtitles.as_ptr()), pszSpec: w!("*.srt") },
            COMDLG_FILTERSPEC { pszName: PCWSTR(all_files.as_ptr()), pszSpec: w!("*.*") },
        ];
        dialog.SetFileTypes(&filters).map_err(DialogError)?;
        dialog.SetFileTypeIndex(1).map_err(DialogError)?;
        show_and_read(&dialog, owner)
    }
}

/// Affiche le dialogue de choix d'un dossier (sous-lot 2.7), modal par rapport à `owner`. `Ok(None)` : annulé.
pub fn pick_folder(owner: Option<HWND>, title: &str) -> Result<Option<PathBuf>, DialogError> {
    // SAFETY : mêmes garanties que `pick_file` (COM de ce fil, objets locaux, chaîne du système copiée puis libérée).
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).map_err(DialogError)?;
        let current = dialog.GetOptions().map_err(DialogError)?;
        dialog.SetOptions(FILEOPENDIALOGOPTIONS(current.0 | FOLDER_OPTIONS.0)).map_err(DialogError)?;
        dialog.SetTitle(&HSTRING::from(title)).map_err(DialogError)?;
        show_and_read(&dialog, owner)
    }
}

/// Montre le dialogue et rend le chemin choisi (copié, puis la chaîne du système est libérée).
///
/// # Safety
/// Appelé sur le fil de l'interface, COM initialisé pour ce fil.
unsafe fn show_and_read(dialog: &IFileOpenDialog, owner: Option<HWND>) -> Result<Option<PathBuf>, DialogError> {
    // SAFETY : voir ci-dessus ; `name` vient de `GetDisplayName` et est libéré une seule fois.
    unsafe {
        match dialog.Show(owner) {
            Ok(()) => {}
            Err(error) if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => return Ok(None),
            Err(error) => return Err(DialogError(error)),
        }
        let item = dialog.GetResult().map_err(DialogError)?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).map_err(DialogError)?;
        let path = PathBuf::from(OsString::from_wide(name.as_wide()));
        CoTaskMemFree(Some(name.0.cast_const().cast()));
        Ok(Some(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_the_dialog_options_when_read_then_the_recent_documents_list_is_never_fed() {
        // C26 : sans cette option, Windows ajoute chaque fichier ouvert à « Documents récents ».
        assert_ne!(REQUIRED_OPTIONS.0 & FOS_DONTADDTORECENT.0, 0);
    }

    #[test]
    fn given_the_folder_dialog_options_when_read_then_it_picks_an_existing_folder_and_never_feeds_the_recent_list() {
        // Sous-lot 2.7 : choisir un dossier à exclure ne doit pas lui-même laisser de trace dans Windows.
        for option in [FOS_DONTADDTORECENT, FOS_PICKFOLDERS, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST] {
            assert_ne!(FOLDER_OPTIONS.0 & option.0, 0);
        }
        assert_eq!(FOLDER_OPTIONS.0 & FOS_FILEMUSTEXIST.0, 0, "un dossier n'est pas un fichier");
    }

    #[test]
    fn given_the_dialog_options_when_read_then_only_existing_files_of_the_file_system_are_accepted() {
        for option in [FOS_FORCEFILESYSTEM, FOS_FILEMUSTEXIST, FOS_PATHMUSTEXIST] {
            assert_ne!(REQUIRED_OPTIONS.0 & option.0, 0);
        }
    }

    #[test]
    fn given_the_external_audio_filter_when_built_then_only_extensions_decoded_by_the_child_are_listed() {
        let spec = audio_dialog_spec();
        assert_eq!(spec, "*.m4a;*.mka;*.flac;*.wav;*.ogg;*.oga;*.mp3");
        assert!(!spec.contains("ac3"), "AC-3/E-AC-3 brut est refuse par detect_unsupported_raw_header");
        assert!(!spec.contains("dts"), "DTS n'est pas decode par le fils");
    }
}
