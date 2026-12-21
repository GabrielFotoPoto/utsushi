//! Contrôles multimédia du système (SMTC sous Windows, « À l'écoute » sur macOS) : ce qui est accepté et ce qui est publié.
//! Commun aux deux systèmes ; les règles de vie privée sont celles de `docs/LOT-2.md` (D16, C97 à C101).

use utsushi_ui::actions::ActionId;

/// Commandes acceptées depuis les contrôles système (liste fermée, C99).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaCommand {
    Play,
    Pause,
    Next,
    Previous,
}

/// État de lecture publié vers le système.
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

/// Calcule l'état à publier vers le système (C100, D16, filtre 2.7).
///
/// En mode privé ou pour un fichier d'un dossier exclu, les contrôles sont désactivés et rien n'est publié.
/// Sinon, seul le titre générique traduit est publié (jamais le nom ni le chemin du fichier).
pub fn compute_snapshot(
    private_mode: bool,
    excluded: bool,
    has_video: bool,
    is_playing: bool,
    is_ended: bool,
    generic_title: &str,
) -> SmtcSnapshot {
    if private_mode || excluded {
        return SmtcSnapshot { enabled: false, status: PlaybackState::Closed, title: None };
    }
    if !has_video {
        return SmtcSnapshot { enabled: true, status: PlaybackState::Closed, title: None };
    }
    let status = if is_playing && !is_ended { PlaybackState::Playing } else { PlaybackState::Paused };
    let title = if generic_title.is_empty() { None } else { Some(generic_title.to_owned()) };
    SmtcSnapshot { enabled: true, status, title }
}

/// Échec d'un appel au système sur les contrôles multimédia système.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SmtcError;

/// Abstraction des appels au système (testable sans fenêtre).
pub trait SmtcBackend {
    fn set_enabled(&mut self, enabled: bool) -> Result<(), SmtcError>;
    fn set_playback_status(&mut self, status: PlaybackState) -> Result<(), SmtcError>;
    fn set_title(&mut self, title: &str) -> Result<(), SmtcError>;
    fn clear_display(&mut self) -> Result<(), SmtcError>;
}

/// Contrôles multimédia du système, avec mémorisation du dernier état appliqué avec succès.
pub struct SystemControls<B> {
    pub(crate) backend: B,
    last: Option<SmtcSnapshot>,
}

impl<B: SmtcBackend> SystemControls<B> {
    /// Construit un contrôleur SMTC à partir d'un backend fourni.
    pub fn from_backend(backend: B) -> Self {
        Self { backend, last: None }
    }

    /// Initialise SMTC sans bloquer le démarrage en cas d'échec (C101).
    pub fn try_init<E>(create: impl FnOnce() -> Result<B, E>, on_unavailable: impl FnOnce()) -> Option<Self> {
        match create() {
            Ok(backend) => Some(Self::from_backend(backend)),
            Err(_) => {
                on_unavailable();
                None
            }
        }
    }

    /// Applique `snapshot` aux contrôles système s'il a changé ; réinitialise l'état mémorisé en cas d'échec.
    pub fn apply(&mut self, snapshot: &SmtcSnapshot) {
        if self.last.as_ref() == Some(snapshot) {
            return;
        }
        match self.try_apply(snapshot) {
            Ok(()) => self.last = Some(snapshot.clone()),
            Err(_) => self.last = None,
        }
    }

    fn try_apply(&mut self, snapshot: &SmtcSnapshot) -> Result<(), SmtcError> {
        self.backend.set_enabled(snapshot.enabled)?;
        self.backend.set_playback_status(snapshot.status)?;
        if let Some(ref title) = snapshot.title {
            self.backend.set_title(title)?;
        } else {
            self.backend.clear_display()?;
        }
        Ok(())
    }
}
