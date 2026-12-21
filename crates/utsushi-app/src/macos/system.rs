//! Ce que le lecteur demande à macOS hors de sa fenêtre : choisir un fichier, le montrer dans le Finder, copier un texte,
//! connaître la langue et empêcher la veille.
#![allow(unsafe_code)]

use std::path::{Path, PathBuf};

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSModalResponseOK, NSOpenPanel, NSPasteboard, NSPasteboardTypeString, NSWindow, NSWorkspace};
use objc2_foundation::{
    NSActivityOptions, NSArray, NSDate, NSDateFormatter, NSDateFormatterStyle, NSLocale, NSObjectProtocol,
    NSProcessInfo, NSString, NSURL,
};
use utsushi_ui::Language;
use utsushi_ui::power::{ExecutionState, Mode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    File,
    Folder,
}

/// Demande un fichier ou un dossier dans une feuille de `window`, sans arrêter la lecture. `then` n'est appelé qu'avec un
/// choix. Tous les fichiers sont proposés : la sonde décide, comme pour « Tous les fichiers » sous Windows.
pub fn pick(window: &NSWindow, pick: Pick, prompt: &str, then: impl Fn(PathBuf) + 'static) {
    let panel = NSOpenPanel::openPanel(MainThreadMarker::from(window));
    panel.setCanChooseFiles(pick == Pick::File);
    panel.setCanChooseDirectories(pick == Pick::Folder);
    panel.setAllowsMultipleSelection(false);
    panel.setPrompt(Some(&NSString::from_str(prompt)));
    let answered = panel.clone();
    let handler = RcBlock::new(move |response| {
        if response == NSModalResponseOK
            && let Some(path) = answered.URLs().firstObject().and_then(|url| url.to_file_path())
        {
            then(path);
        }
    });
    panel.beginSheetModalForWindow_completionHandler(window, &handler);
}

/// Montre le fichier dans le Finder. Faux s'il n'existe plus.
pub fn reveal(path: &Path) -> bool {
    let Some(url) = path.exists().then(|| NSURL::from_file_path(path)).flatten() else { return false };
    NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&[url]));
    true
}

/// Ouvre un dossier dans le Finder.
pub fn open_folder(path: &Path) {
    if let Some(url) = NSURL::from_directory_path(path) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

/// Le jour d'un instant Unix, écrit selon les réglages régionaux de l'utilisateur.
pub fn short_date(unix_secs: u64) -> String {
    let date = NSDate::dateWithTimeIntervalSince1970(unix_secs as f64);
    let (day, time) = (NSDateFormatterStyle::ShortStyle, NSDateFormatterStyle::NoStyle);
    NSDateFormatter::localizedStringFromDate_dateStyle_timeStyle(&date, day, time).to_string()
}

/// Copie un texte brut. Faux si le presse-papiers le refuse.
pub fn copy(text: &str) -> bool {
    let pasteboard = NSPasteboard::generalPasteboard();
    pasteboard.clearContents();
    // SAFETY : constante d'AppKit, toujours présente.
    let kind = unsafe { NSPasteboardTypeString };
    pasteboard.setString_forType(&NSString::from_str(text), kind)
}

/// La première langue des réglages de l'utilisateur.
pub fn language() -> Language {
    NSLocale::preferredLanguages().firstObject().map_or(Language::English, |tag| Language::from_tag(&tag.to_string()))
}

/// Empêche la veille de l'écran et du Mac pendant la lecture (C41).
#[derive(Default)]
pub struct Activity(Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>);

impl ExecutionState for Activity {
    fn set(&mut self, mode: Mode) {
        let process = NSProcessInfo::processInfo();
        if let Some(activity) = self.0.take() {
            // SAFETY : activité rendue par `beginActivityWithOptions:reason:`, terminée une seule fois.
            unsafe { process.endActivity(&activity) };
        }
        if mode == Mode::KeepAwake {
            let options = NSActivityOptions::UserInitiated | NSActivityOptions::IdleDisplaySleepDisabled;
            self.0 = Some(process.beginActivityWithOptions_reason(options, &NSString::from_str("Lecture vidéo")));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// `pmset` dit ce que le système retient, pas ce que nous croyons avoir demandé.
    #[test]
    fn la_lecture_retient_la_veille_et_la_pause_la_rend() {
        let is_held = || {
            let output = Command::new("/usr/bin/pmset").args(["-g", "assertions"]).output().expect("pmset");
            let owner = format!("pid {}(", std::process::id());
            let text = String::from_utf8_lossy(&output.stdout).into_owned();
            text.lines().any(|line| line.contains(&owner) && line.contains("PreventUserIdleDisplaySleep"))
        };
        let mut activity = Activity::default();
        assert!(!is_held());
        activity.set(Mode::KeepAwake);
        assert!(is_held());
        activity.set(Mode::Release);
        assert!(!is_held());
    }

    #[test]
    fn une_date_ne_montre_que_le_jour() {
        let shown = short_date(1_800_000_000);
        assert!(shown.contains("15") && !shown.contains(':'), "{shown}");
    }

    #[test]
    fn un_fichier_disparu_n_ouvre_pas_le_finder() {
        assert!(!reveal(Path::new("/DEMO/absent.mp4")));
    }
}
