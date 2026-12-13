//! Contrôles multimédia système Windows (SMTC, sous-lot 2.10).
//!
//! Règles de sécurité et de vie privée (D16, C97 à C101) :
//! - canal strictement limité à lecture, pause, suivant, précédent ; toute autre commande est ignorée (C99) ;
//! - aucune métadonnée de fichier (ni nom, ni chemin, ni vignette) n'est jamais publiée vers Windows : seul un titre
//!   générique traduit est affiché (C100, D16), et rien du tout en mode privé ou pour un dossier exclu (2.7) ;
//! - en mode privé, les contrôles système sont désactivés (`IsEnabled = false`) et toute commande entrante est ignorée ;
//! - un échec d'initialisation n'empêche jamais le lecteur de démarrer (C101).

use utsushi_ui::actions::ActionId;
use windows::Foundation::TypedEventHandler;
use windows::Media::{
    MediaPlaybackStatus, MediaPlaybackType, SystemMediaTransportControls, SystemMediaTransportControlsButton,
    SystemMediaTransportControlsButtonPressedEventArgs,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::WinRT::ISystemMediaTransportControlsInterop;
use windows::core::{HSTRING, factory};

/// Commandes acceptées depuis les contrôles système (liste fermée, C99).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaCommand {
    Play,
    Pause,
    Next,
    Previous,
}

/// État de lecture publié vers Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackState {
    Closed,
    Playing,
    Paused,
}

/// État désiré des contrôles système, calculé de façon pure (testable sans fenêtre).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmtcSnapshot {
    pub enabled: bool,
    pub status: PlaybackState,
    pub title: Option<String>,
}

/// Valide un bouton reçu de Windows : seuls lecture, pause, suivant et précédent sont acceptés (C99).
pub fn parse_button(button: SystemMediaTransportControlsButton) -> Option<MediaCommand> {
    match button {
        SystemMediaTransportControlsButton::Play => Some(MediaCommand::Play),
        SystemMediaTransportControlsButton::Pause => Some(MediaCommand::Pause),
        SystemMediaTransportControlsButton::Next => Some(MediaCommand::Next),
        SystemMediaTransportControlsButton::Previous => Some(MediaCommand::Previous),
        _ => None,
    }
}

/// Traduit une commande multimédia validée en action du modèle (C97, C98).
///
/// `Play` ne bascule que si la lecture est arrêtée ou terminée ; `Pause` ne bascule que si la lecture est en cours.
pub fn resolve_action(command: MediaCommand, has_video: bool, is_playing: bool, is_ended: bool) -> Option<ActionId> {
    if !has_video {
        return None;
    }
    match command {
        MediaCommand::Play if !is_playing || is_ended => Some(ActionId::PlayPause),
        MediaCommand::Pause if is_playing && !is_ended => Some(ActionId::PlayPause),
        MediaCommand::Play | MediaCommand::Pause => None,
        MediaCommand::Next => Some(ActionId::NextFile),
        MediaCommand::Previous => Some(ActionId::PreviousFile),
    }
}

/// Calcule l'état à publier vers Windows (C100, D16, filtre 2.7).
///
/// En mode privé, les contrôles sont désactivés et aucun titre n'est publié. Pour un fichier d'un dossier exclu,
/// aucun titre n'est publié. Sinon, seul le titre générique traduit est publié (jamais le nom ni le chemin du fichier).
pub fn compute_snapshot(
    private_mode: bool,
    excluded: bool,
    has_video: bool,
    is_playing: bool,
    is_ended: bool,
    generic_title: &str,
) -> SmtcSnapshot {
    if private_mode {
        return SmtcSnapshot { enabled: false, status: PlaybackState::Closed, title: None };
    }
    if !has_video {
        return SmtcSnapshot { enabled: true, status: PlaybackState::Closed, title: None };
    }
    let status = if is_playing && !is_ended { PlaybackState::Playing } else { PlaybackState::Paused };
    let title = if excluded || generic_title.is_empty() { None } else { Some(generic_title.to_owned()) };
    SmtcSnapshot { enabled: true, status, title }
}

/// Contrôles multimédia système Windows attachés au `HWND` de la fenêtre principale.
pub struct Smtc {
    controls: SystemMediaTransportControls,
    token: i64,
    last: Option<SmtcSnapshot>,
}

impl Smtc {
    /// Initialise SMTC sur `hwnd` et envoie les commandes validées à `on_command`.
    #[allow(unsafe_code)]
    pub fn new(hwnd: HWND, on_command: impl Fn(MediaCommand) + Send + Sync + 'static) -> windows::core::Result<Self> {
        let interop: ISystemMediaTransportControlsInterop = factory::<SystemMediaTransportControls, _>()?;
        // SAFETY : `hwnd` est la poignée vivante de la fenêtre principale sur le fil d'interface.
        let controls: SystemMediaTransportControls = unsafe { interop.GetForWindow(hwnd)? };
        controls.SetIsPlayEnabled(true)?;
        controls.SetIsPauseEnabled(true)?;
        controls.SetIsNextEnabled(true)?;
        controls.SetIsPreviousEnabled(true)?;
        let handler = TypedEventHandler::<
            SystemMediaTransportControls,
            SystemMediaTransportControlsButtonPressedEventArgs,
        >::new(move |_, args| {
            if let Some(args) = args.as_ref()
                && let Ok(button) = args.Button()
                && let Some(command) = parse_button(button)
            {
                on_command(command);
            }
            Ok(())
        });
        let token = controls.ButtonPressed(&handler)?;
        Ok(Self { controls, token, last: None })
    }

    /// Applique `snapshot` aux contrôles système uniquement s'il a changé.
    pub fn apply(&mut self, snapshot: &SmtcSnapshot) {
        if self.last.as_ref() == Some(snapshot) {
            return;
        }
        let _ = self.controls.SetIsEnabled(snapshot.enabled);
        let status = match snapshot.status {
            PlaybackState::Closed => MediaPlaybackStatus::Closed,
            PlaybackState::Playing => MediaPlaybackStatus::Playing,
            PlaybackState::Paused => MediaPlaybackStatus::Paused,
        };
        let _ = self.controls.SetPlaybackStatus(status);
        if let Ok(updater) = self.controls.DisplayUpdater() {
            if let Some(ref title) = snapshot.title {
                let _ = updater.SetType(MediaPlaybackType::Video);
                if let Ok(props) = updater.VideoProperties() {
                    let _ = props.SetTitle(&HSTRING::from(title));
                }
            } else {
                let _ = updater.ClearAll();
            }
            let _ = updater.Update();
        }
        self.last = Some(snapshot.clone());
    }
}

impl Drop for Smtc {
    fn drop(&mut self) {
        let _ = self.controls.RemoveButtonPressed(self.token);
        let _ = self.controls.SetIsEnabled(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c97_given_playing_when_pause_pressed_then_resolves_to_play_pause_action() {
        assert_eq!(resolve_action(MediaCommand::Pause, true, true, false), Some(ActionId::PlayPause));
        assert_eq!(resolve_action(MediaCommand::Play, true, false, false), Some(ActionId::PlayPause));
        assert_eq!(resolve_action(MediaCommand::Play, true, false, true), Some(ActionId::PlayPause));
        // Évite d'inverser l'état si le bouton correspond déjà à l'état courant.
        assert_eq!(resolve_action(MediaCommand::Play, true, true, false), None);
        assert_eq!(resolve_action(MediaCommand::Pause, true, false, false), None);
    }

    #[test]
    fn c98_given_next_or_previous_when_video_open_then_resolves_to_neighbor_action_and_none_without_video() {
        assert_eq!(resolve_action(MediaCommand::Next, true, true, false), Some(ActionId::NextFile));
        assert_eq!(resolve_action(MediaCommand::Previous, true, false, false), Some(ActionId::PreviousFile));
        assert_eq!(resolve_action(MediaCommand::Next, false, false, false), None);
        assert_eq!(resolve_action(MediaCommand::Previous, false, false, false), None);
    }

    #[test]
    fn c99_given_unknown_or_disallowed_button_when_parsed_then_ignored() {
        assert_eq!(parse_button(SystemMediaTransportControlsButton::Play), Some(MediaCommand::Play));
        assert_eq!(parse_button(SystemMediaTransportControlsButton::Pause), Some(MediaCommand::Pause));
        assert_eq!(parse_button(SystemMediaTransportControlsButton::Next), Some(MediaCommand::Next));
        assert_eq!(parse_button(SystemMediaTransportControlsButton::Previous), Some(MediaCommand::Previous));
        assert_eq!(parse_button(SystemMediaTransportControlsButton::Stop), None);
        assert_eq!(parse_button(SystemMediaTransportControlsButton::Record), None);
        assert_eq!(parse_button(SystemMediaTransportControlsButton::FastForward), None);
        assert_eq!(parse_button(SystemMediaTransportControlsButton::Rewind), None);
        assert_eq!(parse_button(SystemMediaTransportControlsButton::ChannelUp), None);
        assert_eq!(parse_button(SystemMediaTransportControlsButton::ChannelDown), None);
        assert_eq!(parse_button(SystemMediaTransportControlsButton(999)), None);
    }

    #[test]
    fn c100_given_private_mode_or_excluded_folder_then_no_title_is_published_and_private_disables_controls() {
        let priv_snap = compute_snapshot(true, false, true, true, false, "Lecture vidéo");
        assert_eq!(priv_snap, SmtcSnapshot { enabled: false, status: PlaybackState::Closed, title: None });

        let excl_snap = compute_snapshot(false, true, true, true, false, "Lecture vidéo");
        assert_eq!(excl_snap, SmtcSnapshot { enabled: true, status: PlaybackState::Playing, title: None });

        let normal_snap = compute_snapshot(false, false, true, true, false, "Lecture vidéo");
        assert_eq!(
            normal_snap,
            SmtcSnapshot { enabled: true, status: PlaybackState::Playing, title: Some("Lecture vidéo".to_owned()) }
        );

        let idle_snap = compute_snapshot(false, false, false, false, false, "Lecture vidéo");
        assert_eq!(idle_snap, SmtcSnapshot { enabled: true, status: PlaybackState::Closed, title: None });
    }
}
