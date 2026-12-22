//! Le bloc « À l'écoute » de macOS et les touches multimédia. Le système n'apprend jamais le nom du fichier, et rien du tout
//! en mode privé ou pour un dossier exclu (`media_controls`).
#![allow(unsafe_code)]

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSDictionary, NSString};
use objc2_media_player::{
    MPMediaItemPropertyTitle, MPNowPlayingInfoCenter, MPNowPlayingPlaybackState, MPRemoteCommand,
    MPRemoteCommandCenter, MPRemoteCommandHandlerStatus,
};

use crate::media_controls::{MediaCommand, PlaybackState, SmtcBackend, SmtcError};

/// Une demande du système : ce qu'elle veut dire dépend de la lecture en cours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemRequest {
    Command(MediaCommand),
    /// La touche Lecture d'un clavier ou d'un casque.
    PlayPause,
}

pub struct NowPlaying {
    center: Retained<MPNowPlayingInfoCenter>,
    commands: Vec<(Retained<MPRemoteCommand>, Retained<AnyObject>)>,
}

impl NowPlaying {
    /// `on_request` peut être appelé depuis un autre fil d'exécution.
    pub fn new(on_request: impl Fn(SystemRequest) + Clone + Send + Sync + 'static) -> NowPlaying {
        // SAFETY : objets partagés de MediaPlayer, toujours présents.
        let (center, remote) =
            unsafe { (MPNowPlayingInfoCenter::defaultCenter(), MPRemoteCommandCenter::sharedCommandCenter()) };
        // SAFETY : simples accesseurs. Toute autre commande du système reste sans effet (C99).
        let accepted = unsafe {
            [
                (remote.playCommand(), SystemRequest::Command(MediaCommand::Play)),
                (remote.pauseCommand(), SystemRequest::Command(MediaCommand::Pause)),
                (remote.togglePlayPauseCommand(), SystemRequest::PlayPause),
                (remote.nextTrackCommand(), SystemRequest::Command(MediaCommand::Next)),
                (remote.previousTrackCommand(), SystemRequest::Command(MediaCommand::Previous)),
            ]
        };
        let listen = |(command, request): (Retained<MPRemoteCommand>, SystemRequest)| {
            let on_request = on_request.clone();
            let handler = RcBlock::new(move |_event| {
                on_request(request);
                MPRemoteCommandHandlerStatus::Success
            });
            // SAFETY : le bloc a la signature attendue ; il est `Send` et `Sync`, et MediaPlayer le garde jusqu'à `removeTarget:`.
            let target = unsafe { command.addTargetWithHandler(&handler) };
            (command, target)
        };
        NowPlaying { center, commands: accepted.into_iter().map(listen).collect() }
    }
}

impl SmtcBackend for NowPlaying {
    fn set_enabled(&mut self, enabled: bool) -> Result<(), SmtcError> {
        for (command, _) in &self.commands {
            // SAFETY : simple réglage.
            unsafe { command.setEnabled(enabled) };
        }
        Ok(())
    }

    fn set_playback_status(&mut self, status: PlaybackState) -> Result<(), SmtcError> {
        let state = match status {
            PlaybackState::Closed => MPNowPlayingPlaybackState::Stopped,
            PlaybackState::Playing => MPNowPlayingPlaybackState::Playing,
            PlaybackState::Paused => MPNowPlayingPlaybackState::Paused,
        };
        // SAFETY : simple réglage.
        unsafe { self.center.setPlaybackState(state) };
        Ok(())
    }

    fn set_title(&mut self, title: &str) -> Result<(), SmtcError> {
        let title = NSString::from_str(title);
        // SAFETY : constante de MediaPlayer, toujours présente.
        let key = unsafe { MPMediaItemPropertyTitle };
        let info = NSDictionary::<NSString, AnyObject>::from_slices(&[key], &[&title]);
        // SAFETY : le titre est une chaîne, comme MediaPlayer l'attend.
        unsafe { self.center.setNowPlayingInfo(Some(&info)) };
        Ok(())
    }

    fn clear_display(&mut self) -> Result<(), SmtcError> {
        // SAFETY : `nil` efface ce qui est publié.
        unsafe { self.center.setNowPlayingInfo(None) };
        Ok(())
    }
}

/// Le lecteur se ferme : le système oublie tout.
impl Drop for NowPlaying {
    fn drop(&mut self) {
        let _ = self.clear_display();
        let _ = self.set_playback_status(PlaybackState::Closed);
        for (command, target) in &self.commands {
            // SAFETY : cible rendue par `addTargetWithHandler:`.
            unsafe { command.removeTarget(Some(target)) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_controls::{SystemControls, compute_snapshot};

    /// Ce que le système tient vraiment, relu chez lui.
    #[test]
    fn le_systeme_n_apprend_qu_un_titre_general_et_rien_en_mode_prive() {
        let mut controls = SystemControls::from_backend(NowPlaying::new(|_| {}));
        // SAFETY : lectures simples.
        let published = || unsafe {
            let center = MPNowPlayingInfoCenter::defaultCenter();
            let is_enabled = MPRemoteCommandCenter::sharedCommandCenter().playCommand().isEnabled();
            let info = center.nowPlayingInfo();
            let title = info.as_ref().and_then(|info| info.objectForKey(MPMediaItemPropertyTitle));
            let title = title.and_then(|title| title.downcast::<NSString>().ok()).map(|title| title.to_string());
            (is_enabled, center.playbackState(), title, info.map_or(0, |info| info.count()))
        };
        let title = Some("DEMO".to_owned());
        controls.apply(&compute_snapshot(false, false, true, true, false, "DEMO"));
        assert_eq!(published(), (true, MPNowPlayingPlaybackState::Playing, title.clone(), 1));
        controls.apply(&compute_snapshot(false, false, true, false, false, "DEMO"));
        assert_eq!(published(), (true, MPNowPlayingPlaybackState::Paused, title, 1));
        for (is_private, is_excluded) in [(true, false), (false, true)] {
            controls.apply(&compute_snapshot(is_private, is_excluded, true, true, false, "DEMO"));
            assert_eq!(published(), (false, MPNowPlayingPlaybackState::Stopped, None, 0));
        }
        controls.apply(&compute_snapshot(false, false, true, true, false, "DEMO"));
        drop(controls);
        let (_, state, title, _) = published();
        assert_eq!((state, title), (MPNowPlayingPlaybackState::Stopped, None));
    }
}
