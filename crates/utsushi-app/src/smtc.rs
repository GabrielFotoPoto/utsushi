//! Contrôles multimédia système Windows (SMTC, sous-lot 2.10).
//!
//! Règles de sécurité et de vie privée (D16, C97 à C101) :
//! - canal strictement limité à lecture, pause, suivant, précédent ; toute autre commande est ignorée (C99) ;
//! - aucune métadonnée de fichier (ni nom, ni chemin, ni vignette) n'est jamais publiée vers Windows : seul un titre
//!   générique traduit est affiché (C100, D16), et rien du tout en mode privé ou pour un dossier exclu (2.7) ;
//! - en mode privé ou pour un fichier exclu, les contrôles système sont désactivés (`IsEnabled = false`) et toute
//!   commande entrante est ignorée ;
//! - un échec d'initialisation n'empêche jamais le lecteur de démarrer (C101).

use windows::Foundation::TypedEventHandler;
use windows::Media::{
    MediaPlaybackStatus, MediaPlaybackType, SystemMediaTransportControls, SystemMediaTransportControlsButton,
    SystemMediaTransportControlsButtonPressedEventArgs,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::WinRT::ISystemMediaTransportControlsInterop;
use windows::core::{HSTRING, factory};

pub use crate::media_controls::{
    MediaCommand, PlaybackState, SmtcBackend, SmtcError, SmtcSnapshot, SystemControls, compute_snapshot, resolve_action,
};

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

/// Implémentation WinRT des contrôles multimédia système attachés au `HWND` de la fenêtre principale.
pub struct WindowsSmtc {
    controls: SystemMediaTransportControls,
    token: i64,
}

impl WindowsSmtc {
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
        Ok(Self { controls, token })
    }
}

impl SmtcBackend for WindowsSmtc {
    fn set_enabled(&mut self, enabled: bool) -> Result<(), SmtcError> {
        self.controls.SetIsEnabled(enabled).map_err(|_| SmtcError)
    }

    fn set_playback_status(&mut self, status: PlaybackState) -> Result<(), SmtcError> {
        let status = match status {
            PlaybackState::Closed => MediaPlaybackStatus::Closed,
            PlaybackState::Playing => MediaPlaybackStatus::Playing,
            PlaybackState::Paused => MediaPlaybackStatus::Paused,
        };
        self.controls.SetPlaybackStatus(status).map_err(|_| SmtcError)
    }

    fn set_title(&mut self, title: &str) -> Result<(), SmtcError> {
        let updater = self.controls.DisplayUpdater().map_err(|_| SmtcError)?;
        updater.SetType(MediaPlaybackType::Video).map_err(|_| SmtcError)?;
        let props = updater.VideoProperties().map_err(|_| SmtcError)?;
        props.SetTitle(&HSTRING::from(title)).map_err(|_| SmtcError)?;
        updater.Update().map_err(|_| SmtcError)
    }

    fn clear_display(&mut self) -> Result<(), SmtcError> {
        let updater = self.controls.DisplayUpdater().map_err(|_| SmtcError)?;
        updater.ClearAll().map_err(|_| SmtcError)?;
        updater.Update().map_err(|_| SmtcError)
    }
}

impl Drop for WindowsSmtc {
    fn drop(&mut self) {
        let _ = self.controls.RemoveButtonPressed(self.token);
        let _ = self.controls.SetIsEnabled(false);
    }
}

/// Les contrôles système de Windows.
pub type Smtc<B = WindowsSmtc> = SystemControls<B>;

impl Smtc<WindowsSmtc> {
    /// Initialise SMTC sur `hwnd` et envoie les commandes validées à `on_command`.
    pub fn new(hwnd: HWND, on_command: impl Fn(MediaCommand) + Send + Sync + 'static) -> windows::core::Result<Self> {
        WindowsSmtc::new(hwnd, on_command).map(Self::from_backend)
    }
}

#[cfg(test)]
mod tests {
    use utsushi_ui::actions::ActionId;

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
    fn c100_given_private_mode_or_excluded_folder_then_no_title_is_published_and_controls_are_disabled() {
        let priv_snap = compute_snapshot(true, false, true, true, false, "Lecture vidéo");
        assert_eq!(priv_snap, SmtcSnapshot { enabled: false, status: PlaybackState::Closed, title: None });

        let excl_snap = compute_snapshot(false, true, true, true, false, "Lecture vidéo");
        assert_eq!(excl_snap, SmtcSnapshot { enabled: false, status: PlaybackState::Closed, title: None });

        let normal_snap = compute_snapshot(false, false, true, true, false, "Lecture vidéo");
        assert_eq!(
            normal_snap,
            SmtcSnapshot { enabled: true, status: PlaybackState::Playing, title: Some("Lecture vidéo".to_owned()) }
        );

        let idle_snap = compute_snapshot(false, false, false, false, false, "Lecture vidéo");
        assert_eq!(idle_snap, SmtcSnapshot { enabled: true, status: PlaybackState::Closed, title: None });
    }

    #[derive(Default)]
    struct FakeSmtc {
        enabled: bool,
        status: Option<PlaybackState>,
        title: Option<String>,
        cleared: bool,
        fail_set_enabled: bool,
        fail_clear: bool,
        apply_calls: usize,
    }

    impl SmtcBackend for FakeSmtc {
        fn set_enabled(&mut self, enabled: bool) -> Result<(), SmtcError> {
            self.apply_calls += 1;
            if self.fail_set_enabled {
                return Err(SmtcError);
            }
            self.enabled = enabled;
            Ok(())
        }

        fn set_playback_status(&mut self, status: PlaybackState) -> Result<(), SmtcError> {
            self.status = Some(status);
            Ok(())
        }

        fn set_title(&mut self, title: &str) -> Result<(), SmtcError> {
            self.title = Some(title.to_owned());
            self.cleared = false;
            Ok(())
        }

        fn clear_display(&mut self) -> Result<(), SmtcError> {
            if self.fail_clear {
                return Err(SmtcError);
            }
            self.title = None;
            self.cleared = true;
            Ok(())
        }
    }

    #[test]
    fn given_playing_when_paused_then_smtc_transitions_to_paused_state() {
        let mut smtc = Smtc::from_backend(FakeSmtc::default());
        let playing = compute_snapshot(false, false, true, true, false, "Lecture vidéo");
        smtc.apply(&playing);
        assert_eq!(smtc.backend.status, Some(PlaybackState::Playing));

        assert_eq!(resolve_action(MediaCommand::Pause, true, true, false), Some(ActionId::PlayPause));
        let paused = compute_snapshot(false, false, true, false, false, "Lecture vidéo");
        smtc.apply(&paused);
        assert!(smtc.backend.enabled);
        assert_eq!(smtc.backend.status, Some(PlaybackState::Paused));
        assert_eq!(smtc.backend.title.as_deref(), Some("Lecture vidéo"));
    }

    #[test]
    fn given_last_file_in_folder_when_next_command_then_no_neighbor_and_no_error() {
        let root = std::env::temp_dir().join(format!("utsushi-smtc-next-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("ZZ-TEST-dernier.mp4");
        std::fs::write(&file, b"").unwrap();

        assert_eq!(resolve_action(MediaCommand::Next, true, true, false), Some(ActionId::NextFile));
        assert_eq!(crate::folder::neighbor(&file, crate::folder::Direction::Next), Ok(None));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn given_active_smtc_when_private_mode_or_excluded_then_controls_are_disabled_and_display_cleared() {
        let playing = compute_snapshot(false, false, true, true, false, "Lecture vidéo");

        let mut smtc_private = Smtc::from_backend(FakeSmtc::default());
        smtc_private.apply(&playing);
        let priv_snap = compute_snapshot(true, false, true, true, false, "Lecture vidéo");
        smtc_private.apply(&priv_snap);
        assert!(!smtc_private.backend.enabled);
        assert_eq!(smtc_private.backend.status, Some(PlaybackState::Closed));
        assert!(smtc_private.backend.cleared);
        assert_eq!(smtc_private.backend.title, None);

        let mut smtc_excluded = Smtc::from_backend(FakeSmtc::default());
        smtc_excluded.apply(&playing);
        let excl_snap = compute_snapshot(false, true, true, true, false, "Lecture vidéo");
        smtc_excluded.apply(&excl_snap);
        assert!(!smtc_excluded.backend.enabled);
        assert_eq!(smtc_excluded.backend.status, Some(PlaybackState::Closed));
        assert!(smtc_excluded.backend.cleared);
        assert_eq!(smtc_excluded.backend.title, None);
    }

    #[test]
    fn given_winrt_failure_on_private_mode_when_retried_then_applies_once_recovered() {
        let mut smtc = Smtc::from_backend(FakeSmtc::default());
        let playing = compute_snapshot(false, false, true, true, false, "Lecture vidéo");
        smtc.apply(&playing);

        let priv_snap = compute_snapshot(true, false, true, true, false, "Lecture vidéo");
        // Échec sur SetIsEnabled(false) : ne doit pas mémoriser `priv_snap`.
        smtc.backend.fail_set_enabled = true;
        smtc.apply(&priv_snap);
        assert!(smtc.backend.enabled);

        // Échec sur ClearAll() : ne doit pas mémoriser `priv_snap`.
        smtc.backend.fail_set_enabled = false;
        smtc.backend.fail_clear = true;
        smtc.apply(&priv_snap);
        assert_eq!(smtc.backend.title.as_deref(), Some("Lecture vidéo"));

        // Rétablissement : le prochain apply avec le même snapshot doit aboutir.
        smtc.backend.fail_clear = false;
        let calls_before = smtc.backend.apply_calls;
        smtc.apply(&priv_snap);
        assert!(smtc.backend.apply_calls > calls_before);
        assert!(!smtc.backend.enabled);
        assert!(smtc.backend.cleared);
        assert_eq!(smtc.backend.title, None);
    }

    #[test]
    fn given_partial_failure_on_exclusion_when_exclusion_cleared_then_controls_are_reenabled() {
        let mut smtc = Smtc::from_backend(FakeSmtc::default());
        let playing = compute_snapshot(false, false, true, true, false, "Lecture vidéo");
        smtc.apply(&playing);

        // Échec partiel : désactivation réussie, effacement du titre en échec.
        let excluded = compute_snapshot(false, true, true, true, false, "Lecture vidéo");
        smtc.backend.fail_clear = true;
        smtc.apply(&excluded);
        assert!(!smtc.backend.enabled);
        assert_eq!(smtc.backend.status, Some(PlaybackState::Closed));

        // Retour à l'état normal sans échec : les contrôles doivent être réactivés.
        smtc.backend.fail_clear = false;
        smtc.apply(&playing);
        assert!(smtc.backend.enabled);
        assert_eq!(smtc.backend.status, Some(PlaybackState::Playing));
        assert_eq!(smtc.backend.title.as_deref(), Some("Lecture vidéo"));
    }

    #[test]
    fn given_winrt_init_failure_when_starting_then_startup_continues_without_smtc() {
        let mut reported = false;
        let smtc = Smtc::<FakeSmtc>::try_init(|| Err(SmtcError), || reported = true);
        assert!(smtc.is_none());
        assert!(reported);
    }
}
