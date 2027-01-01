//! Écran des raccourcis clavier : génération de la liste depuis la table d'actions (`ActionTable`).
//!
//! Aucune touche ni aucun libellé n'est recopié à la main ici : les groupes couvrent exhaustivement `ActionId`,
//! les touches sont lues dans `ActionTable::inputs_of`, et les libellés viennent de `Texts` (`ui/texts.slint`,
//! traduits en français et en anglais).

use crate::actions::{ActionId, ActionTable, MacShortcut};

/// Catégorie d'affichage dans le panneau « Raccourcis clavier ».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShortcutGroup {
    Playback,
    Navigation,
    Audio,
    Display,
    Files,
}

impl ShortcutGroup {
    /// Ordre d'affichage des groupes (identique à la maquette validée).
    pub const ALL: [ShortcutGroup; 5] = [
        ShortcutGroup::Playback,
        ShortcutGroup::Navigation,
        ShortcutGroup::Audio,
        ShortcutGroup::Display,
        ShortcutGroup::Files,
    ];

    /// Identifiant stable passé à `Texts.shortcut-group(...)`.
    pub fn id(self) -> &'static str {
        match self {
            ShortcutGroup::Playback => "playback",
            ShortcutGroup::Navigation => "navigation",
            ShortcutGroup::Audio => "audio",
            ShortcutGroup::Display => "display",
            ShortcutGroup::Files => "files",
        }
    }
}

/// Une ligne générée depuis la table d'actions : groupe, action et touches liées formatées.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutEntry {
    pub group: ShortcutGroup,
    pub action: ActionId,
    /// Touches liées dans la table, séparées par ` / `.
    pub keys: String,
}

/// Une touche pressée dans la fenêtre des raccourcis, réduite à ce qu'elle comprend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutsPress {
    /// Fermer le panneau (Échap ou F1).
    Close,
    /// Toute autre touche (laissée à Slint pour la navigation au clavier).
    Other,
}

/// Groupe d'affichage d'une action. Le `match` est exhaustif : tout nouvel `ActionId` doit choisir son groupe.
pub fn group_of(action: ActionId) -> ShortcutGroup {
    match action {
        ActionId::PlayPause
        | ActionId::StepFrame
        | ActionId::Faster
        | ActionId::Slower
        | ActionId::NormalRate
        | ActionId::SetMarkerA
        | ActionId::SetMarkerB
        | ActionId::ClearMarkers
        | ActionId::ToggleFileLoop
        | ActionId::CycleEndAction
        | ActionId::OpenEndChoice
        | ActionId::EndChoiceLeft
        | ActionId::EndChoiceRight
        | ActionId::EndChoiceConfirm
        | ActionId::CloseEndChoice => ShortcutGroup::Playback,

        ActionId::Back
        | ActionId::Forward
        | ActionId::BackMedium
        | ActionId::ForwardMedium
        | ActionId::BackLong
        | ActionId::ForwardLong
        | ActionId::NextChapter
        | ActionId::PreviousChapter
        | ActionId::Start
        | ActionId::End
        | ActionId::GotoTime
        | ActionId::CloseGoto
        | ActionId::ToggleRemaining => ShortcutGroup::Navigation,

        ActionId::VolumeUp
        | ActionId::VolumeDown
        | ActionId::ToggleMute
        | ActionId::Equalizer
        | ActionId::CloseEqualizer
        | ActionId::EqualizerBandUp
        | ActionId::EqualizerBandDown
        | ActionId::EqualizerBandUpMore
        | ActionId::EqualizerBandDownMore
        | ActionId::EqualizerBandZero
        | ActionId::NextAudioTrack
        | ActionId::AudioDelayMinus
        | ActionId::AudioDelayPlus
        | ActionId::AudioDelayReset
        | ActionId::NextSubtitleTrack => ShortcutGroup::Audio,

        ActionId::ToggleFullscreen
        | ActionId::ExitFullscreen
        | ActionId::ToggleAlwaysOnTop
        | ActionId::ToggleMinimal
        | ActionId::ExitMinimal
        | ActionId::ToggleBitrate
        | ActionId::FocusBar
        | ActionId::Preferences
        | ActionId::ClosePreferences
        | ActionId::DismissError
        | ActionId::OpenContextMenu
        | ActionId::Shortcuts
        | ActionId::CloseShortcuts
        | ActionId::WindowScale25
        | ActionId::WindowScale50
        | ActionId::WindowScale100
        | ActionId::WindowScale150
        | ActionId::WindowScale200 => ShortcutGroup::Display,

        ActionId::Open
        | ActionId::OpenFolder
        | ActionId::OpenExternalAudio
        | ActionId::OpenSubtitles
        | ActionId::NextFile
        | ActionId::PreviousFile
        | ActionId::OpenLocation
        | ActionId::CloseFile
        | ActionId::Properties
        | ActionId::CloseProperties
        | ActionId::CaptureImage
        | ActionId::CopyImage
        | ActionId::CancelCapturePrompt
        | ActionId::CycleCapturePromptFocus
        | ActionId::TogglePlaylist
        | ActionId::TogglePlaylistShuffle
        | ActionId::ClosePlaylist
        | ActionId::PlaylistUp
        | ActionId::PlaylistDown
        | ActionId::PlaylistFirst
        | ActionId::PlaylistLast
        | ActionId::PlaylistPlay
        | ActionId::ToggleChapters
        | ActionId::CloseChapters
        | ActionId::ChaptersUp
        | ActionId::ChaptersDown
        | ActionId::ChaptersFirst
        | ActionId::ChaptersLast
        | ActionId::ChaptersPlay => ShortcutGroup::Files,
    }
}

fn is_window_scale(action: ActionId) -> bool {
    matches!(
        action,
        ActionId::WindowScale25
            | ActionId::WindowScale50
            | ActionId::WindowScale100
            | ActionId::WindowScale150
            | ActionId::WindowScale200
    )
}

/// Génère la liste ordonnée des raccourcis depuis `table` : chaque action liée apparaît exactement une fois,
/// regroupée par catégorie.
pub fn entries_from_table(table: &ActionTable) -> Vec<ShortcutEntry> {
    let mut entries = Vec::new();
    for group in ShortcutGroup::ALL {
        for action in ActionId::ALL {
            if group_of(action) != group {
                continue;
            }
            let mut inputs = table.inputs_of(action);
            if is_window_scale(action) {
                // Les caractères AZERTY sont la même touche que le chiffre : un seul nom suffit à la lire.
                inputs.retain(|input| input.to_string().ends_with(|c: char| c.is_ascii_digit()));
            }
            if inputs.is_empty() {
                continue;
            }
            let keys = inputs.iter().map(ToString::to_string).collect::<Vec<_>>().join(" / ");
            entries.push(ShortcutEntry { group, action, keys });
        }
    }
    entries
}

/// Comme [`entries_from_table`], avec une seule touche par action, écrite comme dans les menus de macOS. Les gestes de souris
/// n'y sont pas.
pub fn macos_entries(table: &ActionTable) -> Vec<ShortcutEntry> {
    let with_key =
        |entry: ShortcutEntry| Some(ShortcutEntry { keys: MacShortcut::of(table, entry.action)?.to_string(), ..entry });
    entries_from_table(table).into_iter().filter_map(with_key).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn les_raccourcis_de_macos_ont_leurs_signes_et_aucun_doublon() {
        let entries = macos_entries(&ActionTable::macos().unwrap());
        let mut keys: Vec<_> = entries.iter().map(|entry| entry.keys.as_str()).collect();
        assert!(keys.contains(&"⌃⌘F") && keys.contains(&"⇧⌘O"));
        assert!(keys.iter().all(|key| !key.contains("Ctrl") && !key.contains("Click")));
        keys.sort_unstable();
        let count = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), count);
    }
}
